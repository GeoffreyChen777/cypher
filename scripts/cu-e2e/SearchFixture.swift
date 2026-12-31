import AppKit
import WebKit

// Out-of-process, disposable, inactive target. No address ever navigates anywhere.
// The page only reports DOM state: no evaluateJavaScript, scripted focus or input.
private let page = """
<!doctype html><meta charset=utf-8>
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; form-action 'none'; base-uri 'none'">
<style>body{height:1600px}input,button,textarea{font-size:18px}</style>
<form><input id=q type=search aria-label="Page query" autocomplete=off>
<button id=find>Find locally</button></form>
<p id=result>No results yet</p><textarea id=notes aria-label="Notes"></textarea>
<input id=locked type=password aria-label="Locked" value="NEVER-EXPOSE" autocomplete=off>
<button id=off disabled>Unavailable</button>
<div id=pad style="position:absolute;top:210px;left:8px;width:180px;height:40px;user-select:none">Drag surface</div>
<script>
let submits=0, downs=0, padDown=0, padUp=0, distance=0, start=0, offClicks=0, moves=0, buttons=-1, lastX=0, upX=0;
let metaDowns=0, metaClicks=0;
addEventListener('mousedown',e=>{downs++;if(e.metaKey)metaDowns++;report()});
addEventListener('click',e=>{if(e.metaKey)metaClicks++;report()});
pad.onmousedown=e=>{start=e.clientX;padDown++;report()};
pad.onmousemove=e=>{moves++;buttons=e.buttons;lastX=e.clientX;if(e.buttons===1)distance=e.clientX-start;report()};
pad.onmouseup=e=>{padUp++;upX=e.clientX;report()};
off.onclick=()=>{offClicks++;report()};
const report=()=>webkit.messageHandlers.receipt.postMessage({
  query:q.value, notes:notes.value, result:result.textContent, submits,
  active:document.activeElement.id, scroll:scrollY, downs, padDown, padUp, distance, offClicks,
  moves, buttons, lastX, upX, metaDowns, metaClicks
});
document.querySelector('form').onsubmit=e=>{
  e.preventDefault(); submits++; result.textContent='Found: '+q.value; report();
};
for (const name of ['focusin','focusout','input','scroll','load']) addEventListener(name,report);
</script>
"""

// An additional opt-in comparison, never a substitute for stock WKWebView.
final class FirstMouseWeb: WKWebView {
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
}

// No AX action: this receiver needs real NSWindow routing and drag events.
final class DragPad: NSView {
    var downs = 0, ups = 0, moves = 0, distance = 0, start = 0
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func mouseDown(with event: NSEvent) {
        downs += 1
        start = Int(event.locationInWindow.x)
    }
    override func mouseDragged(with event: NSEvent) {
        moves += 1
        distance = Int(event.locationInWindow.x) - start
    }
    override func mouseUp(with event: NSEvent) { ups += 1 }
}

@MainActor
final class SearchFixture: NSObject, NSApplicationDelegate, WKScriptMessageHandler, WKNavigationDelegate {
    let parent = getppid()
    let shield = CommandLine.arguments.contains("--shield")
    let cycles = CommandLine.arguments.contains("--cycles")
    var webView: WKWebView?
    var revision = 0
    let address = NSTextField(frame: NSRect(x: 12, y: 278, width: 410, height: 28))
    var window: NSWindow?
    var second: NSWindow?
    let other = NSTextField(frame: NSRect(x: 12, y: 278, width: 410, height: 28))
    let next = NSTextField(frame: NSRect(x: 12, y: 220, width: 410, height: 28))
    let pad = DragPad(frame: NSRect(x: 12, y: 100, width: 200, height: 50))
    var moved = false
    var opens = 0, submissions = 0, keys = 0, clicks = 0, activations = 0
    var scrolls = 0
    var becameKey = 0
    var interrupted = false
    let cursor = NSEvent.mouseLocation
    var drags = 0, dragX = 0
    var mouse: [String: Any] = [:]
    var loaded = 0.0
    var submitted = ""
    var dom: [String: Any] = [:]
    var last: Data?

