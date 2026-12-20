import AppKit
import InputMethodKit

/// The IMK input controller for the DSH dictation input method.
///
/// It consumes only its configured hotkey (and Enter/Escape while a preview is
/// pending); every other key goes back through `super.handle`, leaving normal
/// typing to the client application. Voice and remote events arrive out of band
/// from the Node helper and are rendered into the active client.
@objc(DSHSpeechInputController)
final class DSHMacInputController: IMKInputController {
    private var markedActive = false
    private var alertVisible = false
    private var hotKeyHeld = false
    private var releaseWatchTimer: Timer?

    deinit {
        releaseWatchTimer?.invalidate()
    }

    override func activateServer(_ sender: Any!) {
        super.activateServer(sender)
        DSHRuntime.shared.setActiveController(self)
        if DSHRuntime.shared.pendingPreview != nil {
            showPreview(DSHRuntime.shared.pendingPreview ?? "")
        } else {
            showState(DSHRuntime.shared.state)
        }
    }

    override func deactivateServer(_ sender: Any!) {
        stopReleaseWatch()
        if hotKeyHeld {
            _ = DSHRuntime.shared.sendTrigger("release")
            hotKeyHeld = false
        }
        if markedActive {
            client().setMarkedText("", selectionRange: NSRange(location: 0, length: 0), replacementRange: NSRange(location: NSNotFound, length: 0))
            markedActive = false
        }
        DSHRuntime.shared.clearActiveController(self)
        super.deactivateServer(sender)
    }

    override func handle(_ event: NSEvent!, client sender: Any!) -> Bool {
        guard let event = event else { return false }
        let runtime = DSHRuntime.shared
        switch event.type {
        case .keyDown:
            if runtime.state == "preview" {
                if event.keyCode == 36 || event.keyCode == 76 {
                    _ = runtime.sendTrigger("confirm")
                    return true
                }
                if event.keyCode == 53 {
                    _ = runtime.sendTrigger("cancel")
                    return true
                }
            }
            if runtime.hotKey.matches(event) {
                if !event.isARepeat {
                    if runtime.state == "recording" {
                        stopReleaseWatch()
                        hotKeyHeld = false
                        _ = runtime.sendTrigger(runtime.triggerMode == "hold" ? "release" : "press")
                    } else if runtime.state == "idle" {
                        if runtime.sendTrigger("press") {
                            hotKeyHeld = runtime.triggerMode == "hold"
                            if hotKeyHeld { startReleaseWatch() }
                        } else {
                            NSSound.beep()
                        }
                    }
                }
                return true
            }
        case .keyUp:
            if runtime.triggerMode == "hold" && (hotKeyHeld || runtime.hotKey.matches(event)) {
                stopReleaseWatch()
                _ = runtime.sendTrigger("release")
                hotKeyHeld = false
                return true
            }
        case .flagsChanged:
            // The release can arrive as a modifier release when the user lets
            // go of Ctrl before Space; end the hold recording then.
            if runtime.triggerMode == "hold" && hotKeyHeld && !runtime.hotKey.modifiersHeld(in: event) {
                stopReleaseWatch()
                _ = runtime.sendTrigger("release")
                hotKeyHeld = false
            }
        default:
            break
        }
        return super.handle(event, client: sender)
    }

    /// InputMethodKit only delivers keyDown and mouse events to the input
    /// controller, so the IMK fallback (used when the global event tap has no
    /// Input Monitoring grant) never receives keyUp/flagsChanged. Poll the
    /// current modifier state while a modifier chord is held and send the
    /// release once the user lets go. No-modifier chords and early second
    /// presses are handled by the keyDown branch above.
    private func startReleaseWatch() {
        stopReleaseWatch()
        guard DSHRuntime.shared.hotKey.hasModifier else { return }
        let timer = Timer(timeInterval: 0.05, repeats: true) { [weak self] _ in
            guard let self = self else { return }
            let runtime = DSHRuntime.shared
            guard self.hotKeyHeld else {
                self.stopReleaseWatch()
                return
            }
            if !runtime.hotKey.modifiersHeld(in: NSEvent.modifierFlags) {
                self.hotKeyHeld = false
                self.stopReleaseWatch()
                _ = runtime.sendTrigger("release")
            }
        }
        RunLoop.main.add(timer, forMode: .common)
        releaseWatchTimer = timer
    }

    private func stopReleaseWatch() {
        releaseWatchTimer?.invalidate()
        releaseWatchTimer = nil
    }

