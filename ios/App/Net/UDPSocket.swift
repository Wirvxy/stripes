import Darwin
import Foundation

/// Microseconds on the clock that CACurrentMediaTime and presentedTime also use.
func nowUs() -> UInt64 {
    DispatchTime.now().uptimeNanoseconds / 1000
}

/// A plain BSD socket: one system call per packet and no queues in between.
/// Sending is safe from any thread; the descriptor is closed when the last user lets go.
final class UDPSocket {
    enum SendResult {
        case sent
        /// "No route to host": what iOS answers when local network access is refused.
        case noRoute
        case failed
    }

    private let fd: Int32

    init?() {
        fd = socket(AF_INET, SOCK_DGRAM, 0)
        guard fd >= 0 else { return nil }
        _ = fcntl(fd, F_SETFL, O_NONBLOCK)
        // Room for a whole keyframe. Too large a size is refused outright, leaving the small default.
        let sizes: [Int32] = [4 << 20, 2 << 20, 1 << 20, 512 << 10]
        for size in sizes {
            if set(SO_RCVBUF, size) { break }
        }
        set(SO_SNDBUF, 1 << 20)
        set(SO_NOSIGPIPE, 1)
        // SO_NET_SERVICE_TYPE = NET_SERVICE_TYPE_VI (sys/socket.h): interactive video, which
        // Wi-Fi puts ahead of ordinary traffic.
        set(0x1116, 3)
    }

    deinit {
        if fd >= 0 { close(fd) }
    }

    /// A refused option costs some performance at most; the defaults still work.
    @discardableResult
    private func set(_ option: Int32, _ value: Int32) -> Bool {
        var value = value
        return setsockopt(fd, SOL_SOCKET, option, &value, socklen_t(MemoryLayout<Int32>.size)) == 0
    }

    @discardableResult
    func send(_ packet: Data, to address: sockaddr_in) -> SendResult {
        var address = address
        let sent = packet.withUnsafeBytes { bytes in
            withUnsafePointer(to: &address) { pointer in
                pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                    sendto(fd, bytes.baseAddress, bytes.count, 0, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
                }
            }
        }
        if sent >= 0 { return .sent }
        return errno == EHOSTUNREACH ? .noRoute : .failed
    }

    /// Waits until a packet can be read or the time is up. A broken socket returns at once, every
    /// time, so pause a little then instead of letting the caller spin.
    func wait(milliseconds: Int32) {
        var p = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
        let ready = poll(&p, 1, milliseconds)
        if ready < 0 || (ready > 0 && Int32(p.revents) & POLLIN == 0) {
            usleep(5_000)
        }
    }

    /// Returns nil when nothing is waiting. The packet lies in `buffer`, until the next call.
    func receive(into buffer: UnsafeMutableRawBufferPointer) -> (packet: UnsafeRawBufferPointer, from: sockaddr_in)? {
        var from = sockaddr_in()
        var length = socklen_t(MemoryLayout<sockaddr_in>.size)
        let count = withUnsafeMutablePointer(to: &from) { pointer in
            pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                recvfrom(fd, buffer.baseAddress, buffer.count, 0, $0, &length)
            }
        }
        guard count > 0 else { return nil }
        return (packet: UnsafeRawBufferPointer(rebasing: buffer[0..<count]), from: from)
    }

    static func address(ipv4 text: String, port: UInt16) -> sockaddr_in? {
        var a = sockaddr_in()
        a.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        a.sin_family = sa_family_t(AF_INET)
        a.sin_port = port.bigEndian
        return inet_pton(AF_INET, text, &a.sin_addr) == 1 ? a : nil
    }

    /// Looks up a name such as MY-PC.local. Can block for seconds.
    static func resolve(_ name: String, port: UInt16) -> [sockaddr_in] {
        var hints = addrinfo()
        hints.ai_family = AF_INET
        hints.ai_socktype = SOCK_DGRAM
        var list: UnsafeMutablePointer<addrinfo>?
        guard getaddrinfo(name, nil, &hints, &list) == 0, let first = list else { return [] }
        defer { freeaddrinfo(first) }
        var out: [sockaddr_in] = []
        var entry: UnsafeMutablePointer<addrinfo>? = first
        while let e = entry {
            if e.pointee.ai_family == AF_INET, let sa = e.pointee.ai_addr {
                var a = sa.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { $0.pointee }
                a.sin_port = port.bigEndian
                out.append(a)
            }
            entry = e.pointee.ai_next
        }
        return out
    }
}
