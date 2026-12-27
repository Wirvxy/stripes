import Foundation

/// Finds the PC, keeps the encrypted link alive and moves video, state and input over it.
/// Follows crates/proto/src/client.rs. One instance serves one `start`; make a new one to restart.
final class Connection {
    enum Status {
        /// The PC's first packet has arrived.
        case connected
        /// Nothing heard for two seconds; already looking for the PC again.
        case lost
        /// No answer for a while; still trying.
        case unreachable(localNetworkBlocked: Bool)
    }

    // Set before `start`. All are called on the network thread.
    var onStatus: ((Status) -> Void)?
    var onFrame: ((CompleteFrame) -> Void)?
    /// There is something new for `takeState`. Not repeated until it has been taken.
    var onState: (() -> Void)?
    var onCursorBitmap: ((CursorBitmap) -> Void)?

    /// Silence after which the link counts as dead.
    private static let silenceUs: UInt64 = 2_000_000
    /// Regular feedback also keeps the iPhone's Wi-Fi radio from dozing off.
    private static let feedbackUs: UInt64 = 8_000
    private static let patienceUs: UInt64 = 6_000_000
    private static let helloUs: UInt64 = 100_000
    /// The PC forgets a handshake that is not completed, so do not cling to an old one.
    private static let handshakeUs: UInt64 = 5_000_000
    /// The PC may acknowledge a move just before it reports the new position.
    private static let moveSettlesUs: UInt64 = 150_000

    private struct Link {
        let socket: UDPSocket
        let peer: sockaddr_in
        let sealer: Sealer

        func send(_ message: Data) {
            socket.send(sealer.seal(message), to: peer)
        }
    }

    private let key: Data
    private let port: UInt16
    private let hosts: [String]
    private let meter: StreamMeter

    /// Guards everything below.
    private let lock = NSLock()
    private var stopped = false
    private var link: Link?
    private var settings: StreamSettings
    private var resolved: [sockaddr_in] = []
    private var state: HostState?
    private var statePosted = false
    private var decoderFailed = false
    /// Sent but not acknowledged yet, oldest first.
    private var pending: [InputEvent] = []
    private var nextEvent: UInt32 = 1
    private var cursorSeq: UInt32 = 0
    private var cursorX: UInt16 = 0
    private var cursorY: UInt16 = 0
    private var movedAt: UInt64 = 0

    /// `hosts` are IPv4 addresses or names to look up.
    init(key: Data, port: UInt16, hosts: [String], settings: StreamSettings, meter: StreamMeter) {
        self.key = key
        self.port = port
        self.hosts = hosts
        self.settings = settings
        self.meter = meter
    }

    func start() {
        let thread = Thread { self.run() }
        thread.name = "Stripes network"
        thread.qualityOfService = .userInteractive
        thread.start()
    }

    /// Says goodbye, which also makes the PC release anything still held.
    func stop() {
        lock.lock()
        stopped = true
        let link = self.link
        self.link = nil
        lock.unlock()
        for _ in 0..<3 {
            link?.send(Data([Wire.msgBye]))
        }
    }

    func update(_ settings: StreamSettings) {
        lock.lock()
        self.settings = settings
        lock.unlock()
    }

    /// The decoder cannot go on without a keyframe.
    func requestKeyframe() {
        lock.lock()
        decoderFailed = true
        lock.unlock()
    }

    /// The newest state, and whether the PC has applied every cursor move sent so far.
    func takeState() -> (state: HostState, settled: Bool)? {
        lock.lock()
        defer { lock.unlock() }
        statePosted = false
        guard let state = state else { return nil }
        return (state: state, settled: state.cursorAck == cursorSeq)
    }

    // MARK: Input

    func moveCursor(x: UInt16, y: UInt16) {
        lock.lock()
        cursorX = x
        cursorY = y
        guard let link = self.link else {
            // Nobody to acknowledge this move.
            lock.unlock()
            return
        }
        cursorSeq += 1
        movedAt = nowUs()
        let message = inputMessage()
        lock.unlock()
        link.send(message)
    }

