import AppKit

/// The menu-bar presence of the input method.
///
/// It mirrors the Windows tray and the Linux overlay tray: current state in the
/// tooltip, state-sensitive cancellation and confirmation, and the common menu
/// actions. The panel is driven by the same runtime as the floating microphone.
final class DSHStatusBar: NSObject, NSMenuDelegate {
    private let runtime: DSHRuntime
    private let item: NSStatusItem

    init(runtime: DSHRuntime) {
        self.runtime = runtime
        self.item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        super.init()
        let menu = NSMenu(title: "DSH 语音输入")
        menu.delegate = self
        menu.autoenablesItems = false
        item.menu = menu
        update()
    }

    func update() {
        let state = runtime.state
        let preview = runtime.pendingPreview
        let symbol: String
        var label = "DSH 语音输入法"
        switch state {
        case "recording":
            symbol = "record.circle.fill"
            label += " — 录音中"
        case "transcribing":
            symbol = "hourglass"
            label += " — 识别中"
        case "preparing", "loading":
            symbol = "hourglass"
            label += " — 准备中"
        case "preview":
            symbol = "checkmark.circle.fill"
            label += " — 预览"
        default:
            symbol = "mic.fill"
        }
        if let button = item.button {
            let image = NSImage(systemSymbolName: symbol, accessibilityDescription: label)
                ?? NSImage(systemSymbolName: "mic.fill", accessibilityDescription: label)
            image?.isTemplate = true
            button.image = image
            let warnings = runtime.permissionWarnings()
            if !warnings.isEmpty {
                label += "（\(warnings.joined(separator: "；"))）"
            }
            if let preview = preview, !preview.isEmpty {
                button.toolTip = "\(label)：\(preview.prefix(40))"
            } else {
                button.toolTip = label
            }
        }
    }

    func menuNeedsUpdate(_ menu: NSMenu) {
        menu.removeAllItems()
        let state = runtime.state
        let status = NSMenuItem(title: "状态：\(runtime.stateLabel)", action: nil, keyEquivalent: "")
        status.isEnabled = false
        menu.addItem(status)
        if let error = runtime.lastError, !error.isEmpty {
            let detail = NSMenuItem(title: "最近错误：\(error)", action: nil, keyEquivalent: "")
            detail.isEnabled = false
            menu.addItem(detail)
        }
        for warning in runtime.permissionWarnings() {
            let item = NSMenuItem(title: "提示：\(warning)", action: nil, keyEquivalent: "")
            item.isEnabled = false
            menu.addItem(item)
        }
        menu.addItem(.separator())
        if state == "recording" {
            menu.addItem(runtime.menuItem("取消录音", #selector(DSHRuntime.cancelCurrent)))
        }
        if state == "preview" {
            menu.addItem(runtime.menuItem("确认上屏", #selector(DSHRuntime.confirmCurrent)))
            menu.addItem(runtime.menuItem("取消预览", #selector(DSHRuntime.cancelCurrent)))
        }
        if state == "recording" || state == "preview" {
            menu.addItem(.separator())
        }
        menu.addItem(runtime.menuItem("设置…", #selector(DSHRuntime.openSettingsFromMenu)))
        menu.addItem(runtime.menuItem(
            runtime.floatingMicVisible ? "隐藏麦克风悬浮窗" : "显示麦克风悬浮窗",
            #selector(DSHRuntime.toggleFloatingMicVisibility)
        ))
        menu.addItem(runtime.menuItem("打开配置目录", #selector(DSHRuntime.openConfigDirectoryFromMenu)))
        menu.addItem(runtime.buildPermissionMenu())
        menu.addItem(.separator())
        menu.addItem(runtime.menuItem("退出", #selector(DSHRuntime.quitFromMenu)))
    }

    func close() {
        item.menu = nil
        NSStatusBar.system.removeStatusItem(item)
    }
}
