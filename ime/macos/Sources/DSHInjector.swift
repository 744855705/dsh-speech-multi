import AppKit
import ApplicationServices
import CoreGraphics
import Foundation
import Darwin

/// Native bridge used by the Node remote-action backend.
///
/// The remote buttons are not typing through the IMK controller: a remote
/// shortcut has to work immediately in the focused application whether or not
/// an IMK client is currently active. CGEvent posting needs Accessibility, so
/// this helper reports that permission to the settings page instead of
/// silently doing nothing.
enum DSHInjector {
    static func printAccess() -> Int32 {
        let trusted = AXIsProcessTrusted()
        let object: [String: Any] = trusted
            ? ["state": "ready"]
            : [
                "state": "needs",
                "detail": "macOS has not granted Accessibility to DSH Speech IME",
                "steps": [[
                    "label": "Grant Accessibility to DSH Speech IME in System Settings → Privacy & Security → Accessibility, then restart the input method.",
                ]],
            ]
        if let data = try? JSONSerialization.data(withJSONObject: object),
           let line = String(data: data, encoding: .utf8) {
            print(line)
        }
        return 0
    }

    static func injectKey(keyCode: UInt16, flags: UInt64) -> Int32 {
        guard AXIsProcessTrusted() else {
            fail("Accessibility permission is required to inject shortcuts")
            return 1
        }
        let eventFlags = CGEventFlags(rawValue: flags)
        guard let source = CGEventSource(stateID: .combinedSessionState) else {
            fail("could not create a keyboard event source")
            return 1
        }
        if let down = CGEvent(keyboardEventSource: source, virtualKey: CGKeyCode(keyCode), keyDown: true) {
            down.flags = eventFlags
            down.post(tap: .cghidEventTap)
        } else {
            fail("could not create the key-down event")
            return 1
        }
        usleep(10_000)
        if let up = CGEvent(keyboardEventSource: source, virtualKey: CGKeyCode(keyCode), keyDown: false) {
            up.flags = eventFlags
            up.post(tap: .cghidEventTap)
        } else {
            fail("could not create the key-up event")
            return 1
        }
        print("{\"done\":true}")
        return 0
    }

    /// Type text into the frontmost application as Unicode keyboard events.
    ///
    /// This is the macOS counterpart of SendInput on Windows: it is the fallback
    /// when the DSH input method is not the active input source and therefore has
    /// no IMK client to commit through.
    static func injectText(_ text: String, completion: ((Bool) -> Void)? = nil) -> Bool {
        guard AXIsProcessTrusted() else {
            fail("Accessibility permission is required to inject text")
            return false
        }
        guard !text.isEmpty else { return true }
        // A CGEventTap callback and every IMK path run on the main thread;
        // the pacing `usleep` between chunks must never block them.
        if Thread.isMainThread {
            injectionQueue.async {
                let succeeded = performInjection(text)
                if !succeeded {
                    fail("could not create the Unicode text events")
                }
                if let completion = completion {
                    DispatchQueue.main.async { completion(succeeded) }
                }
            }
            return true
        }
        let succeeded = performInjection(text)
        completion?(succeeded)
        return succeeded
    }

    /// Synchronous variant for the `--inject-text` CLI, where the process exits
    /// right after the call and an enqueued injection would be lost.
    static func injectTextSynchronously(_ text: String) -> Bool {
        guard AXIsProcessTrusted() else {
            fail("Accessibility permission is required to inject text")
            return false
        }
        guard !text.isEmpty else { return true }
        return performInjection(text)
    }

    private static let injectionQueue = DispatchQueue(
        label: "io.github.inputmethod.dshspeechime.inject-text",
        qos: .userInitiated
    )

    private static func performInjection(_ text: String) -> Bool {
        guard let source = CGEventSource(stateID: .combinedSessionState) else {
            fail("could not create a keyboard event source")
            return false
        }
        var chunk: [UniChar] = []
        var succeeded = true

        func flush() {
            if chunk.isEmpty || !succeeded { return }
            chunk.withUnsafeBufferPointer { buffer in
                guard let base = buffer.baseAddress else { return }
                guard let down = CGEvent(keyboardEventSource: source, virtualKey: 0, keyDown: true),
                      let up = CGEvent(keyboardEventSource: source, virtualKey: 0, keyDown: false) else {
                    succeeded = false
                    return
                }
                down.flags = []
                up.flags = []
                down.keyboardSetUnicodeString(stringLength: buffer.count, unicodeString: base)
                up.keyboardSetUnicodeString(stringLength: buffer.count, unicodeString: base)
                down.post(tap: .cghidEventTap)
                up.post(tap: .cghidEventTap)
            }
            chunk.removeAll(keepingCapacity: true)
            if succeeded { usleep(1_000) }
        }

        // A newline is keyboard Return (virtual key 36), not a Unicode control
        // character: terminals and text views ignore the latter.
        func typeReturn() {
            guard let down = CGEvent(keyboardEventSource: source, virtualKey: 36, keyDown: true),
                  let up = CGEvent(keyboardEventSource: source, virtualKey: 36, keyDown: false) else {
                succeeded = false
                return
            }
            down.flags = []
            up.flags = []
            down.post(tap: .cghidEventTap)
            up.post(tap: .cghidEventTap)
            if succeeded { usleep(1_000) }
        }

        let characters = Array(text)
        var index = 0
        while index < characters.count {
            let character = characters[index]
            index += 1
            if character == "\r" {
                if index < characters.count, characters[index] == "\n" { index += 1 }
                flush()
                typeReturn()
                continue
            }
            if character == "\n" {
                flush()
                typeReturn()
                continue
            }
            let units = Array(String(character).utf16)
            if !chunk.isEmpty && chunk.count + units.count > 20 { flush() }
            chunk.append(contentsOf: units)
        }
        flush()
        if !succeeded {
            fail("could not create the Unicode text events")
            return false
        }
        return true
    }

    static func injectMedia(_ name: String) -> Int32 {
        guard AXIsProcessTrusted() else {
            fail("Accessibility permission is required to inject media keys")
            return 1
        }
        let keyType: Int32
        switch name {
        case "AudioVolumeUp": keyType = 0
        case "AudioVolumeDown": keyType = 1
        case "AudioVolumeMute": keyType = 7
        case "MediaPlayPause": keyType = 16
        case "MediaTrackNext": keyType = 17
        case "MediaTrackPrevious": keyType = 18
        // ev_keymap.h has no NX_KEYTYPE_STOP; keyType 16 is the shared
        // play/pause system key that macOS also routes to "stop" for media.
        case "MediaStop": keyType = 16
        default:
            fail("unsupported macOS media key: \(name)")
            return 1
        }
        postSystemKey(keyType: keyType, down: true)
        usleep(10_000)
        postSystemKey(keyType: keyType, down: false)
        print("{\"done\":true}")
        return 0
    }

    private static func postSystemKey(keyType: Int32, down: Bool) {
        let phase: Int32 = down ? 0x0A00 : 0x0B00
        let data1 = Int((keyType << 16) | phase)
        if let event = NSEvent.otherEvent(
            with: .systemDefined,
            location: NSPoint(x: 0, y: 0),
            modifierFlags: [],
            timestamp: ProcessInfo.processInfo.systemUptime,
            windowNumber: 0,
            context: nil,
            subtype: 8,
            data1: data1,
            data2: -1
        ) {
            event.cgEvent?.post(tap: .cghidEventTap)
        }
    }

    private static func fail(_ message: String) {
        FileHandle.standardError.write(Data((message + "\n").utf8))
    }
}
