import Foundation

/// Message layouts, all little-endian. Mirrors crates/proto/src/wire.rs; change both together.
/// `write(to:)` starts with the message type byte, `read(_:)` starts after it.
enum Wire {
    static let version: UInt8 = 1

    static let kindHello: UInt8 = 1
    static let kindWelcome: UInt8 = 2
    static let kindData: UInt8 = 3

    /// Fits inside a Tailscale / WireGuard tunnel (MTU 1280) without IP fragmentation.
    static let maxDatagram = 1200
    static let header = 9
    static let tag = 16
    static let videoHeader = 28
    static let shard = maxDatagram - header - tag - videoHeader

    static let msgVideo: UInt8 = 0x10
    static let msgCursorShape: UInt8 = 0x12
    static let msgState: UInt8 = 0x13
    static let msgFeedback: UInt8 = 0x20
    static let msgInput: UInt8 = 0x21
    static let msgBye: UInt8 = 0x23

    static let flagKey: UInt8 = 1
    static let flagHEVC: UInt8 = 2
    /// In a NACK: "I have nothing of this frame, send all of it".
    static let allShards: UInt16 = 0xFFFF

    static let buttonDown: UInt8 = 1
    static let buttonUp: UInt8 = 2
    static let wheel: UInt8 = 3
    static let keyDown: UInt8 = 4
    static let keyUp: UInt8 = 5
    static let char: UInt8 = 6

    static let maxNacks = 180
    static let maxEvents = 70
    static let shapeChunk = 1100
    static let maxShapeSide: UInt16 = 512
}

/// Reads integers off the front of a message. Every read returns nil once the bytes run out.
struct Reader {
    fileprivate let data: Data
    fileprivate var position = 0

    init(_ data: Data) {
        self.data = data
    }

    mutating func int<T: FixedWidthInteger>(_ type: T.Type) -> T? {
        let size = T.bitWidth / 8
        let start = position
        guard data.count - start >= size else { return nil }
        var value: UInt64 = 0
        data.withUnsafeBytes { (bytes: UnsafeRawBufferPointer) in
            for i in 0..<size {
                value |= UInt64(bytes[start + i]) << UInt64(8 * i)
            }
        }
        position = start + size
        return T(truncatingIfNeeded: value)
    }

    mutating func rest() -> Data {
        defer { position = data.count }
        return data.dropFirst(position)
    }
}

extension Data {
    mutating func put<T: FixedWidthInteger>(_ value: T) {
        // "Swift.", because Data has a method of the same name.
        Swift.withUnsafeBytes(of: value.littleEndian) { append(contentsOf: $0) }
    }
}

struct VideoHeader {
    var flags: UInt8
    var frame: UInt32
    /// Data shards are 0..<count, parity shards count..<count + parity.
    var shard: UInt16
    var count: UInt16
    var parity: UInt16
    var len: UInt32
    var captureUs: UInt64
    /// Capture-to-encoded time on the PC.
    var encodeUs: UInt32

    var isKey: Bool { flags & Wire.flagKey != 0 }

    func write(to out: inout Data) {
        out.put(Wire.msgVideo)
        out.put(flags)
        out.put(frame)
        out.put(shard)
        out.put(count)
        out.put(parity)
        out.put(len)
        out.put(captureUs)
        out.put(encodeUs)
    }

    static func read(_ r: inout Reader) -> VideoHeader? {
        // Every video packet has this fixed layout. Check and borrow the body once for all
        // eight fields. The caller already consumed the type byte, so offsets can be unaligned.
        let start = r.position
        let size = Wire.videoHeader - 1
        guard r.data.count - start >= size else { return nil }
        r.position += size
        return r.data.withUnsafeBytes { (p: UnsafeRawBufferPointer) in
            VideoHeader(
                flags: p[start],
                frame: UInt32(littleEndian: p.loadUnaligned(fromByteOffset: start + 1, as: UInt32.self)),
                shard: UInt16(littleEndian: p.loadUnaligned(fromByteOffset: start + 5, as: UInt16.self)),
                count: UInt16(littleEndian: p.loadUnaligned(fromByteOffset: start + 7, as: UInt16.self)),
                parity: UInt16(littleEndian: p.loadUnaligned(fromByteOffset: start + 9, as: UInt16.self)),
                len: UInt32(littleEndian: p.loadUnaligned(fromByteOffset: start + 11, as: UInt32.self)),
                captureUs: UInt64(littleEndian: p.loadUnaligned(fromByteOffset: start + 15, as: UInt64.self)),
                encodeUs: UInt32(littleEndian: p.loadUnaligned(fromByteOffset: start + 23, as: UInt32.self)))
        }
    }
}

