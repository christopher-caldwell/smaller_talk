// Runs crates/desktop/src/browser/annotate.js in a real WKWebView, in its own content world as
// Smaller Talk does, while the page moves, replaces and navigates away from what was marked.
// Usage: check <annotate.js>. Exits non-zero on the first failed expectation.
import AppKit
import WebKit

let page = """
<!doctype html><title>Fixture</title><style>
body { margin: 0; font: 14px sans-serif }
#app > * { position: absolute; left: 40px; width: 150px; height: 40px }
#target { top: 60px } #other { top: 200px }
</style><div id="app"><button id="target">Target</button><button id="other">Other</button></div>
"""

final class Site: NSObject, WKURLSchemeHandler {
    func webView(_ webView: WKWebView, start task: WKURLSchemeTask) {
        let data = Data(page.utf8)
        task.didReceive(URLResponse(url: task.request.url!, mimeType: "text/html",
            expectedContentLength: data.count, textEncodingName: "utf-8"))
        task.didReceive(data)
        task.didFinish()
    }
    func webView(_ webView: WKWebView, stop task: WKURLSchemeTask) {}
}

final class Messages: NSObject, WKScriptMessageHandler {
    var bodies: [[String: Any]] = []
    func userContentController(_ c: WKUserContentController, didReceive message: WKScriptMessage) {
        let data = (message.body as! String).data(using: .utf8)!
        bodies.append(try! JSONSerialization.jsonObject(with: data) as! [String: Any])
    }
}

let script = try! String(contentsOfFile: CommandLine.arguments[1], encoding: .utf8)
let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let messages = Messages()
let world = WKContentWorld.world(name: "SmallerTalkAnnotate")
let configuration = WKWebViewConfiguration()
configuration.setURLSchemeHandler(Site(), forURLScheme: "fixture")
configuration.websiteDataStore = .nonPersistent()
configuration.userContentController.add(messages, contentWorld: world, name: "smallerTalkAnnotation")
let size = NSRect(x: 0, y: 0, width: 600, height: 400)
let web = WKWebView(frame: size, configuration: configuration)
let window = NSWindow(contentRect: size, styleMask: [.borderless], backing: .buffered, defer: false)
window.contentView = web
window.setFrameOrigin(NSPoint(x: 0, y: 0))
window.level = .floating
app.finishLaunching()
window.orderFrontRegardless()
app.activate(ignoringOtherApps: true)

func pause(_ seconds: Double) {
    let until = Date(timeIntervalSinceNow: seconds)
    repeat {
        if let event = app.nextEvent(matching: .any, until: until, inMode: .default, dequeue: true) {
            app.sendEvent(event)
        }
    } while Date() < until
}

@discardableResult
func evaluate(_ source: String, _ inWorld: WKContentWorld) -> Any? {
    var done = false
    var value: Any?
    web.evaluateJavaScript(source, in: nil, in: inWorld) { result in
        switch result {
        case .success(let v): value = v
        case .failure(let error): fail("script error: \(error)\n\(source.prefix(200))")
        }
        done = true
    }
    while !done { pause(0.01) }
    return value
}

func fail(_ text: String) -> Never {
    print("FAIL: \(text)")
    exit(1)
}

// The page's own world, where the site's code runs.
func inPage(_ source: String) {
    evaluate(source + ";0", .page)
    pause(0.6)
}

func load(_ path: String) {
    web.load(URLRequest(url: URL(string: "fixture://site\(path)")!))
    settle()
}

func settle() {
    pause(0.2)
    while web.isLoading { pause(0.05) }
    pause(0.3)
}

// What Rust does after a load: evaluate the script with the mode on. The hooks only let this
// check see inside the closed shadow root and count the script's timers.
func annotate(_ enable: Bool = true) {
    evaluate("""
    if (!window.hooked) {
      window.hooked = true;
      const attach = Element.prototype.attachShadow;
      Element.prototype.attachShadow = function (o) { return window.shadow = attach.call(this, o); };
      window.timers = new Set();
      const set = window.setInterval, clear = window.clearInterval;
      window.setInterval = (f, ms) => { const t = set(f, ms); timers.add(t); return t; };
      window.clearInterval = (t) => { timers.delete(t); clear(t); };
    }
    0
    """, world)
    evaluate("\(script)(\(enable), 1, true)", world)
}

