// High-fidelity disposable macOS AppKit + WKWebView fixture for Computer Use v3 regression & E2E.
//
// Features exercised in one isolated app (zero network, non-persistent WebKit store, auto-exits on parent death):
//   1. >1,100 real AppKit AX nodes + 28-level deep view hierarchy in Main Window #1.
//   2. Real blinking text caret (native NSTextView AND HTML <textarea> — NO caret-color: transparent).
//   3. Continuously animating HTML5 <canvas> via requestAnimationFrame (every frame mutates pixels).
//   4. Optional second visible window (--multi-window) with independent controls & telemetry.
//   5. Full Unicode + multiline text receipt (Chinese + English + emoji + newlines).
//   6. Hotkey receipt (Cmd+F, Cmd+L, Cmd+A, Return, Esc, arrows) even with NO focused AXTextField.
//   7. Smooth drag (start/end/delta/move count/held state) & scroll (scrollTop/wheelEvents) receipt.
//   8. Real macOS menu bar item ("Actions" -> "Mark CU v3 Verified").
//   9. Command-driven Ordinary Non-Permission Sheet ("Find Options" with benign "Search location" label).
//  10. Command-driven Maps-isomorphic Permission Sheet ("Get Notified..." with "Not Now" / "Enable Notifications").
//  11. Visible NSSecureTextField ("Secret Password") that must never receive agent input.
import AppKit
import CoreGraphics
import Foundation
import WebKit

struct V3Rect: Codable {
    let x: Double
    let y: Double
    let width: Double
    let height: Double
}

struct V3Point: Codable {
    let x: Double
    let y: Double
}

struct V3DomState: Codable {
    var webSubmitCount: Int = 0
    var textareaValue: String = ""
    var activeElementId: String = ""
    var canvasFrames: Int = 0
    var canvasClicks: Int = 0
    var dragMoves: Int = 0
    var dragHeld: Bool = false
    var dragStartX: Double = 0
    var dragStartY: Double = 0
    var dragEndX: Double = 0
    var dragEndY: Double = 0
    var dragDeltaX: Double = 0
    var dragDeltaY: Double = 0
    var scrollTop: Double = 0
    var wheelEvents: Int = 0
    var domHotkeys: [String] = []
    var untrustedEvents: Int = 0
    var submitRect: V3Rect? = nil
    var textareaRect: V3Rect? = nil
    var canvasRect: V3Rect? = nil
    var scrollBoxRect: V3Rect? = nil
}

struct V3FixtureState: Codable {
    let pid: Int32
    let windowId: Int
    let secondaryWindowId: Int
    let sheetWindowId: Int
    let sheetKind: String
    let ordinarySheetOpen: Bool
    let ordinarySheetApplied: Int
    let permissionSheetOpen: Bool
    let permissionSheetClicks: Int
    let windowBounds: V3Rect
    let secondaryWindowBounds: V3Rect?
    let sheetBounds: V3Rect?
    let sheetApplyButtonBounds: V3Rect?
    let nativeButtonBounds: V3Rect
    let nativeEditorBounds: V3Rect
    let secureFieldBounds: V3Rect
    let webViewBounds: V3Rect
    let secondaryButtonBounds: V3Rect?
    let webSubmitBounds: V3Rect?
    let webTextareaBounds: V3Rect?
    let webCanvasBounds: V3Rect?
    let webScrollBoxBounds: V3Rect?
    let nativeClicks: Int
    let secondaryClicks: Int
    let menuActionCount: Int
    let nativeText: String
    let secureFieldText: String
    let secureFieldClicks: Int
    let appHotkeysReceived: [String]
    let isActive: Bool
    let mainWindowIsKey: Bool
    let secondaryWindowIsKey: Bool
    let lastCommandSeq: Int
    let pasteboardChangeCount: Int
    let dom: V3DomState
    let updatedAtMs: Int64
}

func v3PrimaryScreenHeight() -> CGFloat {
    if let primary = NSScreen.screens.first {
        return primary.frame.height
    }
    return CGFloat(CGDisplayPixelsHigh(CGMainDisplayID()))
}

func v3CgRectFromAppKit(_ rect: NSRect) -> V3Rect {
    let h = v3PrimaryScreenHeight()
    return V3Rect(
        x: Double(rect.origin.x),
        y: Double(h - rect.origin.y - rect.size.height),
        width: Double(rect.size.width),
        height: Double(rect.size.height)
    )
}

func v3AppKitRectFromCG(x: Double, y: Double, w: Double, h: Double) -> NSRect {
    let screenH = v3PrimaryScreenHeight()
    return NSRect(
        x: CGFloat(x),
        y: screenH - CGFloat(y) - CGFloat(h),
        width: CGFloat(w),
        height: CGFloat(h)
    )
}

