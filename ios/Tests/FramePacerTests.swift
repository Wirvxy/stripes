import CoreVideo
import XCTest
@testable import PCRemote

final class FramePacerTests: XCTestCase {
    /// A real iPhone can report presentation while holding a non-recursive layer lock.
    /// The simulator doesn't deliver that callback, so exercise the same handoff here.
    @MainActor
    func testPresentationDoesNotReenterTheDisplayCallback() {
        let renderer = VideoRenderer()
        let generation = renderer.start()
        defer { renderer.stop() }
        let callbacks = DispatchQueue(label: "Simulated Core Animation callback")
        let inside = DispatchSpecificKey<Bool>()
        callbacks.setSpecific(key: inside, value: true)
        let shown = expectation(description: "reported all visible frames")
        shown.expectedFulfillmentCount = 120
        renderer.onShown = { atUs, captureUs in
            XCTAssertNil(DispatchQueue.getSpecific(key: inside), "still inside the display callback")
            XCTAssertEqual(atUs, captureUs + 20_000)
            shown.fulfill()
        }
        callbacks.sync {
            for id in UInt64(1)...240 {
                let capture = id * 16_667
                let finished = renderer.presentationHandler(id: id, captureUs: capture, generation: generation)
                // A dropped frame releases its slot without reporting display time.
                finished(id.isMultiple(of: 2) ? capture + 20_000 : 0)
            }
        }
        withExtendedLifetime(renderer) { wait(for: [shown], timeout: 5) }
    }

    @MainActor
    func testOldVideoCannotReenterAfterReturningFromBackground() throws {
        let renderer = VideoRenderer()
        let shown = expectation(description: "only the new session reports presentation")
        renderer.onShown = { _, capture in
            XCTAssertEqual(capture, 200)
            shown.fulfill()
        }
        let old = renderer.start()
        let previous = renderer.presentationHandler(id: 1, captureUs: 100, generation: old)
        renderer.stop()
        let current = renderer.start()
        defer { renderer.stop() }
        XCTAssertNotEqual(old, current)

        // A decoder may finish asynchronously after its session has closed.
        var buffer: CVPixelBuffer?
        XCTAssertEqual(CVPixelBufferCreate(nil, 32, 32, kCVPixelFormatType_32BGRA, nil, &buffer), kCVReturnSuccess)
        renderer.submit(try XCTUnwrap(buffer), captureUs: 100, generation: old)
        XCTAssertEqual(renderer.videoSize, .zero)

        // Both sessions can have a frame 1. The new callback runs on the same serial
        // queue, so waiting for it also lets the stale one run without a timed sleep.
        previous(1_000)
        renderer.presentationHandler(id: 1, captureUs: 200, generation: current)(2_000)
        wait(for: [shown], timeout: 5)
    }

    /// Plays a stream against a display. Each frame is seen `lag` refreshes after it was sent.
    /// Returns when frames were sent, and the longest wait between arrival and sending.
    private func play(refresh: Double, arrivals: [Double], lag: Double) -> (sent: [Double], longestWait: Double) {
        var pacer = FramePacer()
        var sent: [Double] = []
        var showing: [(id: UInt64, at: Double)] = []
        var waiting: Double?
        var longest = 0.0
        var next = 0
        let step = 0.0005
        var nextTick = 0.0
        var now = 0.0
        let end = (arrivals.last ?? 0) + 0.2
        while now < end {
            if now >= nextTick {
                pacer.ticked(at: nextTick, period: refresh)
                nextTick += refresh
            }
            for shown in showing where shown.at <= now { pacer.finished(shown.id) }
            showing.removeAll { $0.at <= now }
            while next < arrivals.count, arrivals[next] <= now {
                // Only the newest frame waits.
                waiting = arrivals[next]
                next += 1
            }
            if let arrived = waiting, let id = pacer.commit(at: now) {
                waiting = nil
                sent.append(now)
                longest = max(longest, now - arrived)
                showing.append((id: id, at: now + lag * refresh))
            }
            now += step
        }
        return (sent: sent, longestWait: longest)
    }

    private func steady(fps: Double, seconds: Double) -> [Double] {
        (0..<Int(fps * seconds)).map { 0.004 + Double($0) / fps }
    }

    func testSixtyHertzDisplayShowsEveryFrame() {
        let arrivals = steady(fps: 60, seconds: 2)
        let result = play(refresh: 1.0 / 60, arrivals: arrivals, lag: 1.9)
        XCTAssertGreaterThanOrEqual(result.sent.count, arrivals.count - 3)
        XCTAssertLessThan(result.longestWait, 1.0 / 60 + 0.002, "a frame may wait for one refresh at most")
    }

    func testProMotionDrawsWithoutWaiting() {
        let arrivals = steady(fps: 60, seconds: 2)
        let result = play(refresh: 1.0 / 120, arrivals: arrivals, lag: 1.9)
        XCTAssertGreaterThanOrEqual(result.sent.count, arrivals.count - 1)
        XCTAssertLessThan(result.longestWait, 0.002)
    }

