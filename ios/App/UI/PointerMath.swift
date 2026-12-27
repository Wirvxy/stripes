// Gesture and coordinate maths for the session screen. Plain value types: no UIKit, no clocks,
// no side effects, so everything here can be unit-tested.
//
// RemoteCursor         Cursor position on the PC as a fraction 0...1. Fractions of a pixel are
//                      kept, so slow movement is never rounded away. `wireX`/`wireY` are the
//                      0...65535 values that RemoteSession.moveCursor expects.
// Viewport             Where the PC picture sits inside the view: aspect fit, zoom 1...6, and
//                      panning that keeps the cursor inside the visible part.
//                      `setLayout(container:visible:)`, `setScreen`, `zoom(by:keeping:)`, `follow`.
// PointerAcceleration  Finger speed in points per second -> gain.
// CursorLead           How far ahead of the finger the cursor is drawn.
// TwoFingerClassifier  Decides once whether two fingers scroll or pinch.
// ScrollAccumulator    Finger travel in points -> whole wheel units (120 = one notch), keeps the
//                      remainder.
// VelocityTracker      Release speed from the last 100 ms of samples.
// Momentum             Exponential slow-down after a scroll: `step(dt)` returns the travel.
// GestureEngine        Raw touches in, GestureActions out. Feed it `began`, `moved`, `ended`,
//                      `cancelAll`, and call `tick` at `deadline`. Times are seconds on any
//                      monotonic clock; points are view points.
import CoreGraphics
import Foundation

enum PointerMode: String, Codable, CaseIterable {
    /// The whole screen is a trackpad; the finger does not have to be on the cursor.
    case trackpad
    /// The cursor goes where the finger is.
    case touch
}

// MARK: - Cursor

struct RemoteCursor: Equatable {
    private(set) var x: Double
    private(set) var y: Double

    init(x: Double = 0.5, y: Double = 0.5) {
        self.x = min(max(x, 0), 1)
        self.y = min(max(y, 0), 1)
    }

    init(wireX: UInt16, wireY: UInt16) {
        x = Double(wireX) / 65535
        y = Double(wireY) / 65535
    }

    var wireX: UInt16 { UInt16((x * 65535).rounded()) }
    var wireY: UInt16 { UInt16((y * 65535).rounded()) }

    /// Position in PC pixels.
    func pixel(on screen: CGSize) -> CGPoint {
        CGPoint(x: x * max(Double(screen.width) - 1, 1), y: y * max(Double(screen.height) - 1, 1))
    }

    /// Moves by a distance in PC pixels and stops at the screen edges.
    mutating func move(dx: Double, dy: Double, on screen: CGSize) {
        guard dx.isFinite, dy.isFinite else { return }
        self = RemoteCursor(
            x: x + dx / max(Double(screen.width) - 1, 1),
            y: y + dy / max(Double(screen.height) - 1, 1)
        )
    }
}

// MARK: - Viewport

struct Viewport: Equatable {
    static let zoomRange: ClosedRange<CGFloat> = 1...6

    private(set) var container: CGSize = .zero
    /// The part of the container that nothing covers, such as the area above the keyboard.
    private(set) var visible: CGRect = .zero
    /// PC pixels.
    private(set) var screen: CGSize = .zero
    private(set) var zoom: CGFloat = 1
    private(set) var origin: CGPoint = .zero

    init() {}

    var isReady: Bool {
        container.width > 0 && container.height > 0 && screen.width > 0 && screen.height > 0
    }

    /// Points per PC pixel.
    var scale: CGFloat {
        guard isReady else { return 1 }
        return min(container.width / screen.width, container.height / screen.height) * zoom
    }

    /// Where the picture goes, in view points.
    var frame: CGRect {
        guard isReady else { return .zero }
        return CGRect(origin: origin, size: CGSize(width: screen.width * scale, height: screen.height * scale))
    }

    func point(for cursor: RemoteCursor) -> CGPoint {
        let p = cursor.pixel(on: screen)
        return CGPoint(x: origin.x + p.x * scale, y: origin.y + p.y * scale)
    }

