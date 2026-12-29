import AppKit
import WebKit

// Out-of-process, disposable, inactive target. No address ever navigates anywhere.
// The page only reports DOM state: no evaluateJavaScript, scripted focus or input.
private let page = """
<!doctype html><meta charset=utf-8>
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; form-action 'none'; base-uri 'none'">
<style>body{height:1600px}input,button,textarea{font-size:18px}</style>
<form><input id=q type=search aria-label="Page query" autocomplete=off>
<button>Find locally</button></form>
<p id=result>No results yet</p><textarea id=notes aria-label="Notes"></textarea>
<input type=password aria-label="Locked" value="NEVER-EXPOSE" autocomplete=off>
<script>
let submits=0;
const report=()=>webkit.messageHandlers.receipt.postMessage({
  query:q.value, notes:notes.value, result:result.textContent, submits,
  active:document.activeElement.id, scroll:scrollY
});
document.querySelector('form').onsubmit=e=>{
  e.preventDefault(); submits++; result.textContent='Found: '+q.value; report();
};
for (const name of ['focusin','focusout','input','scroll','load']) addEventListener(name,report);
</script>
"""

@MainActor
final class SearchFixture: NSObject, NSApplicationDelegate, WKScriptMessageHandler, WKNavigationDelegate {
    let parent = getppid()
    let address = NSTextField(frame: NSRect(x: 12, y: 278, width: 410, height: 28))
    var window: NSWindow?
    var opens = 0, submissions = 0, keys = 0, clicks = 0, activations = 0
    var submitted = ""
    var lastPoint = ""
    var dom: [String: Any] = [:]
    var last: Data?

    func publish() {
        let state: [String: Any] = [
            "pid": getpid(), "window": window?.windowNumber ?? 0, "opens": opens,
            "address": address.stringValue, "submitted": submitted, "submissions": submissions,
            "keys": keys, "clicks": clicks, "activations": activations, "dom": dom,
            "point": lastPoint, "responder": String(describing: type(of: window?.firstResponder as AnyObject))
        ]
        let data = try! JSONSerialization.data(withJSONObject: state, options: .sortedKeys)
        if data != last {
            try! data.write(to: URL(fileURLWithPath: "state.json"), options: .atomic)
            last = data
        }
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .keyDown]) { [weak self] event in
            if event.type == .keyDown { self?.keys += 1 } else {
                self?.clicks += 1
                self?.lastPoint = NSStringFromPoint(event.locationInWindow)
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

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        opens += 1
        guard window == nil else { return false }
        let w = NSWindow(contentRect: NSRect(x: 80, y: 80, width: 440, height: 320),
                         styleMask: [.titled], backing: .buffered, defer: false)
        window = w
        w.title = "Local search"
        w.animationBehavior = .none
        w.ignoresMouseEvents = true
        w.isRestorable = false
        address.setAccessibilityLabel("Local address")
        address.target = self
        address.action = #selector(submit)
        w.contentView!.addSubview(address)
        let config = WKWebViewConfiguration()
        config.websiteDataStore = .nonPersistent()
        config.userContentController.add(self, name: "receipt")
        let web = WKWebView(frame: NSRect(x: 0, y: 0, width: 440, height: 265), configuration: config)
        web.navigationDelegate = self
        w.contentView!.addSubview(web)
        w.orderBack(nil)
        web.loadHTMLString(page, baseURL: nil)
        return false
    }

    @objc func submit() {
        submissions += 1
        submitted = address.stringValue
    }

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
                 decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        decisionHandler(action.request.url?.absoluteString == "about:blank" ? .allow : .cancel)
    }

    func userContentController(_ userContentController: WKUserContentController,
                               didReceive message: WKScriptMessage) {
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
