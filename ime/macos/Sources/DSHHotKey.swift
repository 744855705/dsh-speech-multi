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

    /// One enabled macOS symbolic shortcut that consumes the same chord.
    struct SystemShortcutConflict: Equatable {
        let id: Int
        let name: String
    }

    static let fallback = DSHHotKey(keyCode: 49, ctrl: true, alt: true, shift: false, meta: false)

    func matches(_ event: NSEvent) -> Bool {
        guard event.keyCode == keyCode else { return false }
        return modifiersHeld(in: event)
    }

    /// Whether a CGEventTap event carries exactly this hotkey's modifiers.
    func modifiersMatch(_ flags: CGEventFlags) -> Bool {
        flags.contains(.maskControl) == ctrl
            && flags.contains(.maskAlternate) == alt
            && flags.contains(.maskShift) == shift
            && flags.contains(.maskCommand) == meta
    }

    var hasModifier: Bool {
        ctrl || alt || shift || meta
    }

    func modifiersHeld(in flags: NSEvent.ModifierFlags) -> Bool {
        return flags.contains(.control) == ctrl
            && flags.contains(.option) == alt
            && flags.contains(.shift) == shift
            && flags.contains(.command) == meta
    }

    func modifiersHeld(in event: NSEvent) -> Bool {
        modifiersHeld(in: event.modifierFlags)
    }

    /// Human-readable name for the configured chord on macOS.
    var label: String {
        var parts: [String] = []
        if ctrl { parts.append("Control") }
        if alt { parts.append("Option") }
        if shift { parts.append("Shift") }
        if meta { parts.append("Command") }
        parts.append(Self.displayKeyNames[keyCode] ?? "键码\(keyCode)")
        return parts.joined(separator: "+")
    }

    /// NSEvent modifier flags for the four modifiers this IME matches.
    var modifierFlags: UInt64 {
        (ctrl ? 0x0004_0000 : 0)
            | (alt ? 0x0008_0000 : 0)
            | (shift ? 0x0002_0000 : 0)
            | (meta ? 0x0010_0000 : 0)
    }

    /// An enabled macOS symbolic shortcut (System Settings → Keyboard →
    /// Keyboard Shortcuts) that consumes the same chord before the event tap
    /// or the active IMK controller can see it.
    /// Cached result of `probeSystemShortcutConflict()`. Reading
    /// `com.apple.symbolichotkeys.plist` synchronously from every `refreshUI`
    /// blocked the main thread (and the event tap), so the cache is filled on
    /// a background queue and the first call for a chord only schedules it.
    func systemShortcutConflict() -> SystemShortcutConflict? {
        let key = cacheKey
        Self.conflictLock.lock()
        let entry = Self.conflictCache[key]
        Self.conflictLock.unlock()
        if entry == nil { refreshSystemShortcutConflict() }
        return entry?.value
    }

    /// Re-read the system shortcut table in the background and call back on the
    /// main queue, so opening a menu can refresh the warning without blocking.
    func refreshSystemShortcutConflict(_ completion: @escaping () -> Void = {}) {
        let key = cacheKey
        let hotKey = self
        Self.conflictLock.lock()
        if Self.conflictRefreshing.contains(key) {
            Self.conflictLock.unlock()
            DispatchQueue.main.async(execute: completion)
            return
        }
        Self.conflictRefreshing.insert(key)
        Self.conflictLock.unlock()
        Self.conflictQueue.async {
            let found = hotKey.probeSystemShortcutConflict()
            Self.conflictLock.lock()
            let previous = Self.conflictCache[key]
            Self.conflictCache[key] = ConflictCacheEntry(value: found)
            Self.conflictRefreshing.remove(key)
            Self.conflictLock.unlock()
            // Only repaint when the answer actually changed; otherwise the
            // completion would re-enter refreshUI forever.
            if previous?.value != found {
                DispatchQueue.main.async(execute: completion)
            }
        }
    }

    private func probeSystemShortcutConflict() -> SystemShortcutConflict? {
        guard let data = try? Data(contentsOf: Self.symbolicHotkeysURL),
              let root = try? PropertyListSerialization.propertyList(from: data, options: [], format: nil) as? [String: Any],
              let entries = root["AppleSymbolicHotKeys"] as? [String: Any] else { return nil }
        let wantedKey = Int(keyCode)
        let wantedFlags = modifierFlags & Self.systemModifierMask
        for (rawID, rawEntry) in entries {
            guard let id = Int(rawID), let entry = rawEntry as? [String: Any] else { continue }
            let enabled = (entry["enabled"] as? NSNumber)?.boolValue ?? false
            guard enabled,
                  let value = entry["value"] as? [String: Any],
                  let parameters = value["parameters"] as? [Any],
                  parameters.count >= 3,
                  let keyCode = (parameters[1] as? NSNumber)?.intValue,
                  let flags = (parameters[2] as? NSNumber)?.uint64Value,
                  keyCode == wantedKey,
                  (flags & Self.systemModifierMask) == wantedFlags else { continue }
            return SystemShortcutConflict(id: id, name: Self.systemShortcutName(id))
        }
        return nil
    }

    private var cacheKey: String {
        "\(keyCode)-\(ctrl ? 1 : 0)\(alt ? 1 : 0)\(shift ? 1 : 0)\(meta ? 1 : 0)"
    }

    private final class ConflictCacheEntry {
        let value: SystemShortcutConflict?
        init(value: SystemShortcutConflict?) { self.value = value }
    }

    private static let conflictQueue = DispatchQueue(
        label: "io.github.inputmethod.dshspeechime.hotkey-conflict",
        qos: .utility
    )
    private static let conflictLock = NSLock()
    private static var conflictCache: [String: ConflictCacheEntry] = [:]
    private static var conflictRefreshing: Set<String> = []

    static let systemModifierMask: UInt64 = 0x0002_0000 | 0x0004_0000 | 0x0008_0000 | 0x0010_0000

    private static var symbolicHotkeysURL: URL {
        FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/Preferences/com.apple.symbolichotkeys.plist")
    }

    private static func systemShortcutName(_ id: Int) -> String {
        switch id {
        case 60: return "选择上一个输入源"
        case 61: return "在输入菜单中切换到下一个输入源"
        case 64, 65: return "显示聚焦搜索"
        default: return "系统快捷键 #\(id)"
        }
    }

    private static let displayKeyNames: [UInt16: String] = {
        var names: [UInt16: String] = [
            36: "Return", 48: "Tab", 49: "Space", 51: "Backspace",
            53: "Escape", 76: "Enter", 117: "Forward Delete",
            122: "F1", 120: "F2", 99: "F3", 118: "F4", 96: "F5", 97: "F6",
            98: "F7", 100: "F8", 101: "F9", 109: "F10", 103: "F11", 111: "F12",
            123: "←", 124: "→", 125: "↓", 126: "↑",
        ]
        for (name, code) in keyCodes where names[code] == nil {
            names[code] = name.count == 1 ? name.uppercased() : name.capitalized
        }
        return names
    }()

    static func parse(_ text: String) -> DSHHotKey? {
        let parts = text
            .split(separator: "+")
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty }
        guard let keyPart = parts.last else { return nil }
        let keyName = keyPart.lowercased()
        // A bare function key (F1–F24) is usable as a global hotkey; every
        // other single key still needs at least one modifier.
        let bareFunctionKey = parts.count == 1
            && keyCodes[keyName] != nil
            && Self.isFunctionKey(keyName)
        guard parts.count >= 2 || bareFunctionKey else { return nil }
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
        guard let keyCode = keyCodes[keyName] else { return nil }
        return DSHHotKey(keyCode: keyCode, ctrl: ctrl, alt: alt, shift: shift, meta: meta)
    }

    private static func isFunctionKey(_ name: String) -> Bool {
        guard name.count >= 2, name.first == "f", let number = Int(name.dropFirst()) else {
            return false
        }
        return (1...24).contains(number)
    }

    private static let keyCodes: [String: UInt16] = [
        "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7,
        "c": 8, "v": 9, "b": 11, "q": 12, "w": 13, "e": 14, "r": 15, "y": 16,
        "t": 17, "1": 18, "2": 19, "3": 20, "4": 21, "6": 22, "5": 23, "=": 24,
        "9": 25, "7": 26, "-": 27, "8": 28, "0": 29, "]": 30, "o": 31, "u": 32,
        "[": 33, "i": 34, "p": 35, "return": 36, "enter": 36, "l": 37, "j": 38,
        "'": 39, "k": 40, ";": 41, "\\": 42, ",": 43, "/": 44, "n": 45, "m": 46,
        ".": 47, "tab": 48, "space": 49, "`": 50, "backspace": 51,
        // macOS has no separate forward-delete code: 117 is Forward Delete.
        "delete": 117, "forwarddelete": 117,
        "escape": 53, "esc": 53, "f1": 122, "f2": 120, "f3": 99, "f4": 118,
        "f5": 96, "f6": 97, "f7": 98, "f8": 100, "f9": 101, "f10": 109,
        "f11": 103, "f12": 111, "f13": 105, "f14": 107, "f15": 113,
        "f16": 106, "f17": 64, "f18": 79, "f19": 80, "f20": 90,
        // macOS keyboards stop at F20. A PC keyboard's F21–F24 report the same
        // physical key codes as the Mac F14–F17 keys, so these aliases match what
        // the OS actually delivers instead of inventing unusable key codes.
        // codes so a configured F21–F24 still parses on external keyboards.
        "f21": 107, "f22": 113, "f23": 106, "f24": 64,
        "home": 115, "pageup": 116, "insert": 114,
        "end": 119, "pagedown": 121, "left": 123, "arrowleft": 123,
        "right": 124, "arrowright": 124, "down": 125, "arrowdown": 125,
        "up": 126, "arrowup": 126,
        "numpad0": 82, "numpad1": 83, "numpad2": 84, "numpad3": 85,
        "numpad4": 86, "numpad5": 87, "numpad6": 88, "numpad7": 89,
        "numpad8": 91, "numpad9": 92, "numpadclear": 71, "numpaddecimal": 65,
        "numpadmultiply": 67, "numpadadd": 69, "numpaddivide": 75,
        "numpadenter": 76, "numpadsubtract": 78,
    ]
}