    /// The cursor position under a point of the view, limited to the PC screen.
    func cursor(at point: CGPoint) -> RemoteCursor {
        guard isReady else { return RemoteCursor() }
        return RemoteCursor(
            x: Double((point.x - origin.x) / scale) / max(Double(screen.width) - 1, 1),
            y: Double((point.y - origin.y) / scale) / max(Double(screen.height) - 1, 1)
        )
    }

    mutating func setLayout(container: CGSize, visible: CGRect) {
        self.container = container
        self.visible = visible
        clamp()
    }

    mutating func setScreen(_ size: CGSize) {
        screen = size
        clamp()
    }

    /// Zooms so that the cursor stays where it is on the phone, as far as the edges allow.
    mutating func zoom(by factor: CGFloat, keeping cursor: RemoteCursor) {
        guard isReady, factor.isFinite, factor > 0 else { return }
        let before = point(for: cursor)
        zoom = min(max(zoom * factor, Self.zoomRange.lowerBound), Self.zoomRange.upperBound)
        let after = point(for: cursor)
        origin.x += before.x - after.x
        origin.y += before.y - after.y
        follow(cursor)
    }

    /// Pans just enough to keep the cursor away from the edges of the visible part.
    mutating func follow(_ cursor: RemoteCursor) {
        guard isReady else { return }
        let p = point(for: cursor)
        let area = visible.insetBy(dx: min(56, visible.width * 0.25), dy: min(56, visible.height * 0.25))
        if p.x < area.minX { origin.x += area.minX - p.x }
        if p.x > area.maxX { origin.x -= p.x - area.maxX }
        if p.y < area.minY { origin.y += area.minY - p.y }
        if p.y > area.maxY { origin.y -= p.y - area.maxY }
        clamp()
    }

    private mutating func clamp() {
        guard isReady else { return }
        let size = CGSize(width: screen.width * scale, height: screen.height * scale)
        origin.x = Self.clamp(origin.x, length: size.width, low: visible.minX, high: visible.maxX)
        origin.y = Self.clamp(origin.y, length: size.height, low: visible.minY, high: visible.maxY)
    }

    /// Centres what fits; otherwise allows panning without showing a gap.
    private static func clamp(_ value: CGFloat, length: CGFloat, low: CGFloat, high: CGFloat) -> CGFloat {
        if length <= high - low {
            return low + (high - low - length) / 2
        }
        return min(max(value, high - length), low)
    }
}

// MARK: - Speed

struct PointerAcceleration: Equatable {
    /// User setting, 1 = normal.
    var speed: Double = 1

    /// Slow movement is slightly slower than the finger for precision, quick swipes go further.
    func gain(pointsPerSecond v: Double) -> Double {
        let t = min(max(v - 80, 0) / 1400, 1)
        return speed * (0.9 + 1.9 * t)
    }
}

/// What is drawn now becomes visible one refresh later. Drawing the cursor where the finger will be
/// by then hides that delay. Only for drawing: the PC always gets the real position.
enum CursorLead {
    /// One refresh at 60 Hz. Predictions further ahead are wrong too often.
    static let longest = 0.018
    /// Points per second. Up to here the user is aiming, and sees exactly what a tap will hit.
    static let aiming = 120.0
    /// From here on the whole prediction counts.
    static let swiping = 360.0

    /// `dx`, `dy`: predicted finger travel in points during the next `dt` seconds.
    static func travel(dx: Double, dy: Double, dt: Double) -> CGVector {
        guard dt > 0, dt <= longest, dx.isFinite, dy.isFinite else { return .zero }
        let speed = (dx * dx + dy * dy).squareRoot() / dt
        let k = min(max((speed - aiming) / (swiping - aiming), 0), 1)
        return CGVector(dx: dx * k, dy: dy * k)
    }
}

struct ScrollAccumulator: Equatable {
    static let unitsPerPoint = 3.0
    /// Smaller steps than this only cost packets.
    static let smallestStep = 10.0

    private var x = 0.0
    private var y = 0.0