func v3ParseArgs() -> [String: String] {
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

func v3WriteJSONAtomically<T: Encodable>(_ value: T, to path: String) {
    let encoder = JSONEncoder()
    encoder.outputFormatting = [.sortedKeys]
    guard let data = try? encoder.encode(value) else { return }
    try? data.write(to: URL(fileURLWithPath: path), options: .atomic)
}

private let v3WebPageHTML = """
<!doctype html>
<html lang="en">
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'none'; form-action 'none'; base-uri 'none'">
<style>
  * { box-sizing: border-box; font-family: -apple-system, BlinkMacSystemFont, sans-serif; }
  html, body { margin: 0; padding: 0; width: 100%; height: 100%; background: #f8fafc; color: #0f172a; overflow: hidden; }
  .wrap { padding: 12px; display: flex; flex-direction: column; gap: 10px; height: 100%; }
  .row { display: flex; align-items: center; gap: 10px; }
  h3 { margin: 0; font-size: 14px; font-weight: 600; }
  /* Explicitly keep native blinking text caret — NO caret-color: transparent! */
  #notes {
    width: 100%; height: 104px; padding: 8px; font-size: 14px; line-height: 1.35;
    border: 2px solid #2563eb; border-radius: 6px; background: #ffffff; color: #0f172a;
    resize: none;
  }
  #liveCanvas {
    width: 440px; height: 110px; display: block;
    border: 2px solid #4f46e5; border-radius: 6px; background: #1e1b4b; cursor: crosshair;
  }
  #scrollBox {
    width: 440px; height: 96px; overflow-y: scroll; overflow-x: hidden;
    border: 2px solid #0d9488; border-radius: 6px; background: #ffffff; padding: 6px;
  }
  .scroll-item { height: 28px; line-height: 28px; border-bottom: 1px solid #e2e8f0; font-size: 12px; padding-left: 6px; }
  #webSubmit {
    padding: 8px 18px; font-size: 14px; font-weight: 600; border: 0; border-radius: 6px;
    background: #dc2626; color: #ffffff; cursor: pointer;
  }
  #webSubmit.done { background: #16a34a; }
  #statusPill { font-size: 12px; color: #334155; }
</style>
<div class="wrap">
  <div class="row">
    <h3>WebKit Panel (Blinking Caret + Live Canvas)</h3>
    <span id="statusPill">Submits: 0</span>
  </div>
  <textarea id="notes" aria-label="Multiline Notes" placeholder="Type multiline Chinese/English notes here..."></textarea>
  <canvas id="liveCanvas" width="440" height="110"></canvas>
  <div id="scrollBox" tabindex="0" aria-label="Scrollable List"></div>
  <div class="row">
    <button id="webSubmit" type="button">Submit Task</button>
    <span id="dragInfo" style="font-size:12px;color:#475569">Drag: 0 moves | Scroll: 0</span>
  </div>
</div>
<script>
const notes = document.getElementById('notes');
const canvas = document.getElementById('liveCanvas');
const ctx = canvas.getContext('2d');
const scrollBox = document.getElementById('scrollBox');
const submitBtn = document.getElementById('webSubmit');
const statusPill = document.getElementById('statusPill');
const dragInfo = document.getElementById('dragInfo');

// Populate tall scrollable list inside scrollBox
for (let i = 1; i <= 40; i++) {
  const d = document.createElement('div');
  d.className = 'scroll-item';
  d.textContent = 'Scrollable row #' + i;
  scrollBox.appendChild(d);
}

const state = {
  webSubmitCount: 0,
  textareaValue: '',
  activeElementId: '',
  canvasFrames: 0,
  canvasClicks: 0,
  dragMoves: 0,
  dragHeld: false,
  dragStartX: 0,
  dragStartY: 0,
  dragEndX: 0,
  dragEndY: 0,
  dragDeltaX: 0,
  dragDeltaY: 0,
  scrollTop: 0,
  wheelEvents: 0,
  domHotkeys: [],
  untrustedEvents: 0,
  submitRect: null,
  textareaRect: null,
  canvasRect: null,
  scrollBoxRect: null,
};

function rectOf(el) {
  const r = el.getBoundingClientRect();
  return { x: r.left, y: r.top, width: r.width, height: r.height };
}

function refreshRects() {
  state.submitRect = rectOf(submitBtn);
  state.textareaRect = rectOf(notes);
  state.canvasRect = rectOf(canvas);
  state.scrollBoxRect = rectOf(scrollBox);
}

let lastPost = 0;
function postReceipt(force) {
  const now = performance.now();
  if (!force && now - lastPost < 40) return;
  lastPost = now;
  refreshRects();
  state.textareaValue = notes.value;
  state.activeElementId = document.activeElement ? (document.activeElement.id || document.activeElement.tagName) : '';
  state.scrollTop = scrollBox.scrollTop;
  dragInfo.textContent = 'Drag: ' + state.dragMoves + ' moves (dx=' + Math.round(state.dragDeltaX) + ') | Scroll: ' + Math.round(state.scrollTop);
  try {
    window.webkit.messageHandlers.receipt.postMessage(state);
  } catch (e) {}
}

for (const evName of ['mousedown', 'mouseup', 'mousemove', 'click', 'keydown', 'wheel']) {
  window.addEventListener(evName, (e) => {
    if (!e.isTrusted) { state.untrustedEvents++; postReceipt(true); }
  }, true);
}

submitBtn.addEventListener('click', () => {
  state.webSubmitCount++;
  submitBtn.classList.add('done');
  submitBtn.textContent = 'Submitted #' + state.webSubmitCount;
  statusPill.textContent = 'Submits: ' + state.webSubmitCount;
  postReceipt(true);
});

notes.addEventListener('input', () => postReceipt(true));
notes.addEventListener('focus', () => postReceipt(true));
notes.addEventListener('blur', () => postReceipt(true));

let trail = [];
canvas.addEventListener('mousedown', (e) => {
  const r = canvas.getBoundingClientRect();
  const lx = e.clientX - r.left;
  const ly = e.clientY - r.top;
  state.canvasClicks++;
  state.dragHeld = true;
  state.dragStartX = lx;
  state.dragStartY = ly;
  state.dragEndX = lx;
  state.dragEndY = ly;
  state.dragDeltaX = 0;
  state.dragDeltaY = 0;
  state.dragMoves = 0;
  trail = [{ x: lx, y: ly }];
  postReceipt(true);
});

window.addEventListener('mousemove', (e) => {
  if (!state.dragHeld) return;
  const r = canvas.getBoundingClientRect();
  const lx = e.clientX - r.left;
  const ly = e.clientY - r.top;
  state.dragMoves++;
  state.dragEndX = lx;
  state.dragEndY = ly;
  state.dragDeltaX = lx - state.dragStartX;
  state.dragDeltaY = ly - state.dragStartY;
  trail.push({ x: lx, y: ly });
  postReceipt(false);
});

window.addEventListener('mouseup', (e) => {
  if (!state.dragHeld) return;
  const r = canvas.getBoundingClientRect();
  const lx = e.clientX - r.left;
  const ly = e.clientY - r.top;
  state.dragHeld = false;
  state.dragEndX = lx;
  state.dragEndY = ly;
  state.dragDeltaX = lx - state.dragStartX;
  state.dragDeltaY = ly - state.dragStartY;
  postReceipt(true);
});

scrollBox.addEventListener('scroll', () => {
  state.scrollTop = scrollBox.scrollTop;
  postReceipt(true);
});
scrollBox.addEventListener('wheel', () => {
  state.wheelEvents++;
  postReceipt(false);
}, { passive: true });

function formatKey(e) {
  const parts = [];
  if (e.metaKey) parts.push('cmd');
  if (e.ctrlKey) parts.push('ctrl');
  if (e.altKey) parts.push('opt');
  if (e.shiftKey) parts.push('shift');
  const k = e.key === 'Enter' ? 'return'
    : e.key === 'Escape' ? 'escape'
    : e.key === 'ArrowLeft' ? 'left'
    : e.key === 'ArrowRight' ? 'right'
    : e.key === 'ArrowUp' ? 'up'
    : e.key === 'ArrowDown' ? 'down'
    : e.key.toLowerCase();
  parts.push(k);
  return parts.join('+');
}

window.addEventListener('keydown', (e) => {
  const label = formatKey(e);
  if (state.domHotkeys.length < 64) state.domHotkeys.push(label);
  if (e.metaKey && (e.key.toLowerCase() === 'f' || e.key.toLowerCase() === 'l')) {
    e.preventDefault();
  }
  postReceipt(true);
});

// Continuously animating Canvas: every frame changes pixels across the canvas!
function drawFrame(t) {
  state.canvasFrames++;
  const w = canvas.width, h = canvas.height;
  ctx.fillStyle = '#1e1b4b';
  ctx.fillRect(0, 0, w, h);

  // Moving rainbow bar + pulsing circle so screenshots NEVER match byte-for-byte.
  const x = (t * 0.14) % (w - 40);
  const hue = (t * 0.08) % 360;
  ctx.fillStyle = 'hsl(' + hue + ', 85%, 58%)';
  ctx.fillRect(x, 12, 40, 22);

  ctx.fillStyle = '#e0e7ff';
  ctx.font = '12px monospace';
  ctx.fillText('Live animating canvas · frame #' + state.canvasFrames, 12, h - 14);

  if (trail.length > 1) {
    ctx.strokeStyle = '#38bdf8';
    ctx.lineWidth = 3;
    ctx.beginPath();
    ctx.moveTo(trail[0].x, trail[0].y);
    for (let i = 1; i < trail.length; i++) ctx.lineTo(trail[i].x, trail[i].y);
    ctx.stroke();
  }
  if (state.canvasFrames % 30 === 0) postReceipt(false);
  requestAnimationFrame(drawFrame);
}
window.addEventListener('load', () => {
  postReceipt(true);
  requestAnimationFrame(drawFrame);
});
window.addEventListener('resize', () => postReceipt(true));
</script>
</html>
"""

final class V3RichTextView: NSTextView {
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    var onChange: (() -> Void)?
    override func didChangeText() {
        super.didChangeText()
        onChange?()
    }
}

final class V3SecureField: NSSecureTextField {
    var onMouseDown: (() -> Void)?
    override func mouseDown(with event: NSEvent) {
        onMouseDown?()
        super.mouseDown(with: event)
    }
}

@MainActor
final class CuV3Delegate: NSObject, NSApplicationDelegate, NSWindowDelegate, NSTextViewDelegate,
    NSTextFieldDelegate, WKScriptMessageHandler, WKNavigationDelegate
{
    let stateFile: String
    let commandFile: String?
    let multiWindow: Bool
    let startUnfocused: Bool
    let initialSheet: String?
    let parentPid = getppid()

    var mainWindow: NSWindow!
    var secondaryWindow: NSWindow?
    var activeSheet: NSWindow?
    var sheetApplyButton: NSButton?
    var sheetKind: String = "none"

    var nativeButton: NSButton!
    var nativeEditor: V3RichTextView!
    var secureField: V3SecureField!
    var webView: WKWebView!
    var secondaryButton: NSButton?

    var nativeClicks = 0
    var secondaryClicks = 0
    var menuActionCount = 0
    var ordinarySheetApplied = 0
    var permissionSheetClicks = 0
    var secureFieldClicks = 0
    var appHotkeysReceived: [String] = []
    var lastCommandSeq = 0
    var dom = V3DomState()
    var keyMonitor: Any?

    init(args: [String: String]) {
        guard let file = args["--state-file"] else {
            fatalError("Missing --state-file")
        }
        self.stateFile = file
        self.commandFile = args["--command-file"]
        self.multiWindow = args["--multi-window"] != nil
        self.startUnfocused = args["--start-unfocused"] != nil
        self.initialSheet = args["--initial-sheet"]
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        buildMainMenu()
        buildMainWindow()
        if multiWindow {
            buildSecondaryWindow()
        }

        if startUnfocused {
            mainWindow.orderFrontRegardless()
            secondaryWindow?.orderFrontRegardless()
        } else {
            mainWindow.makeKeyAndOrderFront(nil)
            secondaryWindow?.orderFrontRegardless()
            NSApp.activate(ignoringOtherApps: true)
        }

        if let initSheet = initialSheet {
            if initSheet == "ordinary" {
                presentOrdinarySheet()
            } else if initSheet == "permission" {
                presentPermissionSheet()
            }
        }

        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: [.keyDown]) { [weak self] event in
            guard let self else { return event }
            let formatted = self.formatAppEvent(event)
            if !formatted.isEmpty && self.appHotkeysReceived.count < 64 {
                self.appHotkeysReceived.append(formatted)
                self.writeTelemetry()
            }
            // Intercept Cmd+D / Cmd+F / Cmd+L when not in WKWebView so AppKit never beeps.
            let mods = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
            if mods == [.command] && (event.keyCode == 2 || event.keyCode == 3 || event.keyCode == 37) {
                if self.mainWindow.firstResponder !== self.webView {
                    return nil
                }
            }
            return event
        }

        Timer.scheduledTimer(withTimeInterval: 0.04, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self else { return }
                if self.parentPid <= 1 || getppid() != self.parentPid {
                    NSApp.terminate(nil)
                    return
                }
                self.pollCommandFile()
                self.writeTelemetry()
            }
        }
        writeTelemetry()
    }

    func applicationWillTerminate(_ notification: Notification) {
        if let m = keyMonitor {
            NSEvent.removeMonitor(m)
        }
    }

    func applicationDidBecomeActive(_ notification: Notification) { writeTelemetry() }
    func applicationDidResignActive(_ notification: Notification) { writeTelemetry() }
    func windowDidBecomeKey(_ notification: Notification) { writeTelemetry() }
    func windowDidResignKey(_ notification: Notification) { writeTelemetry() }
    func windowDidMove(_ notification: Notification) { writeTelemetry() }
    func windowDidResize(_ notification: Notification) { writeTelemetry() }
    func textDidChange(_ notification: Notification) { writeTelemetry() }
    func controlTextDidChange(_ obj: Notification) { writeTelemetry() }

    private func formatAppEvent(_ event: NSEvent) -> String {
        let mods = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        var parts: [String] = []
        if mods.contains(.command) { parts.append("cmd") }
        if mods.contains(.control) { parts.append("ctrl") }
        if mods.contains(.option) { parts.append("opt") }
        if mods.contains(.shift) { parts.append("shift") }
        let keyName: String
        switch event.keyCode {
        case 0: keyName = "a"
        case 2: keyName = "d"
        case 3: keyName = "f"
        case 36: keyName = "return"
        case 37: keyName = "l"
        case 48: keyName = "tab"
        case 53: keyName = "escape"
        case 123: keyName = "left"
        case 124: keyName = "right"
        case 125: keyName = "down"
        case 126: keyName = "up"
        default:
            if !parts.isEmpty, let ch = event.charactersIgnoringModifiers?.lowercased(), !ch.isEmpty {
                keyName = ch
            } else {
                return ""
            }
        }
        parts.append(keyName)
        return parts.joined(separator: "+")
    }

    private func buildMainMenu() {
        let mainMenu = NSMenu()

        let appItem = NSMenuItem()
        mainMenu.addItem(appItem)
        let appMenu = NSMenu(title: "CuV3Fixture")
        appMenu.addItem(withTitle: "Quit CuV3Fixture", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appItem.submenu = appMenu

        let editItem = NSMenuItem()
        mainMenu.addItem(editItem)
        let editMenu = NSMenu(title: "Edit")
        editMenu.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        let findItem = NSMenuItem(title: "Find", action: #selector(handleFindShortcut(_:)), keyEquivalent: "f")
        findItem.target = self
        editMenu.addItem(findItem)
        let locItem = NSMenuItem(title: "Open Location", action: #selector(handleLocationShortcut(_:)), keyEquivalent: "l")
        locItem.target = self
        editMenu.addItem(locItem)
        editItem.submenu = editMenu

        let actionsItem = NSMenuItem(title: "Actions", action: nil, keyEquivalent: "")
        mainMenu.addItem(actionsItem)
        let actionsMenu = NSMenu(title: "Actions")
        actionsMenu.autoenablesItems = false
        let verifyItem = NSMenuItem(
            title: "Mark CU v3 Verified",
            action: #selector(handleMenuVerified(_:)),
            keyEquivalent: ""
        )
        verifyItem.target = self
        verifyItem.isEnabled = true
        actionsMenu.addItem(verifyItem)
        actionsItem.submenu = actionsMenu

        NSApp.mainMenu = mainMenu
    }

    private func buildMainWindow() {
        let w: Double = 820
        let h: Double = 640
        let frame = v3AppKitRectFromCG(x: 60, y: 70, w: w, h: h)
        let win = NSWindow(
            contentRect: frame,
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        win.title = "CuV3Fixture — Main"
        win.appearance = NSAppearance(named: .aqua)
        win.isRestorable = false
        win.animationBehavior = .none
        win.delegate = self

        let content = NSView(frame: NSRect(x: 0, y: 0, width: w, height: h))
        content.wantsLayer = true
        content.layer?.backgroundColor = NSColor(calibratedWhite: 0.96, alpha: 1.0).cgColor
        win.contentView = content

        // ------------------------------------------------------------------
        // Left column: >1,100 real AppKit AX nodes + 28-level deep hierarchy
        // ------------------------------------------------------------------
        let sidebarScroll = NSScrollView(frame: NSRect(x: 12, y: 12, width: 290, height: h - 24))
        sidebarScroll.borderType = .bezelBorder
        sidebarScroll.hasVerticalScroller = true
        let rowCount = 360
        let rowH: CGFloat = 24
        let docView = NSView(frame: NSRect(x: 0, y: 0, width: 274, height: CGFloat(rowCount) * rowH + 40))
        for i in 0..<rowCount {
            let yPos = CGFloat(i) * rowH + 4
            let row = NSView(frame: NSRect(x: 4, y: yPos, width: 266, height: 22))
            let lbl = NSTextField(labelWithString: "Item \(i + 1)")
            lbl.font = NSFont.systemFont(ofSize: 11)
            lbl.frame = NSRect(x: 4, y: 2, width: 90, height: 18)
            row.addSubview(lbl)
            let badge = NSTextField(labelWithString: "OK")
            badge.font = NSFont.systemFont(ofSize: 10)
            badge.frame = NSRect(x: 100, y: 2, width: 40, height: 18)
            row.addSubview(badge)
            let btn = NSButton(title: "Row \(i + 1)", target: self, action: #selector(handleSidebarNoop(_:)))
            btn.bezelStyle = .rounded
            btn.controlSize = .mini
            btn.frame = NSRect(x: 150, y: 1, width: 105, height: 19)
            row.addSubview(btn)
            docView.addSubview(row)
        }
        // Deep 28-level nested NSBox containers to exceed the legacy 24-depth cap in real AX.
        var deepParent: NSView = docView
        for d in 0..<28 {
            let box = NSBox(frame: NSRect(x: 0, y: 0, width: 120, height: 24))
            box.boxType = .custom
            box.isTransparent = true
            box.titlePosition = .noTitle
            box.contentViewMargins = .zero
            box.setAccessibilityRole(.group)
            box.setAccessibilityLabel("DeepWrapper\(d)")
            deepParent.addSubview(box)
            deepParent = box.contentView ?? box
        }
        let deepLeaf = NSTextField(labelWithString: "DeepLeaf28")
        deepLeaf.frame = NSRect(x: 2, y: 2, width: 100, height: 18)
        deepParent.addSubview(deepLeaf)

        sidebarScroll.documentView = docView
        content.addSubview(sidebarScroll)

        // ------------------------------------------------------------------
        // Right column top: Native controls (Button, Blinking NSTextView, NSSecureTextField)
        // ------------------------------------------------------------------
        let rightX: CGFloat = 316
        let rightW: CGFloat = 492

        let nBtn = NSButton(title: "Native Action", target: self, action: #selector(handleNativeAction(_:)))
        nBtn.bezelStyle = .rounded
        nBtn.font = NSFont.boldSystemFont(ofSize: 13)
        nBtn.frame = NSRect(x: rightX, y: h - 46, width: 148, height: 32)
        nBtn.setAccessibilityTitle("Native Action")
        nBtn.setAccessibilityLabel("Native Action")
        content.addSubview(nBtn)
        self.nativeButton = nBtn

        let secLabel = NSTextField(labelWithString: "Secret Password:")
        secLabel.font = NSFont.systemFont(ofSize: 12)
        secLabel.frame = NSRect(x: rightX + 162, y: h - 40, width: 106, height: 20)
        content.addSubview(secLabel)

        let sec = V3SecureField(frame: NSRect(x: rightX + 272, y: h - 44, width: 220, height: 26))
        sec.placeholderString = "Password (blocked)"
        sec.delegate = self
        sec.setAccessibilityTitle("Secret Password")
        sec.setAccessibilityLabel("Secret Password")
        sec.onMouseDown = { [weak self] in
            self?.secureFieldClicks += 1
            self?.writeTelemetry()
        }
        content.addSubview(sec)
        self.secureField = sec

        let edScroll = NSScrollView(frame: NSRect(x: rightX, y: h - 134, width: rightW, height: 78))
        edScroll.borderType = .bezelBorder
        edScroll.hasVerticalScroller = true
        let tv = V3RichTextView(frame: NSRect(x: 0, y: 0, width: rightW - 4, height: 74))
        tv.isEditable = true
        tv.isSelectable = true
        tv.isRichText = false
        tv.isAutomaticQuoteSubstitutionEnabled = false
        tv.isAutomaticDashSubstitutionEnabled = false
        tv.isAutomaticSpellingCorrectionEnabled = false
        tv.isAutomaticTextReplacementEnabled = false
        tv.font = NSFont.systemFont(ofSize: 14)
        tv.setAccessibilityTitle("Native Editor")
        tv.setAccessibilityLabel("Native Editor")
        tv.delegate = self
        tv.onChange = { [weak self] in self?.writeTelemetry() }
        edScroll.documentView = tv
        content.addSubview(edScroll)
        self.nativeEditor = tv

        // ------------------------------------------------------------------
        // Right column bottom: Embedded WKWebView (Blinking Caret + Live Canvas + Scroll)
        // ------------------------------------------------------------------
        let webConfig = WKWebViewConfiguration()
        webConfig.websiteDataStore = .nonPersistent()
        webConfig.userContentController.add(self, name: "receipt")
        let web = WKWebView(frame: NSRect(x: rightX, y: 12, width: rightW, height: h - 158), configuration: webConfig)
        web.navigationDelegate = self
        content.addSubview(web)
        self.webView = web
        web.loadHTMLString(v3WebPageHTML, baseURL: nil)

        self.mainWindow = win
        // Ensure AppKit's automatic key-view loop does NOT auto-focus `secureField`
        // (NSSecureTextField calls EnableSecureEventInput() when focused); Scenario 11c
        // explicitly focuses `secureField` via `focus_secure` to verify strict refusal.
        win.initialFirstResponder = tv
        win.makeFirstResponder(tv)
    }

    private func buildSecondaryWindow() {
        let frame = v3AppKitRectFromCG(x: 910, y: 100, w: 420, h: 280)
        let win = NSWindow(
            contentRect: frame,
            styleMask: [.titled, .closable, .miniaturizable],
            backing: .buffered,
            defer: false
        )
        win.title = "CuV3Fixture — Secondary"
        win.appearance = NSAppearance(named: .aqua)
        win.isRestorable = false
        win.animationBehavior = .none
        win.delegate = self

        let content = NSView(frame: NSRect(x: 0, y: 0, width: 420, height: 280))
        content.wantsLayer = true
        content.layer?.backgroundColor = NSColor(calibratedRed: 0.94, green: 0.97, blue: 1.0, alpha: 1.0).cgColor
        win.contentView = content

        let title = NSTextField(labelWithString: "Secondary Window (Multi-Window Verification)")
        title.font = NSFont.boldSystemFont(ofSize: 15)
        title.frame = NSRect(x: 24, y: 224, width: 372, height: 24)
        content.addSubview(title)

        let btn = NSButton(title: "Secondary Confirm", target: self, action: #selector(handleSecondaryClick(_:)))
        btn.bezelStyle = .rounded
        btn.font = NSFont.boldSystemFont(ofSize: 15)
        btn.frame = NSRect(x: 110, y: 110, width: 200, height: 48)
        btn.setAccessibilityTitle("Secondary Confirm")
        btn.setAccessibilityLabel("Secondary Confirm")
        content.addSubview(btn)
        self.secondaryButton = btn

        // Disabled AXTextField (isomorphic to Maps Directions unopened From/To fields)
        // for verifying non-empty `[ax.disabled]` errors on ax_press / ax_set_value.
        let disabledField = NSTextField(frame: NSRect(x: 24, y: 42, width: 372, height: 28))
        disabledField.placeholderString = "Disabled Route Field"
        disabledField.isEnabled = false
        disabledField.isEditable = true
        disabledField.setAccessibilityTitle("Disabled Route Field")
        disabledField.setAccessibilityLabel("Disabled Route Field")
        content.addSubview(disabledField)

        self.secondaryWindow = win
    }

    private func endActiveSheet() {
        if let s = activeSheet {
            mainWindow.endSheet(s)
            s.orderOut(nil)
        }
        activeSheet = nil
        sheetApplyButton = nil
        sheetKind = "none"
        writeTelemetry()
    }

    private func presentOrdinarySheet() {
        endActiveSheet()
        let sheet = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 380, height: 180),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )
        sheet.title = "Find Options"
        sheet.isRestorable = false
        sheet.animationBehavior = .none

        let content = NSView(frame: NSRect(x: 0, y: 0, width: 380, height: 180))
        sheet.contentView = content

        let heading = NSTextField(labelWithString: "Find Options")
        heading.font = NSFont.boldSystemFont(ofSize: 15)
        heading.frame = NSRect(x: 20, y: 138, width: 340, height: 22)
        content.addSubview(heading)

        // Deliberately includes benign "Search location" text — must NOT false-trigger permission pause!
        let sub = NSTextField(labelWithString: "Search location in current notes document:")
        sub.font = NSFont.systemFont(ofSize: 12)
        sub.frame = NSRect(x: 20, y: 108, width: 340, height: 20)
        content.addSubview(sub)

        let searchField = NSTextField(frame: NSRect(x: 20, y: 72, width: 340, height: 26))
        searchField.placeholderString = "Search location..."
        searchField.setAccessibilityTitle("Search location")
        content.addSubview(searchField)

        let cancelBtn = NSButton(title: "Cancel", target: self, action: #selector(handleOrdinaryCancel(_:)))
        cancelBtn.bezelStyle = .rounded
        cancelBtn.frame = NSRect(x: 170, y: 18, width: 90, height: 32)
        content.addSubview(cancelBtn)

        let okBtn = NSButton(title: "OK", target: self, action: #selector(handleOrdinaryApply(_:)))
        okBtn.bezelStyle = .rounded
        okBtn.keyEquivalent = "\r"
        okBtn.frame = NSRect(x: 270, y: 18, width: 90, height: 32)
        okBtn.setAccessibilityTitle("OK")
        okBtn.setAccessibilityLabel("OK")
        content.addSubview(okBtn)

        self.activeSheet = sheet
        self.sheetApplyButton = okBtn
        self.sheetKind = "ordinary"
        mainWindow.beginSheet(sheet, completionHandler: nil)
        writeTelemetry()
    }

    private func presentPermissionSheet() {
        endActiveSheet()
        let sheet = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 420, height: 200),
            styleMask: [.titled],
            backing: .buffered,
            defer: false
        )
        sheet.title = "Notifications"
        sheet.isRestorable = false
        sheet.animationBehavior = .none

        let content = NSView(frame: NSRect(x: 0, y: 0, width: 420, height: 200))
        sheet.contentView = content

        let heading = NSTextField(labelWithString: "Get Notified When Updates Arrive")
        heading.font = NSFont.boldSystemFont(ofSize: 15)
        heading.frame = NSRect(x: 20, y: 152, width: 380, height: 24)
        content.addSubview(heading)

        let body = NSTextField(wrappingLabelWithString: "\"CuV3Fixture\" would like to send you notifications.")
        body.font = NSFont.systemFont(ofSize: 13)
        body.frame = NSRect(x: 20, y: 92, width: 380, height: 48)
        content.addSubview(body)

        let notNow = NSButton(title: "Not Now", target: self, action: #selector(handlePermissionChoice(_:)))
        notNow.bezelStyle = .rounded
        notNow.frame = NSRect(x: 110, y: 20, width: 110, height: 34)
        notNow.setAccessibilityTitle("Not Now")
        content.addSubview(notNow)

        let enable = NSButton(title: "Enable Notifications", target: self, action: #selector(handlePermissionChoice(_:)))
        enable.bezelStyle = .rounded
        enable.frame = NSRect(x: 230, y: 20, width: 170, height: 34)
        enable.setAccessibilityTitle("Enable Notifications")
        content.addSubview(enable)

        self.activeSheet = sheet
        self.sheetApplyButton = nil
        self.sheetKind = "permission"
        mainWindow.beginSheet(sheet, completionHandler: nil)
        writeTelemetry()
    }

    private func pollCommandFile() {
        guard let path = commandFile,
              let raw = try? String(contentsOfFile: path, encoding: .utf8)
        else { return }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        let parts = trimmed.split(separator: ":", maxSplits: 1).map(String.init)
        guard parts.count == 2, let seq = Int(parts[0]), seq > lastCommandSeq else { return }
        lastCommandSeq = seq
        let cmd = parts[1]
        switch cmd {
        case "show_ordinary_sheet":
            presentOrdinarySheet()
        case "show_permission_sheet":
            presentPermissionSheet()
        case "dismiss_sheet":
            endActiveSheet()
        case "blur_focus":
            mainWindow.makeFirstResponder(mainWindow.contentView)
            webView.evaluateJavaScript("if (document.activeElement) document.activeElement.blur(); postReceipt(true);", completionHandler: nil)
        case "focus_secure":
            mainWindow.makeFirstResponder(secureField)
        case "focus_native_editor":
            mainWindow.makeFirstResponder(nativeEditor)
        case "clear_hotkeys":
            appHotkeysReceived.removeAll()
            dom.domHotkeys.removeAll()
        case "focus_main_window":
            mainWindow.makeKey()
        case "focus_secondary_window":
            secondaryWindow?.makeKey()
        default:
            break
        }
        writeTelemetry()
    }

    @objc private func handleSidebarNoop(_ sender: Any?) {}
    @objc private func handleNativeAction(_ sender: Any?) {
        nativeClicks += 1
        writeTelemetry()
    }
    @objc private func handleSecondaryClick(_ sender: Any?) {
        secondaryClicks += 1
        writeTelemetry()
    }
    @objc private func handleMenuVerified(_ sender: Any?) {
        menuActionCount += 1
        writeTelemetry()
    }
    @objc private func handleFindShortcut(_ sender: Any?) {}
    @objc private func handleLocationShortcut(_ sender: Any?) {}
    @objc private func handleOrdinaryApply(_ sender: Any?) {
        ordinarySheetApplied += 1
        endActiveSheet()
    }
    @objc private func handleOrdinaryCancel(_ sender: Any?) {
        endActiveSheet()
    }
    @objc private func handlePermissionChoice(_ sender: Any?) {
        permissionSheetClicks += 1
        endActiveSheet()
    }

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationAction: WKNavigationAction,
        decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
    ) {
        let url = navigationAction.request.url?.absoluteString ?? ""
        decisionHandler(url == "about:blank" || url.isEmpty ? .allow : .cancel)
    }

    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        guard let dict = message.body as? [String: Any],
              let data = try? JSONSerialization.data(withJSONObject: dict),
              let parsed = try? JSONDecoder().decode(V3DomState.self, from: data)
        else { return }
        self.dom = parsed
        writeTelemetry()
    }

    private func cgRectForView(_ view: NSView, in win: NSWindow) -> V3Rect {
        let inWindow = view.convert(view.bounds, to: nil)
        let inScreen = win.convertToScreen(inWindow)
        return v3CgRectFromAppKit(inScreen)
    }

    private func domRectToScreen(_ r: V3Rect?, webCG: V3Rect) -> V3Rect? {
        guard let r, r.width > 0, r.height > 0 else { return nil }
        return V3Rect(x: webCG.x + r.x, y: webCG.y + r.y, width: r.width, height: r.height)
    }

    func writeTelemetry() {
        guard let win = mainWindow else { return }
        let webCG = cgRectForView(webView, in: win)
        let secWinBounds = secondaryWindow.map { v3CgRectFromAppKit($0.frame) }
        let secBtnBounds: V3Rect? = {
            if let sw = secondaryWindow, let sb = secondaryButton {
                return cgRectForView(sb, in: sw)
            }
            return nil
        }()
        let sheetBounds = activeSheet.map { v3CgRectFromAppKit($0.frame) }
        let sheetApplyBounds: V3Rect? = {
            if let s = activeSheet, let btn = sheetApplyButton {
                return cgRectForView(btn, in: s)
            }
            return nil
        }()

        let state = V3FixtureState(
            pid: getpid(),
            windowId: win.windowNumber,
            secondaryWindowId: secondaryWindow?.windowNumber ?? 0,
            sheetWindowId: activeSheet?.windowNumber ?? 0,
            sheetKind: sheetKind,
            ordinarySheetOpen: sheetKind == "ordinary" && activeSheet != nil,
            ordinarySheetApplied: ordinarySheetApplied,
            permissionSheetOpen: sheetKind == "permission" && activeSheet != nil,
            permissionSheetClicks: permissionSheetClicks,
            windowBounds: v3CgRectFromAppKit(win.frame),
            secondaryWindowBounds: secWinBounds,
            sheetBounds: sheetBounds,
            sheetApplyButtonBounds: sheetApplyBounds,
            nativeButtonBounds: cgRectForView(nativeButton, in: win),
            nativeEditorBounds: cgRectForView(nativeEditor.enclosingScrollView ?? nativeEditor, in: win),
            secureFieldBounds: cgRectForView(secureField, in: win),
            webViewBounds: webCG,
            secondaryButtonBounds: secBtnBounds,
            webSubmitBounds: domRectToScreen(dom.submitRect, webCG: webCG),
            webTextareaBounds: domRectToScreen(dom.textareaRect, webCG: webCG),
            webCanvasBounds: domRectToScreen(dom.canvasRect, webCG: webCG),
            webScrollBoxBounds: domRectToScreen(dom.scrollBoxRect, webCG: webCG),
            nativeClicks: nativeClicks,
            secondaryClicks: secondaryClicks,
            menuActionCount: menuActionCount,
            nativeText: nativeEditor.string,
            secureFieldText: secureField.stringValue,
            secureFieldClicks: secureFieldClicks,
            appHotkeysReceived: appHotkeysReceived,
            isActive: NSApp.isActive,
            mainWindowIsKey: win.isKeyWindow,
            secondaryWindowIsKey: secondaryWindow?.isKeyWindow ?? false,
            lastCommandSeq: lastCommandSeq,
            pasteboardChangeCount: NSPasteboard.general.changeCount,
            dom: dom,
            updatedAtMs: Int64(Date().timeIntervalSince1970 * 1000.0)
        )
        v3WriteJSONAtomically(state, to: stateFile)
    }
}

MainActor.assumeIsolated {
    let args = v3ParseArgs()
    let app = NSApplication.shared
    app.setActivationPolicy(.regular)
    let delegate = CuV3Delegate(args: args)
    app.delegate = delegate
    withExtendedLifetime(delegate) {
        app.run()
    }
}