    /// Queues events at the last cursor position and sends them at once. While there is no
    /// connection they are dropped: a click must not land seconds later.
    func send(_ events: [(kind: UInt8, code: UInt16, value: Int32)]) {
        lock.lock()
        guard let link = self.link, !events.isEmpty else {
            lock.unlock()
            return
        }
        for e in events {
            pending.append(InputEvent(id: nextEvent, kind: e.kind, code: e.code, value: e.value, x: cursorX, y: cursorY))
            nextEvent += 1
        }
        let message = inputMessage()
        lock.unlock()
        link.send(message)
    }

    /// Lock held.
    private func inputMessage() -> Data {
        let message = InputMessage(cursorSeq: cursorSeq, x: cursorX, y: cursorY,
                                   events: Array(pending.prefix(Wire.maxEvents)))
        var out = Data(capacity: 10 + 15 * message.events.count)
        message.write(to: &out)
        return out
    }

    // MARK: Network thread

    private var isStopped: Bool {
        lock.lock()
        defer { lock.unlock() }
        return stopped
    }

    private func run() {
        while let (link, opener) = connect() {
            guard adopt(link) else { return }
            let heard = stream(link, opener)
            lock.lock()
            self.link = nil
            let stopped = self.stopped
            lock.unlock()
            if stopped { return }
            if heard { onStatus?(.lost) }
        }
    }

