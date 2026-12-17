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
        if hotKeyHeld {
            _ = DSHRuntime.shared.sendTrigger("release")
            hotKeyHeld = false
        }
        if markedActive {
            setMarkedText("", selectionRange: NSRange(location: 0, length: 0), replacementRange: NSRange(location: NSNotFound, length: 0))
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
                    if !runtime.sendTrigger("press") { NSSound.beep() }
                    else { hotKeyHeld = true }
                }
                return true
            }
        case .keyUp:
            if hotKeyHeld || runtime.hotKey.matches(event) {
                _ = runtime.sendTrigger("release")
                hotKeyHeld = false
                return true
            }
        case .flagsChanged:
            // The release can arrive as a modifier release when the user lets
            // go of Ctrl before Space; end the hold/toggle recording then.
            if hotKeyHeld && !runtime.hotKey.modifiersHeld(in: event) {
                _ = runtime.sendTrigger("release")
                hotKeyHeld = false
            }
        default:
            break
        }
        return super.handle(event, client: sender)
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
        menu.addItem(menuItem("辅助功能权限…", action: #selector(promptAccessibility(_:))))
        menu.addItem(menuItem("输入监控设置…", action: #selector(openInputMonitoring(_:))))
        menu.addItem(menuItem("麦克风设置…", action: #selector(openMicrophone(_:))))
        return menu
    }

    func showState(_ state: String) {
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
        setMarked(text)
    }

    func commit(_ text: String) {
        setMarked(nil)
        insertText(text, replacementRange: NSRange(location: NSNotFound, length: 0))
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
            setMarkedText(
                text,
                selectionRange: NSRange(location: text.utf16.count, length: 0),
                replacementRange: NSRange(location: NSNotFound, length: 0)
            )
            markedActive = true
        } else if markedActive {
            setMarkedText(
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

    @objc private func promptAccessibility(_ sender: Any?) {
        DSHRuntime.shared.promptAccessibility()
    }

    @objc private func openInputMonitoring(_ sender: Any?) {
        DSHRuntime.shared.openInputMonitoringSettings()
    }

    @objc private func openMicrophone(_ sender: Any?) {
        DSHRuntime.shared.openMicrophoneSettings()
    }
}