/// PC to phone: everything needed to resynchronise. The newest one wins.
struct HostState {
    /// Phone clock from the feedback this answers, or 0.
    var echoUs: UInt64
    var hostUs: UInt64
    var inputAck: UInt32
    var cursorAck: UInt32
    var lastFrame: UInt32
    var cursorVisible: Bool
    var cursorShape: UInt32
    var cursorX: UInt16
    var cursorY: UInt16
    var width: UInt16
    var height: UInt16
    var kbps: UInt32

    func write(to out: inout Data) {
        out.put(Wire.msgState)
        out.put(echoUs)
        out.put(hostUs)
        out.put(inputAck)
        out.put(cursorAck)
        out.put(lastFrame)
        out.put(UInt8(cursorVisible ? 1 : 0))
        out.put(cursorShape)
        out.put(cursorX)
        out.put(cursorY)
        out.put(width)
        out.put(height)
        out.put(kbps)
    }

    static func read(_ r: inout Reader) -> HostState? {
        guard let echoUs = r.int(UInt64.self),
              let hostUs = r.int(UInt64.self),
              let inputAck = r.int(UInt32.self),
              let cursorAck = r.int(UInt32.self),
              let lastFrame = r.int(UInt32.self),
              let visible = r.int(UInt8.self),
              let shape = r.int(UInt32.self),
              let x = r.int(UInt16.self),
              let y = r.int(UInt16.self),
              let width = r.int(UInt16.self),
              let height = r.int(UInt16.self),
              let kbps = r.int(UInt32.self)
        else { return nil }
        return HostState(echoUs: echoUs, hostUs: hostUs, inputAck: inputAck, cursorAck: cursorAck,
                         lastFrame: lastFrame, cursorVisible: visible != 0, cursorShape: shape,
                         cursorX: x, cursorY: y, width: width, height: height, kbps: kbps)
    }
}

/// Phone to PC, about 125 times a second. Doubles as ping, config and loss report.
struct Feedback {
    var clientUs: UInt64
    var highestSeq: UInt64
    var received: UInt32
    var rttUs: UInt32
    var haveShape: UInt32
    var wantKey: Bool
    /// Limits picked by the user; 0 = no limit.
    var maxWidth: UInt16
    var maxKbps: UInt32
    var hevc: Bool
    var nacks: [(frame: UInt32, shard: UInt16)]

    func write(to out: inout Data) {
        out.put(Wire.msgFeedback)
        out.put(clientUs)
        out.put(highestSeq)
        out.put(received)
        out.put(rttUs)
        out.put(haveShape)
        out.put(UInt8(wantKey ? 1 : 0))
        out.put(maxWidth)
        out.put(maxKbps)
        out.put(UInt8(hevc ? 1 : 0))
        let sent = nacks.prefix(Wire.maxNacks)
        out.put(UInt8(sent.count))
        for nack in sent {
            out.put(nack.frame)
            out.put(nack.shard)
        }
    }

    static func read(_ r: inout Reader) -> Feedback? {
        guard let clientUs = r.int(UInt64.self),
              let highestSeq = r.int(UInt64.self),
              let received = r.int(UInt32.self),
              let rttUs = r.int(UInt32.self),
              let haveShape = r.int(UInt32.self),
              let wantKey = r.int(UInt8.self),
              let maxWidth = r.int(UInt16.self),
              let maxKbps = r.int(UInt32.self),
              let hevc = r.int(UInt8.self),
              let count = r.int(UInt8.self)
        else { return nil }
        var nacks: [(frame: UInt32, shard: UInt16)] = []
        for _ in 0..<count {
            guard let frame = r.int(UInt32.self), let shard = r.int(UInt16.self) else { return nil }
            nacks.append((frame: frame, shard: shard))
        }
        return Feedback(clientUs: clientUs, highestSeq: highestSeq, received: received, rttUs: rttUs,
                        haveShape: haveShape, wantKey: wantKey != 0, maxWidth: maxWidth, maxKbps: maxKbps,
                        hevc: hevc != 0, nacks: nacks)
    }
}

