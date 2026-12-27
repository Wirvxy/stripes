import CoreVideo
import Foundation
import XCTest
@testable import PCRemote

// Protocol constants written out again on purpose: the tests must not trust the app's own copy.
enum Spec {
    static let maxDatagram = 1200
    static let header = 9
    static let tag = 16
    static let videoHeader = 28
    static let shard = 1147
    static let flagKey: UInt8 = 1
    static let flagHEVC: UInt8 = 2
    static let allShards: UInt16 = 0xFFFF
}

extension Data {
    init(hex: String) {
        self.init()
        var high: UInt8?
        for c in hex.utf8 {
            let v: UInt8
            switch c {
            case 48...57: v = c - 48
            case 65...70: v = c - 55
            case 97...102: v = c - 87
            default: continue
            }
            if let h = high {
                append(h << 4 | v)
                high = nil
            } else {
                high = v
            }
        }
    }

    var hexString: String { map { String(format: "%02x", $0) }.joined() }
}

/// Bytes i ^ mask for i in 0..<count, as in the Rust vector test.
func patterned(_ count: Int, xor mask: UInt8 = 0) -> Data {
    Data((0..<count).map { UInt8(truncatingIfNeeded: $0) ^ mask })
}

final class BundleToken {}

func resource(_ name: String, _ ext: String) throws -> Data {
    let bundle = Bundle(for: BundleToken.self)
    let url = bundle.url(forResource: name, withExtension: ext)
        ?? bundle.url(forResource: name, withExtension: ext, subdirectory: "Fixtures")
    return try Data(contentsOf: XCTUnwrap(url, "\(name).\(ext) is not in the test bundle"))
}

struct ClipFrame {
    let flags: UInt8
    let data: Data
}

/// Clip format of crates/mockhost: repeated [length u32 LE][flags u8][Annex B data].
func readClip(_ name: String) throws -> [ClipFrame] {
    let bytes = [UInt8](try resource(name, "pcrv"))
    var frames: [ClipFrame] = []
    var i = 0
    while i + 5 <= bytes.count {
        let n = Int(bytes[i]) | Int(bytes[i + 1]) << 8 | Int(bytes[i + 2]) << 16 | Int(bytes[i + 3]) << 24
        let end = i + 5 + n
        XCTAssertLessThanOrEqual(end, bytes.count, "clip is cut off")
        guard end <= bytes.count else { break }
        frames.append(ClipFrame(flags: bytes[i + 4], data: Data(bytes[(i + 5)..<end])))
        i = end
    }
    return frames
}

/// xorshift64, the same generator the Rust tests use.
struct XorShift {
    var state: UInt64

    mutating func next() -> UInt64 {
        state ^= state << 13
        state ^= state >> 7
        state ^= state << 17
        return state
    }

    mutating func chance(_ p: Double) -> Bool {
        Double(next() % 1_000_000) / 1e6 < p
    }
}

/// Host side frame splitter, following crates/proto/src/video.rs.
struct SplitFrame {
    let header: VideoHeader
    let data: Data
    private let bytes: [UInt8]
    private let parity: [[UInt8]]

    init(frame: UInt32, flags: UInt8, data: Data, group: Int) {
        let bytes = [UInt8](data)
        let count = (bytes.count + Spec.shard - 1) / Spec.shard
        let groups = group == 0 ? 0 : (count + group - 1) / group
        var parity = [[UInt8]](repeating: [UInt8](repeating: 0, count: min(bytes.count, Spec.shard)), count: groups)
        if groups > 0 {
            for shard in 0..<count {
                let start = shard * Spec.shard
                let end = min(start + Spec.shard, bytes.count)
                let j = shard % groups
                for k in start..<end {
                    parity[j][k - start] ^= bytes[k]
                }
            }
        }
        self.bytes = bytes
        self.data = data
        self.parity = parity
        header = VideoHeader(flags: flags, frame: frame, shard: 0, count: UInt16(count), parity: UInt16(groups),
                             len: UInt32(bytes.count), captureUs: 0, encodeUs: 0)
    }

    var count: UInt16 { header.count }
    var shards: UInt16 { header.count + header.parity }

    func shard(_ index: UInt16) -> (VideoHeader, Data) {
        var h = header
        h.shard = index
        if index < header.count {
            let start = Int(index) * Spec.shard
            return (h, Data(bytes[start..<min(start + Spec.shard, bytes.count)]))
        }
        return (h, Data(parity[Int(index - header.count)]))
    }
}

struct RGB: CustomStringConvertible {
    let r: Double
    let g: Double
    let b: Double

    var description: String { String(format: "(%.0f, %.0f, %.0f)", r, g, b) }

    func isClose(to o: RGB, within tolerance: Double) -> Bool {
        abs(r - o.r) <= tolerance && abs(g - o.g) <= tolerance && abs(b - o.b) <= tolerance
    }
}

/// Reads one pixel of an NV12 buffer as RGB (BT.709, limited range).
func pixel(_ buffer: CVPixelBuffer, x: Int, y: Int) throws -> RGB {
    XCTAssertEqual(CVPixelBufferGetPixelFormatType(buffer), kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange)
    XCTAssertEqual(CVPixelBufferLockBaseAddress(buffer, .readOnly), kCVReturnSuccess)
    defer { CVPixelBufferUnlockBaseAddress(buffer, .readOnly) }
    let luma = try XCTUnwrap(CVPixelBufferGetBaseAddressOfPlane(buffer, 0))
    let chroma = try XCTUnwrap(CVPixelBufferGetBaseAddressOfPlane(buffer, 1))
    let yRow = CVPixelBufferGetBytesPerRowOfPlane(buffer, 0)
    let cRow = CVPixelBufferGetBytesPerRowOfPlane(buffer, 1)
    let lumaByte = luma.load(fromByteOffset: y * yRow + x, as: UInt8.self)
    let cbByte = chroma.load(fromByteOffset: (y / 2) * cRow + (x / 2) * 2, as: UInt8.self)
    let crByte = chroma.load(fromByteOffset: (y / 2) * cRow + (x / 2) * 2 + 1, as: UInt8.self)
    let yy = (Double(lumaByte) - 16) / 219
    let cb = (Double(cbByte) - 128) / 224
    let cr = (Double(crByte) - 128) / 224
    func clamp(_ v: Double) -> Double { min(max(v, 0), 1) * 255 }
    return RGB(r: clamp(yy + 1.5748 * cr),
               g: clamp(yy - 0.1873 * cb - 0.4681 * cr),
               b: clamp(yy + 1.8556 * cb))
}
