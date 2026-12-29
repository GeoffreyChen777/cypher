import AppKit
import CoreGraphics
import Foundation

// Disposable native macOS AppKit fixture for Computer Use E2E verification.
//
// Modes:
//   1. Main target app (default):
//      CuTestTarget --state-file <path> [--x <f>] [--y <f>] [--w <f>] [--h <f>]
//                   [--start-unfocused] [--with-overlay --overlay-helper <path>]
//   2. Overlay helper (--overlay-only):
//      NotificationCenter --overlay-only --parent-pid <pid> --x <f> --y <f> --w <f> --h <f>
//                         --meta-file <path>
//      Opens an NSStatusWindowLevel click-through transparent NSWindow covering the
//      target window to simulate macOS NotificationCenter's elevated transparent backdrop.

struct RectJSON: Codable {
    let x: Double
    let y: Double
    let width: Double
    let height: Double
}

struct PointJSON: Codable {
    let x: Double
    let y: Double
}

struct StyleRunJSON: Codable, Equatable {
    let text: String
    let bold: Bool
    let italic: Bool
    let underline: Bool
}

struct OverlayMetaJSON: Codable {
    let pid: Int32
    let windowId: Int
    let bounds: RectJSON
}

struct TargetStateJSON: Codable {
    let pid: Int32
    let windowId: Int
    let overlayPid: Int32?
    let overlayWindowId: Int?
    let windowBounds: RectJSON
    let submitButtonBounds: RectJSON
    let textViewBounds: RectJSON
    let plainText: String
    let runs: [StyleRunJSON]
    let submitCount: Int
    let menuTriggeredCount: Int
    let lastClickWindowPoint: PointJSON?
    let lastClickScreenPoint: PointJSON?
    let lastClickInsideSubmit: Bool?
    let lastKeyModifierFlags: UInt
    let updatedAtMs: Int64
}

func primaryScreenHeight() -> CGFloat {
    if let primary = NSScreen.screens.first {
        return primary.frame.height
    }
    return CGFloat(CGDisplayPixelsHigh(CGMainDisplayID()))
}

func cgRectFromAppKitScreenRect(_ rect: NSRect) -> RectJSON {
    let h = primaryScreenHeight()
    return RectJSON(
        x: Double(rect.origin.x),
        y: Double(h - rect.origin.y - rect.size.height),
        width: Double(rect.size.width),
        height: Double(rect.size.height)
    )
}

func appKitScreenRectFromCG(x: Double, y: Double, w: Double, h: Double) -> NSRect {
    let screenH = primaryScreenHeight()
    return NSRect(
        x: CGFloat(x),
        y: screenH - CGFloat(y) - CGFloat(h),
        width: CGFloat(w),
        height: CGFloat(h)
    )
}

func cgPointFromAppKitScreenPoint(_ pt: NSPoint) -> PointJSON {
    let h = primaryScreenHeight()
    return PointJSON(x: Double(pt.x), y: Double(h - pt.y))
}

func writeJSONAtomically<T: Encodable>(_ value: T, to path: String) {
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
    guard let data = try? encoder.encode(value) else { return }
    let url = URL(fileURLWithPath: path)
    let tmpUrl = URL(fileURLWithPath: "\(path).tmp.\(getpid())")
    do {
        try data.write(to: tmpUrl, options: .atomic)
        _ = try? FileManager.default.removeItem(at: url)
        try FileManager.default.moveItem(at: tmpUrl, to: url)
    } catch {
        try? data.write(to: url)
    }
}

func parseArgs() -> [String: String] {
    var out: [String: String] = [:]
    let args = CommandLine.arguments
    var i = 1
    while i < args.count {
        let arg = args[i]
        if arg.hasPrefix("--") {
            if i + 1 < args.count && !args[i + 1].hasPrefix("--") {
                out[arg] = args[i + 1]
                i += 2
            } else {
                out[arg] = "true"
                i += 1
            }
        } else {
            i += 1
        }
    }
    return out
}

// ============================================================================
// Mode 2: Click-Through NSStatusWindowLevel Overlay Helper
// ============================================================================

final class OverlayHelperDelegate: NSObject, NSApplicationDelegate {
    let parentPid: pid_t
    let cgRect: RectJSON
    let metaFile: String
    var window: NSWindow?
    var parentWatchTimer: Timer?

