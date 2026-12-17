import AppKit

/// The hotkey expression used by the IME settings, interpreted against an IMK key event.
///
/// InputMethodKit hands the controller NSEvents only while this input method is
/// active, so matching the event here avoids a second global hotkey system and
/// keeps the typed hotkey string in one place.
struct DSHHotKey {
    let keyCode: UInt16
    let ctrl: Bool
    let alt: Bool
    let shift: Bool
    let meta: Bool

    static let fallback = DSHHotKey(keyCode: 49, ctrl: true, alt: true, shift: false, meta: false)

    func matches(_ event: NSEvent) -> Bool {
        guard event.keyCode == keyCode else { return false }
        return modifiersHeld(in: event)
    }

    func modifiersHeld(in event: NSEvent) -> Bool {
        let flags = event.modifierFlags
        return flags.contains(.control) == ctrl
            && flags.contains(.option) == alt
            && flags.contains(.shift) == shift
            && flags.contains(.command) == meta
    }

    static func parse(_ text: String) -> DSHHotKey? {
        let parts = text
            .split(separator: "+")
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
        guard let keyPart = parts.last, parts.count >= 2 else { return nil }
        var ctrl = false
        var alt = false
        var shift = false
        var meta = false
        for part in parts.dropLast() {
            switch part.lowercased() {
            case "ctrl", "control":
                ctrl = true
            case "alt", "option":
                alt = true
            case "shift":
                shift = true
            case "cmd", "command", "meta", "super":
                meta = true
            default:
                return nil
            }
        }
        guard let keyCode = keyCodes[keyPart.lowercased()] else { return nil }
        return DSHHotKey(keyCode: keyCode, ctrl: ctrl, alt: alt, shift: shift, meta: meta)
    }

    private static let keyCodes: [String: UInt16] = [
        "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7,
        "c": 8, "v": 9, "b": 11, "q": 12, "w": 13, "e": 14, "r": 15, "y": 16,
        "t": 17, "1": 18, "2": 19, "3": 20, "4": 21, "6": 22, "5": 23, "=": 24,
        "9": 25, "7": 26, "-": 27, "8": 28, "0": 29, "]": 30, "o": 31, "u": 32,
        "[": 33, "i": 34, "p": 35, "return": 36, "enter": 36, "l": 37, "j": 38,
        "'": 39, "k": 40, ";": 41, "\\": 42, ",": 43, "/": 44, "n": 45, "m": 46,
        ".": 47, "tab": 48, "space": 49, "`": 50, "delete": 51, "backspace": 51,
        "escape": 53, "esc": 53, "f1": 122, "f2": 120, "f3": 99, "f4": 118,
        "f5": 96, "f6": 97, "f7": 98, "f8": 100, "f9": 101, "f10": 109,
        "f11": 103, "f12": 111, "home": 115, "pageup": 116, "forwarddelete": 117,
        "end": 119, "pagedown": 121, "left": 123, "arrowleft": 123,
        "right": 124, "arrowright": 124, "down": 125, "arrowdown": 125,
        "up": 126, "arrowup": 126,
    ]
}
