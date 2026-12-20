import AppKit
import ApplicationServices
import AVFoundation
import CoreBluetooth
import Foundation

/// Process-wide state for the InputMethodKit server and its native UI.
///
/// The IMK executable owns the Node helper process, the control-socket clients,
/// the menu-bar item, the floating microphone, the HUD, the global hotkey tap and
/// the currently active IMK controller. There is one instance because the system
/// owns the input-method process; this code adds no instance lock.
final class DSHRuntime: NSObject {
    static let shared = DSHRuntime()

    private var helperProcess: Process?
    private var helperLog: FileHandle?
    private var client: DSHControlClient?
    private var writer: DSHControlClient?
    private var watchdog: DispatchSourceTimer?
    private var retryIndex = 0
    private var nextHelperAttempt = Date.distantPast
    private var healthySince: Date?
    private var stopping = true
    private weak var activeController: DSHMacInputController?

    private var statusBar: DSHStatusBar?
    private var floatingMic: DSHFloatingMic?
    private var hud: DSHHud?
    private var hotKeyTap: DSHHotKeyTap?
    private var bluetoothProbe: CBCentralManager?

    private let stateLock = NSLock()
    private var stateValue = "idle"
    private var pendingPreviewValue: String?
    private var lastErrorValue: String?
    private var hotKeyValue = DSHHotKey.fallback
    private var floatingMicSizeValue = 30
    private var triggerModeValue = "hold"
    private var accessibilityPromptedThisLaunch = false

    private let fileManager = FileManager.default

    private override init() {
        super.init()
    }

    var state: String {
        stateLock.lock()
        defer { stateLock.unlock() }
        return stateValue
    }

    var pendingPreview: String? {
        stateLock.lock()
        defer { stateLock.unlock() }
        return pendingPreviewValue
    }

    var lastError: String? {
        stateLock.lock()
        defer { stateLock.unlock() }
        return lastErrorValue
    }

    var hotKey: DSHHotKey {
        stateLock.lock()
        defer { stateLock.unlock() }
        return hotKeyValue
    }

    var triggerMode: String {
        stateLock.lock()
        defer { stateLock.unlock() }
        return triggerModeValue
    }

    var floatingMicVisible: Bool {
        floatingMic?.isVisible ?? false
    }

    var globalUIReady: Bool {
        hotKeyTap?.installed ?? false
    }

    var stateLabel: String {
        switch state {
        case "recording": return "录音中"
        case "transcribing": return "识别中"
        case "preview": return "等待确认"
        case "preparing", "loading": return "准备中"
        default: return "空闲"
        }
    }

    private var appSupportDirectory: URL {
        if let override = ProcessInfo.processInfo.environment["DSH_SPEECH_IME_APP_SUPPORT"]?.trimmingCharacters(in: .whitespacesAndNewlines),
           !override.isEmpty {
            return URL(fileURLWithPath: override, isDirectory: true)
        }
        let base = fileManager.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent("Library/Application Support")
        return base.appendingPathComponent("dsh-speech-ime", isDirectory: true)
    }

    private var socketPath: String {
        if let override = ProcessInfo.processInfo.environment["DSH_SPEECH_IME_SOCKET"]?.trimmingCharacters(in: .whitespacesAndNewlines),
           !override.isEmpty {
            return override
        }
        return appSupportDirectory.appendingPathComponent("control.sock").path
    }

    private var appDirectory: URL? {
        if let override = ProcessInfo.processInfo.environment["DSH_SPEECH_IME_RESOURCES"]?.trimmingCharacters(in: .whitespacesAndNewlines),
           !override.isEmpty {
            return URL(fileURLWithPath: override, isDirectory: true)
        }
        return Bundle.main.resourceURL?.appendingPathComponent("app", isDirectory: true)
    }

    private func nodeExecutable(in app: URL) -> URL? {
        #if arch(arm64)
        let preferred = "node-arm64"
        #else
        let preferred = "node-x64"
        #endif
        let candidates = [
            app.appendingPathComponent(preferred),
            app.appendingPathComponent("node"),
        ]
        return candidates.first { fileManager.isExecutableFile(atPath: $0.path) }
    }

    private var helperEntry: URL? {
        appDirectory?.appendingPathComponent("lib/ime/helper/entry.js")
    }

