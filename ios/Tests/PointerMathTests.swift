import CoreGraphics
import XCTest
@testable import PCRemote

final class PointerMathTests: XCTestCase {
    private let screen = CGSize(width: 1600, height: 900)
    private let whole = CGRect(x: 0, y: 0, width: 800, height: 400)

    // MARK: Cursor

    func testCursorKeepsWireValues() {
        let values: [UInt16] = [0, 1, 255, 32768, 65534, 65535]
        for v in values {
            let c = RemoteCursor(wireX: v, wireY: 65535 - v)
            XCTAssertEqual(c.wireX, v)
            XCTAssertEqual(c.wireY, 65535 - v)
        }
    }

    func testCursorStopsAtTheEdges() {
        var c = RemoteCursor()
        c.move(dx: 99_999, dy: -99_999, on: screen)
        XCTAssertEqual(c.wireX, 65535)
        XCTAssertEqual(c.wireY, 0)
        let before = c
        c.move(dx: .nan, dy: .infinity, on: screen)
        XCTAssertEqual(c, before)
    }

    func testSlowMovementIsNotRoundedAway() {
        var c = RemoteCursor(x: 0, y: 0)
        for _ in 0..<100 {
            c.move(dx: 0.1, dy: 0.05, on: screen)
        }
        let p = c.pixel(on: screen)
        XCTAssertEqual(Double(p.x), 10, accuracy: 0.001)
        XCTAssertEqual(Double(p.y), 5, accuracy: 0.001)
    }

    // MARK: Viewport

    private func viewport() -> Viewport {
        var v = Viewport()
        v.setLayout(container: whole.size, visible: whole)
        v.setScreen(screen)
        return v
    }

    func testPictureIsFittedAndCentred() {
        XCTAssertEqual(Viewport().frame, .zero, "nothing to show before the sizes are known")
        let f = viewport().frame
        XCTAssertEqual(Double(f.height), 400, accuracy: 0.01)
        XCTAssertEqual(Double(f.width), 711.11, accuracy: 0.01)
        XCTAssertEqual(Double(f.midX), 400, accuracy: 0.01)
        XCTAssertEqual(Double(f.midY), 200, accuracy: 0.01)
    }

    func testPointAndCursorAreInverse() {
        var v = viewport()
        v.zoom(by: 2.5, keeping: RemoteCursor(x: 0.3, y: 0.7))
        let c = RemoteCursor(x: 0.35, y: 0.66)
        let back = v.cursor(at: v.point(for: c))
        XCTAssertEqual(back.x, c.x, accuracy: 1e-6)
        XCTAssertEqual(back.y, c.y, accuracy: 1e-6)
        let outside = v.cursor(at: CGPoint(x: -99_999, y: 99_999))
        XCTAssertEqual(outside.x, 0)
        XCTAssertEqual(outside.y, 1)
    }

    func testZoomIsLimited() {
        var v = viewport()
        let c = RemoteCursor()
        v.zoom(by: 100, keeping: c)
        XCTAssertEqual(v.zoom, 6)
        v.zoom(by: 0.0001, keeping: c)
        XCTAssertEqual(v.zoom, 1)
        let before = v
        let useless: [CGFloat] = [0, -1, .nan, .infinity]
        for factor in useless {
            v.zoom(by: factor, keeping: c)
        }
        XCTAssertEqual(v, before)
    }

    func testZoomKeepsTheCursorInPlace() {
        var v = viewport()
        let c = RemoteCursor()
        let before = v.point(for: c)
        v.zoom(by: 2, keeping: c)
        let after = v.point(for: c)
        XCTAssertEqual(Double(after.x), Double(before.x), accuracy: 0.01)
        XCTAssertEqual(Double(after.y), Double(before.y), accuracy: 0.01)
    }

    func testCornersCanBeReachedWithoutAGap() {
        for x in [0.0, 1.0] {
            for y in [0.0, 1.0] {
                var v = viewport()
                v.zoom(by: 3, keeping: RemoteCursor())
                let corner = RemoteCursor(x: x, y: y)
                v.follow(corner)
                let p = v.point(for: corner)
                XCTAssertTrue(whole.insetBy(dx: -0.01, dy: -0.01).contains(p), "cursor at \(p)")
                XCTAssertLessThanOrEqual(v.frame.minX, 0.01)
                XCTAssertLessThanOrEqual(v.frame.minY, 0.01)
                XCTAssertGreaterThanOrEqual(v.frame.maxX, 799.99)
                XCTAssertGreaterThanOrEqual(v.frame.maxY, 399.99)
            }
        }
    }

