import AppKit
import ApplicationServices
import AVFoundation
import CoreBluetooth
import Foundation

/// Process-wide state for the InputMethodKit server and its native UI.
///
/// The IMK executable owns the native helper process, the control-socket clients,
/// the menu-bar item, the floating microphone, the HUD, the global hotkey tap and
/// the currently active IMK controller. There is one instance because the system
/// owns the input-method process; this code adds no instance lock.
final class DSHRuntime: NSObject {
    static let shared = DSHRuntime()

    private var helperProcess: Process?
    private var helperLog: FileHandle?
    private var client: DSHControlClient?
    private var writer: DSHControlClient?
    private let triggerQueue = DispatchQueue(label: "io.github.inputmethod.dshspeechime.trigger", qos: .userInitiated)
    private var triggerUsesClient = false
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
    private var connectedValue = false
    private var pendingPreviewValue: String?
    private var lastErrorValue: String?
    private var hotKeyValue = DSHHotKey.fallback
    private var floatingMicSizeValue = 30
    private var floatingMicPositionValue: (x: Int, y: Int)?
    private var hudEnabledValue = true
    private var preserveErrorValue = false
    private var triggerModeValue = "hold"
    private var triggerSourceValue = "hold-key"
    private var providerNameValue = ""
    private var providerReadyValue = true
    private var accessibilityPromptedThisLaunch = false
    /// Deadline of the temporary `error` face of the floating microphone.
    private var errorStateUntil: Date?

    private let fileManager = FileManager.default

    private override init() {
        super.init()
    }

    var state: String {
        stateLock.lock()
        defer { stateLock.unlock() }
        return connectedValue ? stateValue : "disconnected"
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

    var triggerSource: String {
        stateLock.lock()
        defer { stateLock.unlock() }
        return triggerSourceValue
    }

    var floatingMicSize: Int {
        stateLock.lock()
        defer { stateLock.unlock() }
        return floatingMicSizeValue
    }

    var floatingMicPosition: (x: Int, y: Int)? {
        stateLock.lock()
        defer { stateLock.unlock() }
        return floatingMicPositionValue
    }

    var floatingMicVisible: Bool {
        floatingMic?.isVisible ?? false
    }

    var globalUIReady: Bool {
        hotKeyTap?.installed ?? false
    }

    /// Recording hint driven by the helper's `triggerSource`: holding the hotkey
    /// and the microphone click end the same recording differently.
    var recordingHint: String {
        triggerSource == "hold-key"
            ? "松开快捷键结束 · Esc 取消"
            : "再次点击或按键结束 · Esc 取消"
    }

    var stateLabel: String {
        switch state {
        case "recording": return "录音中"
        case "transcribing": return "识别中"
        case "preview": return "等待确认"
        case "preparing", "loading": return "准备中"
        case "disconnected": return "未连接"
        // "待机" matches the Linux/Windows menu and ui-spec.json floatingMic.idle.
        default: return "待机"
        }
    }

    // MARK: - Paths

    /// Base directory that `dsh-speech-ime` is appended to. Mirrors
    /// `ime/helper/settings.ts` exactly: explicit App Support override first,
    /// then XDG_CONFIG_HOME, then ~/Library/Application Support.
    private var applicationSupportBase: URL {
        let environment = ProcessInfo.processInfo.environment
        if let override = environment["DSH_SPEECH_IME_APP_SUPPORT"]?
            .trimmingCharacters(in: .whitespacesAndNewlines),
           !override.isEmpty {
            return URL(fileURLWithPath: override, isDirectory: true)
        }
        if let xdg = environment["XDG_CONFIG_HOME"]?
            .trimmingCharacters(in: .whitespacesAndNewlines),
           !xdg.isEmpty {
            return URL(fileURLWithPath: xdg, isDirectory: true)
        }
        return fileManager.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory())
                .appendingPathComponent("Library/Application Support", isDirectory: true)
    }

    private var appSupportDirectory: URL {
        applicationSupportBase.appendingPathComponent("dsh-speech-ime", isDirectory: true)
    }

    private var socketPath: String {
        if let override = ProcessInfo.processInfo.environment["DSH_SPEECH_IME_SOCKET"]?
            .trimmingCharacters(in: .whitespacesAndNewlines),
           !override.isEmpty {
            return override
        }
        return appSupportDirectory.appendingPathComponent("control.sock").path
    }

    private var appDirectory: URL? {
        if let override = ProcessInfo.processInfo.environment["DSH_SPEECH_IME_RESOURCES"]?
            .trimmingCharacters(in: .whitespacesAndNewlines),
           !override.isEmpty {
            return URL(fileURLWithPath: override, isDirectory: true)
        }
        return Bundle.main.resourceURL?.appendingPathComponent("app", isDirectory: true)
    }