    /// Start the native UI and the shared helper connection. Called once from the
    /// IMK entry point on the main thread.
    func startServer() {
        stopping = false
        do {
            try fileManager.createDirectory(
                at: appSupportDirectory,
                withIntermediateDirectories: true,
                attributes: [.posixPermissions: 0o700]
            )
        } catch {
            NSLog("DSH Speech IME: cannot create %@: %@", appSupportDirectory.path, error.localizedDescription)
        }
        statusBar = DSHStatusBar(runtime: self)
        floatingMic = DSHFloatingMic(runtime: self, size: floatingMicSizeValue)
        hud = DSHHud()
        hotKeyTap = DSHHotKeyTap(runtime: self)
        _ = hotKeyTap?.install()
        refreshUI()
        if !tryConnect() {
            startHelperIfNeeded(force: true)
        }
        let timer = DispatchSource.makeTimerSource(queue: .main)
        timer.schedule(deadline: .now() + 1.0, repeating: 1.0)
        timer.setEventHandler { [weak self] in
            self?.watchdogTick()
        }
        timer.resume()
        watchdog = timer
        // TCC lists an app in each privacy pane only after it asks. Check the
        // actual grant on every launch (the old "prompted" flags could hide a
        // missing Input Monitoring grant forever); the permission menu can
        // ask again explicitly.
        if ProcessInfo.processInfo.environment["DSH_SPEECH_IME_SKIP_PERMISSION_PROMPTS"] != "1" {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.8) { [weak self] in
                self?.requestPermissionsIfNeeded()
            }
        }
    }

    /// Stop the helper and the native UI when the IMK server exits.
    func stop() {
        stopping = true
        watchdog?.cancel()
        watchdog = nil
        hotKeyTap?.uninstall()
        hotKeyTap = nil
        client?.close()
        client = nil
        writer?.close()
        writer = nil
        if let process = helperProcess, process.isRunning {
            process.terminate()
        }
        helperProcess = nil
        helperLog?.closeFile()
        helperLog = nil
        hud?.stop()
        hud = nil
        floatingMic?.close()
        floatingMic = nil
        statusBar?.close()
        statusBar = nil
    }

    func setActiveController(_ controller: DSHMacInputController) {
        activeController = controller
        refreshUI()
    }

    func clearActiveController(_ controller: DSHMacInputController) {
        if activeController === controller {
            activeController = nil
            refreshUI()
        }
    }

    /// Caret rectangle supplied by the active IMK client, if any.
    func activeControllerCaretRect() -> CGRect? {
        guard Thread.isMainThread else { return nil }
        return activeController?.caretRect()
    }

    @discardableResult
    func sendTrigger(_ action: String) -> Bool {
        if stopping { return false }
        let message: [String: Any] = ["type": "trigger", "action": action]
        if writer?.send(message) == true { return true }
        return client?.send(message) == true
    }

    @discardableResult
    func sendControl(_ message: [String: Any]) -> Bool {
        if stopping { return false }
        if writer?.send(message) == true { return true }
        return client?.send(message) == true
    }

    func openSettings() {
        guard let app = appDirectory, let node = nodeExecutable(in: app), let entry = helperEntry else {
            NSLog("DSH Speech IME: helper resources are missing; cannot open settings")
            return
        }
        let process = Process()
        process.executableURL = node
        process.arguments = [entry.path, "settings-web"]
        process.environment = helperEnvironment()
        DispatchQueue.global(qos: .utility).async {
            do {
                try process.run()
            } catch {
                NSLog("DSH Speech IME: could not launch settings: %@", error.localizedDescription)
            }
        }
    }

    func openConfigDirectory() {
        try? fileManager.createDirectory(at: appSupportDirectory, withIntermediateDirectories: true)
        NSWorkspace.shared.open(appSupportDirectory)
    }

    func promptAccessibility() {
        let options = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
        _ = AXIsProcessTrustedWithOptions(options)
    }

    /// Request the permissions used by local dictation. Every launch checks
    /// the real grant state; `force` is used by the permission menu when the
    /// user explicitly asks again. Microphone is requested first so its TCC
    /// alert appears before the two event-access prompts.
    func requestPermissionsIfNeeded(force: Bool = false) {
        if !Thread.isMainThread {
            DispatchQueue.main.async { [weak self] in
                self?.requestPermissionsIfNeeded(force: force)
            }
            return
        }
        let microphone = AVCaptureDevice.authorizationStatus(for: .audio)
        if microphone == .notDetermined {
            AVCaptureDevice.requestAccess(for: .audio) { [weak self] _ in
                DispatchQueue.main.async { self?.requestEventPermissions(force: force) }
            }
            return
        }
        requestEventPermissions(force: force)
    }

    private func requestEventPermissions(force: Bool) {
        if !AXIsProcessTrusted() {
            // The launch check and the explicit permission action can both
            // reach this path; ask the system at most once per launch unless
            // the user explicitly requests it again from the menu.
            if force || !accessibilityPromptedThisLaunch {
                accessibilityPromptedThisLaunch = true
                promptAccessibility()
            }
        }
        if !CGPreflightListenEventAccess() {
            _ = CGRequestListenEventAccess()
        }
        if force {
            requestBluetoothPermission()
        }
        refreshUI()
    }

    /// Missing grants and system-shortcut conflicts worth surfacing in menus.
    func permissionWarnings() -> [String] {
        var warnings: [String] = []
        if !AXIsProcessTrusted() {
            warnings.append("缺少辅助功能权限")
        }
        if !CGPreflightListenEventAccess() {
            warnings.append("缺少输入监控权限")
        }
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .denied, .restricted:
            warnings.append("麦克风权限不可用")
        default:
            break
        }
        if let conflict = hotKey.systemShortcutConflict() {
            warnings.append("热键 \(hotKey.label) 被 macOS「\(conflict.name)」占用")
        }
        return warnings
    }

    /// Bluetooth is only used by the optional remote control. The app itself
    /// creates a central manager once so the permission is discoverable in
    /// System Settings and appears in the app's permission list.
    func requestBluetoothPermission() {
        if !Thread.isMainThread {
            DispatchQueue.main.async { [weak self] in
                self?.requestBluetoothPermission()
            }
            return
        }
        switch CBCentralManager.authorization {
        case .notDetermined:
            bluetoothProbe = CBCentralManager(
                delegate: nil,
                queue: .main,
                options: [CBCentralManagerOptionShowPowerAlertKey: false]
            )
        case .denied, .restricted:
            openBluetoothSettings()
        case .allowedAlways:
            break
        @unknown default:
            break
        }
    }

    func openAccessibilitySettings() {
        openSystemSettings("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
    }

    func openInputMonitoringSettings() {
        openSystemSettings("x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent")
    }

    func openMicrophoneSettings() {
        openSystemSettings("x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone")
    }

    func openBluetoothSettings() {
        openSystemSettings("x-apple.systempreferences:com.apple.preference.security?Privacy_Bluetooth")
    }

    func openKeyboardShortcutsSettings() {
        openSystemSettings("x-apple.systempreferences:com.apple.Keyboard-Settings.extension")
    }

    private func openSystemSettings(_ value: String) {
        if let url = URL(string: value) {
            NSWorkspace.shared.open(url)
        }
    }

    private func helperEnvironment() -> [String: String] {
        var environment = ProcessInfo.processInfo.environment
        environment["DSH_SPEECH_IME_SOCKET"] = socketPath
        let executable = Bundle.main.executablePath ?? CommandLine.arguments[0]
        environment["DSH_SPEECH_IME_RECORDER"] = executable
        environment["DSH_SPEECH_IME_RECORDER_KIND"] = "macos"
        environment["DSH_SPEECH_IME_MACOS_HELPER"] = executable
        return environment
    }

    private func watchdogTick() {
        if stopping { return }
        if !(hotKeyTap?.installed ?? false), AXIsProcessTrusted(), CGPreflightListenEventAccess() {
            _ = hotKeyTap?.install()
            if hotKeyTap?.installed == true { refreshUI() }
        }
        if let process = helperProcess, !process.isRunning {
            helperExited()
        }
        if client == nil || writer == nil {
            if !tryConnect() {
                startHelperIfNeeded()
            }
        }
        if client != nil {
            if healthySince == nil {
                healthySince = Date()
            } else if let since = healthySince, Date().timeIntervalSince(since) >= 15 {
                retryIndex = 0
                nextHelperAttempt = .distantPast
            }
        } else {
            healthySince = nil
        }
    }

    private func startHelperIfNeeded(force: Bool = false) {
        if stopping || client != nil { return }
        if let process = helperProcess, process.isRunning { return }
        if !force, Date() < nextHelperAttempt { return }
        guard let app = appDirectory, let node = nodeExecutable(in: app), let entry = helperEntry else {
            NSLog("DSH Speech IME: helper resources are missing in %@", appDirectory?.path ?? "(none)")
            scheduleRetry()
            return
        }
        let process = Process()
        process.executableURL = node
        process.arguments = [entry.path, "serve"]
        process.currentDirectoryURL = app
        process.environment = helperEnvironment()
        openLogFile()
        if let log = helperLog {
            process.standardOutput = log
            process.standardError = log
        }
        process.terminationHandler = { [weak self, weak process] _ in
            DispatchQueue.main.async {
                guard let self = self, let process = process, self.helperProcess === process else { return }
                self.helperExited()
            }
        }
        do {
            try process.run()
            helperProcess = process
            NSLog("DSH Speech IME: started helper %@ %@", node.path, entry.path)
        } catch {
            NSLog("DSH Speech IME: could not start helper: %@", error.localizedDescription)
            scheduleRetry()
        }
    }

    private func helperExited() {
        helperProcess = nil
        helperLog?.closeFile()
        helperLog = nil
        healthySince = nil
        if stopping { return }
        dropConnections()
        scheduleRetry()
    }

    private func scheduleRetry() {
        let delays: [TimeInterval] = [2, 4, 8, 15]
        let delay = delays[min(retryIndex, delays.count - 1)]
        if retryIndex < delays.count - 1 { retryIndex += 1 }
        nextHelperAttempt = Date(timeIntervalSinceNow: delay)
    }

    @discardableResult
    private func tryConnect() -> Bool {
        if client != nil && writer != nil { return true }
        if stopping { return false }
        if client == nil {
            let candidate = DSHControlClient()
            candidate.onEvent = { [weak self, weak candidate] event in
                guard let self = self, let candidate = candidate, self.client === candidate else { return }
                self.handle(event: event)
            }
            candidate.onDisconnect = { [weak self, weak candidate] in
                guard let self = self, let candidate = candidate, self.client === candidate else { return }
                self.client = nil
                self.writer?.close()
                self.writer = nil
                self.handleDisconnected()
            }
            guard candidate.connect(path: socketPath) else { return false }
            client = candidate
            candidate.send(["type": "hello"])
        }
        if writer == nil {
            let writerClient = DSHControlClient()
            writerClient.onDisconnect = { [weak self, weak writerClient] in
                guard let self = self, let writerClient = writerClient, self.writer === writerClient else { return }
                self.writer = nil
                self.client?.close()
                self.client = nil
                self.handleDisconnected()
            }
            guard writerClient.connect(path: socketPath) else {
                client?.close()
                client = nil
                return false
            }
            writerClient.send(["type": "writer"])
            writer = writerClient
        }
        return true
    }

    private func dropConnections() {
        client?.close()
        client = nil
        writer?.close()
        writer = nil
    }

    private func handleDisconnected() {
        if stopping { return }
        healthySince = nil
        stateLock.lock()
        stateValue = "idle"
        pendingPreviewValue = nil
        stateLock.unlock()
        refreshUI()
    }

    private func openLogFile() {
        if helperLog != nil { return }
        let path = appSupportDirectory.appendingPathComponent("helper.log").path
        if !fileManager.fileExists(atPath: path) {
            fileManager.createFile(atPath: path, contents: nil)
        }
        guard let handle = FileHandle(forWritingAtPath: path) else { return }
        handle.seekToEndOfFile()
        helperLog = handle
    }

    private func handle(event: [String: Any]) {
        let type = event["type"] as? String ?? ""
        if type == "hello" || type == "settings" {
            if let settings = event["settings"] as? [String: Any] {
                applySettings(settings)
            }
            if type == "hello", let value = event["state"] as? String {
                setState(value)
            } else {
                refreshUI()
            }
            return
        }
        switch type {
        case "state":
            if let value = event["state"] as? String {
                setState(value)
            }
        case "preview":
            if let text = event["text"] as? String {
                stateLock.lock()
                pendingPreviewValue = text
                stateLock.unlock()
                refreshUI()
            }
        case "commit":
            if let text = event["text"] as? String {
                stateLock.lock()
                pendingPreviewValue = nil
                stateLock.unlock()
                refreshUI()
                deliverCommit(text)
            }
        case "error":
            if let message = event["message"] as? String {
                reportError(message)
            }
        default:
            break
        }
    }

    private func applySettings(_ settings: [String: Any]) {
        if let spec = settings["darwinHotkeySpec"] as? [String: Any],
           let keyCode = spec["keyCode"] as? NSNumber {
            let parsed = DSHHotKey(
                keyCode: keyCode.uint16Value,
                ctrl: (spec["ctrl"] as? Bool) ?? false,
                alt: (spec["alt"] as? Bool) ?? false,
                shift: (spec["shift"] as? Bool) ?? false,
                meta: (spec["meta"] as? Bool) ?? false
            )
            stateLock.lock()
            hotKeyValue = parsed
            stateLock.unlock()
        } else if let text = settings["hotkey"] as? String,
                  let parsed = DSHHotKey.parse(text) {
            stateLock.lock()
            hotKeyValue = parsed
            stateLock.unlock()
        }
        if let size = settings["floatingMicSize"] as? NSNumber {
            let clamped = max(20, min(64, size.intValue))
            stateLock.lock()
            floatingMicSizeValue = clamped
            stateLock.unlock()
            floatingMic?.setSize(clamped)
        }
        if let mode = settings["triggerMode"] as? String {
            stateLock.lock()
            triggerModeValue = mode
            stateLock.unlock()
        }
    }

    private func setState(_ value: String) {
        stateLock.lock()
        stateValue = value
        if value == "idle" { pendingPreviewValue = nil }
        stateLock.unlock()
        refreshUI()
    }

    private func reportError(_ message: String) {
        stateLock.lock()
        lastErrorValue = message
        stateLock.unlock()
        NSLog("DSH Speech IME: helper error: %@", message)
        hud?.showError(message)
        refreshUI()
    }

    private func deliverCommit(_ text: String) {
        if text.isEmpty { return }
        if let controller = activeController {
            controller.commit(text)
            return
        }
        if !DSHInjector.injectText(text) {
            reportError("无法上屏：请授予辅助功能权限，或选择 DSH 语音输入法作为当前输入源")
        }
    }

    private func refreshUI() {
        if !Thread.isMainThread {
            DispatchQueue.main.async { [weak self] in
                self?.refreshUI()
            }
            return
        }
        statusBar?.update()
        floatingMic?.setState(state)
        let preview = pendingPreview
        let message: String
        let hint: String
        switch state {
        case "recording":
            message = "● 录音中…"
            hint = triggerMode == "toggle" ? "再按一次结束 · Esc 取消" : "松开结束 · Esc 取消"
        case "transcribing":
            message = "… 识别中"
            hint = ""
        case "preparing", "loading":
            message = "… 准备中"
            hint = ""
        case "preview":
            message = (preview ?? "").isEmpty ? "… 等待确认" : (preview ?? "")
            hint = "Enter 上屏 · Esc 取消"
        default:
            message = ""
            hint = ""
        }
        hud?.update(message: message, hint: hint)
    }

    func menuItem(_ title: String, _ action: Selector) -> NSMenuItem {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: "")
        item.target = self
        return item
    }

    private func permissionStatusItem(_ title: String) -> NSMenuItem {
        let item = NSMenuItem(title: title, action: nil, keyEquivalent: "")
        item.isEnabled = false
        return item
    }

    private func microphonePermissionLabel() -> String {
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized: return "已授权"
        case .denied: return "已拒绝"
        case .restricted: return "受限"
        case .notDetermined: return "未请求"
        @unknown default: return "未知"
        }
    }

    private func bluetoothPermissionLabel() -> String {
        switch CBCentralManager.authorization {
        case .allowedAlways: return "已授权"
        case .denied: return "已拒绝"
        case .restricted: return "受限"
        case .notDetermined: return "未请求"
        @unknown default: return "未知"
        }
    }

    /// The menu that makes every permission request explicit and discoverable.
    /// Status entries are read when the menu is built, so reopening it refreshes
    /// them after the user returns from System Settings.
    func buildPermissionMenu() -> NSMenuItem {
        let root = NSMenuItem(title: "权限与授权…", action: nil, keyEquivalent: "")
        let menu = NSMenu(title: "权限与授权")
        menu.autoenablesItems = false
        menu.addItem(permissionStatusItem("麦克风：\(microphonePermissionLabel())"))
        menu.addItem(permissionStatusItem("辅助功能：\(AXIsProcessTrusted() ? "已授权" : "未授权")"))
        menu.addItem(permissionStatusItem("输入监控：\(CGPreflightListenEventAccess() ? "已授权" : "未授权")"))
        menu.addItem(permissionStatusItem("蓝牙：\(bluetoothPermissionLabel())"))
        if let conflict = hotKey.systemShortcutConflict() {
            menu.addItem(permissionStatusItem("热键冲突：macOS「\(conflict.name)」"))
            menu.addItem(menuItem("打开键盘快捷键设置…", #selector(openKeyboardShortcutsSettingsFromMenu)))
        }
        menu.addItem(.separator())
        menu.addItem(menuItem("请求权限（麦克风、辅助功能、输入监控、蓝牙）…", #selector(requestPermissionsFromMenu)))
        menu.addItem(menuItem("请求蓝牙权限…", #selector(requestBluetoothFromMenu)))
        menu.addItem(.separator())
        menu.addItem(menuItem("打开辅助功能设置…", #selector(openAccessibilitySettingsFromMenu)))
        menu.addItem(menuItem("打开输入监控设置…", #selector(openInputMonitoringSettingsFromMenu)))
        menu.addItem(menuItem("打开麦克风设置…", #selector(openMicrophoneSettingsFromMenu)))
        menu.addItem(menuItem("打开蓝牙设置…", #selector(openBluetoothSettingsFromMenu)))
        root.submenu = menu
        return root
    }

    func buildActionMenu(includeStatus: Bool) -> NSMenu {
        let menu = NSMenu(title: "DSH 语音输入")
        menu.autoenablesItems = false
        if includeStatus {
            let statusItem = NSMenuItem(title: "状态：\(stateLabel)", action: nil, keyEquivalent: "")
            statusItem.isEnabled = false
            menu.addItem(statusItem)
            if let error = lastError, !error.isEmpty {
                let detail = NSMenuItem(title: "最近错误：\(error)", action: nil, keyEquivalent: "")
                detail.isEnabled = false
                menu.addItem(detail)
            }
            for warning in permissionWarnings() {
                let item = NSMenuItem(title: "提示：\(warning)", action: nil, keyEquivalent: "")
                item.isEnabled = false
                menu.addItem(item)
            }
            menu.addItem(.separator())
        }
        let current = state
        if current == "recording" {
            menu.addItem(menuItem("取消录音", #selector(cancelCurrent)))
        }
        if current == "preview" {
            menu.addItem(menuItem("确认上屏", #selector(confirmCurrent)))
            menu.addItem(menuItem("取消预览", #selector(cancelCurrent)))
        }
        if current == "recording" || current == "preview" {
            menu.addItem(.separator())
        }
        menu.addItem(menuItem("设置…", #selector(openSettingsFromMenu)))
        menu.addItem(menuItem(
            floatingMicVisible ? "隐藏麦克风悬浮窗" : "显示麦克风悬浮窗",
            #selector(toggleFloatingMicVisibility)
        ))
        menu.addItem(menuItem("打开配置目录", #selector(openConfigDirectoryFromMenu)))
        menu.addItem(buildPermissionMenu())
        menu.addItem(.separator())
        menu.addItem(menuItem("退出", #selector(quitFromMenu)))
        return menu
    }

    @objc func cancelCurrent() {
        _ = sendTrigger("cancel")
    }

    @objc func confirmCurrent() {
        _ = sendTrigger("confirm")
    }

    @objc func openSettingsFromMenu() {
        openSettings()
    }

    @objc func toggleFloatingMicVisibility() {
        floatingMic?.toggleVisibility()
        refreshUI()
    }

    @objc func openConfigDirectoryFromMenu() {
        openConfigDirectory()
    }

    @objc func requestPermissionsFromMenu() {
        requestPermissionsIfNeeded(force: true)
    }

    @objc func requestBluetoothFromMenu() {
        requestBluetoothPermission()
    }

    @objc func openAccessibilitySettingsFromMenu() {
        openAccessibilitySettings()
    }

    @objc func openInputMonitoringSettingsFromMenu() {
        openInputMonitoringSettings()
    }

    @objc func openMicrophoneSettingsFromMenu() {
        openMicrophoneSettings()
    }

    @objc func openBluetoothSettingsFromMenu() {
        openBluetoothSettings()
    }

    @objc func openKeyboardShortcutsSettingsFromMenu() {
        openKeyboardShortcutsSettings()
    }

    @objc func quitFromMenu() {
        NSApp.terminate(nil)
    }
}
