import Foundation

struct CompleteFrame {
    let frame: UInt32
    let flags: UInt8
    let captureUs: UInt64
    let encodeUs: UInt32
    /// Annex B.
    let data: Data

    var isKey: Bool { flags & Wire.flagKey != 0 }
    var isHEVC: Bool { flags & Wire.flagHEVC != 0 }
}

private func elapsed(_ from: UInt64, _ to: UInt64) -> UInt64 {
    to > from ? to - from : 0
}

private func ceilDiv(_ a: Int, _ b: Int) -> Int {
    (a + b - 1) / b
}

/// `dst` must be at least as long as `src`. Works on whole words, so it stays cheap in debug builds.
private func xor(_ dst: inout Data, with src: Data) {
    dst.withUnsafeMutableBytes { (d: UnsafeMutableRawBufferPointer) in
        src.withUnsafeBytes { (s: UnsafeRawBufferPointer) in
            let count = min(d.count, s.count)
            var i = 0
            while i + 8 <= count {
                let v = d.loadUnaligned(fromByteOffset: i, as: UInt64.self)
                    ^ s.loadUnaligned(fromByteOffset: i, as: UInt64.self)
                d.storeBytes(of: v, toByteOffset: i, as: UInt64.self)
                i += 8
            }
            while i < count {
                d[i] ^= s[i]
                i += 1
            }
        }
    }
}

/// One frame while its shards arrive.
private final class PartialFrame {
    var header: VideoHeader?
    var data = Data()
    // On an ordered stream, firstMissing alone describes everything we have. Allocate
    // the four tables only when a gap, parity packet or repeat request actually needs them.
    private(set) var firstMissing = 0
    private(set) var count = 0
    private var later: [Bool] = []
    private var parity: [Data?] = []
    private var groupMissing: [Int] = []
    private var nacked: [UInt64] = []
    // Every shard before checkedThrough has either arrived or already been requested.
    // Only a retry can make one of those requests necessary again.
    private var checkedThrough = 0
    private var oldestRequest = UInt64.max
    var top = 0
    let born: UInt64
    var lastRx: UInt64
    private var nackedAll: UInt64 = 0

    init(born: UInt64) {
        self.born = born
        lastRx = born
    }

    var isComplete: Bool { count > 0 && firstMissing == count }
    var isKey: Bool { header?.isKey ?? false }
    /// Charge the entire reservation, even while only a prefix has arrived.
    var length: Int { Int(header?.len ?? 0) }

    func begin(_ h: VideoHeader) {
        data = Data(capacity: Int(h.len))
        count = Int(h.count)
        header = h
    }

    func has(_ i: Int) -> Bool {
        i < firstMissing || (!later.isEmpty && later[i])
    }

    func requestMissing(frame: UInt32, newest: UInt32, now: UInt64, silence: UInt64, again: UInt64,
                        limit: Int, into want: inout [(frame: UInt32, shard: UInt16)]) {
        guard !isComplete, want.count < limit else { return }
        let quiet = elapsed(lastRx, now) > silence
        if header == nil {
            if quiet, nackedAll == 0 || elapsed(nackedAll, now) > again {
                nackedAll = now
                want.append((frame, Wire.allShards))
            }
            return
        }
        let end = quiet || frame < newest ? count : top
        guard firstMissing < end else { return }
        // On a paced link a single gap can remain open for hundreds of polls. Look at
        // just the new suffix until the oldest request is due at the current RTT.
        if oldestRequest == 0 || elapsed(oldestRequest, now) > again {
            checkedThrough = 0
            oldestRequest = .max
        }
        let start = max(firstMissing, checkedThrough)
        guard start < end else { return }
        if nacked.isEmpty { nacked = [UInt64](repeating: 0, count: count) }
        for i in start..<end where !has(i) {
            if nacked[i] == 0 || elapsed(nacked[i], now) > again {
                guard want.count < limit else {
                    checkedThrough = i
                    return
                }
                nacked[i] = now
                want.append((frame, UInt16(i)))
            }
            oldestRequest = min(oldestRequest, nacked[i])
        }
        checkedThrough = end
    }