func save(_ x: Int, _ y: Int, _ comment: String, area: (Int, Int)? = nil) {
    let count = messages.bodies.count
    let (w, h) = area ?? (0, 0)
    evaluate("__smallerTalkAnnotate.automate(\(area != nil), \(x), \(y), \(w), \(h), '\(comment)')",
        world)
    let deadline = Date(timeIntervalSinceNow: 5)
    while messages.bodies.count == count && Date() < deadline { pause(0.05) }
    if messages.bodies.count != count + 1 {
        fail("\(comment): no message was posted; document is "
            + "\(evaluate("document.visibilityState", world) ?? "?")")
    }
}

// The top of each mark's outline, or nil where none is drawn.
func tops() -> [Int?] {
    let value = evaluate("""
    JSON.stringify([...shadow.firstChild.children].map(
      (m) => m.style.display === 'none' ? null : Math.round(m.getBoundingClientRect().top)))
    """, world) as! String
    let list = try! JSONSerialization.jsonObject(with: value.data(using: .utf8)!) as! [Any]
    return list.map { ($0 as? NSNumber)?.intValue }
}

func timers() -> Int { (evaluate("timers.size", world) as! NSNumber).intValue }

func expect(_ expected: [Int?], _ step: String) {
    let actual = tops()
    if actual != expected { fail("\(step): expected \(expected), got \(actual)") }
    print("ok   \(step): \(expected.map { $0.map(String.init) ?? "hidden" })")
}

load("/a")
annotate()
if timers() != 0 { fail("a timer runs with nothing to draw") }
save(70, 80, "element")
save(30, 190, "area", area: (180, 70))
annotate(false)
expect([60, 190], "saved on A")
if (evaluate("document.visibilityState", world) as! String) != "visible" {
    fail("the fixture window must be visible")
}

inPage("target.style.top = '120px'; other.style.top = '260px'")
expect([120, 250], "moved without scroll or resize")
inPage("target.style.transform = 'translateY(10px)'")
expect([130, 250], "transformed")
inPage("target.style.cssText = ''; other.style.top = ''")
expect([60, 190], "moved back")
inPage("target.style.display = 'none'; other.style.visibility = 'hidden'")
expect([nil, nil], "hidden targets")
inPage("target.style.display = ''; other.style.visibility = ''")
expect([60, 190], "shown again")

inPage("window.kept = [target, other]; target.remove(); other.remove()")
expect([nil, nil], "removed targets")
inPage("window.dispatchEvent(new Event('resize'))")
expect([nil, nil], "removed targets after resize")
inPage("app.innerHTML = '<button id=target>Different</button><button id=other>Else</button>'")
expect([nil, nil], "replaced by different elements")
inPage("app.replaceChildren(...kept)")
expect([60, 190], "originals reinserted")

inPage("history.pushState({}, '', '#section')")
expect([60, 190], "a plain anchor is the same page")
inPage("history.pushState({}, '', '/b')")
expect([nil, nil], "pushState with the same elements still there")
inPage("window.dispatchEvent(new Event('resize'))")
expect([nil, nil], "resize on B")
inPage("app.innerHTML = '<p>B</p>'")
expect([nil, nil], "route content replaced")
inPage("history.back()")
expect([nil, nil], "popstate back before the route renders")
inPage("app.innerHTML = '<button id=target>Target</button><button id=other>Other</button>'")
expect([60, 190], "popstate back once re-rendered")
inPage("history.forward()")
expect([nil, nil], "popstate forward")
inPage("app.innerHTML = '<p>B</p>'")
// The route renders before the address changes, with no DOM change afterwards.
inPage("app.innerHTML = '<button id=target>Target</button><button id=other>Other</button>'")
inPage("history.pushState({}, '', '/a#section')")
expect([60, 190], "rendered before pushState")
inPage("history.pushState({}, '', '#/route')")
expect([nil, nil], "hash route")
inPage("history.back()")
expect([60, 190], "back from hash route")

// A mark saved on another route belongs to that route alone.
inPage("history.pushState({}, '', '/c')")
annotate()
save(70, 80, "on C")
annotate(false)
expect([nil, nil, 60], "saved on C")
inPage("history.back()")
expect([60, 190, nil], "back on A")

// Host cleanup, as after a send: marks go, and so does every timer.
let ids = messages.bodies.map { $0["id"] as! String }
evaluate("__smallerTalkAnnotate.sync([['\(ids[0])', 1]], 2)", world)
expect([60], "sync keeps one")
evaluate("__smallerTalkAnnotate.sync([], 1)", world)
expect([], "sync removes all")
if timers() != 0 { fail("a timer outlived the last mark") }

