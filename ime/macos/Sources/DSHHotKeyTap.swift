import ApplicationServices
import CoreGraphics
import Foundation

/// The global hotkey and preview-key tap.
///
/// InputMethodKit only delivers keys while the DSH input method is active. The
/// tap is the macOS counterpart of the Windows low-level hook: it consumes the
/// configured chord in every application and the Enter/Escape pair while a
/// preview is waiting. It needs Accessibility and Input Monitoring, and without
/// those grants the IMK
/// controller keeps its own fallback path.
final class DSHHotKeyTap {
    private weak var runtime: DSHRuntime?
    private var tap: CFMachPort?
    private var source: CFRunLoopSource?
    private var hotKeyDown = false
    private(set) var installed = false

    init(runtime: DSHRuntime) {
        self.runtime = runtime
    }

    /// Install the tap when Accessibility is available.
    @discardableResult
    func install() -> Bool {
        if installed { return true }
        guard AXIsProcessTrusted(), CGPreflightListenEventAccess() else { return false }
        let mask: CGEventMask = (1 << CGEventType.keyDown.rawValue)
            | (1 << CGEventType.keyUp.rawValue)
            | (1 << CGEventType.flagsChanged.rawValue)
        let callback: CGEventTapCallBack = { _, type, event, refcon in
            guard let refcon = refcon else { return Unmanaged.passUnretained(event) }
            let tap = Unmanaged<DSHHotKeyTap>.fromOpaque(refcon).takeUnretainedValue()
            return tap.handle(type: type, event: event)
        }
        guard let tap = CGEvent.tapCreate(
            tap: .cgSessionEventTap,
            place: .headInsertEventTap,
            options: .defaultTap,
            eventsOfInterest: mask,
            callback: callback,
            userInfo: Unmanaged.passUnretained(self).toOpaque()
        ) else {
            return false
        }
        guard let source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, tap, 0) else {
            CGEvent.tapEnable(tap: tap, enable: false)
            return false
        }
        self.tap = tap
        self.source = source
        CFRunLoopAddSource(CFRunLoopGetMain(), source, .commonModes)
        CGEvent.tapEnable(tap: tap, enable: true)
        installed = true
        return true
    }

    func uninstall() {
        if let tap = tap {
            CGEvent.tapEnable(tap: tap, enable: false)
        }
        if let source = source {
            CFRunLoopRemoveSource(CFRunLoopGetMain(), source, .commonModes)
        }
        tap = nil
        source = nil
        installed = false
        hotKeyDown = false
    }

    private func handle(type: CGEventType, event: CGEvent) -> Unmanaged<CGEvent>? {
        switch type {
        case .tapDisabledByTimeout, .tapDisabledByUserInput:
            if let tap = tap { CGEvent.tapEnable(tap: tap, enable: true) }
            return Unmanaged.passUnretained(event)
        default:
            break
        }
        guard let runtime = runtime else { return Unmanaged.passUnretained(event) }
        let keyCode = UInt16(event.getIntegerValueField(.keyboardEventKeycode))
        let flags = event.flags
        let repeatEvent = event.getIntegerValueField(.keyboardEventAutorepeat) != 0

        if type == .flagsChanged {
            if hotKeyDown && !runtime.hotKey.modifiersMatch(flags) {
                hotKeyDown = false
                _ = runtime.sendTrigger("release")
            }
            return Unmanaged.passUnretained(event)
        }

        if runtime.state == "preview" && (keyCode == 36 || keyCode == 76 || keyCode == 53) {
            if type == .keyDown && !repeatEvent {
                _ = runtime.sendTrigger(keyCode == 53 ? "cancel" : "confirm")
            }
            return nil
        }

        if keyCode == runtime.hotKey.keyCode && runtime.hotKey.modifiersMatch(flags) {
            if type == .keyDown {
                if !repeatEvent && !hotKeyDown {
                    hotKeyDown = true
                    _ = runtime.sendTrigger("press")
                }
                return nil
            }
            if type == .keyUp {
                if hotKeyDown {
                    hotKeyDown = false
                    _ = runtime.sendTrigger("release")
                }
                return nil
            }
        }
        if type == .keyUp && hotKeyDown && keyCode == runtime.hotKey.keyCode {
            hotKeyDown = false
            _ = runtime.sendTrigger("release")
            return nil
        }
        return Unmanaged.passUnretained(event)
    }
}
