// Fake user activity for the benchmark: switch apps, type, move the mouse.
//   activity <docs dir>
// Reads one command per line from stdin and runs until stdin closes:
//   rect <x> <y> <width> <height>   where each window it brings to the front goes
//   cover 1 | cover 0               fill the screen with TextEdit and Finder instead, or stop that
// Keys go only to TextEdit, and only while its focused window is one of our hs-bench
// documents; they are sent to TextEdit's pid, so they cannot land in another app.
// The mouse only moves, never clicks.
import AppKit
import ApplicationServices

let dir = CommandLine.arguments[1]
let docA = dir + "/hs-bench-a.txt", docB = dir + "/hs-bench-b.txt", folder = dir + "/hs-bench-files"
srand48(42)

/// What the benchmark asked for on stdin.
final class Orders {
    private let lock = NSLock()
    private var rect: CGRect?, cover = false, ended = false

    func read() {
        while let line = readLine() {
            let p = line.split(separator: " ").map(String.init)
            let n = p.dropFirst().compactMap(Double.init)
            lock.withLock {
                if p.first == "rect", n.count == 4 { rect = CGRect(x: n[0], y: n[1], width: n[2], height: n[3]) }
                if p.first == "cover", n.count == 1 { cover = n[0] == 1 }
            }
        }
        lock.withLock { ended = true }
    }
    var stopped: Bool { lock.withLock { ended } }
    /// Where the next window goes; nil leaves it where it is.
    var target: CGRect? { lock.withLock { cover ? CGDisplayBounds(CGMainDisplayID()) : rect } }
}
let orders = Orders()
Thread.detachNewThread { orders.read() }
func stopped() -> Bool { orders.stopped }

func run(_ args: [String]) {
    let p = Process()
    p.executableURL = URL(fileURLWithPath: "/usr/bin/open")
    p.arguments = args
    try? p.run()
    p.waitUntilExit()
}

func attr(_ el: AXUIElement, _ name: String) -> AnyObject? {
    var v: AnyObject?
    return AXUIElementCopyAttributeValue(el, name as CFString, &v) == .success ? v : nil
}
func title(_ w: AXUIElement) -> String { (attr(w, kAXTitleAttribute) as? String) ?? "" }
func focusedTitle(_ pid: pid_t) -> String {
    attr(AXUIElementCreateApplication(pid), kAXFocusedWindowAttribute).map { title($0 as! AXUIElement) } ?? ""
}
/// The app's windows whose title starts with `prefix`.
func windows(_ bundle: String, _ prefix: String) -> [AXUIElement] {
    guard let app = NSRunningApplication.runningApplications(withBundleIdentifier: bundle).first else { return [] }
    let all = attr(AXUIElementCreateApplication(app.processIdentifier), kAXWindowsAttribute) as? [AXUIElement]
    return (all ?? []).filter { title($0).hasPrefix(prefix) }
}

/// Moves the app's windows whose title starts with `prefix` to the place the benchmark asked for.
/// Calculator keeps its size.
func place(_ bundle: String, _ prefix: String) {
    guard var r = orders.target else { return }
    for w in windows(bundle, prefix) {
        AXUIElementSetAttributeValue(w, kAXPositionAttribute as CFString, AXValueCreate(.cgPoint, &r.origin)!)
        AXUIElementSetAttributeValue(w, kAXSizeAttribute as CFString, AXValueCreate(.cgSize, &r.size)!)
    }
}

let screen = CGDisplayBounds(CGMainDisplayID())
var pos = CGPoint(x: screen.midX, y: screen.midY)
func jiggle() {
    pos.x = min(max(pos.x + CGFloat(drand48() * 80 - 40), screen.minX + 100), screen.maxX - 100)
    pos.y = min(max(pos.y + CGFloat(drand48() * 60 - 30), screen.minY + 100), screen.maxY - 100)
    CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: pos, mouseButton: .left)?
        .post(tap: .cghidEventTap)
}

/// Waits, moving the mouse twice a second (keeps the idle timer at zero).
func idle(_ secs: Double) {
    let end = Date().addingTimeInterval(secs)
    while Date() < end && !stopped() { jiggle(); usleep(500_000) }
}

let words = """
the quick brown fox jumps over the lazy dog while a small team reviews the weekly plan \
budget numbers look fine but the release date may move by two days so we write notes \
meeting at three about the new design draft and the open questions from last sprint
""".split(separator: " ").map(String.init)
var w = 0, onLine = 0

func key(_ pid: pid_t, code: CGKeyCode, text: String?) {
    for down in [true, false] {
        guard let e = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down) else { continue }
        if let text {
            var u = Array(text.utf16)
            e.keyboardSetUnicodeString(stringLength: u.count, unicodeString: &u)
        }
        e.postToPid(pid)
    }
}

/// Types words into TextEdit at about six characters a second.
func type(_ secs: Double) {
    let end = Date().addingTimeInterval(secs)
    while Date() < end && !stopped() {
        guard let app = NSWorkspace.shared.frontmostApplication,
              app.bundleIdentifier == "com.apple.TextEdit",
              focusedTitle(app.processIdentifier).hasPrefix("hs-bench") else { idle(0.5); continue }
        let word = words[w % words.count] + " "
        w += 1
        for ch in word {
            key(app.processIdentifier, code: 0, text: String(ch))
            usleep(UInt32(120_000 + drand48() * 80_000))
        }
        onLine += 1
        if onLine == 12 { key(app.processIdentifier, code: 36, text: nil); onLine = 0 }
        if drand48() < 0.3 { jiggle() }
    }
}

let textEdit = "com.apple.TextEdit", finder = "com.apple.finder", calculator = "com.apple.calculator"

/// Opens something, gives its window time to show, puts the window in place and waits.
func show(_ args: [String], _ bundle: String, _ prefix: String, then secs: Double) {
    run(args)
    idle(1)
    place(bundle, prefix)
    idle(secs)
}

let before = Set(NSWorkspace.shared.runningApplications.compactMap(\.bundleIdentifier))
while !stopped() {
    show(["-a", "TextEdit", docA], textEdit, "hs-bench", then: 0.5); type(25)
    show([folder], finder, "hs-bench-files", then: 14)
    show(["-a", "Calculator"], calculator, "", then: 9)
    show(["-a", "TextEdit", docB], textEdit, "hs-bench", then: 0.5); type(20)
}
// Close our folder window and quit the apps we started; leave the ones that were already open.
for w in windows(finder, "hs-bench-files") {
    if let b = attr(w, kAXCloseButtonAttribute) { AXUIElementPerformAction(b as! AXUIElement, kAXPressAction as CFString) }
}
for id in [textEdit, calculator] where !before.contains(id) {
    NSRunningApplication.runningApplications(withBundleIdentifier: id).forEach { $0.terminate() }
}