// What is sent for each comment.
let sent = messages.bodies
if sent.map({ $0["comment"] as! String }) != ["element", "area", "on C"] { fail("comments") }
if sent[0]["selector"] as? String != "button#target" || sent[0]["text"] as? String != "Target" {
    fail("element description: \(sent[0])")
}
if (sent[1]["contains"] as! [[String: Any]]).first?["selector"] as? String != "button#other" {
    fail("area description: \(sent[1])")
}
if !(sent[2]["url"] as! String).hasSuffix("/c") { fail("url of the third comment") }
print("ok   messages")

// Blank space picks the page itself, which is an element comment like any other.
annotate()
save(500, 350, "blank space")
if !["html", "body"].contains(messages.bodies.last!["tag"] as? String ?? "") {
    fail("blank space: \(messages.bodies.last!)")
}
evaluate("__smallerTalkAnnotate.sync([], 1)", world)
annotate(false)
print("ok   element comment on blank space")

// Full navigation: a new document starts with no overlay, and Back draws nothing stale.
annotate()
save(70, 80, "before leaving")
load("/next")
let overlays = "document.querySelectorAll('[data-smaller-talk-annotate]').length"
if (evaluate(overlays, .page) as! NSNumber).intValue != 0 { fail("overlay on the new page") }
print("ok   full navigation leaves no overlay")
web.goBack()
settle()
let restored = (evaluate(overlays, .page) as! NSNumber).intValue
if restored != 0 {
    // Restored from the page cache: the host's next sync prunes it.
    evaluate("__smallerTalkAnnotate.sync([], 1)", world)
    expect([], "cached page after sync")
}
print("ok   back after full navigation (\(restored == 0 ? "new document" : "page cache"))")

// Real input: a comment box left open while the page navigates away and back.
load("/input")
annotate()
func mouse(_ type: NSEvent.EventType, _ x: CGFloat, _ y: CGFloat) {
    let event = NSEvent.mouseEvent(with: type, location: NSPoint(x: x, y: size.height - y),
        modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
        windowNumber: window.windowNumber, context: nil, eventNumber: 0, clickCount: 1, pressure: 1)!
    switch type {
    case .leftMouseDown: web.mouseDown(with: event)
    case .leftMouseDragged: web.mouseDragged(with: event)
    default: web.mouseUp(with: event)
    }
    pause(0.3)
}
func box() -> String {
    evaluate("""
    (() => { const i = shadow.querySelector('input');
      return i.style.display + ':' + i.value })()
    """, world) as! String
}
window.makeKey()
window.makeFirstResponder(web)
func key(_ characters: String, _ code: UInt16) {
    let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [],
        timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
        context: nil, characters: characters, charactersIgnoringModifiers: characters,
        isARepeat: false, keyCode: code)!
    web.keyDown(with: event)
    pause(0.6)
}
mouse(.leftMouseDown, 30, 190)
mouse(.leftMouseDragged, 210, 260)
mouse(.leftMouseUp, 210, 260)
if box() != "block:" { fail("a real drag did not open the comment box: \(box())") }
key("\u{1b}", 53)
if box() != "none:" || timers() != 0 { fail("Escape did not cancel: \(box()), \(timers())") }
print("ok   real drag, then Escape")
mouse(.leftMouseDown, 70, 80)
mouse(.leftMouseUp, 70, 80)
if box() != "block:" { fail("a real click did not open the comment box: \(box())") }
evaluate("shadow.querySelector('input').value = 'half typed'", world)
inPage("history.pushState({}, '', '/elsewhere'); app.innerHTML = '<p>Elsewhere</p>'")
if box() != "none:half typed" { fail("open box on another route: \(box())") }
inPage("history.back()")
if box() != "block:half typed" { fail("open box after coming back: \(box())") }
let posted = messages.bodies.count
evaluate("shadow.querySelector('input').focus()", world)
key("\r", 36)
// The target was replaced while away, so the description is the one taken when it was picked.
if messages.bodies.count != posted + 1 { fail("Enter did not save") }
let last = messages.bodies.last!
if last["comment"] as? String != "half typed" || last["selector"] as? String != "button#target"
    || !(last["url"] as! String).hasSuffix("/input") {
    fail("comment saved after navigating: \(last)")
}
print("ok   comment box survives leaving and returning")
exit(0)
