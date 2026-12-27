import AppKit
import InputMethodKit
import Foundation
import Darwin

func writeStandardError(_ message: String) {
    FileHandle.standardError.write(Data((message + "\n").utf8))
}

/// The IMK server is an accessory application: no dock icon, no window, and
/// only the Node helper's child processes perform capture and injection.
final class DSHApplicationDelegate: NSObject, NSApplicationDelegate {
    func applicationWillTerminate(_ notification: Notification) {
        DSHRuntime.shared.stop()
    }
}

let arguments = CommandLine.arguments

/// Value of `--flag <value>` regardless of where the flag appears, so both
/// `--device <uid> --record <wav>` and `--record <wav> --device <uid>` work.
func argumentValue(after flag: String) -> String? {
    guard let index = arguments.firstIndex(of: flag), index + 1 < arguments.count else {
        return nil
    }
    let value = arguments[index + 1]
    guard !value.hasPrefix("--") else { return nil }
    return value
}

if arguments.contains("--list-devices") {
    exit(DSHRecorder.listDevices())
}
if let index = arguments.firstIndex(of: "--record"), index + 1 < arguments.count {
    let outputPath = arguments[index + 1]
    guard !outputPath.hasPrefix("--") else {
        writeStandardError("--record requires an output path")
        exit(1)
    }
    exit(DSHRecorder.run(outputPath: outputPath, deviceUID: argumentValue(after: "--device")))
}
if let index = arguments.firstIndex(of: "--inject-key"), index + 2 < arguments.count {
    guard let keyCode = UInt16(arguments[index + 1]), let flags = UInt64(arguments[index + 2]) else {
        writeStandardError("invalid --inject-key arguments")
        exit(1)
    }
    exit(DSHInjector.injectKey(keyCode: keyCode, flags: flags))
}
if let index = arguments.firstIndex(of: "--inject-media"), index + 1 < arguments.count {
    exit(DSHInjector.injectMedia(arguments[index + 1]))
}
if let index = arguments.firstIndex(of: "--inject-text"), index + 1 < arguments.count {
    let text = arguments[index + 1]
    // The CLI exits right after this call, so it must not enqueue the injection.
    if DSHInjector.injectTextSynchronously(text) {
        print("{\"done\":true}")
        exit(0)
    }
    exit(1)
}
if arguments.contains("--access") {
    exit(DSHInjector.printAccess())
}

guard let connectionName = Bundle.main.object(forInfoDictionaryKey: "InputMethodConnectionName") as? String,
      !connectionName.isEmpty else {
    writeStandardError("DSH Speech IME: InputMethodConnectionName is missing from Info.plist")
    exit(2)
}
let bundleIdentifier = Bundle.main.bundleIdentifier ?? "io.github.inputmethod.dshspeechime.macos"
let application = NSApplication.shared
let delegate = DSHApplicationDelegate()
application.delegate = delegate
var imkServer: IMKServer?
imkServer = IMKServer(name: connectionName, bundleIdentifier: bundleIdentifier)
if imkServer == nil {
    writeStandardError("DSH Speech IME: IMKServer could not be created")
    exit(3)
}
DSHRuntime.shared.startServer()
application.run()