    func testABurstNeverQueues() {
        // Five frames at the same moment: the first refresh takes one, the next takes the newest.
        let result = play(refresh: 1.0 / 60, arrivals: [0.004, 0.0041, 0.0042, 0.0043, 0.0044], lag: 1.5)
        XCTAssertLessThanOrEqual(result.sent.count, 2)
    }

    func testOneFramePerRefresh() {
        var pacer = FramePacer()
        pacer.ticked(at: 10, period: 0.02)
        XCTAssertNotNil(pacer.commit(at: 10.001))
        XCTAssertNil(pacer.commit(at: 10.019))
        // No tick arrived for this refresh; the clock alone must be enough.
        XCTAssertNotNil(pacer.commit(at: 10.021))
    }

    func testCarriesOnWhenTheDisplayNeverReportsBack() {
        var pacer = FramePacer()
        pacer.ticked(at: 0, period: 0.01)
        XCTAssertNotNil(pacer.commit(at: 0.001))
        XCTAssertNotNil(pacer.commit(at: 0.011))
        XCTAssertNil(pacer.commit(at: 0.021), "two frames are on their way")
        XCTAssertNotNil(pacer.commit(at: 0.300))
    }

    func testFinishedFramesMakeRoom() {
        var pacer = FramePacer()
        pacer.ticked(at: 0, period: 0.01)
        let first = pacer.commit(at: 0.001)
        XCTAssertNotNil(pacer.commit(at: 0.011))
        XCTAssertNil(pacer.commit(at: 0.021))
        if let first = first { pacer.finished(first) }
        XCTAssertNotNil(pacer.commit(at: 0.022))
    }

    func testNewerPictureUsesTheSameSlotAfterDrawableWait() {
        var pacer = FramePacer()
        pacer.ticked(at: 0, period: 1.0 / 60)
        pacer.arrived(at: 0.003)
        let id = pacer.commit(at: 0.003)
        XCTAssertNotNil(id)
        pacer.arrived(at: 0.019)
        pacer.replacedWhileWaiting(at: 0.021)
        if let id { pacer.finished(id) }
        pacer.arrived(at: 0.025)
        XCTAssertNil(pacer.commit(at: 0.026), "already used this refresh")
        XCTAssertNotNil(pacer.commit(at: 0.034))
    }

    func testLostCallbacksCannotFreezeFourteenFrames() {
        var pacer = FramePacer()
        pacer.ticked(at: 0, period: 1.0 / 60)
        let first = pacer.commit(at: 0.001)
        XCTAssertNotNil(pacer.commit(at: 0.018))
        XCTAssertNil(pacer.commit(at: 0.051))
        XCTAssertNotNil(pacer.commit(at: 0.068))
        if let first { pacer.finished(first) }
        XCTAssertNil(pacer.commit(at: 0.069), "late callback cannot reopen this refresh")
    }

    // MARK: Getting back on time

    /// 60 frames per second on a 60 Hz display, driven like VideoRenderer does it. `extra` is one
    /// additional frame early on, which shares a refresh with another. Returns the wait of each
    /// frame sent, and the number of the frame.
    private func drive(frames: Int, phase: Double, extra: Double) -> [(frame: Int, wait: Double)] {
        let refresh = 1.0 / 60
        var pacer = FramePacer()
        var events: [(at: Double, frame: Int?)] = []
        for i in 0..<frames {
            events.append((at: Double(i) * refresh + phase, frame: i))
        }
        events.append((at: refresh + extra, frame: -1))
        for i in 0..<(frames + 5) {
            events.append((at: Double(i) * refresh + 0.0001, frame: nil))
        }
        events.sort { $0.at < $1.at }
        var waiting: (frame: Int, at: Double)?
        var sent: [(frame: Int, wait: Double)] = []
        for event in events {
            if let frame = event.frame {
                waiting = (frame: frame, at: event.at)
                pacer.arrived(at: event.at)
            } else {
                pacer.ticked(at: event.at - 0.0001, period: refresh)
            }
            if let next = waiting, let id = pacer.commit(at: event.at) {
                waiting = nil
                sent.append((frame: next.frame, wait: event.at - next.at))
                pacer.finished(id)
            }
        }
        XCTAssertNil(waiting, "the last frame must always be shown")
        return sent
    }

    func testOneSkippedFrameEndsAPermanentDelay() {
        // The extra frame takes the refresh of frame 1, so that and every later frame has to wait.
        let sent = drive(frames: 60, phase: 0.008, extra: 0.004)
        XCTAssertGreaterThan(sent.first { $0.frame == 1 }?.wait ?? 0, 0.005)
        for item in sent where item.frame >= 5 {
            XCTAssertLessThan(item.wait, 0.001, "frame \(item.frame) is still late")
        }
        XCTAssertEqual(sent.filter { $0.frame >= 0 }.count, 59, "exactly one frame is skipped")
    }

    func testTheLastFrameIsShownEvenIfItWasToBeSkipped() {
        // Ends at every point around the skipped frame; `drive` checks that nothing is left over.
        for frames in 2...30 {
            let sent = drive(frames: frames, phase: 0.008, extra: 0.004)
            XCTAssertEqual(sent.last?.frame, frames - 1)
        }
    }
}
