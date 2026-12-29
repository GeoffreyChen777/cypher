// Dedicated disposable graphical login ONLY. Never used by test-search.sh.
// The page implements its own business logic; no injected input, JS driver,
// evaluateJavaScript, network requests or access to existing profiles.
import AppKit
import WebKit

private let page = """
<!doctype html><meta charset=utf-8>
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'none'; form-action 'none'; base-uri 'none'">
<style>
body { background:white; height:1400px; margin:0; user-select:none }
button,input,canvas,#tile { appearance:none; position:absolute; border:0; border-radius:0; font:18px sans-serif; left:40px; }
button { top:40px; width:160px; height:52px; background:#de2b63; }
input { top:120px; width:360px; height:44px; background:#23be9a; caret-color:transparent; }
canvas { top:220px; background:#375cde }
#tile { top:350px; width:60px; height:48px; background:#df8f22 }
</style>
<button id="go">Record once</button>
<form id="form"><input id="query" aria-label="Public query" autocomplete="off"></form>
<canvas width="380" height="80" id="pad"></canvas><div id="tile"></div>
<script>
const q=document.querySelector('input'), c=pad.getContext('2d');
let clicks=0, downs=0, ups=0, meta=0, bad=0, moves=0, submits=0, enter=0;
let result='', held='', x0=0, position=40, ink=0;
function report() {
  webkit.messageHandlers.receipt.postMessage({clicks,downs,ups,meta,bad,moves,submits,enter,
    result,held,ink,position,value:q.value,editor:document.activeElement===q,scroll:scrollY});
}
for(const name of ['mousedown','mouseup','click','keydown','keyup','mousemove']) {
 addEventListener(name,e=>{if(!e.isTrusted)bad++;if(e.metaKey||e.ctrlKey||e.altKey)meta++},true);
}
go.onclick=()=>{clicks++;report()};
q.onkeydown=e=>{if(e.key==='Enter')enter++};
form.onsubmit=e=>{e.preventDefault();submits++;result=q.value;report()};
addEventListener('mousedown',e=>{
  downs++;x0=e.clientX;
  if(e.target===pad) { held='pad'; c.beginPath(); c.lineWidth=4;c.strokeStyle='#fff';
    c.moveTo(e.offsetX,e.offsetY); }
  if(e.target===tile) held='tile';
  report();
});
addEventListener('mousemove',e=>{
  if(!held)return;
  if(e.buttons!==1) {bad++;report();return}
  moves++;
  if(held==='pad'){
    const r=pad.getBoundingClientRect();c.lineTo(e.clientX-r.left,e.clientY-r.top);c.stroke();
    const a=c.getImageData(0,0,380,80).data;ink=0;
    for(let i=0;i<380;i++)for(let y=0;y<80;y++)if(a[(y*380+i)*4+3]){ink++;break}
  } else {position=40+e.clientX-x0;tile.style.left=position+'px'}
  report();
});
addEventListener('mouseup',e=>{ups++;held='';report()});
for(const name of ['load','focusin','input','scroll'])addEventListener(name,report);
</script>
"""

@MainActor private final class Target: NSObject, NSApplicationDelegate, WKScriptMessageHandler, WKNavigationDelegate {
    let parent = getppid()
    let cover = CommandLine.arguments.contains("--cover")
    let window = NSWindow(contentRect: NSRect(x: 160, y: 120, width: 580, height: 480),
                          styleMask: [.titled], backing: .buffered, defer: false)
    var dom: [String: Any] = [:]
    var received = 0
    var last: Data?
    func publish() {
        guard getppid() == parent else { exit(0) }
        let payload: [String: Any] = ["pid":getpid(),"window":window.windowNumber,"dom":dom,
            "key":window.isKeyWindow,"active":NSApp.isActive,"events":received]
        let data = try! JSONSerialization.data(withJSONObject:payload, options:.sortedKeys)
        if last != data {
            try! data.write(to: URL(fileURLWithPath:cover ? "cover.json" : "target.json"),options:.atomic)
            last=data
        }
    }
    func applicationDidFinishLaunching(_ notification: Notification) {
        window.isRestorable = false
        window.animationBehavior = .none
        if cover {
            window.title = "Isolation witness — expected input: zero"
            NSEvent.addLocalMonitorForEvents(matching:[.leftMouseDown,.leftMouseDragged,.keyDown,.scrollWheel]) { [weak self] event in
                self?.received += 1
                return event
            }
            window.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps:true)
        } else {
            window.title = "Local visual fixture"
            let config = WKWebViewConfiguration()
            config.websiteDataStore = .nonPersistent()
            config.userContentController.add(self,name:"receipt")
            let web = WKWebView(frame:window.contentView!.bounds, configuration:config)
            web.navigationDelegate = self
            window.contentView = web
            window.orderBack(nil)
            web.loadHTMLString(page,baseURL:nil)
        }
        Timer.scheduledTimer(withTimeInterval:0.02,repeats:true) { [weak self] _ in
            MainActor.assumeIsolated { self?.publish() }
        }
    }
    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
                 decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        decisionHandler(action.request.url?.absoluteString == "about:blank" ? .allow : .cancel)
    }
    func userContentController(_ userContentController: WKUserContentController,
                               didReceive message: WKScriptMessage) {
        dom = message.body as! [String: Any]
        publish()
    }
}

MainActor.assumeIsolated {
    guard CommandLine.arguments.contains("--isolated-fixture"),
          ProcessInfo.processInfo.environment["CU_DISPOSABLE_GRAPHICAL_LOGIN"] == "confirmed" else {exit(2)}
    let app = NSApplication.shared
    let target = Target()
    precondition(app.setActivationPolicy(.regular))
    app.delegate = target
    withExtendedLifetime(target) { app.run() }
}