    func publish() {
        if NSEvent.mouseLocation != cursor { interrupted = true }
        if !shield {
            if second == nil && FileManager.default.fileExists(atPath: "add-window") {
                let extra = makeWindow()
                extra.contentView!.addSubview(other)
                extra.contentView!.addSubview(next)
                extra.contentView!.addSubview(pad)
                other.nextKeyView = next
                extra.orderBack(nil)
                second = extra
            }
            if !moved && FileManager.default.fileExists(atPath: "move-window") {
                window?.setFrameOrigin(NSPoint(x: 120, y: 140))
                moved = window?.frame.origin == NSPoint(x: 120, y: 140)
            }
        }
        let state: [String: Any] = [
            "pid": getpid(), "window": window?.windowNumber ?? 0, "opens": opens,
            "address": address.stringValue, "submitted": submitted, "submissions": submissions,
            "keys": keys, "clicks": clicks, "activations": activations, "dom": dom,
            "second": second?.windowNumber ?? 0, "other": other.stringValue,
            "nextFocused": next.currentEditor() != nil, "next": next.stringValue,
            "scrolls": scrolls, "moved": moved, "mouse": mouse, "loaded": loaded,
            "drags": drags, "dragX": dragX, "interrupted": interrupted,
            "padDown": pad.downs, "padUp": pad.ups, "padMoves": pad.moves, "distance": pad.distance,
            "revision": revision, "becameKey": becameKey
        ]
        let data = try! JSONSerialization.data(withJSONObject: state, options: .sortedKeys)
        if data != last {
            try! data.write(to: URL(fileURLWithPath: shield ? "shield.json" : "state.json"), options: .atomic)
            last = data
        }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NotificationCenter.default.addObserver(self, selector: #selector(recordKey),
            name: NSWindow.didBecomeKeyNotification, object: nil)
        NSWorkspace.shared.notificationCenter.addObserver(self, selector: #selector(interrupt),
            name: NSWorkspace.didActivateApplicationNotification, object: nil)
        if shield {
            window = makeWindow()
            window?.title = "Inactive cover"
            window?.orderBack(nil)
        }
        NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .leftMouseDragged, .keyDown, .scrollWheel]) { [weak self] event in
            switch event.type {
            case .keyDown: self?.keys += 1
            case .leftMouseDragged:
                self?.drags += 1
                self?.dragX = Int(event.locationInWindow.x)
            case .scrollWheel: self?.scrolls += 1
            default:
                self?.clicks += 1
                let p = event.locationInWindow
                let hit = event.window?.contentView?.hitTest(p)
                self?.mouse = ["x": p.x, "y": p.y, "key": event.window?.isKeyWindow == true,
                               "command": event.modifierFlags.contains(.command),
                               "active": NSApp.isActive, "primary": event.window === self?.window,
                               "web": hit is WKWebView, "subtype": event.subtype.rawValue]
            }
            return event
        }
        Timer.scheduledTimer(withTimeInterval: 0.02, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, getppid() == self.parent else { exit(0) }
                self.publish()
            }
        }
    }

    func applicationDidBecomeActive(_ notification: Notification) { activations += 1 }
    @objc func recordKey() { becameKey += 1 }
    @objc func interrupt() { interrupted = true }

    func makeWindow() -> NSWindow {
        let w = NSWindow(contentRect: NSRect(x: 80, y: 80, width: 440, height: 320),
                         styleMask: [.titled], backing: .buffered, defer: false)
        w.title = "Local search"
        w.animationBehavior = .none
        w.ignoresMouseEvents = true
        w.isRestorable = false
        return w
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        opens += 1
        guard window == nil else { return false }
        let w = makeWindow()
        window = w
        address.setAccessibilityLabel("Local address")
        address.target = self
        address.action = #selector(submit)
        w.contentView!.addSubview(address)
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.userContentController.add(self, name: "receipt")
        let frame = NSRect(x: 0, y: 0, width: 440, height: 265)
        let web = CommandLine.arguments.contains("--accept-first") ?
            FirstMouseWeb(frame: frame, configuration: config) : WKWebView(frame: frame, configuration: config)
        web.navigationDelegate = self
        webView = web
        w.contentView!.addSubview(web)
        w.orderBack(nil)
        web.loadHTMLString(page, baseURL: nil)
        return false
    }

    @objc func submit() {
        submissions += 1
        submitted = address.stringValue
        // The local address bar can navigate only to a new in-memory copy
        // of the same form. No network URL, scripted focus or input.
        if cycles && submitted == "local-\(revision + 1)" {
            revision += 1
            dom = [:]
            loaded = 0
            let dx = [8, 24, 42, 8][revision % 4]
            let dy = [8, 19, 12, 8][revision % 4]
            let html = page.replacingOccurrences(of: "body{height:", with:
                "body{margin:\(dy)px 0 0 \(dx)px;height:")
            webView?.loadHTMLString(html, baseURL: nil)
        }
    }

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
                 decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        decisionHandler(action.request.url?.absoluteString == "about:blank" ? .allow : .cancel)
    }

    func userContentController(_ userContentController: WKUserContentController,
                               didReceive message: WKScriptMessage) {
        if loaded == 0 { loaded = ProcessInfo.processInfo.systemUptime }
        dom = message.body as! [String: Any]
    }
}

MainActor.assumeIsolated {
    let app = NSApplication.shared
    let delegate = SearchFixture()
    precondition(app.setActivationPolicy(.prohibited))
    app.delegate = delegate
    withExtendedLifetime(delegate) { app.run() }
}
