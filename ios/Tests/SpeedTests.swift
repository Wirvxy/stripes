import CoreMedia
import CoreVideo
import VideoToolbox
import XCTest
@testable import PCRemote

/// Benchmarks. Each prints `BENCH name=<name> value=<number> unit=<unit>`, the median of several rounds.
///
/// Only uses what the tag `before-speed` has too, so the same file measures the old and the new code.
/// The figures mean something in an optimised build only:
/// `SWIFT_OPTIMIZATION_LEVEL=-O ENABLE_TESTABILITY=YES`.
final class SpeedTests: XCTestCase {
    private let key = patterned(32, xor: 0x3C)

    private func microseconds(_ body: () throws -> Void) rethrows -> Double {
        let start = DispatchTime.now().uptimeNanoseconds
        try body()
        return Double(DispatchTime.now().uptimeNanoseconds - start) / 1000
    }

    /// The first round only warms up.
    private func report(_ name: String, _ unit: String, rounds: Int = 9, _ round: () throws -> Double) rethrows {
        _ = try round()
        var values: [Double] = []
        for _ in 0..<rounds {
            values.append(try round())
        }
        values.sort()
        print(String(format: "BENCH name=%@ value=%.3f unit=%@", name, values[values.count / 2], unit))
    }

    /// Replay the same ten seconds of 60 FPS arrivals through the production pacer.
    /// One frame per second is delayed by 10 ms, crossing a 60 Hz refresh boundary.
    /// This measures virtual time spent waiting to commit, not GPU or network time.
    func testNative60Pacing() {
        for hz in [60, 120] {
            let period = 1.0 / Double(hz)
            var events: [(time: Double, frame: Int?)] = []
            for n in 0..<600 {
                let jitter = n % 60 == 10 ? 0.010 : 0
                events.append((Double(n) / 60 + 0.008 + jitter, n))
            }
            for tick in 0..<(hz * 10 + 4) {
                events.append((Double(tick) * period + 0.0001, nil))
            }
            events.sort { $0.time < $1.time }
            var pacer = FramePacer()
            var pending: Double?
            var waits: [Double] = []
            var submitted: [(id: UInt64, due: Double)] = []
            for e in events {
                for entry in submitted where entry.due <= e.time { pacer.finished(entry.id) }
                submitted.removeAll { $0.due <= e.time }
                if e.frame != nil {
                    pacer.arrived(at: e.time)
                    pending = e.time
                } else {
                    pacer.ticked(at: e.time - 0.0001, period: period)
                }
                if let arrival = pending, let id = pacer.commit(at: e.time) {
                    waits.append((e.time - arrival) * 1000)
                    pending = nil
                    submitted.append((id, e.time + period))
                }
            }
            XCTAssertNil(pending)
            XCTAssertGreaterThanOrEqual(waits.count, 580)
            let prefix = "pacer60_at_\(hz)hz"
            let mean = waits.reduce(0, +) / Double(max(1, waits.count))
            print(String(format: "BENCH name=%@_mean value=%.4f unit=ms/frame", prefix, mean))
            print("BENCH name=\(prefix)_skipped value=\(600 - waits.count) unit=frames")
            print("BENCH name=\(prefix)_over5ms value=\(waits.filter { $0 > 5 }.count) unit=frames")
        }
    }

    /// Looks like compressed video: random bytes without an accidental start code.
    private func noise(_ count: Int, seed: UInt64) -> Data {
        var rng = XorShift(state: seed)
        var bytes: [UInt8] = []
        bytes.reserveCapacity(count + 8)
        while bytes.count < count {
            var word = rng.next()
            for _ in 0..<8 {
                var byte = UInt8(truncatingIfNeeded: word)
                word >>= 8
                let n = bytes.count
                if byte < 4, n >= 2, bytes[n - 1] == 0, bytes[n - 2] == 0 { byte = 4 }
                bytes.append(byte)
            }
        }
        return Data(bytes[0..<count])
    }

    // MARK: Receiving