    init(parentPid: pid_t, cgRect: RectJSON, metaFile: String) {
        self.parentPid = parentPid
        self.cgRect = cgRect
        self.metaFile = metaFile
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let frame = appKitScreenRectFromCG(x: cgRect.x, y: cgRect.y, w: cgRect.width, h: cgRect.height)
        let win = NSWindow(
            contentRect: frame,
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        win.level = .statusBar // NSStatusWindowLevel (layer > 0, typically 25)
        win.ignoresMouseEvents = true
        win.alphaValue = 1.0
        win.isOpaque = false
        // Near-zero alpha tint guarantees WindowServer creates a real on-screen backing
        // surface (visible in CGWindowListCopyWindowInfo with alpha=1.0, layer=25) while
        // staying visually transparent and 100% click-through.
        win.backgroundColor = NSColor(white: 0.0, alpha: 0.004)
        win.hasShadow = false
        win.collectionBehavior = [.canJoinAllSpaces, .stationary, .ignoresCycle]
        win.orderFrontRegardless()
        self.window = win

        let meta = OverlayMetaJSON(
            pid: getpid(),
            windowId: win.windowNumber,
            bounds: cgRectFromAppKitScreenRect(win.frame)
        )
        writeJSONAtomically(meta, to: metaFile)

        // Exit immediately if parent disappears or stdin pipe closes.
        if parentPid > 1 {
            parentWatchTimer = Timer.scheduledTimer(withTimeInterval: 0.25, repeats: true) { [weak self] _ in
                guard let self else { return }
                if kill(self.parentPid, 0) != 0 && errno == ESRCH {
                    NSApp.terminate(nil)
                }
            }
        }
        DispatchQueue.global(qos: .utility).async {
            var byte: UInt8 = 0
            while read(STDIN_FILENO, &byte, 1) > 0 {}
            DispatchQueue.main.async {
                NSApp.terminate(nil)
            }
        }
    }
}

// ============================================================================
// Mode 1: Main CuTestTarget App (Rich Text NSTextView + Submit Button)
// ============================================================================

final class CuRichTextView: NSTextView {
    var onTelemetryChange: (() -> Void)?
    var lastKeyModifierFlags: UInt = 0

    override func keyDown(with event: NSEvent) {
        lastKeyModifierFlags = event.modifierFlags.intersection(.deviceIndependentFlagsMask).rawValue
        super.keyDown(with: event)
        onTelemetryChange?()
    }

    private func defaultBaseFont() -> NSFont {
        return NSFont(name: "Helvetica Neue", size: 22) ?? NSFont.systemFont(ofSize: 22)
    }

    private func toggledFont(_ font: NSFont, trait: NSFontTraitMask) -> NSFont {
        let fm = NSFontManager.shared
        let traits = fm.traits(of: font)
        if traits.contains(trait) {
            return fm.convert(font, toNotHaveTrait: trait)
        } else {
            return fm.convert(font, toHaveTrait: trait)
        }
    }

    @objc func toggleBoldFormat(_ sender: Any?) {
        applyFontTraitToggle(.boldFontMask)
    }

    @objc func toggleItalicFormat(_ sender: Any?) {
        applyFontTraitToggle(.italicFontMask)
    }

    @objc func toggleUnderlineFormat(_ sender: Any?) {
        let range = selectedRange()
        if range.length > 0, let storage = textStorage {
            var allUnderlined = true
            storage.enumerateAttribute(.underlineStyle, in: range, options: []) { val, _, _ in
                let raw = (val as? NSNumber)?.intValue ?? 0
                if raw == 0 { allUnderlined = false }
            }
            storage.beginEditing()
            if allUnderlined {
                storage.removeAttribute(.underlineStyle, range: range)
            } else {
                storage.addAttribute(.underlineStyle, value: NSUnderlineStyle.single.rawValue, range: range)
            }
            storage.endEditing()
        } else {
            var attrs = typingAttributes
            let current = (attrs[.underlineStyle] as? NSNumber)?.intValue ?? 0
            if current != 0 {
                attrs.removeValue(forKey: .underlineStyle)
            } else {
                attrs[.underlineStyle] = NSUnderlineStyle.single.rawValue
            }
            typingAttributes = attrs
        }
        onTelemetryChange?()
    }

    @objc func clearDocument(_ sender: Any?) {
        let base = defaultBaseFont()
        textStorage?.setAttributedString(NSAttributedString(string: ""))
        typingAttributes = [
            .font: base,
            .foregroundColor: NSColor.black,
        ]
        onTelemetryChange?()
    }