    func testCursorStaysAboveTheKeyboard() {
        var v = viewport()
        let visible = CGRect(x: 0, y: 0, width: 800, height: 200)
        v.setLayout(container: whole.size, visible: visible)
        let bottom = RemoteCursor(x: 0.5, y: 1)
        v.follow(bottom)
        XCTAssertLessThanOrEqual(v.point(for: bottom).y, 200.01)
    }

    // MARK: Speed and scrolling

    func testAccelerationGrowsWithSpeedAndIsLimited() {
        let a = PointerAcceleration()
        XCTAssertEqual(a.gain(pointsPerSecond: 0), 0.9, accuracy: 1e-9)
        var last = 0.0
        for v in stride(from: 0.0, through: 3000, by: 50) {
            let g = a.gain(pointsPerSecond: v)
            XCTAssertGreaterThanOrEqual(g, last)
            last = g
        }
        XCTAssertEqual(last, 2.8, accuracy: 1e-9)
        XCTAssertEqual(PointerAcceleration(speed: 2).gain(pointsPerSecond: 0), 1.8, accuracy: 1e-9)
    }

    func testCursorIsDrawnAheadOnlyWhenTheFingerIsQuick() {
        let refresh = 1.0 / 60
        // 60 points per second: aiming.
        XCTAssertEqual(CursorLead.travel(dx: 1, dy: 0, dt: refresh), .zero)
        // 600 points per second: the whole prediction.
        XCTAssertEqual(CursorLead.travel(dx: 6, dy: -8, dt: refresh), CGVector(dx: 6.0, dy: -8.0))
        let between = CursorLead.travel(dx: 4, dy: 0, dt: refresh)
        XCTAssertEqual(Double(between.dx), 2, accuracy: 0.001)
        XCTAssertEqual(CursorLead.travel(dx: 9, dy: 9, dt: 0.05), .zero, "too far ahead to be trusted")
        XCTAssertEqual(CursorLead.travel(dx: 9, dy: 9, dt: 0), .zero)
        XCTAssertEqual(CursorLead.travel(dx: .nan, dy: 9, dt: refresh), .zero)
    }

    func testScrollDirectionAndRemainder() throws {
        var s = ScrollAccumulator()
        XCTAssertNil(s.add(dx: 0, dy: 1, natural: true), "too small to be worth a packet")
        let down = try XCTUnwrap(s.add(dx: 0, dy: 10, natural: true))
        XCTAssertEqual(down.dx, 0)
        XCTAssertEqual(down.dy, 33, "the finger pulls the page down, which is the wheel turning up")

        s.reset()
        XCTAssertEqual(try XCTUnwrap(s.add(dx: 0, dy: 10, natural: false)).dy, -30)
        s.reset()
        XCTAssertEqual(try XCTUnwrap(s.add(dx: 10, dy: 0, natural: true)).dx, -30)

        s.reset()
        var total = 0
        for _ in 0..<100 {
            total += s.add(dx: 0, dy: 1.7, natural: true)?.dy ?? 0
        }
        XCTAssertEqual(Double(total), 510, accuracy: 10, "nothing may be lost to rounding")
    }

    func testVelocity() {
        var t = VelocityTracker()
        XCTAssertEqual(t.velocity(at: 0), .zero)
        for i in 0..<3 {
            t.add(CGPoint(x: 0, y: 10 * i), at: 0.02 * Double(i))
        }
        XCTAssertEqual(Double(t.velocity(at: 0.05).dy), 500, accuracy: 0.001)
        XCTAssertEqual(t.velocity(at: 0.2), .zero, "the finger rested before it was lifted")
    }

    func testMomentumSlowsDownAndEnds() {
        var m = Momentum()
        m.start(CGVector(dx: 100, dy: 0))
        XCTAssertFalse(m.isActive, "a slow release does not coast")
        m.start(CGVector(dx: 0, dy: 1000))
        var travel = 0.0
        var steps = 0
        while m.isActive && steps < 1000 {
            travel += Double(m.step(1.0 / 60).dy)
            steps += 1
        }
        XCTAssertFalse(m.isActive)
        XCTAssertEqual(travel, 312, accuracy: 2)
        m.start(CGVector(dx: 100_000, dy: 0))
        XCTAssertEqual(Double(m.velocity.dx), Momentum.fastest, accuracy: 0.001)
        m.stop()
        XCTAssertEqual(m.step(1), .zero)
    }