    /// One second of video at 60 frames per second as it comes off the network, one parity packet
    /// for every ten: decrypt, read the header, put the frames together.
    private func receive(_ name: String, megabits: Int) {
        let sealer = Sealer(key: key)
        let count = 60
        let size = megabits * 1_000_000 / 8 / count
        var packets: [Data] = []
        for id in 1...count {
            let frame = SplitFrame(frame: UInt32(id), flags: id == 1 ? Spec.flagKey : 0,
                                   data: noise(size, seed: UInt64(id) &* 0x9E37_79B9), group: 10)
            for shard in 0..<frame.shards {
                let (header, payload) = frame.shard(shard)
                var message = Data()
                header.write(to: &message)
                message.append(payload)
                packets.append(sealer.seal(message))
            }
        }
        var complete = 0
        report(name, "us/frame") {
            let opener = Opener(key: key)
            var assembler = FrameAssembler()
            complete = 0
            let time = microseconds {
                for (i, packet) in packets.enumerated() {
                    guard let opened = opener.open(packet) else { continue }
                    var reader = Reader(opened.plain.dropFirst())
                    guard let header = VideoHeader.read(&reader) else { continue }
                    complete += assembler.shard(header, reader.rest(), now: 1_000_000 + UInt64(i)).count
                }
            }
            return time / Double(count)
        }
        XCTAssertEqual(complete, count)
    }

    func testReceive15Mbit() {
        receive("receive_15mbit", megabits: 15)
    }

    func testReceive40Mbit() {
        receive("receive_40mbit", megabits: 40)
    }

    /// Plaintext input, after decryption. A keyframe arrives one packet per poll.
    /// Time all assembly work, including the same checks for gaps as Connection.stream.
    func testKeyframeOnPacedLink() {
        let picture = SplitFrame(frame: 1, flags: Spec.flagKey, data: noise(256 * 1024, seed: 42), group: 10)
        let packets = (0..<picture.shards).map { picture.shard($0) }
        report("assemble_256kb_paced", "us/frame") {
            var assembler = FrameAssembler()
            var complete: [CompleteFrame] = []
            var missing = 0
            let time = microseconds {
                for (i, packet) in packets.enumerated() {
                    let now = UInt64(i) * 250
                    let result = assembler.shard(packet.0, packet.1, now: now)
                    if !result.isEmpty { complete = result }
                    missing += assembler.nacks(now: now, rttUs: 20_000, max: Wire.maxNacks).count
                }
            }
            XCTAssertEqual(missing, 0)
            XCTAssertEqual(complete.first?.data, picture.data)
            return time
        }
    }

    /// One early packet of a 256 KiB keyframe is lost. At 12 Mbit/s each full packet
    /// takes 800 us. Repeats queue behind the original burst, so parity repairs it first.
    /// This measures CPU work, not the simulated time spent waiting for packets.
    func testPacedKeyframeWithLoss() {
        let picture = SplitFrame(frame: 1, flags: Spec.flagKey, data: noise(256 * 1024, seed: 42), group: 10)
        let packets = (0..<picture.shards).map { picture.shard($0) }
        report("assemble_256kb_paced_loss", "us/frame") {
            var assembler = FrameAssembler()
            var complete: [CompleteFrame] = []
            var requests = 0
            let time = microseconds {
                for (i, packet) in packets.enumerated() where i != 3 {
                    let now = 1_000_000 + UInt64(i) * 800
                    let result = assembler.shard(packet.0, packet.1, now: now)
                    if !result.isEmpty { complete = result }
                    requests += assembler.nacks(now: now, rttUs: 24_000, max: Wire.maxNacks).count
                }
            }
            // First report at packet 4, then every 36 packets (> 28 ms), through packet 220.
            XCTAssertEqual(requests, 7)
            XCTAssertEqual(complete.first?.data, picture.data)
            return time
        }
    }

