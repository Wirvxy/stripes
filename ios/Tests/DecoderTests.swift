import CoreMedia
import CoreVideo
import VideoToolbox
import XCTest
@testable import PCRemote

/// Runs the recorded test pattern through the app's real decoder.
///
/// The pattern is 1280x720: red and green on top, blue and white below, and a black 60 px square
/// moving along the horizontal centre line.
final class DecoderTests: XCTestCase {
    private let frameCount = 120

    /// Collects what the decoder reports, from whatever queue it uses.
    private final class Sink {
        private let lock = NSLock()
        private let arrived = DispatchSemaphore(value: 0)
        private var frames: [(CVPixelBuffer, UInt32, UInt64)] = []
        private var requests = 0

        init(_ decoder: VideoDecoder) {
            decoder.onFrame = { [weak self] buffer, frame in
                guard let self = self else { return }
                self.lock.lock()
                self.frames.append((buffer, frame.frame, frame.captureUs))
                self.lock.unlock()
                self.arrived.signal()
            }
            decoder.onNeedKeyframe = { [weak self] in
                guard let self = self else { return }
                self.lock.lock()
                self.requests += 1
                self.lock.unlock()
            }
        }

        func next(timeout: TimeInterval) -> (buffer: CVPixelBuffer, frame: UInt32, captureUs: UInt64)? {
            guard arrived.wait(timeout: .now() + timeout) == .success else { return nil }
            lock.lock()
            defer { lock.unlock() }
            return frames.removeFirst()
        }

        var keyframeRequests: Int {
            lock.lock()
            defer { lock.unlock() }
            return requests
        }
    }

    private func complete(_ id: Int, _ frame: ClipFrame) -> CompleteFrame {
        CompleteFrame(frame: UInt32(id), flags: frame.flags, captureUs: UInt64(id) * 16_667, encodeUs: 0, data: frame.data)
    }

    private func checkColours(_ buffer: CVPixelBuffer, _ name: String) throws {
        let corners: [(String, Int, Int, RGB)] = [
            ("top left red", 320, 180, RGB(r: 255, g: 0, b: 0)),
            ("top right green", 960, 180, RGB(r: 0, g: 255, b: 0)),
            ("bottom left blue", 320, 540, RGB(r: 0, g: 0, b: 255)),
            ("bottom right white", 960, 540, RGB(r: 255, g: 255, b: 255)),
        ]
        for (place, x, y, want) in corners {
            let got = try pixel(buffer, x: x, y: y)
            XCTAssertTrue(got.isClose(to: want, within: 30), "\(name), \(place): got \(got), expected \(want)")
        }
    }

    /// Centre of the black square on the centre line, if it is visible.
    private func squareCentre(_ buffer: CVPixelBuffer) throws -> Int? {
        let black = RGB(r: 0, g: 0, b: 0)
        var hits: [Int] = []
        for x in stride(from: 4, to: 1280, by: 8) {
            let colour = try pixel(buffer, x: x, y: 360)
            if colour.isClose(to: black, within: 60) {
                hits.append(x)
            }
        }
        guard let first = hits.first, let last = hits.last, last - first <= 80 else { return nil }
        return (first + last) / 2
    }

    private func checkClip(_ name: String, codec: CMVideoCodecType, label: String) throws {
        let clip = try readClip(name)
        XCTAssertEqual(clip.count, frameCount)
        XCTAssertEqual(clip.filter { $0.flags & Spec.flagKey != 0 }.count, 1)
        XCTAssertEqual((clip.first?.flags ?? 0) & Spec.flagKey, Spec.flagKey, "the clip must start with a keyframe")

        let decoder = VideoDecoder()
        let sink = Sink(decoder)
        var times: [Double] = []
        var centres = Set<Int>()
        for (i, frame) in clip.enumerated() {
            let start = DispatchTime.now().uptimeNanoseconds
            decoder.decode(complete(i + 1, frame))
            // One in, one out: a decoder that holds frames back would add their length as delay.
            guard let out = sink.next(timeout: i == 0 ? 10 : 3) else {
                if i == 0 && !VTIsHardwareDecodeSupported(codec) && codec != kCMVideoCodecType_H264 {
                    throw XCTSkip("this machine has no \(label) decoder, so \(label) was NOT tested")
                }
                XCTFail("\(label): frame \(i + 1) did not come out of the decoder")
                return
            }
            times.append(Double(DispatchTime.now().uptimeNanoseconds - start) / 1e6)
            XCTAssertEqual(out.frame, UInt32(i + 1), "frames must come out in order")
            XCTAssertEqual(CVPixelBufferGetWidth(out.buffer), 1280)
            XCTAssertEqual(CVPixelBufferGetHeight(out.buffer), 720)
            if i == 0 || i == clip.count - 1 {
                try checkColours(out.buffer, "\(label) frame \(i + 1)")
            }
            if let centre = try squareCentre(out.buffer) {
                centres.insert(centre)
            }
        }
        XCTAssertGreaterThan(centres.count, 10, "\(label): the square should be seen moving")
        XCTAssertEqual(sink.keyframeRequests, 0)
        let steady = times.dropFirst().sorted()
        if let worst = steady.last {
            print(String(format: "%@ decode on this machine: median %.2f ms, worst %.2f ms",
                         label, steady[steady.count / 2], worst))
        }
    }