    /// Starts a session on this link. Returns false if `stop` came first.
    private func adopt(_ link: Link) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        if stopped { return false }
        // The PC starts every session with empty counters.
        state = nil
        pending = []
        nextEvent = 1
        cursorSeq = 0
        movedAt = 0
        decoderFailed = false
        self.link = link
        return true
    }

    private func addresses() -> [sockaddr_in] {
        lock.lock()
        defer { lock.unlock() }
        return hosts.compactMap { UDPSocket.address(ipv4: $0, port: port) } + resolved
    }

    private func lookUpNames() {
        let port = self.port
        let names = hosts.filter { UDPSocket.address(ipv4: $0, port: port) == nil }
        guard !names.isEmpty else { return }
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let found = names.flatMap { UDPSocket.resolve($0, port: port) }
            guard let self = self, !found.isEmpty else { return }
            self.lock.lock()
            self.resolved = found
            self.lock.unlock()
        }
    }

    /// Sends the same HELLO to every known address until one answers. The first answer comes over
    /// the fastest route, so this also chooses between the local network and a VPN.
    private func connect() -> (Link, Opener)? {
        let began = nowUs()
        var told = false
        let buffer = UnsafeMutableRawBufferPointer.allocate(byteCount: 2048, alignment: 16)
        defer { buffer.deallocate() }
        while !isStopped {
            lookUpNames()
            // A new socket every round: the old one may be tied to a network that is gone.
            guard let socket = UDPSocket() else {
                Thread.sleep(forTimeInterval: 0.2)
                continue
            }
            let handshake = ClientHandshake(psk: key)
            let round = nowUs()
            while !isStopped, nowUs() - round < Self.handshakeUs {
                // Paced by the clock and not by what arrives, so nobody can make us flood.
                let sent = nowUs()
                let results = addresses().map { socket.send(handshake.hello, to: $0) }
                // One refusal is enough: packets to the PC's VPN address still leave the phone while
                // iOS refuses every address on the local network.
                let blocked = results.contains(.noRoute)
                while nowUs() - sent < Self.helloUs {
                    socket.wait(milliseconds: 20)
                    guard let (packet, from) = socket.receive(into: buffer) else { continue }
                    if let keys = handshake.finish(Data(packet)) {
                        return (Link(socket: socket, peer: from, sealer: keys.sealer), keys.opener)
                    }
                }
                if !told, !isStopped, nowUs() - began > Self.patienceUs {
                    told = true
                    onStatus?(.unreachable(localNetworkBlocked: blocked))
                }
            }
        }
        return nil
    }

    /// Returns when the PC has gone silent or `stop` was called; true if it was heard at all.
    private func stream(_ link: Link, _ opener: Opener) -> Bool {
        var assembler = FrameAssembler()
        var bitmap = CursorBitmap()
        var clock = ClockSync()
        let buffer = UnsafeMutableRawBufferPointer.allocate(byteCount: 2048, alignment: 16)
        defer { buffer.deallocate() }
        var heard = false
        var highest: UInt64 = 0
        var received: UInt32 = 0
        var newestHostUs: UInt64 = 0
        var lastRx = nowUs()
        var lastFeedback: UInt64 = 0

        while !isStopped {
            let idle = nowUs() - lastFeedback
            let rest = idle >= Self.feedbackUs ? 0 : Int32((Self.feedbackUs - idle + 999) / 1000)
            link.socket.wait(milliseconds: assembler.isWaiting ? min(rest, 2) : rest)

            var videoBytes = 0
            // Bounded, so that a flood of packets cannot hold up the feedback.
            for _ in 0..<256 {
                guard let (packet, _) = link.socket.receive(into: buffer) else { break }
                guard let (seq, message) = opener.open(bytes: packet), let type = message.first else { continue }
                let now = nowUs()
                lastRx = now
                highest = max(highest, seq)
                received = received &+ 1
                if !heard {
                    heard = true
                    onStatus?(.connected)
                }
                var r = Reader(message.dropFirst())
                switch type {
                case Wire.msgVideo:
                    videoBytes += message.count
                    guard let header = VideoHeader.read(&r) else { break }
                    for frame in assembler.shard(header, r.rest(), now: now) {
                        onFrame?(frame)
                    }
                case Wire.msgState:
                    // Packets can overtake each other; an older state must not undo a newer one.
                    guard let s = HostState.read(&r), s.hostUs >= newestHostUs else { break }
                    newestHostUs = s.hostUs
                    if s.echoUs != 0 {
                        clock.add(echoUs: s.echoUs, hostUs: s.hostUs, now: now)
                        meter.clock(rttUs: clock.rttUs, offsetUs: clock.offsetUs)
                    }
                    assembler.announce(last: s.lastFrame, now: now)
                    apply(s, now: now)
                case Wire.msgCursorShape:
                    if bitmap.add(&r) { onCursorBitmap?(bitmap) }
                default:
                    break
                }
            }

            if videoBytes > 0 { meter.received(bytes: videoBytes) }
            if takeDecoderFailure() { assembler.requireKey() }
            let now = nowUs()
            if now - lastRx > Self.silenceUs { return heard }

            // Losses are reported as soon as they are noticed, everything else on schedule.
            let nacks = assembler.nacks(now: now, rttUs: UInt64(clock.rttUs), max: Wire.maxNacks)
            let due = now - lastFeedback >= Self.feedbackUs
            guard due || !nacks.isEmpty else { continue }
            let (settings, input) = outgoing(withInput: due)
            let feedback = Feedback(
                clientUs: now, highestSeq: highest, received: received, rttUs: clock.rttUs,
                haveShape: bitmap.isComplete ? bitmap.id : 0, wantKey: assembler.wantKey,
                maxWidth: UInt16(clamping: settings.maxWidth), maxKbps: UInt32(clamping: settings.maxKbps),
                hevc: settings.hevc, nacks: nacks)
            var out = Data(capacity: 40 + 6 * nacks.count)
            feedback.write(to: &out)
            link.send(out)
            if let input = input { link.send(input) }
            if due { lastFeedback = now }
        }
        return heard
    }

    /// The current settings, and any input that may have been lost on the way.
    private func outgoing(withInput: Bool) -> (StreamSettings, Data?) {
        lock.lock()
        defer { lock.unlock() }
        let unacknowledged = !pending.isEmpty || cursorSeq != (state?.cursorAck ?? 0)
        return (settings, withInput && unacknowledged ? inputMessage() : nil)
    }

    private func takeDecoderFailure() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        let failed = decoderFailed
        decoderFailed = false
        return failed
    }

    private func apply(_ s: HostState, now: UInt64) {
        lock.lock()
        pending.removeAll { $0.id <= s.inputAck }
        state = s
        if s.cursorAck == cursorSeq, now > movedAt + Self.moveSettlesUs {
            // Clicks must land where the PC's cursor is, even if somebody moved the real mouse.
            cursorX = s.cursorX
            cursorY = s.cursorY
        }
        let post = !statePosted
        statePosted = true
        lock.unlock()
        if post { onState?() }
    }
}
