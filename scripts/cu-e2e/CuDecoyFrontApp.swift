import AppKit
import CoreGraphics
import Foundation

// Disposable foreground decoy macOS AppKit fixture for Computer Use v2 occluded-background E2E.
//
// Positioned directly IN FRONT OF and fully occluding `CuTestTarget`, staying active/frontmost
// with focus inside its `NSTextField`. Any stray click or stray keystroke leaking to the
// foreground app increments `clickCount` / `keyDownCount` / `typedText` so Layer 2 & Layer 3
// tests fail immediately if focus stealing or mouse hijacking occurs.

struct DecoyRectJSON: Codable {
    let x: Double
    let y: Double
    let width: Double
    let height: Double
}

struct DecoyStateJSON: Codable {
    let pid: Int32
    let windowId: Int
    let windowBounds: DecoyRectJSON
    let clickCount: Int
    let keyDownCount: Int
    let typedText: String
    let isActive: Bool
    let updatedAtMs: Int64
}

func decoyPrimaryScreenHeight() -> CGFloat {
    if let primary = NSScreen.screens.first {
        return primary.frame.height
    }
    return CGFloat(CGDisplayPixelsHigh(CGMainDisplayID()))
}

func decoyCgRectFromAppKit(_ rect: NSRect) -> DecoyRectJSON {
    let h = decoyPrimaryScreenHeight()
    return DecoyRectJSON(
        x: Double(rect.origin.x),
        y: Double(h - rect.origin.y - rect.size.height),
        width: Double(rect.size.width),
        height: Double(rect.size.height)
    )
}

func decoyAppKitRectFromCG(x: Double, y: Double, w: Double, h: Double) -> NSRect {
    let screenH = decoyPrimaryScreenHeight()
    return NSRect(
        x: CGFloat(x),
        y: screenH - CGFloat(y) - CGFloat(h),
        width: CGFloat(w),
        height: CGFloat(h)
    )
}

func decoyWriteJSONAtomically<T: Encodable>(_ value: T, to path: String) {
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

func decoyParseArgs() -> [String: String] {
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

final class DecoyAppDelegate: NSObject, NSApplicationDelegate, NSTextFieldDelegate, NSWindowDelegate {
    let stateFile: String
    let requestedX: Double
    let requestedY: Double
    let requestedW: Double
    let requestedH: Double

    var window: NSWindow!
    var textField: NSTextField!
    var decoyButton: NSButton!
    var clickCount = 0
    var keyDownCount = 0
    var eventMonitor: Any?

    init(args: [String: String]) {
        self.stateFile = args["--state-file"] ?? "/tmp/cu-decoy-front-state.json"
        self.requestedX = Double(args["--x"] ?? "") ?? 1100.0
        self.requestedY = Double(args["--y"] ?? "") ?? 260.0
        self.requestedW = Double(args["--w"] ?? "") ?? 560.0
        self.requestedH = Double(args["--h"] ?? "") ?? 420.0
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let mainMenu = NSMenu()
        let appItem = NSMenuItem()
        mainMenu.addItem(appItem)
        let appMenu = NSMenu(title: "CuDecoyFrontApp")
        appMenu.addItem(withTitle: "Quit CuDecoyFrontApp", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appItem.submenu = appMenu

        let editItem = NSMenuItem()
        mainMenu.addItem(editItem)
        let editMenu = NSMenu(title: "Edit")
        editMenu.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        editMenu.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editItem.submenu = editMenu
        NSApp.mainMenu = mainMenu

        let frame = decoyAppKitRectFromCG(x: requestedX, y: requestedY, w: requestedW, h: requestedH)
        window = NSWindow(
            contentRect: frame,
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        // Match exact outer CG window frame so it fully occludes CuTestTarget at identical bounds.
        window.setFrame(frame, display: true)
        window.title = "CuDecoyFrontApp"
        window.appearance = NSAppearance(named: .aqua)
        window.delegate = self

        let contentBounds = window.contentView?.bounds ?? NSRect(x: 0, y: 0, width: requestedW, height: requestedH)
        let content = NSView(frame: contentBounds)
        content.wantsLayer = true
        content.layer?.backgroundColor = NSColor(calibratedRed: 0.98, green: 0.95, blue: 0.92, alpha: 1.0).cgColor
        window.contentView = content

        let header = NSTextField(labelWithString: "CuDecoyFrontApp — Active Foreground Occluder")
        header.font = NSFont.boldSystemFont(ofSize: 16)
        header.textColor = .black
        header.frame = NSRect(x: 20, y: contentBounds.height - 42, width: contentBounds.width - 40, height: 24)
        content.addSubview(header)

        let tf = NSTextField(frame: NSRect(x: 20, y: 90, width: contentBounds.width - 40, height: contentBounds.height - 150))
        tf.placeholderString = "Focused decoy text field (must stay empty)"
        tf.font = NSFont.systemFont(ofSize: 18)
        tf.isEditable = true
        tf.isSelectable = true
        tf.delegate = self
        tf.setAccessibilityTitle("DecoyField")
        tf.setAccessibilityLabel("DecoyField")
        content.addSubview(tf)
        self.textField = tf

        let btn = NSButton(title: "Decoy Button", target: self, action: #selector(handleDecoyButton(_:)))
        btn.bezelStyle = .rounded
        btn.font = NSFont.boldSystemFont(ofSize: 16)
        btn.frame = NSRect(x: contentBounds.width - 170, y: 18, width: 150, height: 42)
        btn.setAccessibilityTitle("Decoy Button")
        btn.setAccessibilityLabel("Decoy Button")
        content.addSubview(btn)
        self.decoyButton = btn

        eventMonitor = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown, .otherMouseDown, .keyDown]) { [weak self] event in
            guard let self else { return event }
            switch event.type {
            case .leftMouseDown, .rightMouseDown, .otherMouseDown:
                self.clickCount += 1
                self.writeTelemetry()
            case .keyDown:
                self.keyDownCount += 1
                self.writeTelemetry()
            default:
                break
            }
            return event
        }

        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        window.makeFirstResponder(tf)
        writeTelemetry()
    }

    func applicationDidBecomeActive(_ notification: Notification) {
        writeTelemetry()
    }

    func applicationDidResignActive(_ notification: Notification) {
        writeTelemetry()
    }

    func applicationWillTerminate(_ notification: Notification) {
        if let monitor = eventMonitor {
            NSEvent.removeMonitor(monitor)
        }
    }

    func controlTextDidChange(_ obj: Notification) {
        writeTelemetry()
    }

    @objc private func handleDecoyButton(_ sender: Any?) {
        writeTelemetry()
    }

    private func writeTelemetry() {
        let state = DecoyStateJSON(
            pid: getpid(),
            windowId: window.windowNumber,
            windowBounds: decoyCgRectFromAppKit(window.frame),
            clickCount: clickCount,
            keyDownCount: keyDownCount,
            typedText: textField?.stringValue ?? "",
            isActive: NSApp.isActive,
            updatedAtMs: Int64(Date().timeIntervalSince1970 * 1000.0)
        )
        decoyWriteJSONAtomically(state, to: stateFile)
    }
}

let args = decoyParseArgs()
let app = NSApplication.shared
app.setActivationPolicy(.regular)
let delegate = DecoyAppDelegate(args: args)
app.delegate = delegate
app.run()