    init() {}

    /// Finger travel in points (down and right are positive) to wheel units.
    /// "Natural" moves the page with the finger.
    mutating func add(dx: Double, dy: Double, natural: Bool) -> (dx: Int, dy: Int)? {
        let direction = natural ? 1.0 : -1.0
        x -= dx * Self.unitsPerPoint * direction
        y += dy * Self.unitsPerPoint * direction
        guard abs(x) >= Self.smallestStep || abs(y) >= Self.smallestStep else { return nil }
        let out = (dx: Int(x), dy: Int(y))
        x -= Double(out.dx)
        y -= Double(out.dy)
        return out
    }

    mutating func reset() {
        x = 0
        y = 0
    }
}

struct VelocityTracker {
    private var samples: [(time: TimeInterval, point: CGPoint)] = []

    init() {}

    mutating func reset() {
        samples.removeAll()
    }

    mutating func add(_ point: CGPoint, at time: TimeInterval) {
        samples.append((time, point))
        samples.removeAll { time - $0.time > 0.1 }
    }

    /// Points per second, or zero when the finger rested before it was lifted.
    func velocity(at time: TimeInterval) -> CGVector {
        guard let first = samples.first, let last = samples.last,
              last.time - first.time > 0.01, time - last.time < 0.05 else { return .zero }
        let dt = last.time - first.time
        return CGVector(dx: Double(last.point.x - first.point.x) / dt, dy: Double(last.point.y - first.point.y) / dt)
    }
}

struct Momentum: Equatable {
    static let timeConstant = 0.325
    static let slowest = 40.0
    static let fastest = 6000.0

    private(set) var velocity: CGVector = .zero

    init() {}

    var isActive: Bool { velocity != .zero }

    mutating func start(_ v: CGVector) {
        let speed = hypot(Double(v.dx), Double(v.dy))
        guard speed.isFinite, speed > 150 else {
            velocity = .zero
            return
        }
        let k = min(1, Self.fastest / speed)
        velocity = CGVector(dx: Double(v.dx) * k, dy: Double(v.dy) * k)
    }

    mutating func stop() {
        velocity = .zero
    }

    /// Travel in points during `dt` seconds.
    mutating func step(_ dt: Double) -> CGVector {
        guard isActive, dt > 0 else { return .zero }
        let decay = exp(-dt / Self.timeConstant)
        let k = Self.timeConstant * (1 - decay)
        let travel = CGVector(dx: Double(velocity.dx) * k, dy: Double(velocity.dy) * k)
        velocity = CGVector(dx: Double(velocity.dx) * decay, dy: Double(velocity.dy) * decay)
        if hypot(Double(velocity.dx), Double(velocity.dy)) < Self.slowest {
            velocity = .zero
        }
        return travel
    }
}

// MARK: - Two fingers

enum TwoFingerKind: Equatable { case undecided, scroll, pinch }

struct TwoFingerClassifier: Equatable {
    static let threshold: CGFloat = 8
    /// Enough for an obvious scroll once these fingers can no longer be a two-finger tap.
    static let scrollThreshold: CGFloat = 4

    let startA: CGPoint
    let startB: CGPoint

    func classify(_ a: CGPoint, _ b: CGPoint, mayTap: Bool = true) -> TwoFingerKind {
        let travel = distance(midpoint(startA, startB), midpoint(a, b))
        let spread = abs(distance(a, b) - distance(startA, startB))
        if !mayTap, travel >= Self.scrollThreshold, spread * 2 <= travel { return .scroll }
        guard max(travel, spread) >= Self.threshold else { return .undecided }
        return spread > travel * 1.2 ? .pinch : .scroll
    }
}

func distance(_ a: CGPoint, _ b: CGPoint) -> CGFloat {
    let dx = a.x - b.x, dy = a.y - b.y
    return (dx * dx + dy * dy).squareRoot()
}

func midpoint(_ a: CGPoint, _ b: CGPoint) -> CGPoint {
    CGPoint(x: (a.x + b.x) / 2, y: (a.y + b.y) / 2)
}

