// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu
//
// Sends mouse and key events on macOS, for scripts/macos-input-check.sh.
//   access | click X Y | double X Y | key CODE [cmd] [shift] [alt] [ctrl]
//   drag X1 Y1 X2 Y2 [right] [cmd] [shift] [alt] [escape]
import AppKit

let args = CommandLine.arguments
let words = Set(args.dropFirst())
func number(_ index: Int) -> Double { Double(args[index])! }
func wait(_ seconds: Double) { Thread.sleep(forTimeInterval: seconds) }

var flags: CGEventFlags = []
if words.contains("cmd") { flags.insert(.maskCommand) }
if words.contains("shift") { flags.insert(.maskShift) }
if words.contains("alt") { flags.insert(.maskAlternate) }
if words.contains("ctrl") { flags.insert(.maskControl) }
let source = CGEventSource(stateID: .hidSystemState)

func mouse(
    _ type: CGEventType, _ at: CGPoint, _ button: CGMouseButton, clicks: Int64 = 1,
    keys: CGEventFlags = flags
) {
    let event = CGEvent(
        mouseEventSource: source, mouseType: type, mouseCursorPosition: at, mouseButton: button)!
    event.flags = keys
    event.setIntegerValueField(.mouseEventClickState, value: clicks)
    event.post(tap: .cghidEventTap)
    wait(0.03)
}

func key(_ code: CGKeyCode, _ flags: CGEventFlags) {
    for down in [true, false] {
        let event = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: down)!
        event.flags = flags
        event.post(tap: .cghidEventTap)
        wait(0.05)
    }
}

switch args[1] {
case "access":
    print("may send input:", CGPreflightPostEventAccess(), "accessibility:", AXIsProcessTrusted())
case "click", "double":
    let at = CGPoint(x: number(2), y: number(3))
    mouse(.mouseMoved, at, .left)
    for click in 1...(args[1] == "double" ? 2 : 1) {
        mouse(.leftMouseDown, at, .left, clicks: Int64(click))
        mouse(.leftMouseUp, at, .left, clicks: Int64(click))
    }
case "key":
    key(CGKeyCode(number(2)), flags)
case "drag":
    let right = words.contains("right")
    let button: CGMouseButton = right ? .right : .left
    let from = CGPoint(x: number(2), y: number(3))
    let to = CGPoint(x: number(4), y: number(5))
    mouse(.mouseMoved, from, button)
    // The keys go down after the press, as a user does: Shift held at the
    // press marks a range instead.
    mouse(right ? .rightMouseDown : .leftMouseDown, from, button, keys: [])
    wait(0.2)
    let steps = 40
    for step in 1...steps {
        let part = Double(step) / Double(steps)
        let at = CGPoint(x: from.x + (to.x - from.x) * part, y: from.y + (to.y - from.y) * part)
        mouse(right ? .rightMouseDragged : .leftMouseDragged, at, button)
    }
    // Small moves: the target answers the drag before the drop.
    for step in 0..<10 {
        let at = CGPoint(x: to.x + Double(step % 2), y: to.y)
        mouse(right ? .rightMouseDragged : .leftMouseDragged, at, button)
    }
    if words.contains("escape") { key(53, []) }
    wait(0.3)
    mouse(right ? .rightMouseUp : .leftMouseUp, to, button)
default:
    fatalError("unknown action")
}
