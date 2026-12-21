// Accessibility helper for the benchmark.
//   axctl dump <pid>          list windows and tray items (read only)
//   axctl main <pid>          print "x y width height" of the main window (read only)
//   axctl move <pid> <x> <y>  move the main window
//   axctl close <pid>         press the close button of the main window
//   axctl quit <pid>          open the app's tray menu and press its quit item
//   axctl screen              print "x y width height" of the main display without menu bar and Dock
// Positions are in points from the top left corner of the main display.
import AppKit
import ApplicationServices

func attr(_ el: AXUIElement, _ name: String) -> AnyObject? {
    var v: AnyObject?
    return AXUIElementCopyAttributeValue(el, name as CFString, &v) == .success ? v : nil
}
func children(_ el: AXUIElement, _ name: String = kAXChildrenAttribute) -> [AXUIElement] {
    (attr(el, name) as? [AXUIElement]) ?? []
}
func str(_ el: AXUIElement, _ name: String) -> String { (attr(el, name) as? String) ?? "" }
func press(_ el: AXUIElement) -> Bool { AXUIElementPerformAction(el, kAXPressAction as CFString) == .success }
func frame(_ w: AXUIElement) -> CGRect {
    var r = CGRect.zero
    if let p = attr(w, kAXPositionAttribute) { AXValueGetValue(p as! AXValue, .cgPoint, &r.origin) }
    if let s = attr(w, kAXSizeAttribute) { AXValueGetValue(s as! AXValue, .cgSize, &r.size) }
    return r
}
func show(_ r: CGRect) { print(Int(r.minX), Int(r.minY), Int(r.width), Int(r.height)) }

let args = CommandLine.arguments
if args.count == 2, args[1] == "screen", let s = NSScreen.screens.first {
    let v = s.visibleFrame
    show(CGRect(x: v.minX, y: s.frame.maxY - v.maxY, width: v.width, height: v.height))
    exit(0)
}
guard args.count >= 3, let pid = pid_t(args[2]) else {
    FileHandle.standardError.write("usage: axctl dump|main|move|close|quit <pid> | axctl screen\n".data(using: .utf8)!)
    exit(2)
}
let app = AXUIElementCreateApplication(pid)
let windows = children(app, kAXWindowsAttribute)
let trayItems = attr(app, "AXExtrasMenuBar").map { children($0 as! AXUIElement) } ?? []
// The app's other windows, such as the island, have other titles
let mainWindow = windows.first { ["Backglance", "hindsight"].contains(str($0, kAXTitleAttribute)) }

switch args[1] {
case "dump":
    print("trusted=\(AXIsProcessTrusted()) windows=\(windows.count) tray=\(trayItems.count)")
    for w in windows {
        print("window title=\(str(w, kAXTitleAttribute)) close=\(attr(w, kAXCloseButtonAttribute) != nil) frame=\(frame(w))")
    }
    for t in trayItems {
        print("tray title=\(str(t, kAXTitleAttribute)) desc=\(str(t, kAXDescriptionAttribute))")
    }
case "main":
    guard let w = mainWindow else { exit(1) }
    show(frame(w))
case "move":
    guard args.count == 5, let x = Double(args[3]), let y = Double(args[4]), let w = mainWindow else { exit(1) }
    var p = CGPoint(x: x, y: y)
    let r = AXUIElementSetAttributeValue(w, kAXPositionAttribute as CFString, AXValueCreate(.cgPoint, &p)!)
    print(r == .success ? "moved" : "move failed")
case "close":
    guard let w = mainWindow, let b = attr(w, kAXCloseButtonAttribute) else { print("no window"); exit(1) }
    print(press(b as! AXUIElement) ? "closed" : "press failed")
case "quit":
    guard let t = trayItems.first else { print("no tray item"); exit(1) }
    _ = press(t)
    usleep(500_000)
    // The open menu hangs under the tray item: item → AXMenu → AXMenuItem.
    let items = children(t).flatMap { children($0) }
    let names = items.map { str($0, kAXTitleAttribute) }
    print("menu: \(names)")
    let quitWords = ["退出", "結束", "Quit", "Exit", "終了", "Salir"]
    guard let q = items.first(where: { i in quitWords.contains { str(i, kAXTitleAttribute).contains($0) } }) else {
        // Leave the menu closed again before giving up.
        let esc = CGEvent(keyboardEventSource: nil, virtualKey: 53, keyDown: true)
        esc?.post(tap: .cghidEventTap)
        CGEvent(keyboardEventSource: nil, virtualKey: 53, keyDown: false)?.post(tap: .cghidEventTap)
        print("no quit item"); exit(1)
    }
    print(press(q) ? "quit pressed" : "press failed")
default:
    exit(2)
}
