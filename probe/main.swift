// TsfUiHost macOS 探针：验证 nonactivating panel + WKWebView 能不能在“不抢前台”的前提下打字。
//
// 判定项只有两条：
//   A. panel.isKeyWindow == true 且 NSApp.isActive == false  → 窗口拿到键盘，但 app 没被激活
//   B. 往 panel 发 a/b/c 三个按键，网页里的 keydown 监听收到了 "abc"
//
// 两条都过 → nonactivating panel 这条路成立，宿主可以彻底不碰“交还前台”这件事。
// 任何一条不过 → 这条路断，不用再谈重写。

import Cocoa
import WebKit

setbuf(stdout, nil)

final class Nav: NSObject, WKNavigationDelegate {
    var loaded = false

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        loaded = true
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        print("[web] didFail: \(error.localizedDescription)")
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        print("[web] didFailProvisional: \(error.localizedDescription)")
    }
}

func pump(_ seconds: Double) {
    let end = Date().addingTimeInterval(seconds)
    while Date() < end {
        RunLoop.current.run(mode: .default, before: Date().addingTimeInterval(0.01))
    }
}

func waitUntil(_ timeout: Double, _ cond: () -> Bool) -> Bool {
    var waited = 0.0
    while waited < timeout {
        if cond() { return true }
        pump(0.1)
        waited += 0.1
    }
    return cond()
}

// ---------------------------------------------------------------------------
// 环境
// ---------------------------------------------------------------------------

let app = NSApplication.shared
app.setActivationPolicy(.accessory)

let guiOK = NSScreen.screens.count > 0
print("[env] screens=\(NSScreen.screens.count)")
print("[env] policy=\(app.activationPolicy().rawValue) bundle=\(Bundle.main.bundleIdentifier ?? "nil")")
print("[env] appActive(before)=\(app.isActive)")

// ---------------------------------------------------------------------------
// 窗口：nonactivating panel + WKWebView
// ---------------------------------------------------------------------------

let W: CGFloat = 520
let H: CGFloat = 340
let frame = NSRect(x: 140, y: 140, width: W, height: H)

let panel = NSPanel(contentRect: frame,
                    styleMask: [.nonactivatingPanel, .titled, .closable],
                    backing: .buffered,
                    defer: false)
panel.title = "probe: nonactivating panel + WKWebView"
panel.level = .floating
panel.isFloatingPanel = true
panel.hidesOnDeactivate = false
panel.becomesKeyOnlyIfNeeded = false
panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]

let web = WKWebView(frame: NSRect(x: 0, y: 0, width: W, height: H))
panel.contentView = web

let nav = Nav()
web.navigationDelegate = nav

let html = """
<!doctype html><html><head><meta charset="utf-8"></head>
<body style="font:15px -apple-system;padding:12px">
<h3>probe</h3>
<input id="box" autofocus placeholder="type here" style="font-size:20px;width:320px">
<div id="log" style="margin-top:10px"></div>
<script>
window.__keys = '';
document.addEventListener('keydown', function(e){
  window.__keys += e.key;
  document.getElementById('log').textContent = 'keys=' + window.__keys;
});
window.addEventListener('load', function(){ document.getElementById('box').focus(); });
</script>
</body></html>
"""
web.loadHTMLString(html, baseURL: nil)

let loaded = waitUntil(8.0) { nav.loaded }
print("[web] loaded=\(loaded)")

// ---------------------------------------------------------------------------
// 拿出来：成为 key window，但不激活 app
// ---------------------------------------------------------------------------

panel.makeKeyAndOrderFront(nil)
_ = panel.makeFirstResponder(web)
pump(0.6)

print("[panel] canBecomeKey=\(panel.canBecomeKey) isKey=\(panel.isKeyWindow) visible=\(panel.isVisible) number=\(panel.windowNumber) level=\(panel.level.rawValue)")
print("[app] appActive(after)=\(app.isActive)")

var activeEl = "(未返回)"
var focused = false
web.evaluateJavaScript("document.getElementById('box').focus(); (document.activeElement && document.activeElement.id) || 'none'") { value, error in
    if let error = error {
        activeEl = "error: \(error.localizedDescription)"
    } else {
        activeEl = (value as? String) ?? "nil"
    }
    focused = true
}
_ = waitUntil(4.0) { focused }
print("[web] activeElement=\(activeEl)")

// ---------------------------------------------------------------------------
// 发键
// ---------------------------------------------------------------------------

func sendKey(_ ch: String, _ code: UInt16) {
    guard let ev = NSEvent.keyEvent(with: .keyDown,
                                    location: NSPoint(x: 10, y: 10),
                                    modifierFlags: [],
                                    timestamp: ProcessInfo.processInfo.systemUptime,
                                    windowNumber: panel.windowNumber,
                                    context: nil,
                                    characters: ch,
                                    charactersIgnoringModifiers: ch,
                                    isARepeat: false,
                                    keyCode: code) else {
        print("[key] 构造事件失败: \(ch)")
        return
    }
    panel.sendEvent(ev)
}

sendKey("a", 0)
sendKey("b", 11)
sendKey("c", 8)
pump(0.8)

var keys = "(回调未触发)"
var keysReady = false
web.evaluateJavaScript("window.__keys") { value, error in
    if let error = error {
        keys = "error: \(error.localizedDescription)"
    } else {
        keys = (value as? String) ?? "nil"
    }
    keysReady = true
}
_ = waitUntil(4.0) { keysReady }
print("[web] keysReceived=\(keys)")

// ---------------------------------------------------------------------------
// 判定
// ---------------------------------------------------------------------------

let okA = panel.isKeyWindow && !app.isActive
let okB = (keys == "abc")

print("")
print("=== VERDICT ===")
print("guiAvailable             : \(guiOK ? "yes" : "NO")")
print("A keyWindow && !appActive: \(okA ? "PASS" : "FAIL")  (isKey=\(panel.isKeyWindow) appActive=\(app.isActive))")
print("B webview got 'abc'      : \(okB ? "PASS" : "FAIL")  (got='\(keys)')")

if !guiOK {
    print("RESULT: ENV-NO-GUI")
    exit(2)
}
if okA && okB {
    print("RESULT: PASS")
    exit(0)
}
print("RESULT: FAIL")
exit(1)
