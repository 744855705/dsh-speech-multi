import AppKit
import ApplicationServices
import Foundation

/// Process-wide state for the InputMethodKit server.
///
/// The IMK executable owns the Node helper process, one control-socket client,
/// and the currently active IMK controller. The helper does all audio,
/// transcription and remote-control work; this class only forwards triggers and
/// renders the events it receives.
final class DSHRuntime {
    static let shared = DSHRuntime()

    private var helperProcess: Process?
    private var helperLog: FileHandle?
    private var client: DSHControlClient?
    private var reconnectTimer: DispatchSourceTimer?
    private var lastHelperLaunch = Date.distantPast
    private var stopping = false
    private weak var activeController: DSHMacInputController?

    private(set) var hotKey = DSHHotKey.fallback
    private(set) var state = "idle"
    private(set) var lastError: String?
    private(set) var pendingPreview: String?

    private let fileManager = FileManager.default

    private init() {}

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

    /// Start the Node helper (or attach to one that is already running) and
    /// begin consuming its events. Called once from the IMK server entry point.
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
        if !tryConnect() {
            startHelper()
            scheduleReconnect()
        }
    }

    /// Stop the helper and the socket reader when the IMK server exits.
    func stop() {
        stopping = true
        stopReconnectTimer()
        client?.close()
        client = nil
        if let process = helperProcess, process.isRunning {
            process.terminate()
        }
        helperProcess = nil
        helperLog?.closeFile()
        helperLog = nil
    }

    func setActiveController(_ controller: DSHMacInputController) {
        activeController = controller
    }

    func clearActiveController(_ controller: DSHMacInputController) {
        if activeController === controller {
            activeController = nil
        }
    }

    @discardableResult
    func sendTrigger(_ action: String) -> Bool {
        if client?.send(["type": "trigger", "action": action]) == true {
            return true
        }
        if !stopping {
            scheduleReconnect()
        }
        return false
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

    func openAccessibilitySettings() {
        openSystemSettings("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
    }

    func openInputMonitoringSettings() {
        openSystemSettings("x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent")
    }

    func openMicrophoneSettings() {
        openSystemSettings("x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone")
    }

    func promptAccessibility() {
        let options = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
        _ = AXIsProcessTrustedWithOptions(options)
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

    private func startHelper() {
        guard let app = appDirectory, let node = nodeExecutable(in: app), let entry = helperEntry else {
            NSLog("DSH Speech IME: helper resources are missing in %@", appDirectory?.path ?? "(none)")
            return
        }
        if let process = helperProcess, process.isRunning { return }
        let now = Date()
        if now.timeIntervalSince(lastHelperLaunch) < 2.0 { return }
        lastHelperLaunch = now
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
        process.terminationHandler = { [weak self] _ in
            DispatchQueue.main.async {
                self?.helperExited()
            }
        }
        do {
            try process.run()
            helperProcess = process
            NSLog("DSH Speech IME: started helper %@ %@", node.path, entry.path)
        } catch {
            NSLog("DSH Speech IME: could not start helper: %@", error.localizedDescription)
        }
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

    private func helperExited() {
        helperProcess = nil
        helperLog?.closeFile()
        helperLog = nil
        if !stopping {
            scheduleReconnect()
        }
    }

    private func scheduleReconnect() {
        if stopping || reconnectTimer != nil { return }
        let timer = DispatchSource.makeTimerSource(queue: .main)
        timer.schedule(deadline: .now() + 0.75, repeating: 0.75)
        timer.setEventHandler { [weak self] in
            self?.reconnectTick()
        }
        timer.resume()
        reconnectTimer = timer
    }

    private func stopReconnectTimer() {
        reconnectTimer?.cancel()
        reconnectTimer = nil
    }

    private func reconnectTick() {
        if stopping {
            stopReconnectTimer()
            return
        }
        if client != nil {
            stopReconnectTimer()
            return
        }
        if tryConnect() { return }
        startHelper()
    }

    @discardableResult
    private func tryConnect() -> Bool {
        let candidate = DSHControlClient()
        candidate.onEvent = { [weak self, weak candidate] event in
            guard let self = self, let candidate = candidate, self.client === candidate else { return }
            self.handle(event: event)
        }
        candidate.onDisconnect = { [weak self, weak candidate] in
            guard let self = self, let candidate = candidate, self.client === candidate else { return }
            self.client = nil
            if !self.stopping { self.scheduleReconnect() }
        }
        guard candidate.connect(path: socketPath) else { return false }
        client = candidate
        candidate.send(["type": "hello"])
        stopReconnectTimer()
        return true
    }

    private func handle(event: [String: Any]) {
        if let type = event["type"] as? String, type == "hello" || type == "settings" {
            if let settings = event["settings"] as? [String: Any],
               let text = settings["hotkey"] as? String {
                if let parsed = DSHHotKey.parse(text) {
                    hotKey = parsed
                } else {
                    NSLog("DSH Speech IME: unrecognized hotkey %@; keeping the previous one", text)
                }
            }
            if type == "hello" {
                if let value = event["state"] as? String {
                    state = value
                    activeController?.showState(value)
                }
            }
            return
        }
        switch event["type"] as? String {
        case "state":
            if let value = event["state"] as? String {
                state = value
                activeController?.showState(value)
            }
        case "preview":
            if let text = event["text"] as? String {
                pendingPreview = text
                activeController?.showPreview(text)
            }
        case "commit":
            if let text = event["text"] as? String {
                pendingPreview = nil
                activeController?.commit(text)
            }
        case "error":
            if let message = event["message"] as? String {
                lastError = message
                NSLog("DSH Speech IME: helper error: %@", message)
                activeController?.showError(message)
            }
        default:
            break
        }
    }
}