    private func helperExecutable(in app: URL) -> URL? {
        let candidate = app.appendingPathComponent("dsh-speech-ime-helper")
        return fileManager.isExecutableFile(atPath: candidate.path) ? candidate : nil
    }

    // MARK: - Lifecycle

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
        hud?.setEnabled(hudEnabledValue)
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
        watchdog?.cancel()
        watchdog = nil
        hotKeyTap?.uninstall()
        hotKeyTap = nil
        // Ask the helper to exit gracefully first; it also closes the sockets.
        if let process = helperProcess, process.isRunning {
            let message: [String: Any] = ["type": "shutdown"]
            if writer?.send(message) != true, client?.send(message) != true {
                // No connection: nothing to ask, fall through to terminate.
            }
            let deadline = Date().addingTimeInterval(1.5)
            while process.isRunning, Date() < deadline {
                Thread.sleep(forTimeInterval: 0.02)
            }
            if process.isRunning { process.terminate() }
        }
        stopping = true
        client?.close()
        client = nil
        writer?.close()
        writer = nil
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

    // MARK: - Control socket

    @discardableResult
    func sendTrigger(_ action: String) -> Bool {
        return triggerQueue.sync { () -> Bool in
            if stopping { return false }
            let message: [String: Any] = ["type": "trigger", "action": action]
            if triggerUsesClient {
                return client?.send(message) == true
            }
            if writer?.send(message) == true { return true }
            // Once the writer path has failed, keep the entire trigger segment on
            // the client socket instead of bouncing press/release across sockets.
            triggerUsesClient = true
            return client?.send(message) == true
        }
    }

    private func resetTriggerSocketSelection() {
        triggerQueue.sync {
            triggerUsesClient = false
        }
    }

    @discardableResult
    func sendControl(_ message: [String: Any]) -> Bool {
        if stopping { return false }
        if writer?.send(message) == true { return true }
        return client?.send(message) == true
    }

    // MARK: - Settings and permissions

    func openSettings() {
        guard let app = appDirectory, let helper = helperExecutable(in: app) else {
            NSLog("DSH Speech IME: helper resources are missing; cannot open settings")
            return
        }
        let process = Process()
        process.executableURL = helper
        process.arguments = ["settings-web"]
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
        // Cached: the plist read happens on a background queue, never here.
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

    /// macOS 13 moved keyboard settings into a System Settings extension; macOS
    /// 11–12 only understands the legacy pane URL.
    func openKeyboardShortcutsSettings() {
        if #available(macOS 13.0, *) {
            openSystemSettings("x-apple.systempreferences:com.apple.Keyboard-Settings.extension")
        } else {
            openSystemSettings("x-apple.systempreferences:com.apple.preference.keyboard?Shortcuts")
        }
    }

    private func openSystemSettings(_ value: String) {
        if let url = URL(string: value) {
            NSWorkspace.shared.open(url)
        }
    }

    private func helperEnvironment() -> [String: String] {
        var environment = ProcessInfo.processInfo.environment
        // The native helper resolves DSH_SPEECH_IME_APP_SUPPORT first and appends
        // `dsh-speech-ime`, so pin it to the same base this process resolved:
        // Swift and the helper then agree whether XDG_CONFIG_HOME or the override wins.
        environment["DSH_SPEECH_IME_APP_SUPPORT"] = applicationSupportBase.path
        environment["DSH_SPEECH_IME_SOCKET"] = socketPath
        let executable = Bundle.main.executablePath ?? CommandLine.arguments[0]
        environment["DSH_SPEECH_IME_RECORDER"] = executable
        environment["DSH_SPEECH_IME_RECORDER_KIND"] = "macos"
        environment["DSH_SPEECH_IME_MACOS_HELPER"] = executable
        // The helper resolves its engine through DSH_SPEECH_ENGINE_BIN; without it the
        // engine client falls back to the helper executable itself.
        if let app = appDirectory {
            environment["DSH_SPEECH_ENGINE_BIN"] = app.appendingPathComponent("dsh-speech-engine").path
            environment["G9N9N_HELPER_PATH"] = app.appendingPathComponent("build/darwin/g9n9n-helper").path
        }
        return environment
    }

    // MARK: - Helper supervision

    private func watchdogTick() {
        if stopping { return }
        // A revoked Accessibility or Input Monitoring grant must drop the tap
        // immediately instead of silently keeping a dead event monitor.
        if hotKeyTap?.installed == true, !AXIsProcessTrusted() || !CGPreflightListenEventAccess() {
            hotKeyTap?.uninstall()
            refreshUI()
        }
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
        guard let app = appDirectory, let helper = helperExecutable(in: app) else {
            NSLog("DSH Speech IME: helper resources are missing in %@", appDirectory?.path ?? "(none)")
            scheduleRetry()
            return
        }
        let process = Process()
        process.executableURL = helper
        process.arguments = ["serve"]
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
            NSLog("DSH Speech IME: started helper %@", helper.path)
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
        resetTriggerSocketSelection()
        return true
    }