    func testH264() throws {
        try checkClip("pattern_h264", codec: kCMVideoCodecType_H264, label: "H.264")
    }

    func testHEVC() throws {
        try checkClip("pattern_hevc", codec: kCMVideoCodecType_HEVC, label: "HEVC")
    }

    /// A delayed packet can release several consecutive pictures together. The clip has
    /// one keyframe, so losing a reference in a burst can also damage later pictures.
    func testH264BurstsKeepEveryReferenceAndTimestamp() throws {
        let clip = try readClip("pattern_h264")
        XCTAssertEqual(clip.count, frameCount)
        let decoder = VideoDecoder()
        let sink = Sink(decoder)
        let burst = 4
        for start in stride(from: 0, to: clip.count, by: burst) {
            let indices = start..<min(start + burst, clip.count)
            for i in indices {
                decoder.decode(complete(i + 1, clip[i]))
            }
            for i in indices {
                let out = try XCTUnwrap(sink.next(timeout: i == 0 ? 10 : 3))
                XCTAssertEqual(out.frame, UInt32(i + 1))
                XCTAssertEqual(out.captureUs, UInt64(i + 1) * 16_667)
                if i == clip.count - 1 {
                    try checkColours(out.buffer, "last frame after bursts")
                }
            }
        }
        XCTAssertEqual(sink.keyframeRequests, 0)
    }

    /// Broken data must lead to a keyframe request, never to a crash, and the next keyframe must fix it.
    func testCorruptedFramesAskForAKeyframe() throws {
        let clip = try readClip("pattern_h264")
        let key = try XCTUnwrap(clip.first)
        let decoder = VideoDecoder()
        let sink = Sink(decoder)
        decoder.decode(complete(1, key))
        XCTAssertEqual(sink.next(timeout: 10)?.frame, 1)
        XCTAssertEqual(sink.keyframeRequests, 0)

        var rng = XorShift(state: 0x9E37_79B9_7F4A_7C15)
        // Never zero, so no start code can appear by accident.
        let noise = Data((0..<3000).map { _ in UInt8(rng.next() % 255) + 1 })
        let startCode = Data([0, 0, 0, 1])
        let broken: [(UInt8, Data)] = [
            // First, because the decoder skips what follows an error: this one reaches VideoToolbox.
            (0, startCode + Data([0x41]) + noise),          // a picture made of noise
            (0, noise),                                     // no start code at all
            (0, startCode),                                 // an empty unit
            (Spec.flagKey, startCode + Data([0x67])),       // a parameter set with nothing in it
            (Spec.flagKey, Data(key.data.prefix(60))),      // a keyframe that was cut off
        ]
        for (i, item) in broken.enumerated() {
            decoder.decode(CompleteFrame(frame: UInt32(i + 2), flags: item.0, captureUs: 0, encodeUs: 0, data: item.1))
        }
        let deadline = Date().addingTimeInterval(5)
        while sink.keyframeRequests == 0 && Date() < deadline {
            Thread.sleep(forTimeInterval: 0.01)
        }
        XCTAssertGreaterThan(sink.keyframeRequests, 0, "a broken frame must ask for a keyframe")

        decoder.decode(complete(100, key))
        var recovered = false
        // Pictures salvaged from the broken frames may still come out first.
        while let out = sink.next(timeout: 5) {
            if out.frame == 100 {
                try checkColours(out.buffer, "after recovery")
                recovered = true
                break
            }
        }
        XCTAssertTrue(recovered, "the next keyframe must be shown again")
    }

    func testDeltaFrameAfterResetAsksForAKeyframe() throws {
        let clip = try readClip("pattern_h264")
        try XCTSkipIf(clip.count < 2, "clip is too short")
        let decoder = VideoDecoder()
        let sink = Sink(decoder)
        decoder.decode(complete(1, clip[0]))
        XCTAssertNotNil(sink.next(timeout: 10))
        decoder.reset()
        decoder.decode(complete(2, clip[1]))
        let deadline = Date().addingTimeInterval(5)
        while sink.keyframeRequests == 0 && Date() < deadline {
            Thread.sleep(forTimeInterval: 0.01)
        }
        XCTAssertGreaterThan(sink.keyframeRequests, 0)
    }
}