    func testTwoFingersScrollOrPinch() {
        let c = TwoFingerClassifier(startA: CGPoint(x: 100, y: 100), startB: CGPoint(x: 200, y: 100))
        XCTAssertEqual(c.classify(CGPoint(x: 101, y: 102), CGPoint(x: 201, y: 102)), .undecided)
        XCTAssertEqual(c.classify(CGPoint(x: 100, y: 120), CGPoint(x: 200, y: 120)), .scroll)
        XCTAssertEqual(c.classify(CGPoint(x: 90, y: 100), CGPoint(x: 210, y: 100)), .pinch)
    }

    func testSlowScrollStartsSoonerOnceItCannotBeATap() {
        let c = TwoFingerClassifier(startA: CGPoint(x: 100, y: 100), startB: CGPoint(x: 200, y: 100))
        let a = CGPoint(x: 100, y: 105), b = CGPoint(x: 200, y: 105)
        XCTAssertEqual(c.classify(a, b), .undecided, "a shaky two-finger tap")
        XCTAssertEqual(c.classify(a, b, mayTap: false), .scroll)
        // Only one finger moved so far. That is how many pinches begin.
        XCTAssertEqual(c.classify(CGPoint(x: 93, y: 100), CGPoint(x: 200, y: 100), mayTap: false), .undecided)
    }
}

/// Raw touches in, actions out. The important promises: no stray clicks, and no button left held.
final class GestureEngineTests: XCTestCase {
    private func touch(_ id: Int, _ x: CGFloat, _ y: CGFloat) -> GestureEngine.Touch {
        GestureEngine.Touch(id: id, point: CGPoint(x: x, y: y))
    }

    private func clicks(_ actions: [GestureAction]) -> [MouseButton] {
        actions.compactMap { action -> MouseButton? in
            if case .click(let button) = action { return button }
            return nil
        }
    }

    func testTapIsALeftClick() {
        var g = GestureEngine()
        XCTAssertEqual(g.began([touch(1, 100, 100)], at: 0), [.stopMomentum, .mark])
        XCTAssertEqual(g.ended([touch(1, 100, 100)], at: 0.1), [.restore, .click(.left)])
    }

    func testShakyTapStillClicksWhereItStarted() {
        var g = GestureEngine()
        _ = g.began([touch(1, 100, 100)], at: 0)
        _ = g.moved([touch(1, 103, 101)], at: 0.02)
        XCTAssertEqual(g.ended([touch(1, 103, 101)], at: 0.1), [.restore, .click(.left)])
    }

    func testRestingAndMovingDoNotClick() {
        var g = GestureEngine()
        _ = g.began([touch(1, 100, 100)], at: 0)
        XCTAssertEqual(g.ended([touch(1, 100, 100)], at: 0.6), [], "a long rest is not a tap")

        _ = g.began([touch(2, 100, 100)], at: 2)
        let moved = g.moved([touch(2, 120, 95)], at: 2.02)
        guard case .move(let dx, let dy, let dt)? = moved.first, moved.count == 1 else {
            return XCTFail("expected one move, got \(moved)")
        }
        XCTAssertEqual(dx, 20, accuracy: 1e-9)
        XCTAssertEqual(dy, -5, accuracy: 1e-9)
        XCTAssertEqual(dt, 0.02, accuracy: 1e-9)
        XCTAssertEqual(g.ended([touch(2, 120, 95)], at: 2.1), [])
    }

    func testTwoFingerTapIsOneRightClick() {
        var g = GestureEngine()
        _ = g.began([touch(1, 100, 100)], at: 0)
        _ = g.began([touch(2, 200, 100)], at: 0.03)
        var out = g.ended([touch(1, 100, 100)], at: 0.12)
        out += g.ended([touch(2, 200, 100)], at: 0.15)
        XCTAssertEqual(clicks(out), [.right])

        out = g.began([touch(3, 100, 100), touch(4, 200, 100)], at: 2)
        out += g.ended([touch(3, 100, 100), touch(4, 200, 100)], at: 2.1)
        XCTAssertEqual(clicks(out), [.right])
    }

