import Foundation

/// Finds the units between Annex B start codes (00 00 01 or 00 00 00 01).
enum AnnexB {
    static func units(_ p: UnsafeRawBufferPointer) -> [Range<Int>] {
        var out: [Range<Int>] = []
        var start: Int?

        func finish(at limit: Int) {
            guard let from = start else { return }
            var end = limit
            // A unit never ends in a zero byte, so these belong to the next start code.
            while end > from, p[end - 1] == 0 { end -= 1 }
            if end > from { out.append(from..<end) }
        }

        // A start code ends in 01, and memchr finds those many bytes at a time.
        guard let base = p.baseAddress else { return [] }
        var i = 2
        while i < p.count, let hit = memchr(base + i, 1, p.count - i) {
            i = base.distance(to: UnsafeRawPointer(hit))
            if p[i - 1] == 0, p[i - 2] == 0 {
                finish(at: i - 2)
                start = i + 1
            }
            i += 1
        }
        finish(at: p.count)
        return out
    }
}

/// What the decoder needs to know about one unit of an H.264 or HEVC frame.
enum UnitKind {
    case parameterSet(order: Int)
    case picture
    /// Delimiters, filler and SEI: of no use to VideoToolbox.
    case other

    init(firstByte: UInt8, hevc: Bool) {
        if hevc {
            switch (firstByte >> 1) & 0x3F {
            case 0...31: self = .picture
            case 32: self = .parameterSet(order: 0)
            case 33: self = .parameterSet(order: 1)
            case 34: self = .parameterSet(order: 2)
            default: self = .other
            }
        } else {
            switch firstByte & 0x1F {
            case 1...5: self = .picture
            case 7: self = .parameterSet(order: 0)
            case 8: self = .parameterSet(order: 1)
            default: self = .other
            }
        }
    }
}