struct InputEvent {
    var id: UInt32
    /// One of `Wire.buttonDown` ... `Wire.char`.
    var kind: UInt8
    /// Mouse button (0 left, 1 right, 2 middle), virtual key, or UTF-16 unit.
    var code: UInt16
    /// Wheel: low 16 bits vertical, high 16 bits horizontal (120 = one notch).
    var value: Int32
    var x: UInt16
    var y: UInt16

    static func wheelValue(vertical: Int16, horizontal: Int16) -> Int32 {
        Int32(bitPattern: UInt32(UInt16(bitPattern: vertical)) | UInt32(UInt16(bitPattern: horizontal)) << 16)
    }
}

/// Phone to PC. Repeats every event until the PC acknowledges it, so a click is never dropped.
struct InputMessage {
    /// 0 = the phone has not moved the cursor.
    var cursorSeq: UInt32
    var x: UInt16
    var y: UInt16
    var events: [InputEvent]

    func write(to out: inout Data) {
        out.put(Wire.msgInput)
        out.put(cursorSeq)
        out.put(x)
        out.put(y)
        let sent = events.prefix(Wire.maxEvents)
        out.put(UInt8(sent.count))
        for e in sent {
            out.put(e.id)
            out.put(e.kind)
            out.put(e.code)
            out.put(e.value)
            out.put(e.x)
            out.put(e.y)
        }
    }

    static func read(_ r: inout Reader) -> InputMessage? {
        guard let seq = r.int(UInt32.self),
              let x = r.int(UInt16.self),
              let y = r.int(UInt16.self),
              let count = r.int(UInt8.self)
        else { return nil }
        var events: [InputEvent] = []
        for _ in 0..<count {
            guard let id = r.int(UInt32.self),
                  let kind = r.int(UInt8.self),
                  let code = r.int(UInt16.self),
                  let value = r.int(Int32.self),
                  let ex = r.int(UInt16.self),
                  let ey = r.int(UInt16.self)
            else { return nil }
            events.append(InputEvent(id: id, kind: kind, code: code, value: value, x: ex, y: ey))
        }
        return InputMessage(cursorSeq: seq, x: x, y: y, events: events)
    }
}

/// Cursor bitmap, premultiplied BGRA, collected from as many datagrams as it takes.
struct CursorBitmap {
    private(set) var id: UInt32 = 0
    private(set) var width = 0
    private(set) var height = 0
    private(set) var hotX = 0
    private(set) var hotY = 0
    private(set) var bgra = Data()
    /// One flag per chunk, because a resent bitmap repeats them.
    private var have: [Bool] = []

    var isComplete: Bool { !have.isEmpty && !have.contains(false) }

    /// Adds one MSG_CURSOR_SHAPE body. Returns true when this chunk completed the bitmap.
    mutating func add(_ r: inout Reader) -> Bool {
        guard let id = r.int(UInt32.self),
              let w = r.int(UInt16.self),
              let h = r.int(UInt16.self),
              let hx = r.int(UInt16.self),
              let hy = r.int(UInt16.self),
              let off = r.int(UInt32.self)
        else { return false }
        // Ids only grow, so a lower one is a late packet of a cursor already replaced.
        guard id >= self.id, (1...Wire.maxShapeSide).contains(w), (1...Wire.maxShapeSide).contains(h) else {
            return false
        }
        let chunk = r.rest()
        let total = Int(w) * Int(h) * 4
        if id > self.id {
            self.id = id
            width = Int(w)
            height = Int(h)
            hotX = Int(hx)
            hotY = Int(hy)
            bgra = Data(count: total)
            have = [Bool](repeating: false, count: (total + Wire.shapeChunk - 1) / Wire.shapeChunk)
        }
        let start = Int(off)
        guard total == bgra.count, start < total, start % Wire.shapeChunk == 0,
              chunk.count == min(total - start, Wire.shapeChunk),
              !have[start / Wire.shapeChunk]
        else { return false }
        bgra.replaceSubrange(start..<(start + chunk.count), with: chunk)
        have[start / Wire.shapeChunk] = true
        return isComplete
    }
}