    func put(_ i: Int, _ bytes: Data) {
        let start = i * Wire.shard
        if start == data.count {
            // Ordered video only writes the bytes once. The first out-of-order
            // shard switches to random access, filling the unwritten tail then.
            data.append(bytes)
        } else {
            if data.count < length { data.count = length }
            data.withUnsafeMutableBytes { (target: UnsafeMutableRawBufferPointer) in
                bytes.withUnsafeBytes { (source: UnsafeRawBufferPointer) in
                    // `isValid` has made sure that it fits.
                    guard start + source.count <= target.count, let to = target.baseAddress, let from = source.baseAddress
                    else { return }
                    memcpy(to + start, from, source.count)
                }
            }
        }
        if i == firstMissing {
            firstMissing += 1
            while firstMissing < later.count, later[firstMissing] { firstMissing += 1 }
        } else {
            if later.isEmpty { later = [Bool](repeating: false, count: count) }
            later[i] = true
        }
        if !parity.isEmpty {
            let j = i % parity.count
            groupMissing[j] -= 1
            if groupMissing[j] == 1 { repair(j) }
        }
    }

    func putParity(_ j: Int, _ bytes: Data, groups: Int) {
        // Parity normally follows the data, by which time a complete frame has already
        // been delivered. Count the remaining holes once if parity arrived before that.
        if parity.isEmpty {
            parity = [Data?](repeating: nil, count: groups)
            groupMissing = [Int](repeating: 0, count: groups)
            for i in firstMissing..<count where !has(i) {
                groupMissing[i % groups] += 1
            }
        }
        guard groupMissing[j] > 0 else { return }
        parity[j] = Data(bytes)
        repair(j)
    }

    /// Rebuilds the one missing shard of group `j` if its parity has arrived.
    private func repair(_ j: Int) {
        guard groupMissing[j] == 1, var sum = parity[j] else { return }
        parity[j] = nil
        var hole = 0
        for i in stride(from: j, to: count, by: parity.count) {
            if has(i) {
                let start = i * Wire.shard
                xor(&sum, with: data[start..<min(start + Wire.shard, data.count)])
            } else {
                hole = i
            }
        }
        put(hole, sum.prefix(min(length - hole * Wire.shard, Wire.shard)))
    }
}

/// Reorders, repairs, re-requests and hands out frames in decode order.
/// Port of crates/proto/src/assembler.rs; keep them in step. Used from the network thread only.
struct FrameAssembler {
    private static let maxFrame = 8 << 20
    /// Upper limit for all unfinished frames together.
    private static let maxHeld = 4 * maxFrame
    /// Further behind than this, a fresh keyframe is quicker than catching up.
    private static let maxAhead: UInt32 = 120
    /// Packets this close together may just be reordered, so wait before asking again.
    private static let reorderUs: UInt64 = 2_000
    /// Silence after which the end of a frame counts as lost. A quarter round trip is added,
    /// because on a slow link the gap between two packets of one frame is several milliseconds.
    private static let quietUs: UInt64 = 3_000

    // Consecutive shards normally belong to the same frame. Any insertion,
    // removal or eviction invalidates this shortcut automatically.
    private var recent: PartialFrame?
    private var frames: [UInt32: PartialFrame] = [:] {
        didSet { recent = nil }
    }
    private var heldBytes = 0
    /// Next frame to hand out; nil while waiting for a keyframe.
    private var next: UInt32?
    private var newest: UInt32 = 0
    /// Last frame handed out. Nothing at or before it is ever accepted again.
    private var shown: UInt32 = 0
    /// Frames given up on; each one cost a keyframe.
    private(set) var lost: UInt32 = 0

    init() {}

    var wantKey: Bool { next == nil }
    /// True while a frame is known to exist but has not fully arrived.
    var isWaiting: Bool { !frames.isEmpty }

    /// Size of a parity shard: a full shard, or the whole frame when it is smaller than one.
    private static func parityLength(_ length: Int) -> Int {
        min(length, Wire.shard)
    }

    private static func isValid(_ h: VideoHeader, payload: Int) -> Bool {
        let length = Int(h.len)
        guard h.frame != UInt32.max, length > 0, length <= maxFrame, Int(h.count) == ceilDiv(length, Wire.shard), h.parity <= h.count else {
            return false
        }
        if h.shard < h.count {
            return payload == min(length - Int(h.shard) * Wire.shard, Wire.shard)
        }
        return h.shard - h.count < h.parity && payload == parityLength(length)
    }

    /// The PC says it has sent frames up to `last`; notice any we never heard of.
    mutating func announce(last: UInt32, now: UInt64) {
        guard last > newest else { return }
        if let next = next {
            if last > next, last - next > Self.maxAhead {
                giveUp()
            } else {
                addPlaceholders(after: max(newest, next == 0 ? 0 : next - 1), through: last, now: now)
            }
        }
        newest = last
    }

    private mutating func addPlaceholders(after known: UInt32, through last: UInt32, now: UInt64) {
        guard last > known else { return }
        for f in (known + 1)...last where frames[f] == nil {
            frames[f] = PartialFrame(born: now)
        }
    }