    private func dropConnections() {
        client?.close()
        client = nil
        writer?.close()
        writer = nil
        resetTriggerSocketSelection()
    }

    private func handleDisconnected() {
        if stopping { return }
        healthySince = nil
        stateLock.lock()
        connectedValue = false
        stateValue = "idle"
        pendingPreviewValue = nil
        providerReadyValue = false
        stateLock.unlock()
        refreshUI()
    }

    private func openLogFile() {
        if helperLog != nil { return }
        let path = appSupportDirectory.appendingPathComponent("helper.log").path
        // Keep the log bounded: rotate one previous file once it passes 1 MB.
        if let attributes = try? fileManager.attributesOfItem(atPath: path),
           let size = attributes[.size] as? NSNumber,
           size.intValue > 1_048_576 {
            let backup = appSupportDirectory.appendingPathComponent("helper.log.1").path
            try? fileManager.removeItem(atPath: backup)
            try? fileManager.moveItem(atPath: path, toPath: backup)
        }
        if !fileManager.fileExists(atPath: path) {
            fileManager.createFile(atPath: path, contents: nil)
        }
        guard let handle = FileHandle(forWritingAtPath: path) else { return }
        handle.seekToEndOfFile()
        helperLog = handle
    }

    // MARK: - Helper events

    private func handle(event: [String: Any]) {
        let type = event["type"] as? String ?? ""
        if type == "hello" || type == "settings" {
            if let provider = event["providerName"] as? String {
                stateLock.lock()
                providerNameValue = provider
                providerReadyValue = true
                stateLock.unlock()
            }
            if let settings = event["settings"] as? [String: Any] {
                applySettings(settings)
            }
            if type == "hello", let value = event["state"] as? String {
                stateLock.lock()
                connectedValue = true
                stateLock.unlock()
                setState(value)
            } else {
                refreshUI()
            }
            return
        }
        switch type {
        case "state":
            if let provider = event["providerName"] as? String {
                stateLock.lock()
                providerNameValue = provider
                stateLock.unlock()
            }
            if let source = event["triggerSource"] as? String {
                stateLock.lock()
                triggerSourceValue = source
                stateLock.unlock()
            }
            stateLock.lock()
            preserveErrorValue = (event["preserveError"] as? Bool) ?? false
            stateLock.unlock()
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
                reportError(message, expiresMs: (event["expiresMs"] as? NSNumber)?.intValue)
            }
        case "shutdown":
            break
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
            // Probe the new chord off the main thread and repaint when the
            // cached conflict answer changes.
            parsed.refreshSystemShortcutConflict { [weak self] in
                self?.refreshUI()
            }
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
        if let source = settings["triggerSource"] as? String {
            stateLock.lock()
            triggerSourceValue = source
            stateLock.unlock()
        }
        if let enabled = settings["hudEnabled"] as? Bool {
            stateLock.lock()
            hudEnabledValue = enabled
            stateLock.unlock()
            hud?.setEnabled(enabled)
        }
        if settings.keys.contains("floatingMicPosition") {
            let position = Self.parsePosition(settings["floatingMicPosition"])
            stateLock.lock()
            floatingMicPositionValue = position
            stateLock.unlock()
            floatingMic?.applyStoredPosition(position)
        }
    }

    private static func parsePosition(_ value: Any?) -> (x: Int, y: Int)? {
        guard let dictionary = value as? [String: Any],
              let x = (dictionary["x"] as? NSNumber)?.intValue,
              let y = (dictionary["y"] as? NSNumber)?.intValue else {
            return nil
        }
        return (x: x, y: y)
    }

    private func setState(_ value: String) {
        // A real state supersedes the transient 5 s error face immediately; a
        // stale error must not hide a recording that just started.
        if value == "recording" || value == "preview" || value == "transcribing" {
            errorStateUntil = nil
        }
        stateLock.lock()
        stateValue = value
        if value == "idle" { pendingPreviewValue = nil }
        if value == "preparing" || value == "loading" {
            providerReadyValue = false
        } else if value == "recording" || value == "preview" || value == "transcribing" {
            providerReadyValue = true
        }
        stateLock.unlock()
        refreshUI()
    }

