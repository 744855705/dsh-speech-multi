import AVFoundation
import AudioToolbox
import CoreAudio
import Foundation
import Darwin

/// Local microphone recording for the macOS IME.
///
/// The Node helper starts this executable with `--record <wav>` and writes
/// `stop\n` on stdin. Audio is streamed to disk while the engine runs so the
/// helper can watch the file and auto-stop on trailing silence; `--list-devices`
/// and `--device <uid>` use CoreAudio so a microphone can be enumerated and
/// selected the same way the other platforms' recorders are.
enum DSHRecorder {
    /// Print the CoreAudio input devices as the JSON array the Node helper's
    /// `parseDeviceJson` expects and exit successfully.
    static func listDevices() -> Int32 {
        let devices: [[String: Any]] = inputDeviceUIDs().map { device in
            [
                "id": device.uid,
                "label": device.label,
                "isDefault": device.isDefault,
            ]
        }
        if JSONSerialization.isValidJSONObject(devices),
           let data = try? JSONSerialization.data(withJSONObject: devices),
           let text = String(data: data, encoding: .utf8) {
            print(text)
        } else {
            print("[]")
        }
        return 0
    }

    static func run(outputPath: String, deviceUID: String?) -> Int32 {
        // Resolve an explicit device before asking for microphone access: a
        // missing UID is a caller error, not a permission problem.
        var boundDevice: AudioDeviceID?
        let trimmedUID = deviceUID?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        if !trimmedUID.isEmpty {
            guard let found = inputDeviceID(forUID: trimmedUID) else {
                fail("macOS audio input device not found: \(trimmedUID)")
                return 1
            }
            boundDevice = found
        }

        let permission = DispatchSemaphore(value: 0)
        var granted = false
        AVCaptureDevice.requestAccess(for: .audio) { allowed in
            granted = allowed
            permission.signal()
        }
        if permission.wait(timeout: .now() + 90) == .timedOut {
            fail("macOS microphone permission timed out")
            return 1
        }
        guard granted else {
            fail("macOS microphone permission was not granted; allow DSH Speech IME in System Settings → Privacy & Security → Microphone")
            return 1
        }

        let engine = AVAudioEngine()
        // Access the input node before touching its audio unit; AVAudioEngine
        // creates the HAL unit lazily on first use.
        let input = engine.inputNode
        if let boundDevice = boundDevice {
            guard let audioUnit = input.audioUnit else {
                fail("macOS microphone audio unit is unavailable")
                return 1
            }
            var device = boundDevice
            let status = AudioUnitSetProperty(
                audioUnit,
                kAudioOutputUnitProperty_CurrentDevice,
                kAudioUnitScope_Global,
                0,
                &device,
                UInt32(MemoryLayout<AudioDeviceID>.size)
            )
            guard status == noErr else {
                fail("could not bind the macOS input device \(trimmedUID) (status \(status))")
                return 1
            }
        }
        let inputFormat = input.outputFormat(forBus: 0)
        guard inputFormat.sampleRate > 0, inputFormat.channelCount > 0 else {
            fail("macOS has no usable microphone input device")
            return 1
        }
        guard let outputFormat = AVAudioFormat(commonFormat: .pcmFormatInt16, sampleRate: 16_000, channels: 1, interleaved: true),
              let converter = AVAudioConverter(from: inputFormat, to: outputFormat) else {
            fail("macOS audio format conversion is unavailable")
            return 1
        }

        // The WAV exists and has its header before the engine starts, so the
        // helper can poll the growing file (trailing-silence auto-stop).
        let writer: DSHStreamingWavWriter
        do {
            writer = try DSHStreamingWavWriter(path: outputPath)
        } catch {
            fail("could not create the macOS recording: \(error.localizedDescription)")
            return 1
        }
        let capture = DSHAudioCapture(outputFormat: outputFormat, converter: converter, writer: writer)
        input.installTap(onBus: 0, bufferSize: 4096, format: inputFormat) { buffer, _ in
            capture.append(buffer)
        }
        engine.prepare()
        do {
            try engine.start()
        } catch {
            input.removeTap(onBus: 0)
            try? FileManager.default.removeItem(atPath: outputPath)
            fail("could not start the macOS microphone: \(error.localizedDescription)")
            return 1
        }
        // The Node helper treats the float window between spawn and this line as
        // the recording start; report it only once audio really began.
        print("ready")
        fflush(stdout)

        // Node keeps stdin open until the recording ends and then sends "stop".
        while let line = readLine() {
            if line == "stop" { break }
        }
        input.removeTap(onBus: 0)
        engine.stop()
        do {
            try writer.finish()
        } catch {
            fail("could not finalize the macOS recording: \(error.localizedDescription)")
            return 1
        }
        return 0
    }