    func testTwoFingerScroll() {
        var g = GestureEngine()
        _ = g.began([touch(1, 100, 100), touch(2, 200, 100)], at: 0)
        XCTAssertEqual(g.moved([touch(1, 100, 120), touch(2, 200, 120)], at: 0.02), [.scroll(dx: 0, dy: 20)])
        XCTAssertEqual(g.moved([touch(1, 100, 125), touch(2, 200, 125)], at: 0.04), [.scroll(dx: 0, dy: 5)])
        var out = g.ended([touch(1, 100, 125)], at: 0.05)
        guard case .scrollEnded(let v)? = out.first else { return XCTFail("got \(out)") }
        XCTAssertGreaterThan(v.dy, 0)
        out += g.ended([touch(2, 200, 125)], at: 0.06)
        XCTAssertEqual(clicks(out), [])
    }

    func testPinch() {
        var g = GestureEngine()
        _ = g.began([touch(1, 100, 100), touch(2, 200, 100)], at: 0)
        let out = g.moved([touch(1, 80, 100), touch(2, 220, 100)], at: 0.02)
        guard case .pinch(let factor)? = out.first else { return XCTFail("got \(out)") }
        XCTAssertEqual(Double(factor), 1.4, accuracy: 1e-6)
        XCTAssertEqual(clicks(g.ended([touch(1, 80, 100), touch(2, 220, 100)], at: 0.1)), [])
    }

    private func afterOneTap() -> GestureEngine {
        var g = GestureEngine()
        _ = g.began([touch(1, 100, 100)], at: 0)
        _ = g.ended([touch(1, 100, 100)], at: 0.1)
        return g
    }

    func testDoubleTapIsTwoClicks() {
        var g = afterOneTap()
        _ = g.began([touch(2, 102, 100)], at: 0.2)
        XCTAssertEqual(clicks(g.ended([touch(2, 102, 100)], at: 0.3)), [.left])
    }

    func testDoubleTapAndHoldDrags() throws {
        var g = afterOneTap()
        XCTAssertNil(g.deadline)
        _ = g.began([touch(2, 102, 100)], at: 0.2)
        XCTAssertEqual(try XCTUnwrap(g.deadline), 0.38, accuracy: 1e-9)
        XCTAssertEqual(g.tick(at: 0.3), [])
        XCTAssertEqual(g.tick(at: 0.39), [.dragBegan])
        XCTAssertEqual(g.tick(at: 0.5), [], "the button goes down only once")
        XCTAssertEqual(g.moved([touch(2, 130, 100)], at: 0.6).count, 1)
        XCTAssertEqual(g.ended([touch(2, 130, 100)], at: 0.8), [.dragEnded])
    }

    func testDoubleTapAndMoveDragsWithoutWaiting() {
        var g = afterOneTap()
        _ = g.began([touch(2, 100, 100)], at: 0.2)
        let out = g.moved([touch(2, 120, 100)], at: 0.25)
        XCTAssertEqual(out.first, .dragBegan)
        XCTAssertEqual(out.count, 2)
        XCTAssertEqual(g.ended([touch(2, 120, 100)], at: 0.4), [.dragEnded])
    }

    func testLateOrDistantSecondTapDoesNotDrag() {
        var late = afterOneTap()
        _ = late.began([touch(2, 100, 100)], at: 0.9)
        XCTAssertNil(late.deadline)
        var far = afterOneTap()
        _ = far.began([touch(2, 300, 100)], at: 0.2)
        XCTAssertNil(far.deadline)
    }

    func testInterruptedDragLetsGoOfTheButton() {
        var g = afterOneTap()
        _ = g.began([touch(2, 100, 100)], at: 0.2)
        _ = g.tick(at: 0.4)
        XCTAssertEqual(g.cancelAll(), [.dragEnded])
        XCTAssertEqual(g.ended([touch(2, 100, 100)], at: 0.5), [])
        XCTAssertEqual(g.cancelAll(), [])
        _ = g.began([touch(3, 100, 100)], at: 2)
        XCTAssertEqual(clicks(g.ended([touch(3, 100, 100)], at: 2.1)), [.left], "works again afterwards")
    }

    func testTouchThatStopsScrollingDoesNotClick() {
        var g = GestureEngine()
        _ = g.began([touch(1, 100, 100)], at: 0, stopping: true)
        XCTAssertEqual(g.ended([touch(1, 100, 100)], at: 0.1), [])
    }