    private func applyFontTraitToggle(_ trait: NSFontTraitMask) {
        let base = defaultBaseFont()
        let range = selectedRange()
        if range.length > 0, let storage = textStorage {
            let fm = NSFontManager.shared
            var allHaveTrait = true
            storage.enumerateAttribute(.font, in: range, options: []) { val, _, _ in
                let f = (val as? NSFont) ?? base
                if !fm.traits(of: f).contains(trait) {
                    allHaveTrait = false
                }
            }
            storage.beginEditing()
            storage.enumerateAttribute(.font, in: range, options: []) { val, subRange, _ in
                let f = (val as? NSFont) ?? base
                let converted = allHaveTrait
                    ? fm.convert(f, toNotHaveTrait: trait)
                    : fm.convert(f, toHaveTrait: trait)
                storage.addAttribute(.font, value: converted, range: subRange)
            }
            storage.endEditing()
        } else {
            var attrs = typingAttributes
            let currentFont = (attrs[.font] as? NSFont) ?? base
            attrs[.font] = toggledFont(currentFont, trait: trait)
            attrs[.foregroundColor] = NSColor.black
            typingAttributes = attrs
        }
        onTelemetryChange?()
    }
}

final class TargetAppDelegate: NSObject, NSApplicationDelegate, NSTextViewDelegate, NSWindowDelegate {
    let stateFile: String
    let requestedX: Double
    let requestedY: Double
    let requestedW: Double
    let requestedH: Double
    let startUnfocused: Bool
    let withOverlay: Bool
    let overlayHelperPath: String?

    var window: NSWindow!
    var textView: CuRichTextView!
    var submitButton: NSButton!
    var statusLabel: NSTextField!
    var submitCount = 0
    var menuTriggeredCount = 0
    var lastClickWindowPoint: PointJSON?
    var lastClickScreenPoint: PointJSON?
    var lastClickInsideSubmit: Bool?
    var eventMonitor: Any?

    var overlayProcess: Process?
    var overlayStdinPipe: Pipe?
    var overlayMetaFile: String?
    var overlayPid: Int32?
    var overlayWindowId: Int?
    var overlayPollTimer: Timer?

