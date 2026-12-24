import AppKit

/// The menu-bar presence of the input method.
///
/// It mirrors the Windows tray and the Linux overlay tray: the icon and tooltip
/// follow the runtime state, and the menu itself is built by
/// `DSHRuntime.buildUnifiedMenu` so all three surfaces show the same items.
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
        case "disconnected":
            symbol = "mic.slash"
            label += " — 未连接"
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
        runtime.buildUnifiedMenu(into: menu)
    }

    func close() {
        item.menu = nil
        NSStatusBar.system.removeStatusItem(item)
    }
}