// MARK: - Gestures

enum GestureAction: Equatable {
    /// A finger landed: stop any scroll that is still coasting.
    case stopMomentum
    /// Remember the cursor position, so a slightly shaky tap can go back to it.
    case mark
    case restore
    /// Trackpad mode: finger travel in points over `dt` seconds.
    case move(dx: Double, dy: Double, dt: Double)
    /// Touch mode: put the cursor under this view point.
    case moveTo(CGPoint, follow: Bool)
    case click(MouseButton)
    case dragBegan
    case dragEnded
    case scroll(dx: Double, dy: Double)
    case scrollEnded(velocity: CGVector)
    case pinch(factor: CGFloat)
}

struct GestureEngine {
    struct Touch {
        let id: Int
        let point: CGPoint
        init(id: Int, point: CGPoint) {
            self.id = id
            self.point = point
        }
    }

    static let tapSlop: CGFloat = 7
    static let tapTime = 0.28
    static let twoFingerTapTime = 0.40
    /// A touch this soon after a tap, near the same spot, belongs to that tap.
    static let doubleTapGap = 0.25
    static let doubleTapDistance: CGFloat = 45
    static let dragHold = 0.18

    var mode: PointerMode = .trackpad

    private struct Finger {
        let start: CGPoint
        let began: TimeInterval
        var last: CGPoint
        var time: TimeInterval
    }

    private enum Phase: Equatable { case idle, one, two(TwoFingerKind), ignore }

    private var fingers: [Int: Finger] = [:]
    private var phase: Phase = .idle
    private var first = 0
    private var second = 0
    private var travelled = false
    private var mayTap = false
    private var followsTap = false
    private var dragging = false
    private var lastTap: (time: TimeInterval, point: CGPoint)?
    private var classifier = TwoFingerClassifier(startA: .zero, startB: .zero)
    private var centre: CGPoint = .zero
    private var spread: CGFloat = 1
    private var tracker = VelocityTracker()

    init(mode: PointerMode = .trackpad) {
        self.mode = mode
    }

    /// When `tick` must be called: a second tap that is held turns into a drag.
    var deadline: TimeInterval? {
        guard phase == .one, followsTap, !dragging, let f = fingers[first] else { return nil }
        return f.began + Self.dragHold
    }

    /// `stopping`: a scroll was still coasting, so this touch only stops it.
    mutating func began(_ touches: [Touch], at time: TimeInterval, stopping: Bool = false) -> [GestureAction] {
        var out: [GestureAction] = []
        for t in touches {
            fingers[t.id] = Finger(start: t.point, began: time, last: t.point, time: time)
            switch phase {
            case .idle:
                phase = .one
                first = t.id
                travelled = false
                dragging = false
                mayTap = !stopping
                followsTap = false
                if mayTap, let tap = lastTap, time - tap.time < Self.doubleTapGap,
                   distance(tap.point, t.point) < Self.doubleTapDistance {
                    followsTap = true
                }
                out.append(.stopMomentum)
                // The second tap of a double tap must hit the same pixel as the first.
                if mode == .touch, !followsTap {
                    out.append(.moveTo(t.point, follow: false))
                }
                out.append(.mark)
            case .one:
                // Extra fingers must not disturb a drag.
                guard !dragging, let f = fingers[first] else { continue }
                phase = .two(.undecided)
                second = t.id
                followsTap = false
                if travelled { mayTap = false }
                classifier = TwoFingerClassifier(startA: f.last, startB: t.point)
                tracker.reset()
            case .two(let kind):
                if kind == .scroll { out.append(.scrollEnded(velocity: .zero)) }
                phase = .ignore
            case .ignore:
                break
            }
        }
        return out
    }

    /// Pass all touches that moved in one event together.
    mutating func moved(_ touches: [Touch], at time: TimeInterval) -> [GestureAction] {
        var old: Finger?
        for t in touches {
            guard var f = fingers[t.id] else { continue }
            if t.id == first { old = f }
            f.last = t.point
            f.time = time
            fingers[t.id] = f
        }
        switch phase {
        case .one:
            guard let old, let now = fingers[first] else { return [] }
            return movedOne(from: old, to: now)
        case .two(let kind):
            return movedTwo(kind, at: time)
        case .idle, .ignore:
            return []
        }
    }