    func testThirdFingerCancelsTheTap() {
        var g = GestureEngine()
        _ = g.began([touch(1, 100, 100), touch(2, 200, 100), touch(3, 300, 100)], at: 0)
        let out = g.ended([touch(1, 100, 100), touch(2, 200, 100), touch(3, 300, 100)], at: 0.1)
        XCTAssertEqual(clicks(out), [])
    }

    func testTouchModePutsTheCursorUnderTheFinger() {
        var g = GestureEngine(mode: .touch)
        let start = CGPoint(x: 100, y: 100)
        XCTAssertEqual(g.began([touch(1, 100, 100)], at: 0),
                       [.stopMomentum, .moveTo(start, follow: false), .mark])
        XCTAssertEqual(g.moved([touch(1, 130, 100)], at: 0.02),
                       [.moveTo(CGPoint(x: 130, y: 100), follow: true)])
    }

    func testTouchModeFollowsAtOnceAndAShakyTapGoesBack() {
        var g = GestureEngine(mode: .touch)
        _ = g.began([touch(1, 100, 100)], at: 0)
        XCTAssertEqual(g.moved([touch(1, 102, 100)], at: 0.01),
                       [.moveTo(CGPoint(x: 102, y: 100), follow: false)], "no pan before it is clearly a movement")
        XCTAssertEqual(g.ended([touch(1, 102, 100)], at: 0.1), [.restore, .click(.left)])
        // The second tap of a double tap stays on the pixel of the first.
        XCTAssertEqual(g.began([touch(2, 104, 100)], at: 0.2), [.stopMomentum, .mark])
        XCTAssertEqual(g.moved([touch(2, 106, 100)], at: 0.21), [])
        XCTAssertEqual(g.ended([touch(2, 106, 100)], at: 0.3), [.restore, .click(.left)])
    }

    func testTwoFingerTapStaysARightClickWhenShaky() {
        var g = GestureEngine()
        _ = g.began([touch(1, 100, 100), touch(2, 200, 100)], at: 0)
        XCTAssertEqual(g.moved([touch(1, 100, 105), touch(2, 200, 105)], at: 0.1), [])
        XCTAssertEqual(clicks(g.ended([touch(1, 100, 105), touch(2, 200, 105)], at: 0.2)), [.right])
    }

    func testSlowScrollAfterRestingFingers() {
        var g = GestureEngine()
        _ = g.began([touch(1, 100, 100), touch(2, 200, 100)], at: 0)
        XCTAssertEqual(g.moved([touch(1, 100, 105), touch(2, 200, 105)], at: 0.5), [.scroll(dx: 0, dy: 5)])
        XCTAssertEqual(clicks(g.ended([touch(1, 100, 105), touch(2, 200, 105)], at: 0.6)), [])
    }
}

final class KeyMapTests: XCTestCase {
    func testKeys() {
        XCTAssertEqual(KeyMap.control("\n"), 0x0D)
        XCTAssertEqual(KeyMap.control("\t"), 0x09)
        XCTAssertNil(KeyMap.control("a"))
        XCTAssertEqual(KeyMap.shortcut("c"), 0x43)
        XCTAssertEqual(KeyMap.shortcut("C"), 0x43)
        XCTAssertEqual(KeyMap.shortcut("5"), 0x35)
        XCTAssertNil(KeyMap.shortcut("é"))
    }

    func testModifierHoldsForOneKeyAndLocksOnDoubleTap() {
        var m = ModifierState()
        XCTAssertEqual(m.tap(.control, at: 0), .press)
        XCTAssertTrue(m.makesShortcuts)
        XCTAssertEqual(m.consume(), [.control])
        XCTAssertFalse(m.isOn(.control))

        XCTAssertEqual(m.tap(.alt, at: 10), .press)
        XCTAssertEqual(m.tap(.alt, at: 10.2), ModifierState.Change.none)
        XCTAssertEqual(m.level(.alt), .locked)
        XCTAssertEqual(m.consume(), [], "a locked modifier stays")
        XCTAssertEqual(m.tap(.alt, at: 11), .release)

        XCTAssertEqual(m.tap(.shift, at: 20), .press)
        XCTAssertFalse(m.makesShortcuts, "Shift alone still types text")
        XCTAssertEqual(m.tap(.shift, at: 21), .release)
    }
}
