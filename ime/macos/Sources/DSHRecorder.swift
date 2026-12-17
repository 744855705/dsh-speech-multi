import AVFoundation
import Foundation
import Darwin

/// Local microphone recording for the macOS IME.
///
/// The Node helper starts this executable with `--record <wav>` and writes
/// `stop\n` on stdin. Audio is converted to the engine's required 16 kHz mono
/// PCM16 format before the WAV is handed back.
enum DSHRecorder {
    static func run(outputPath: String) -> Int32 {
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
        let input = engine.inputNode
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
        let capture = DSHAudioCapture(outputFormat: outputFormat, converter: converter, outputPath: outputPath)
        input.installTap(onBus: 0, bufferSize: 4096, format: inputFormat) { buffer, _ in
            capture.append(buffer)
        }
        engine.prepare()
        do {
            try engine.start()
        } catch {
            fail("could not start the macOS microphone: \(error.localizedDescription)")
            return 1
        }

        // Node keeps stdin open until the recording ends and then sends "stop".
        while let line = readLine() {
            if line == "stop" { break }
        }
        input.removeTap(onBus: 0)
        engine.stop()
        do {
            try capture.write()
        } catch {
            fail("could not write the macOS recording: \(error.localizedDescription)")
            return 1
        }
        return 0
    }

    private static func fail(_ message: String) {
        FileHandle.standardError.write(Data((message + "\n").utf8))
    }
}

private final class DSHAudioCapture {
    private let outputFormat: AVAudioFormat
    private let converter: AVAudioConverter
    private let outputPath: String
    private let lock = NSLock()
    private var pcm = Data()

    init(outputFormat: AVAudioFormat, converter: AVAudioConverter, outputPath: String) {
        self.outputFormat = outputFormat
        self.converter = converter
        self.outputPath = outputPath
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
        let chunk = Data(bytes: channel, count: Int(output.frameLength) * MemoryLayout<Int16>.size)
        lock.lock()
        pcm.append(chunk)
        lock.unlock()
    }

    func write() throws {
        lock.lock()
        let audio = pcm
        lock.unlock()
        var wav = Data()
        func appendUInt32(_ value: UInt32) {
            var little = value.littleEndian
            withUnsafeBytes(of: &little) { wav.append(contentsOf: $0) }
        }
        func appendUInt16(_ value: UInt16) {
            var little = value.littleEndian
            withUnsafeBytes(of: &little) { wav.append(contentsOf: $0) }
        }
        func appendASCII(_ value: String) {
            wav.append(value.data(using: .ascii) ?? Data())
        }
        appendASCII("RIFF")
        appendUInt32(UInt32(36 + audio.count))
        appendASCII("WAVE")
        appendASCII("fmt ")
        appendUInt32(16)
        appendUInt16(1)
        appendUInt16(1)
        appendUInt32(16_000)
        appendUInt32(16_000 * 2)
        appendUInt16(2)
        appendUInt16(16)
        appendASCII("data")
        appendUInt32(UInt32(audio.count))
        wav.append(audio)
        try wav.write(to: URL(fileURLWithPath: outputPath), options: .atomic)
    }
}