    mutating func shard(_ h: VideoHeader, _ payload: Data, now: UInt64) -> [CompleteFrame] {
        guard h.frame > shown, Self.isValid(h, payload: payload.count) else { return [] }
        // Small updates often fit one packet. Its optional parity is an exact copy, so
        // either packet suffices. Leave gaps and keyframe jumps to the normal path.
        if h.count == 1, frames.isEmpty, h.frame >= newest, h.frame == next || (next == nil && h.isKey) {
            newest = h.frame
            shown = h.frame
            next = h.frame + 1
            return [CompleteFrame(frame: h.frame, flags: h.flags, captureUs: h.captureUs, encodeUs: h.encodeUs, data: Data(payload))]
        }
        announce(last: h.frame, now: now)
        // Keep what follows a keyframe that is still arriving; anything else is undecodable.
        if next == nil, !h.isKey, !frames.contains(where: { $0.key < h.frame && $0.value.isKey }) {
            return []
        }
        let p: PartialFrame
        if let recent, recent.header?.frame == h.frame {
            p = recent
        } else if let begun = frames[h.frame] {
            p = begun
            recent = p
        } else {
            p = PartialFrame(born: now)
            frames[h.frame] = p
            recent = p
        }
        if let known = p.header {
            guard known.len == h.len, known.parity == h.parity else { return [] }
        } else {
            guard heldBytes + Int(h.len) <= Self.maxHeld else {
                lost += 1
                next = nil
                frames = [:]
                heldBytes = 0
                return []
            }
            p.begin(h)
            heldBytes += p.length
        }
        p.lastRx = now
        if p.isComplete { return [] }
        if h.shard < h.count {
            let i = Int(h.shard)
            p.top = max(p.top, i)
            if p.has(i) { return [] }
            p.put(i, payload)
        } else {
            p.top = Int(h.count)
            p.putParity(Int(h.shard - h.count), payload, groups: Int(h.parity))
        }
        // A complete keyframe is always handed out at once. A complete delta waits for
        // its predecessor, so there is no need to search the backlog for a ready frame.
        guard p.isComplete, p.isKey || h.frame == next else { return [] }
        return drain(from: p)
    }

    private mutating func drain(from first: PartialFrame) -> [CompleteFrame] {
        var out: [CompleteFrame] = []
        var current: PartialFrame? = first
        while let p = current, p.isComplete, let h = p.header {
            frames.removeValue(forKey: h.frame)
            heldBytes -= p.length
            // Only a keyframe jump can leave older entries or gaps without placeholders.
            // When a missing shard unlocks a run of deltas, visit each frame just once.
            let jumped = next != h.frame
            if jumped, !frames.isEmpty {
                retainFrames { id, _ in id > h.frame }
            }
            shown = h.frame
            next = h.frame + 1
            out.append(CompleteFrame(frame: h.frame, flags: h.flags, captureUs: h.captureUs, encodeUs: h.encodeUs, data: p.data))
            if newest - h.frame > Self.maxAhead {
                giveUp()
                break
            }
            if jumped { addPlaceholders(after: h.frame, through: newest, now: p.lastRx) }
            current = frames[h.frame + 1]
        }
        return out
    }

    private mutating func giveUp() {
        lost += 1
        requireKey()
    }

    /// Also called when the decoder reports an error: nothing but a keyframe helps then.
    mutating func requireKey() {
        next = nil
        retainFrames { _, p in p.isKey }
    }

    private mutating func retainFrames(_ keep: (UInt32, PartialFrame) -> Bool) {
        frames = frames.filter { keep($0.key, $0.value) }
        heldBytes = frames.values.reduce(0) { $0 + $1.length }
    }

    /// Call every few milliseconds. Returns the shards to ask for again.
    mutating func nacks(now: UInt64, rttUs: UInt64, max limit: Int) -> [(frame: UInt32, shard: UInt16)] {
        if let next = next, let p = frames[next], elapsed(p.born, now) > 60_000 + 3 * rttUs {
            giveUp()
        }
        guard !frames.isEmpty else { return [] }
        let silence = Self.quietUs + rttUs / 4
        var want: [(frame: UInt32, shard: UInt16)] = []
        let again = rttUs + 2 * Self.reorderUs
        if frames.count == 1, let p = frames[newest] {
            p.requestMissing(frame: newest, newest: newest, now: now, silence: silence, again: again,
                             limit: limit, into: &want)
            return want
        }
        for f in frames.keys.sorted() {
            if want.count >= limit { break }
            frames[f]?.requestMissing(frame: f, newest: newest, now: now, silence: silence, again: again,
                                      limit: limit, into: &want)
        }
        return want
    }
}
