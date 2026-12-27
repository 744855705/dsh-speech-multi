import Foundation
import Darwin

/// Newline-delimited JSON client for the Node IME helper's control socket.
///
/// The helper is the owner of the protocol; the IMK process only sends hello,
/// trigger and prepare requests and renders the events the helper broadcasts.
final class DSHControlClient {
    private var descriptor: Int32 = -1
    private let descriptorLock = NSLock()
    /// Bumped on every connect/close so a queued write never lands on a
    /// descriptor number that the kernel has recycled for a newer socket.
    private var connectionGeneration: UInt64 = 0
    /// Every socket write happens here, never on the caller's thread:
    /// `send()` is called from the main thread and from the CGEventTap callback,
    /// where a blocking `write` would stall input handling.
    private let writeQueue = DispatchQueue(
        label: "io.github.inputmethod.dshspeechime.control-write",
        qos: .userInitiated
    )
    var onEvent: (([String: Any]) -> Void)?
    var onDisconnect: (() -> Void)?

    var isConnected: Bool {
        descriptorLock.lock()
        defer { descriptorLock.unlock() }
        return descriptor >= 0
    }

    @discardableResult
    func connect(path: String) -> Bool {
        close()
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { return false }
        var one: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))

        var address = sockaddr_un()
        address.sun_len = UInt8(MemoryLayout<sockaddr_un>.size)
        address.sun_family = sa_family_t(AF_UNIX)
        let pathBytes = Array(path.utf8)
        let capacity = MemoryLayout.size(ofValue: address.sun_path)
        guard pathBytes.count < capacity else {
            Darwin.close(fd)
            return false
        }
        withUnsafeMutableBytes(of: &address.sun_path) { raw in
            raw.copyBytes(from: pathBytes)
        }
        let result = withUnsafePointer(to: &address) { pointer in
            pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) { socketPointer in
                Darwin.connect(fd, socketPointer, socklen_t(MemoryLayout<sockaddr_un>.size))
            }
        }
        guard result == 0 else {
            Darwin.close(fd)
            return false
        }
        descriptorLock.lock()
        descriptor = fd
        connectionGeneration &+= 1
        descriptorLock.unlock()
        let thread = Thread { [weak self] in
            self?.readLoop(fd)
        }
        thread.start()
        return true
    }

    func close() {
        descriptorLock.lock()
        let fd = descriptor
        descriptor = -1
        connectionGeneration &+= 1
        descriptorLock.unlock()
        if fd >= 0 { Darwin.close(fd) }
    }

    @discardableResult
    func send(_ object: [String: Any]) -> Bool {
        guard JSONSerialization.isValidJSONObject(object),
              var data = try? JSONSerialization.data(withJSONObject: object) else {
            return false
        }
        data.append(0x0A)
        descriptorLock.lock()
        let fd = descriptor
        let generation = connectionGeneration
        descriptorLock.unlock()
        guard fd >= 0 else { return false }
        writeQueue.async { [weak self] in
            self?.writeAll(data, to: fd, generation: generation)
        }
        return true
    }

    /// Handle partial writes and `EINTR`; a closed or broken socket simply drops
    /// the line (the read loop reports the disconnect).
    private func writeAll(_ data: Data, to fd: Int32, generation: UInt64) {
        descriptorLock.lock()
        let current = descriptor
        let currentGeneration = connectionGeneration
        descriptorLock.unlock()
        guard current == fd, currentGeneration == generation else { return }
        var written = 0
        data.withUnsafeBytes { raw in
            guard let base = raw.baseAddress else { return }
            while written < raw.count {
                let count = Darwin.write(fd, base.advanced(by: written), raw.count - written)
                if count < 0 {
                    if errno == EINTR { continue }
                    return
                }
                if count == 0 { return }
                written += count
            }
        }
    }

    private func readLoop(_ fd: Int32) {
        var buffer = Data()
        var bytes = [UInt8](repeating: 0, count: 4096)
        while true {
            let count = Darwin.read(fd, &bytes, bytes.count)
            if count <= 0 { break }
            buffer.append(contentsOf: bytes[0..<count])
            while let newline = buffer.firstIndex(of: 0x0A) {
                let line = buffer.subdata(in: buffer.startIndex..<newline)
                buffer.removeSubrange(buffer.startIndex...newline)
                if line.isEmpty { continue }
                guard let object = try? JSONSerialization.jsonObject(with: line) as? [String: Any] else {
                    continue
                }
                DispatchQueue.main.async { [weak self] in
                    self?.onEvent?(object)
                }
            }
        }
        DispatchQueue.main.async { [weak self] in
            self?.onDisconnect?()
        }
    }
}
