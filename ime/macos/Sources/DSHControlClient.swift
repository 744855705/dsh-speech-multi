import Foundation
import Darwin

/// Newline-delimited JSON client for the Node IME helper's control socket.
///
/// The helper is the owner of the protocol; the IMK process only sends hello,
/// trigger and prepare requests and renders the events the helper broadcasts.
final class DSHControlClient {
    private var descriptor: Int32 = -1
    private let descriptorLock = NSLock()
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
        descriptorLock.unlock()
        if fd >= 0 { Darwin.close(fd) }
    }

    @discardableResult
    func send(_ object: [String: Any]) -> Bool {
        guard JSONSerialization.isValidJSONObject(object),
              let data = try? JSONSerialization.data(withJSONObject: object),
              var text = String(data: data, encoding: .utf8) else {
            return false
        }
        text.append("\n")
        guard let line = text.data(using: .utf8) else { return false }
        descriptorLock.lock()
        let fd = descriptor
        descriptorLock.unlock()
        guard fd >= 0 else { return false }
        var written = 0
        let result: Bool = line.withUnsafeBytes { raw in
            guard let base = raw.baseAddress else { return false }
            while written < raw.count {
                let count = Darwin.write(fd, base.advanced(by: written), raw.count - written)
                if count <= 0 { return false }
                written += count
            }
            return true
        }
        return result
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