    private func reportError(_ message: String, expiresMs: Int?) {
        stateLock.lock()
        lastErrorValue = message
        stateLock.unlock()
        NSLog("DSH Speech IME: helper error: %@", message)
        let duration = expiresMs.map { TimeInterval($0) / 1_000 }
        hud?.showError(message, duration: duration)
        // The floating mic has its own transient error face; without it the
        // six-state palette in ui-spec.json could never be reached.
        let seconds = duration ?? 5
        errorStateUntil = Date().addingTimeInterval(seconds)
        floatingMic?.setState("error")
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds) { [weak self] in
            self?.refreshUI()
        }
        refreshUI()
    }

    private func deliverCommit(_ text: String) {
        if text.isEmpty { return }
        if let controller = activeController {
            controller.commit(text)
            return
        }
        // The injection may finish after this call returns; report the failure
        // through the completion so the error surface still works.
        let accepted = DSHInjector.injectText(text) { [weak self] succeeded in
            if !succeeded {
                self?.reportError("无法上屏：请授予辅助功能权限，或选择 DSH 语音输入法作为当前输入源", expiresMs: 5_000)
            }
        }
        if !accepted {
            reportError("无法上屏：请授予辅助功能权限，或选择 DSH 语音输入法作为当前输入源", expiresMs: 5_000)
        }
    }

    // MARK: - UI

    private func refreshUI() {
        if !Thread.isMainThread {
            DispatchQueue.main.async { [weak self] in
                self?.refreshUI()
            }
            return
        }
        statusBar?.update()
        let current = state
        if let until = errorStateUntil, Date() < until {
            floatingMic?.setState("error")
        } else {
            errorStateUntil = nil
            floatingMic?.setState(current)
        }
        let preview = pendingPreview
        let message: String
        let hint: String
        switch current {
        case "recording":
            message = "● 录音中…"
            hint = recordingHint
        case "transcribing":
            message = "… 识别中"
            hint = "正在调用本地语音引擎"
        case "preparing", "loading":
            // ui-spec.json statusHud.states.preparing.title
            message = "… 准备模型中"
            hint = "正在检查或下载模型资源"
        case "preview":
            message = (preview ?? "").isEmpty ? "识别结果预览" : (preview ?? "")
            hint = "Enter/点击 确认上屏 · Esc 取消"
        default:
            message = ""
            hint = ""
        }
        stateLock.lock()
        let preserveError = preserveErrorValue
        stateLock.unlock()
        hud?.update(state: current, message: message, hint: hint, preserveError: preserveError)
        // IMK fallback: without the global event tap the only surface is the
        // active client's marked text, so drive it from here (M-07).
        if !globalUIReady {
            if current == "preview", let preview = preview, !preview.isEmpty {
                activeController?.showPreview(preview)
            } else {
                activeController?.showState(current)
            }
        }
    }

    // MARK: - Menu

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
        // Refresh the cached conflict in the background; the submenu shows the
        // previous answer and updates on the next open.
        hotKey.refreshSystemShortcutConflict { [weak self] in self?.refreshUI() }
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

    var engineLabel: String {
        stateLock.lock()
        let name = providerNameValue
        let ready = providerReadyValue
        stateLock.unlock()
        let display = name.isEmpty ? "未连接" : name
        return ready ? display : "\(display)（未准备）"
    }

    /// The single menu builder shared by the menu-bar item, the floating mic's
    /// context menu and the IMK controller menu (M-10). Item order and labels
    /// follow ime/shared/ui-spec.json and the plan's section 3.3.
    func buildUnifiedMenu(into menu: NSMenu, includeStatus: Bool = true) {
        menu.removeAllItems()
        menu.autoenablesItems = false
        if includeStatus {
            let statusItem = NSMenuItem(title: "状态：\(stateLabel)", action: nil, keyEquivalent: "")
            statusItem.isEnabled = false
            menu.addItem(statusItem)
            let engineItem = NSMenuItem(title: "引擎：\(engineLabel)", action: nil, keyEquivalent: "")
            engineItem.isEnabled = false
            menu.addItem(engineItem)
            if let error = lastError, !error.isEmpty {
                let detail = NSMenuItem(
                    title: "最近错误：\(String(error.prefix(40)))",
                    action: nil,
                    keyEquivalent: ""
                )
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
        menu.addItem(menuItem("打开设置…", #selector(openSettingsFromMenu)))
        menu.addItem(menuItem(
            floatingMicVisible ? "隐藏麦克风悬浮窗" : "显示麦克风悬浮窗",
            #selector(toggleFloatingMicVisibility)
        ))
        menu.addItem(menuItem("打开配置目录", #selector(openConfigDirectoryFromMenu)))
        menu.addItem(buildPermissionMenu())
        menu.addItem(.separator())
        menu.addItem(menuItem("退出", #selector(quitFromMenu)))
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