    init(args: [String: String]) {
        self.stateFile = args["--state-file"] ?? "/tmp/cu-test-target-state.json"
        self.requestedX = Double(args["--x"] ?? "") ?? 1100.0
        self.requestedY = Double(args["--y"] ?? "") ?? 260.0
        self.requestedW = Double(args["--w"] ?? "") ?? 560.0
        self.requestedH = Double(args["--h"] ?? "") ?? 420.0
        self.startUnfocused = args["--start-unfocused"] != nil
        self.withOverlay = args["--with-overlay"] != nil
        self.overlayHelperPath = args["--overlay-helper"]
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        buildMainMenu()

        let screenFrame = NSScreen.screens.first?.frame ?? NSRect(x: 0, y: 0, width: 1920, height: 1080)
        let clampedW = min(requestedW, Double(screenFrame.width) - 40.0)
        let clampedH = min(requestedH, Double(screenFrame.height) - 80.0)
        let clampedX = max(20.0, min(requestedX, Double(screenFrame.width) - clampedW - 20.0))
        let clampedY = max(40.0, min(requestedY, Double(screenFrame.height) - clampedH - 40.0))

        let frame = appKitScreenRectFromCG(x: clampedX, y: clampedY, w: clampedW, h: clampedH)
        window = NSWindow(
            contentRect: frame,
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        window.title = "CuTestTarget"
        window.appearance = NSAppearance(named: .aqua)
        window.delegate = self

        let content = NSView(frame: NSRect(x: 0, y: 0, width: clampedW, height: clampedH))
        content.wantsLayer = true
        content.layer?.backgroundColor = NSColor.white.cgColor
        window.contentView = content

        let header = NSTextField(labelWithString: "CuTestTarget — Computer Use E2E Fixture")
        header.font = NSFont.boldSystemFont(ofSize: 16)
        header.textColor = .black
        header.frame = NSRect(x: 20, y: clampedH - 42, width: clampedW - 180, height: 24)
        content.addSubview(header)

        statusLabel = NSTextField(labelWithString: "Submits: 0")
        statusLabel.font = NSFont.boldSystemFont(ofSize: 15)
        statusLabel.alignment = .center
        statusLabel.drawsBackground = true
        statusLabel.backgroundColor = NSColor(calibratedRed: 0.92, green: 0.94, blue: 0.97, alpha: 1.0)
        statusLabel.textColor = .black
        statusLabel.frame = NSRect(x: clampedW - 150, y: clampedH - 44, width: 130, height: 28)
        content.addSubview(statusLabel)

        let scrollFrame = NSRect(x: 20, y: 76, width: clampedW - 40, height: clampedH - 132)
        let scrollView = NSScrollView(frame: scrollFrame)
        scrollView.borderType = .bezelBorder
        scrollView.hasVerticalScroller = true
        scrollView.hasHorizontalScroller = false
        scrollView.autoresizingMask = [.width, .height]

        let tv = CuRichTextView(frame: NSRect(x: 0, y: 0, width: scrollFrame.width, height: scrollFrame.height))
        tv.minSize = NSSize(width: 0, height: scrollFrame.height)
        tv.maxSize = NSSize(width: CGFloat.greatestFiniteMagnitude, height: CGFloat.greatestFiniteMagnitude)
        tv.isVerticallyResizable = true
        tv.isHorizontallyResizable = false
        tv.autoresizingMask = [.width]
        tv.textContainer?.containerSize = NSSize(width: scrollFrame.width, height: CGFloat.greatestFiniteMagnitude)
        tv.textContainer?.widthTracksTextView = true

        tv.isRichText = true
        tv.usesFontPanel = true
        tv.allowsUndo = true
        tv.isEditable = true
        tv.isSelectable = true
        tv.isAutomaticQuoteSubstitutionEnabled = false
        tv.isAutomaticDashSubstitutionEnabled = false
        tv.isAutomaticSpellingCorrectionEnabled = false
        tv.isAutomaticTextReplacementEnabled = false
        tv.isContinuousSpellCheckingEnabled = false
        tv.isGrammarCheckingEnabled = false
        tv.backgroundColor = .white
        tv.textColor = .black
        let baseFont = NSFont(name: "Helvetica Neue", size: 22) ?? NSFont.systemFont(ofSize: 22)
        tv.font = baseFont
        tv.typingAttributes = [
            .font: baseFont,
            .foregroundColor: NSColor.black,
        ]
        tv.setAccessibilityTitle("Editor")
        tv.setAccessibilityLabel("Editor")
        tv.delegate = self
        tv.onTelemetryChange = { [weak self] in
            self?.writeTelemetry()
        }
        scrollView.documentView = tv
        content.addSubview(scrollView)
        self.textView = tv

        let btn = NSButton(title: "Submit", target: self, action: #selector(handleSubmit(_:)))
        btn.bezelStyle = .rounded
        btn.font = NSFont.boldSystemFont(ofSize: 16)
        btn.frame = NSRect(x: clampedW - 160, y: 18, width: 140, height: 42)
        btn.setAccessibilityTitle("Submit")
        btn.setAccessibilityLabel("Submit")
        content.addSubview(btn)
        self.submitButton = btn

        if startUnfocused {
            window.orderFrontRegardless()
        } else {
            window.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
        }

        eventMonitor = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown]) { [weak self] event in
            self?.recordMouseDown(event)
            return event
        }

        if withOverlay {
            spawnOverlayHelper()
        }

        writeTelemetry()
    }

    func applicationWillTerminate(_ notification: Notification) {
        if let monitor = eventMonitor {
            NSEvent.removeMonitor(monitor)
        }
        overlayPollTimer?.invalidate()
        if let proc = overlayProcess, proc.isRunning {
            proc.terminate()
        }
        if let meta = overlayMetaFile {
            try? FileManager.default.removeItem(atPath: meta)
        }
    }

    func windowDidMove(_ notification: Notification) {
        writeTelemetry()
    }

    func windowDidResize(_ notification: Notification) {
        writeTelemetry()
    }

    func textDidChange(_ notification: Notification) {
        writeTelemetry()
    }

    func textViewDidChangeTypingAttributes(_ notification: Notification) {
        writeTelemetry()
    }