    private mutating func movedOne(from old: Finger, to now: Finger) -> [GestureAction] {
        var out: [GestureAction] = []
        if !travelled, distance(now.start, now.last) > Self.tapSlop {
            travelled = true
        }
        // Between the second tap and the start of the drag the cursor stays put, so that the
        // drag picks up exactly what the first tap clicked.
        var from = old.last
        if followsTap, !dragging {
            guard travelled else { return [] }
            dragging = true
            from = now.start
            out.append(.dragBegan)
        }
        switch mode {
        case .trackpad:
            let dt = max(now.time - old.time, 1.0 / 240)
            out.append(.move(dx: Double(now.last.x - from.x), dy: Double(now.last.y - from.y), dt: dt))
        case .touch:
            // At once, like the trackpad: a tap goes back to where it started. The picture must
            // not pan yet, though, or the target would slip away from under a shaky tap.
            out.append(.moveTo(now.last, follow: travelled || dragging))
        }
        return out
    }

    private mutating func movedTwo(_ kind: TwoFingerKind, at time: TimeInterval) -> [GestureAction] {
        guard let a = fingers[first]?.last, let b = fingers[second]?.last else { return [] }
        var kind = kind
        if kind == .undecided {
            let began = min(fingers[first]?.began ?? time, fingers[second]?.began ?? time)
            kind = classifier.classify(a, b, mayTap: mayTap && time - began <= Self.twoFingerTapTime)
            guard kind != .undecided else { return [] }
            phase = .two(kind)
            centre = midpoint(classifier.startA, classifier.startB)
            spread = max(distance(classifier.startA, classifier.startB), 1)
        }
        if kind == .scroll {
            let c = midpoint(a, b)
            tracker.add(c, at: time)
            defer { centre = c }
            return [.scroll(dx: Double(c.x - centre.x), dy: Double(c.y - centre.y))]
        }
        let s = max(distance(a, b), 1)
        defer { spread = s }
        return [.pinch(factor: s / spread)]
    }

    mutating func ended(_ touches: [Touch], at time: TimeInterval) -> [GestureAction] {
        var out: [GestureAction] = []
        for t in touches {
            guard let f = fingers.removeValue(forKey: t.id) else { continue }
            switch phase {
            case .one where t.id == first:
                if dragging {
                    dragging = false
                    lastTap = nil
                    out.append(.dragEnded)
                } else if mayTap, !travelled, distance(f.start, t.point) <= Self.tapSlop,
                          time - f.began <= Self.tapTime {
                    lastTap = (time, f.start)
                    out += [.restore, .click(.left)]
                }
                phase = .ignore
            case .two(let kind) where t.id == first || t.id == second:
                let other = fingers[t.id == first ? second : first]
                let start = min(f.began, other?.began ?? f.began)
                if kind == .scroll {
                    out.append(.scrollEnded(velocity: tracker.velocity(at: time)))
                } else if kind == .undecided, mayTap, time - start <= Self.twoFingerTapTime {
                    out += [.restore, .click(.right)]
                }
                lastTap = nil
                phase = .ignore
            default:
                break
            }
            if fingers.isEmpty { phase = .idle }
        }
        return out
    }

    /// The system took the touches away, or the session ended. Never leaves a button held.
    mutating func cancelAll() -> [GestureAction] {
        var out: [GestureAction] = []
        if dragging { out.append(.dragEnded) }
        if phase == .two(.scroll) { out.append(.scrollEnded(velocity: .zero)) }
        fingers.removeAll()
        phase = .idle
        dragging = false
        followsTap = false
        lastTap = nil
        return out
    }

    mutating func tick(at time: TimeInterval) -> [GestureAction] {
        guard let deadline, time >= deadline - 0.001 else { return [] }
        dragging = true
        return [.dragBegan]
    }
}
