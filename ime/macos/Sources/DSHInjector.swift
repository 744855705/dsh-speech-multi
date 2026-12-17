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