    /// One missing packet delays later small screen updates. Measure the CPU time to
    /// release them when that packet arrives, excluding the network wait itself.
    func testRecoverDelayedUpdates() {
        for depth in [6, 60] {
            let packets = (1...depth + 1).map { id in
                SplitFrame(frame: UInt32(id), flags: id == 1 ? Spec.flagKey : 0,
                           data: noise(512, seed: UInt64(id)), group: 0).shard(0)
            }
            report("release_\(depth)_updates", "us/burst") {
                var elapsed = 0.0
                let repeats = 30
                for _ in 0..<repeats {
                    var assembler = FrameAssembler()
                    for (i, packet) in packets.enumerated() where i != 1 {
                        _ = assembler.shard(packet.0, packet.1, now: UInt64(i) * 16_667)
                    }
                    var frames: [CompleteFrame] = []
                    elapsed += microseconds {
                        frames = assembler.shard(packets[1].0, packets[1].1, now: UInt64(depth + 1) * 16_667)
                    }
                    XCTAssertEqual(frames.count, depth)
                    XCTAssertEqual(frames.last?.data, packets.last?.1)
                }
                return elapsed / Double(repeats)
            }
        }
    }

    // MARK: Decoding

    /// Finding the units of an 83 KB frame (40 Mbit/s) made of four slices.
    func testAnnexB() {
        let startCode = Data([0, 0, 0, 1])
        var frame = Data()
        for slice in 0..<4 {
            frame.append(startCode)
            frame.append(0x41)
            frame.append(noise(20_800, seed: UInt64(slice) + 77))
            frame.append(0x80)
        }
        let repeats = 50
        var units = 0
        report("annexb_83kb", "us/frame") {
            units = 0
            let time = microseconds {
                for _ in 0..<repeats {
                    units += frame.withUnsafeBytes { (p: UnsafeRawBufferPointer) in AnnexB.units(p).count }
                }
            }
            return time / Double(repeats)
        }
        XCTAssertEqual(units, 4 * repeats)
    }

    /// From handing over a frame to getting its picture, one frame at a time.
    private func decode(_ name: String, clip clipName: String, codec: CMVideoCodecType) throws {
        let clip = try readClip(clipName)
        let decoder = VideoDecoder()
        let arrived = DispatchSemaphore(value: 0)
        decoder.onFrame = { _, _ in arrived.signal() }
        var id: UInt32 = 0
        var missing = 0
        func run(_ frame: ClipFrame, timeout: TimeInterval) -> Double {
            id += 1
            let next = CompleteFrame(frame: id, flags: frame.flags, captureUs: 0, encodeUs: 0, data: frame.data)
            return microseconds {
                decoder.decode(next)
                if arrived.wait(timeout: .now() + timeout) == .timedOut { missing += 1 }
            }
        }
        _ = run(clip[0], timeout: 10)
        if missing > 0, codec != kCMVideoCodecType_H264, !VTIsHardwareDecodeSupported(codec) {
            throw XCTSkip("this machine has no decoder for \(clipName)")
        }
        report(name, "ms/frame", rounds: 5) {
            var times: [Double] = []
            for frame in clip where missing < 3 {
                let time = run(frame, timeout: 2)
                // The keyframe is not typical.
                if frame.flags & Spec.flagKey == 0 { times.append(time) }
            }
            times.sort()
            return times.isEmpty ? 0 : times[times.count / 2] / 1000
        }
        XCTAssertEqual(missing, 0, "frames did not come out of the decoder")
    }

    func testDecodeH264() throws {
        try decode("decode_h264_720p", clip: "pattern_h264", codec: kCMVideoCodecType_H264)
    }

    func testDecodeHEVC() throws {
        try decode("decode_hevc_720p", clip: "pattern_hevc", codec: kCMVideoCodecType_HEVC)
    }

    // MARK: Input

    /// Building and encrypting the packet for one click.
    func testSealInput() {
        let sealer = Sealer(key: key)
        let click = InputEvent(id: 7, kind: Wire.buttonDown, code: 0, value: 0, x: 30_000, y: 20_000)
        let repeats = 1000
        var bytes = 0
        report("seal_input", "us/packet") {
            bytes = 0
            let time = microseconds {
                for i in 0..<repeats {
                    let message = InputMessage(cursorSeq: UInt32(i), x: 30_000, y: 20_000, events: [click])
                    var plain = Data()
                    message.write(to: &plain)
                    bytes += sealer.seal(plain).count
                }
            }
            return time / Double(repeats)
        }
        XCTAssertEqual(bytes, repeats * (25 + Spec.header + Spec.tag))
    }
}