    private static func fail(_ message: String) {
        FileHandle.standardError.write(Data((message + "\n").utf8))
    }

    // MARK: - CoreAudio device enumeration

    private struct DSHInputDevice {
        let uid: String
        let label: String
        let isDefault: Bool
    }

    private static func allDeviceIDs() -> [AudioDeviceID] {
        var address = AudioObjectPropertyAddress(
            mSelector: kAudioHardwarePropertyDevices,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: 0
        )
        var size: UInt32 = 0
        guard AudioObjectGetPropertyDataSize(
            AudioObjectID(kAudioObjectSystemObject),
            &address,
            0,
            nil,
            &size
        ) == noErr, size > 0 else { return [] }
        let count = Int(size) / MemoryLayout<AudioDeviceID>.size
        var devices = [AudioDeviceID](repeating: 0, count: count)
        guard AudioObjectGetPropertyData(
            AudioObjectID(kAudioObjectSystemObject),
            &address,
            0,
            nil,
            &size,
            &devices
        ) == noErr else { return [] }
        return devices
    }

    private static func hasInputStreams(_ device: AudioDeviceID) -> Bool {
        var address = AudioObjectPropertyAddress(
            mSelector: kAudioDevicePropertyStreams,
            mScope: kAudioObjectPropertyScopeInput,
            mElement: 0
        )
        var size: UInt32 = 0
        guard AudioObjectGetPropertyDataSize(device, &address, 0, nil, &size) == noErr else {
            return false
        }
        return Int(size) / MemoryLayout<AudioStreamID>.size > 0
    }

    private static func stringProperty(
        _ object: AudioObjectID,
        _ selector: AudioObjectPropertySelector
    ) -> String? {
        var address = AudioObjectPropertyAddress(
            mSelector: selector,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: 0
        )
        var value: CFString = "" as CFString
        var size = UInt32(MemoryLayout<CFString>.size)
        let status = withUnsafeMutablePointer(to: &value) { pointer in
            AudioObjectGetPropertyData(object, &address, 0, nil, &size, pointer)
        }
        guard status == noErr else { return nil }
        let text = value as String
        return text.isEmpty ? nil : text
    }

    private static func defaultInputDeviceID() -> AudioDeviceID? {
        var address = AudioObjectPropertyAddress(
            mSelector: kAudioHardwarePropertyDefaultInputDevice,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: 0
        )
        var device = AudioDeviceID(0)
        var size = UInt32(MemoryLayout<AudioDeviceID>.size)
        let status = AudioObjectGetPropertyData(
            AudioObjectID(kAudioObjectSystemObject),
            &address,
            0,
            nil,
            &size,
            &device
        )
        guard status == noErr, device != 0 else { return nil }
        return device
    }

    private static func inputDeviceUIDs() -> [DSHInputDevice] {
        let defaultDevice = defaultInputDeviceID()
        var result: [DSHInputDevice] = []
        for device in allDeviceIDs() where hasInputStreams(device) {
            guard let uid = stringProperty(device, kAudioDevicePropertyDeviceUID) else { continue }
            let label = stringProperty(device, kAudioObjectPropertyName) ?? uid
            result.append(DSHInputDevice(
                uid: uid,
                label: label,
                isDefault: defaultDevice == device
            ))
        }
        return result
    }

    private static func inputDeviceID(forUID uid: String) -> AudioDeviceID? {
        for device in allDeviceIDs() where hasInputStreams(device) {
            if stringProperty(device, kAudioDevicePropertyDeviceUID) == uid {
                return device
            }
        }
        return nil
    }
}

