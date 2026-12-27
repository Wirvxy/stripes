import UIKit

/// Full-screen view that turns raw touches into GestureActions. No gesture recognisers, because
/// those hold back movement until they have made up their mind.
final class TouchSurface: UIView {
    /// Called after every touch event and when `lookahead` ends, also with an empty list.
    var onActions: (([GestureAction]) -> Void)?
    /// True while a scroll is still coasting; the next touch then only stops it.
    var isCoasting: () -> Bool = { false }

    var mode: PointerMode {
        get { engine.mode }
        set {
            guard engine.mode != newValue else { return }
            cancelGestures()
            engine.mode = newValue
        }
    }

    /// Uptime of the last touch event.
    private(set) var lastTouch: TimeInterval = 0
    var isTouching: Bool { !ids.isEmpty }
    /// How far a single moving finger will probably get until the next picture is visible, in
    /// points. Only for drawing. Set while `onActions` runs.
    private(set) var lookahead: CGVector = .zero

    private var engine = GestureEngine()
    private var ids: [ObjectIdentifier: Int] = [:]
    private var nextID = 1
    private var timer: Timer?
    private var restTimer: Timer?

    /// A moving finger reports at every refresh. Without news for this long it has stopped.
    private static let restAfter = 0.03

    override init(frame: CGRect) {
        super.init(frame: frame)
        isMultipleTouchEnabled = true
        backgroundColor = .black
        isAccessibilityElement = true
        accessibilityIdentifier = "screen"
        accessibilityLabel = "PC screen"
        accessibilityHint = "Works like a trackpad. Tap to click, tap with two fingers to right-click."
        accessibilityTraits = .allowsDirectInteraction
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) is not used")
    }

    func cancelGestures() {
        ids.removeAll()
        report(engine.cancelAll())
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        let coasting = isCoasting()
        let ordered = touches.sorted { $0.timestamp < $1.timestamp }
        for t in ordered {
            ids[ObjectIdentifier(t)] = nextID
            nextID += 1
        }
        report(engine.began(collect(ordered), at: time(of: ordered), stopping: coasting))
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        let list = Array(touches)
        report(engine.moved(collect(list), at: time(of: list)), lookahead: predictedTravel(list, event))
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        let list = Array(touches)
        let ended = collect(list)
        for t in list { ids[ObjectIdentifier(t)] = nil }
        report(engine.ended(ended, at: time(of: list)))
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        lastTouch = ProcessInfo.processInfo.systemUptime
        cancelGestures()
    }

    private func collect(_ touches: [UITouch]) -> [GestureEngine.Touch] {
        touches.compactMap { t in
            ids[ObjectIdentifier(t)].map { GestureEngine.Touch(id: $0, point: t.location(in: self)) }
        }
    }

    private func time(of touches: [UITouch]) -> TimeInterval {
        let t = touches.map(\.timestamp).max() ?? ProcessInfo.processInfo.systemUptime
        lastTouch = max(lastTouch, t)
        return t
    }

    private func predictedTravel(_ touches: [UITouch], _ event: UIEvent?) -> CGVector {
        guard ids.count == 1, touches.count == 1, let t = touches.first,
              let predicted = event?.predictedTouches(for: t),
              let ahead = predicted.last(where: { $0.timestamp - t.timestamp <= CursorLead.longest })
        else { return .zero }
        let from = t.location(in: self)
        let to = ahead.location(in: self)
        return CursorLead.travel(dx: Double(to.x - from.x), dy: Double(to.y - from.y), dt: ahead.timestamp - t.timestamp)
    }

    private func report(_ actions: [GestureAction], lookahead: CGVector = .zero) {
        timer?.invalidate()
        timer = nil
        restTimer?.invalidate()
        restTimer = nil
        if let deadline = engine.deadline {
            let wait = max(deadline - ProcessInfo.processInfo.systemUptime, 0.001)
            timer = schedule(after: wait, #selector(deadlineReached))
        }
        if lookahead != .zero {
            restTimer = schedule(after: Self.restAfter, #selector(rested))
        }
        self.lookahead = lookahead
        onActions?(actions)
    }

    private func schedule(after wait: TimeInterval, _ action: Selector) -> Timer {
        let t = Timer(timeInterval: wait, target: self, selector: action, userInfo: nil, repeats: false)
        RunLoop.main.add(t, forMode: .common)
        return t
    }

    /// The finger stopped without a last event, so the prediction was wrong.
    @objc private func rested() {
        report([])
    }

    @objc private func deadlineReached() {
        report(engine.tick(at: ProcessInfo.processInfo.systemUptime))
    }
}