    private func buildMainMenu() {
        let mainMenu = NSMenu()

        let appMenuItem = NSMenuItem()
        mainMenu.addItem(appMenuItem)
        let appMenu = NSMenu(title: "CuTestTarget")
        appMenu.addItem(withTitle: "Quit CuTestTarget", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appMenuItem.submenu = appMenu

        let fileMenuItem = NSMenuItem()
        mainMenu.addItem(fileMenuItem)
        let fileMenu = NSMenu(title: "File")
        fileMenu.addItem(withTitle: "New", action: #selector(CuRichTextView.clearDocument(_:)), keyEquivalent: "n")
        fileMenuItem.submenu = fileMenu

        let editMenuItem = NSMenuItem()
        mainMenu.addItem(editMenuItem)
        let editMenu = NSMenu(title: "Edit")
        editMenu.addItem(withTitle: "Undo", action: Selector(("undo:")), keyEquivalent: "z")
        editMenu.addItem(NSMenuItem.separator())
        editMenu.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        editMenu.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        editMenu.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        editMenu.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editMenuItem.submenu = editMenu

        let formatMenuItem = NSMenuItem()
        mainMenu.addItem(formatMenuItem)
        let formatMenu = NSMenu(title: "Format")
        formatMenu.addItem(withTitle: "Bold", action: #selector(CuRichTextView.toggleBoldFormat(_:)), keyEquivalent: "b")
        formatMenu.addItem(withTitle: "Italic", action: #selector(CuRichTextView.toggleItalicFormat(_:)), keyEquivalent: "i")
        formatMenu.addItem(withTitle: "Underline", action: #selector(CuRichTextView.toggleUnderlineFormat(_:)), keyEquivalent: "u")
        formatMenuItem.submenu = formatMenu

        let actionsMenuItem = NSMenuItem(title: "Actions", action: nil, keyEquivalent: "")
        mainMenu.addItem(actionsMenuItem)
        let actionsMenu = NSMenu(title: "Actions")
        actionsMenu.autoenablesItems = false
        let markVerifiedItem = NSMenuItem(
            title: "Mark Verified",
            action: #selector(handleMarkVerified(_:)),
            keyEquivalent: ""
        )
        markVerifiedItem.target = self
        markVerifiedItem.isEnabled = true
        actionsMenu.addItem(markVerifiedItem)
        let disabledItem = NSMenuItem(
            title: "Disabled Action",
            action: #selector(handleMarkVerified(_:)),
            keyEquivalent: ""
        )
        disabledItem.target = self
        disabledItem.isEnabled = false
        actionsMenu.addItem(disabledItem)
        actionsMenuItem.submenu = actionsMenu

        NSApp.mainMenu = mainMenu
    }

    private func spawnOverlayHelper() {
        guard let helperPath = overlayHelperPath, FileManager.default.isExecutableFile(atPath: helperPath) else {
            return
        }
        let meta = "\(stateFile).overlay.json"
        self.overlayMetaFile = meta
        let winCG = cgRectFromAppKitScreenRect(window.frame)

        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: helperPath)
        proc.arguments = [
            "--overlay-only",
            "--parent-pid", String(getpid()),
            "--x", String(format: "%.1f", winCG.x - 10.0),
            "--y", String(format: "%.1f", winCG.y - 10.0),
            "--w", String(format: "%.1f", winCG.width + 20.0),
            "--h", String(format: "%.1f", winCG.height + 20.0),
            "--meta-file", meta,
        ]
        let pipe = Pipe()
        proc.standardInput = pipe
        do {
            try proc.run()
            self.overlayProcess = proc
            self.overlayStdinPipe = pipe
            self.overlayPid = proc.processIdentifier
        } catch {
            return
        }

        overlayPollTimer = Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { [weak self] timer in
            guard let self, let metaPath = self.overlayMetaFile else {
                timer.invalidate()
                return
            }
            if let data = try? Data(contentsOf: URL(fileURLWithPath: metaPath)),
               let parsed = try? JSONDecoder().decode(OverlayMetaJSON.self, from: data)
            {
                self.overlayPid = parsed.pid
                self.overlayWindowId = parsed.windowId
                self.writeTelemetry()
                timer.invalidate()
            }
        }
    }

    private func recordMouseDown(_ event: NSEvent) {
        guard event.window === window else { return }
        let loc = event.locationInWindow
        let winH = window.frame.height
        let winPt = PointJSON(x: Double(loc.x), y: Double(winH - loc.y))
        let screenNS = window.convertPoint(toScreen: loc)
        let screenCG = cgPointFromAppKitScreenPoint(screenNS)
        let submitCG = cgRectForView(submitButton)
        let inside =
            screenCG.x >= submitCG.x && screenCG.x < submitCG.x + submitCG.width &&
            screenCG.y >= submitCG.y && screenCG.y < submitCG.y + submitCG.height
        lastClickWindowPoint = winPt
        lastClickScreenPoint = screenCG
        lastClickInsideSubmit = inside
        writeTelemetry()
    }

    @objc private func handleSubmit(_ sender: Any?) {
        submitCount += 1
        statusLabel.stringValue = "Submitted #\(submitCount)"
        statusLabel.backgroundColor = NSColor(calibratedRed: 0.16, green: 0.65, blue: 0.30, alpha: 1.0)
        statusLabel.textColor = .white
        writeTelemetry()
    }

    @objc private func handleMarkVerified(_ sender: Any?) {
        menuTriggeredCount += 1
        statusLabel.stringValue = "Verified #\(menuTriggeredCount)"
        statusLabel.backgroundColor = NSColor(calibratedRed: 0.14, green: 0.45, blue: 0.85, alpha: 1.0)
        statusLabel.textColor = .white
        writeTelemetry()
    }

    private func cgRectForView(_ view: NSView) -> RectJSON {
        let inWindow = view.convert(view.bounds, to: nil)
        let inScreen = window.convertToScreen(inWindow)
        return cgRectFromAppKitScreenRect(inScreen)
    }

    private func extractStyleRuns() -> [StyleRunJSON] {
        guard let storage = textView.textStorage, storage.length > 0 else { return [] }
        let fm = NSFontManager.shared
        var merged: [StyleRunJSON] = []
        let full = NSRange(location: 0, length: storage.length)
        storage.enumerateAttributes(in: full, options: []) { attrs, range, _ in
            let text = (storage.string as NSString).substring(with: range)
            if text.isEmpty { return }
            let font = attrs[.font] as? NSFont
            let traits = font.map { fm.traits(of: $0) } ?? []
            let bold = traits.contains(.boldFontMask)
            let italic = traits.contains(.italicFontMask)
            let underlineVal = (attrs[.underlineStyle] as? NSNumber)?.intValue ?? 0
            let underline = underlineVal != 0
            if let last = merged.last,
               last.bold == bold && last.italic == italic && last.underline == underline
            {
                merged[merged.count - 1] = StyleRunJSON(
                    text: last.text + text,
                    bold: bold,
                    italic: italic,
                    underline: underline
                )
            } else {
                merged.append(StyleRunJSON(text: text, bold: bold, italic: italic, underline: underline))
            }
        }
        return merged
    }

    func writeTelemetry() {
        guard let win = window, let tv = textView, let btn = submitButton else { return }
        let state = TargetStateJSON(
            pid: getpid(),
            windowId: win.windowNumber,
            overlayPid: overlayPid,
            overlayWindowId: overlayWindowId,
            windowBounds: cgRectFromAppKitScreenRect(win.frame),
            submitButtonBounds: cgRectForView(btn),
            textViewBounds: cgRectForView(tv.enclosingScrollView ?? tv),
            plainText: tv.string,
            runs: extractStyleRuns(),
            submitCount: submitCount,
            menuTriggeredCount: menuTriggeredCount,
            lastClickWindowPoint: lastClickWindowPoint,
            lastClickScreenPoint: lastClickScreenPoint,
            lastClickInsideSubmit: lastClickInsideSubmit,
            lastKeyModifierFlags: tv.lastKeyModifierFlags,
            updatedAtMs: Int64(Date().timeIntervalSince1970 * 1000.0)
        )
        writeJSONAtomically(state, to: stateFile)
    }
}

// ============================================================================
// Entry Point
// ============================================================================

let parsedArgs = parseArgs()
let app = NSApplication.shared

if parsedArgs["--overlay-only"] != nil {
    app.setActivationPolicy(.accessory)
    let parentPid = pid_t(Int32(parsedArgs["--parent-pid"] ?? "") ?? 0)
    let rect = RectJSON(
        x: Double(parsedArgs["--x"] ?? "") ?? 1090.0,
        y: Double(parsedArgs["--y"] ?? "") ?? 250.0,
        width: Double(parsedArgs["--w"] ?? "") ?? 580.0,
        height: Double(parsedArgs["--h"] ?? "") ?? 440.0
    )
    let metaFile = parsedArgs["--meta-file"] ?? "/tmp/cu-overlay-meta.json"
    let delegate = OverlayHelperDelegate(parentPid: parentPid, cgRect: rect, metaFile: metaFile)
    app.delegate = delegate
    app.run()
} else {
    app.setActivationPolicy(.regular)
    let delegate = TargetAppDelegate(args: parsedArgs)
    app.delegate = delegate
    app.run()
}