private func littleEndianBytes<T: FixedWidthInteger>(_ value: T) -> [UInt8] {
    var little = value.littleEndian
    return withUnsafeBytes(of: &little) { Array($0) }
}

/// Writes the WAV header up front and appends converted PCM as it arrives, so
/// the file grows while recording instead of being assembled at the end.
private final class DSHStreamingWavWriter {
    private let handle: FileHandle
    private let lock = NSLock()
    private var dataBytes: UInt32 = 0
    private var closed = false

    init(path: String) throws {
        try? FileManager.default.removeItem(atPath: path)
        guard FileManager.default.createFile(atPath: path, contents: nil),
              let handle = FileHandle(forWritingAtPath: path) else {
            throw NSError(
                domain: "DSHRecorder",
                code: 1,
                userInfo: [NSLocalizedDescriptionKey: "could not create \(path)"]
            )
        }
        self.handle = handle
        handle.write(Self.header(dataBytes: 0))
    }

    func append(_ data: Data) {
        guard !data.isEmpty else { return }
        lock.lock()
        defer { lock.unlock() }
        guard !closed else { return }
        handle.write(data)
        dataBytes = dataBytes &+ UInt32(data.count)
    }

    /// Backfill the two little-endian length fields (offset 4 = `36 + data`, offset
    /// 40 = `data`) and flush, so the file is a valid WAV once `stop` arrives.
    func finish() throws {
        lock.lock()
        defer { lock.unlock() }
        guard !closed else { return }
        closed = true
        handle.seek(toFileOffset: 4)
        handle.write(Data(littleEndianBytes(36 &+ dataBytes)))
        handle.seek(toFileOffset: 40)
        handle.write(Data(littleEndianBytes(dataBytes)))
        handle.synchronizeFile()
        handle.closeFile()
    }

    private static func header(dataBytes: UInt32) -> Data {
        var header = Data()
        header.append(contentsOf: Array("RIFF".utf8))
        header.append(contentsOf: littleEndianBytes(36 &+ dataBytes))
        header.append(contentsOf: Array("WAVE".utf8))
        header.append(contentsOf: Array("fmt ".utf8))
        header.append(contentsOf: littleEndianBytes(UInt32(16)))
        header.append(contentsOf: littleEndianBytes(UInt16(1)))
        header.append(contentsOf: littleEndianBytes(UInt16(1)))
        header.append(contentsOf: littleEndianBytes(UInt32(16_000)))
        header.append(contentsOf: littleEndianBytes(UInt32(16_000 * 2)))
        header.append(contentsOf: littleEndianBytes(UInt16(2)))
        header.append(contentsOf: littleEndianBytes(UInt16(16)))
        header.append(contentsOf: Array("data".utf8))
        header.append(contentsOf: littleEndianBytes(dataBytes))
        return header
    }
}

private final class DSHAudioCapture {
    private let outputFormat: AVAudioFormat
    private let converter: AVAudioConverter
    private let writer: DSHStreamingWavWriter

    init(outputFormat: AVAudioFormat, converter: AVAudioConverter, writer: DSHStreamingWavWriter) {
        self.outputFormat = outputFormat
        self.converter = converter
        self.writer = writer
    }

    func append(_ buffer: AVAudioPCMBuffer) {
        let ratio = outputFormat.sampleRate / buffer.format.sampleRate
        let estimate = AVAudioFrameCount((Double(buffer.frameLength) * ratio).rounded(.up)) + 16
        guard estimate > 0, let output = AVAudioPCMBuffer(pcmFormat: outputFormat, frameCapacity: estimate) else { return }
        var error: NSError?
        var supplied = false
        let status = converter.convert(to: output, error: &error) { _, outStatus in
            if supplied {
                outStatus.pointee = .noDataNow
                return nil
            }
            supplied = true
            outStatus.pointee = .haveData
            return buffer
        }
        guard status == .haveData || status == .inputRanDry, output.frameLength > 0,
              let channel = output.int16ChannelData?[0] else { return }
        writer.append(Data(bytes: channel, count: Int(output.frameLength) * MemoryLayout<Int16>.size))
    }
}