    override func menu() -> NSMenu! {
        let menu = NSMenu(title: "DSH 语音输入")
        menu.autoenablesItems = false
        let runtime = DSHRuntime.shared
        let status = NSMenuItem(title: "状态：\(stateLabel(runtime.state))", action: nil, keyEquivalent: "")
        status.isEnabled = false
        menu.addItem(status)
        if let error = runtime.lastError, !error.isEmpty {
            let detail = NSMenuItem(title: "最近错误：\(error)", action: nil, keyEquivalent: "")
            detail.isEnabled = false
            menu.addItem(detail)
        }
        menu.addItem(.separator())
        menu.addItem(menuItem("打开语音输入设置…", action: #selector(openSettings(_:))))
        menu.addItem(runtime.buildPermissionMenu())
        return menu
    }

    func showState(_ state: String) {
        guard !DSHRuntime.shared.globalUIReady else { return }
        switch state {
        case "recording":
            setMarked("● 录音中… 松开结束")
        case "transcribing":
            setMarked("… 识别中")
        case "preparing", "loading":
            setMarked("… 准备中")
        case "preview":
            break
        case "idle":
            setMarked(nil)
        default:
            break
        }
    }

    func showPreview(_ text: String) {
        guard !DSHRuntime.shared.globalUIReady else { return }
        setMarked(text)
    }

    func commit(_ text: String) {
        setMarked(nil)
        client().insertText(text, replacementRange: NSRange(location: NSNotFound, length: 0))
    }

    /// Screen-space caret/line rectangle supplied by the active IMK client.
    /// Used by the HUD when Accessibility does not expose a usable caret for
    /// the focused application.
    func caretRect() -> CGRect? {
        guard let textClient = client() else { return nil }
        // Chromium's firstRectForCharacterRange fast path only returns the
        // current caret when the requested range matches the selected range;
        // {0,0} is the document start and often yields zero/wrong rectangles.
        let selection = textClient.selectedRange()
        if selection.location != NSNotFound,
           selection.location >= 0, selection.location < 1_000_000,
           selection.length >= 0, selection.length < 1_000_000 {
            let end = selection.location + selection.length
            var actual = NSRange(location: 0, length: 0)
            let rect = textClient.firstRect(
                forCharacterRange: NSRange(location: end, length: 0),
                actualRange: &actual
            )
            if let rect = Self.normalizedCaretRect(rect) { return rect }
        }

        // Apple documents index 0 as the current selection when there is no
        // inline session. Chromium (Chrome/Electron/WeChat) implements this
        // for candidate-window placement even when AXBoundsForRange returns a
        // zero rectangle for contenteditable fields.
        var lineRect = NSRect.zero
        _ = textClient.attributes(forCharacterIndex: 0, lineHeightRectangle: &lineRect)
        if let rect = Self.normalizedCaretRect(lineRect) { return rect }

        var actual = NSRange(location: 0, length: 0)
        let fallback = textClient.firstRect(
            forCharacterRange: NSRange(location: 0, length: 0),
            actualRange: &actual
        )
        return Self.normalizedCaretRect(fallback)
    }

    private static func normalizedCaretRect(_ rect: NSRect) -> CGRect? {
        guard rect.origin.x.isFinite, rect.origin.y.isFinite,
              rect.width.isFinite, rect.height.isFinite else {
            return nil
        }
        let height = abs(rect.height)
        let width = abs(rect.width)
        guard height >= 4, height <= 300, width <= 600 else { return nil }
        let minX = min(rect.origin.x, rect.origin.x + rect.width)
        let minY = min(rect.origin.y, rect.origin.y + rect.height)
        return CGRect(x: minX, y: minY, width: max(1, width), height: height)
    }

    func showError(_ message: String) {
        setMarked(nil)
        guard !alertVisible else { return }
        alertVisible = true
        let alert = NSAlert()
        alert.messageText = "DSH 语音输入"
        alert.informativeText = message
        alert.alertStyle = .warning
        alert.addButton(withTitle: "好")
        NSApp.activate(ignoringOtherApps: true)
        alert.runModal()
        alertVisible = false
    }

    private func setMarked(_ text: String?) {
        if let text = text, !text.isEmpty {
            client().setMarkedText(
                text,
                selectionRange: NSRange(location: text.utf16.count, length: 0),
                replacementRange: NSRange(location: NSNotFound, length: 0)
            )
            markedActive = true
        } else if markedActive {
            client().setMarkedText(
                "",
                selectionRange: NSRange(location: 0, length: 0),
                replacementRange: NSRange(location: NSNotFound, length: 0)
            )
            markedActive = false
        }
    }

    private func stateLabel(_ state: String) -> String {
        switch state {
        case "recording": return "录音中"
        case "transcribing": return "识别中"
        case "preview": return "等待确认"
        case "preparing", "loading": return "准备中"
        default: return "空闲"
        }
    }

    private func menuItem(_ title: String, action: Selector) -> NSMenuItem {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: "")
        item.target = self
        return item
    }

    @objc private func openSettings(_ sender: Any?) {
        DSHRuntime.shared.openSettings()
    }

}
