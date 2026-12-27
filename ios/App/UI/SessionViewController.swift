import Combine
import QuartzCore
import UIKit

/// Kept apart from SessionModel, so that new figures redraw one line of text and not the whole
/// screen, twice a second and possibly right when a finger moves.
@MainActor
final class StatsModel: ObservableObject {
    @Published var latest: SessionStats?
}

/// What the SwiftUI controls show, and how they reach the controller.
@MainActor
final class SessionModel: ObservableObject {
    @Published var status: SessionStatus = .connecting
    let stats = StatsModel()
    @Published var keyboardShown = false
    weak var controller: SessionViewController?
}

extension SessionStatus {
    /// Value of the "status" accessibility element.
    var uiKey: String {
        switch self {
        case .connecting: return "connecting"
        case .connected: return "connected"
        case .reconnecting: return "reconnecting"
        case .failed: return "failed"
        }
    }
}

/// Shows the PC picture and turns touches and typing into input for the PC.
final class SessionViewController: UIViewController {
    private let session: RemoteSession
    private let model: SessionModel
    private var input: InputOptions

    private let surface = TouchSurface()
    private let cursorLayer = CALayer()
    private let keys = KeyInputView()

    private var viewport = Viewport()
    private var cursor = RemoteCursor()
    private var marked = RemoteCursor()
    /// Last position the PC was told about, or nil if the PC moved the cursor itself.
    private var sent: RemoteCursor?
    private var hostCursor: CursorState?
    private var cursorSize = CGSize.zero
    private var hotSpot = CGPoint.zero
    /// How far ahead of its real position the cursor is drawn, in points. See CursorLead.
    private var lead = CGVector.zero

    private var scroll = ScrollAccumulator()
    private var momentum = Momentum()
    private var momentumLink: CADisplayLink?
    private var momentumTime: CFTimeInterval = 0

    private var modifiers = ModifierState()
    private var lastClick: TimeInterval = 0
    private var keyboardFrame: CGRect?
    private var running = false
    private var closed = false

    private let clickFeedback = UIImpactFeedbackGenerator(style: .light)
    private let dragFeedback = UIImpactFeedbackGenerator(style: .medium)

    init(target: SessionTarget, stream: StreamSettings, input: InputOptions, model: SessionModel) {
        session = RemoteSession(name: target.name, port: target.port, key: target.key, addresses: target.addresses, settings: stream)
        self.input = input
        self.model = model
        super.init(nibName: nil, bundle: nil)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) is not used")
    }

    private var now: TimeInterval { ProcessInfo.processInfo.systemUptime }

    // MARK: Life cycle

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black
        surface.mode = input.mode
        surface.frame = view.bounds
        surface.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        surface.layer.masksToBounds = true
        view.addSubview(surface)
        keys.frame = CGRect(x: 0, y: 0, width: 1, height: 1)
        view.addSubview(keys)

        surface.layer.addSublayer(session.videoLayer)
        cursorLayer.anchorPoint = .zero
        cursorLayer.zPosition = 1
        cursorLayer.isHidden = true
        cursorLayer.contentsGravity = .resize
        surface.layer.addSublayer(cursorLayer)

        surface.isCoasting = { [weak self] in self?.momentum.isActive ?? false }
        surface.onActions = { [weak self] actions in self?.handle(actions) }
        connectKeyboard()
        connectSession()

        let center = NotificationCenter.default
        center.addObserver(self, selector: #selector(willResignActive), name: UIApplication.willResignActiveNotification, object: nil)
        center.addObserver(self, selector: #selector(didEnterBackground), name: UIApplication.didEnterBackgroundNotification, object: nil)
        center.addObserver(self, selector: #selector(willEnterForeground), name: UIApplication.willEnterForegroundNotification, object: nil)
        center.addObserver(self, selector: #selector(keyboardChanged(_:)), name: UIResponder.keyboardWillChangeFrameNotification, object: nil)
        center.addObserver(self, selector: #selector(keyboardHidden), name: UIResponder.keyboardWillHideNotification, object: nil)
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        start()
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        updateLayout()
    }

    private func start() {
        guard !running, !closed else { return }
        running = true
        UIApplication.shared.isIdleTimerDisabled = true
        clickFeedback.prepare()
        session.start()
    }

    private func pause() {
        guard running else { return }
        running = false
        letGoOfEverything()
        session.stop()
        UIApplication.shared.isIdleTimerDisabled = false
    }

    /// The screen was closed for good.
    func shutDown() {
        keys.onActive = nil
        keys.resignFirstResponder()
        pause()
        closed = true
        session.onStatus = nil
        session.onStats = nil
        session.onScreenSize = nil
        session.onCursor = nil
        session.onCursorShape = nil
        NotificationCenter.default.removeObserver(self)
    }

    func retry() {
        pause()
        model.status = .connecting
        start()
    }

    func apply(stream: StreamSettings, input: InputOptions) {
        if session.settings != stream { session.settings = stream }
        if self.input != input {
            self.input = input
            surface.mode = input.mode
        }
    }

    @objc private func willResignActive() {
        letGoOfEverything()
    }

    @objc private func didEnterBackground() {
        pause()
    }

    @objc private func willEnterForeground() {
        if viewIfLoaded?.window != nil { start() }
    }

    // MARK: Session

    private func connectSession() {
        session.onStatus = { [weak self] status in self?.statusChanged(status) }
        session.onStats = { [weak self] stats in self?.model.stats.latest = stats }
        session.onScreenSize = { [weak self] size in
            guard let self else { return }
            self.viewport.setScreen(size)
            self.viewport.follow(self.cursor)
            self.placeLayers()
        }
        session.onCursor = { [weak self] state in
            guard let self else { return }
            self.hostCursor = state
            self.adoptHostCursor()
        }
        session.onCursorShape = { [weak self] image, hotSpot in
            guard let self else { return }
            self.cursorSize = CGSize(width: image.width, height: image.height)
            self.hotSpot = hotSpot
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            self.cursorLayer.contents = image
            CATransaction.commit()
            self.placeLayers()
        }
        if session.screenSize != .zero { viewport.setScreen(session.screenSize) }
    }

    private func statusChanged(_ status: SessionStatus) {
        guard model.status != status else { return }
        // The PC has let go of everything when the connection dropped, so forget it here too.
        if status != .connected { letGoOfEverything() }
        // A new connection has not been told where the cursor is, so the next click must say it.
        sent = nil
        model.status = status
        var answers = true
        let message: String
        switch status {
        case .connecting: message = "Connecting"
        case .connected: message = "Connected"
        case .reconnecting: message = "Connection lost. Reconnecting"
        case .failed(let reason):
            message = reason
            answers = false
        }
        // A PC that does not answer is no reason to keep the phone awake.
        if running { UIApplication.shared.isIdleTimerDisabled = answers }
        UIAccessibility.post(notification: .announcement, argument: message)
    }

    private func letGoOfEverything() {
        stopMomentum()
        surface.cancelGestures()
        keys.bar.stopRepeating()
        modifiers.reset()
        keys.bar.show(modifiers)
        session.releaseAll()
    }

    // MARK: Layout

    private func updateLayout() {
        var visible = view.bounds
        if let keyboardFrame, let screen = view.window?.screen {
            let covered = view.convert(keyboardFrame, from: screen.coordinateSpace)
            // A floating iPad keyboard does not reach the bottom edge and hides nothing for good.
            if covered.maxY >= view.bounds.maxY - 1, covered.minY < view.bounds.maxY {
                visible.size.height = max(covered.minY, 80)
            }
        }
        viewport.setLayout(container: view.bounds.size, visible: visible)
        viewport.follow(cursor)
        placeLayers()
    }

    private func placeLayers() {
        let density = traitCollection.displayScale > 0 ? traitCollection.displayScale : UIScreen.main.scale
        let scale = viewport.scale
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        let frame = viewport.frame
        if session.videoLayer.contentsScale != density { session.videoLayer.contentsScale = density }
        if session.videoLayer.frame != frame { session.videoLayer.frame = frame }
        cursorLayer.contentsScale = density
        cursorLayer.bounds = CGRect(x: 0, y: 0, width: cursorSize.width * scale, height: cursorSize.height * scale)
        placeCursor()
        CATransaction.commit()
    }

    private var hidesCursor: Bool {
        !(hostCursor?.visible ?? false) || cursorLayer.contents == nil || !viewport.isReady
    }

    /// Call inside a transaction with actions disabled.
    private func placeCursor() {
        var p = viewport.point(for: cursor)
        if lead != .zero {
            // By way of a cursor position, because that stops at the edges like the real one.
            p = viewport.point(for: viewport.cursor(at: CGPoint(x: p.x + lead.dx, y: p.y + lead.dy)))
        }
        cursorLayer.position = CGPoint(x: p.x - hotSpot.x * viewport.scale, y: p.y - hotSpot.y * viewport.scale)
        cursorLayer.isHidden = hidesCursor
    }

    private func drawCursor() {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        placeCursor()
        CATransaction.commit()
    }

    // MARK: Cursor

    /// Sends first, then draws: both happen in the same touch event.
    private func setCursor(_ new: RemoteCursor, follow: Bool) {
        cursor = new
        sendCursor()
        if follow {
            let old = viewport
            viewport.follow(cursor)
            if viewport != old {
                placeLayers()
                return
            }
        }
        drawCursor()
    }

    private func sendCursor() {
        guard sent != cursor else { return }
        sent = cursor
        session.moveCursor(x: cursor.wireX, y: cursor.wireY)
    }

    /// Takes over the PC's position when nobody is touching the phone, for example after someone
    /// used the real mouse.
    @objc private func adoptHostCursor() {
        guard let host = hostCursor else { return }
        if host.settled, !surface.isTouching, now - surface.lastTouch > 0.15,
           host.x != cursor.wireX || host.y != cursor.wireY {
            cursor = RemoteCursor(wireX: host.x, wireY: host.y)
            sent = nil
            viewport.follow(cursor)
            placeLayers()
            return
        }
        // The PC confirms every move, and there is nothing to draw for that.
        if cursorLayer.isHidden != hidesCursor { drawCursor() }
    }

    // MARK: Gestures

    private func handle(_ actions: [GestureAction]) {
        let wasAhead = lead != .zero
        lead = .zero
        for action in actions { handle(action) }
        if wasAhead, lead == .zero { drawCursor() }
        if !surface.isTouching {
            // The PC may have reported its position while the finger was still down.
            NSObject.cancelPreviousPerformRequests(withTarget: self, selector: #selector(adoptHostCursor), object: nil)
            perform(#selector(adoptHostCursor), with: nil, afterDelay: 0.16)
        }
    }

    private func handle(_ action: GestureAction) {
        switch action {
        case .stopMomentum:
            stopMomentum()
        case .mark:
            marked = cursor
        case .restore:
            // Only the trackpad pans during a shaky tap, so only there it has to pan back.
            if cursor != marked { setCursor(marked, follow: surface.mode == .trackpad) }
        case .move(let dx, let dy, let dt):
            guard viewport.isReady else { return }
            let speed = (dx * dx + dy * dy).squareRoot() / dt
            let gain = PointerAcceleration(speed: input.pointerSpeed).gain(pointsPerSecond: speed)
            let k = gain / Double(viewport.scale)
            let ahead = surface.lookahead
            lead = CGVector(dx: Double(ahead.dx) * gain, dy: Double(ahead.dy) * gain)
            var next = cursor
            next.move(dx: dx * k, dy: dy * k, on: viewport.screen)
            setCursor(next, follow: true)
        case .moveTo(let point, let follow):
            guard viewport.isReady else { return }
            lead = surface.lookahead
            setCursor(viewport.cursor(at: point), follow: follow)
        case .click(let button):
            sendCursor()
            session.send(.click(button))
            lastClick = now
            clickFeedback.impactOccurred()
            clickFeedback.prepare()
            consumeModifiers()
        case .dragBegan:
            avoidDoubleClick()
            sendCursor()
            session.buttonDown(.left)
            dragFeedback.impactOccurred()
        case .dragEnded:
            session.buttonUp(.left)
            consumeModifiers()
        case .scroll(let dx, let dy):
            sendWheel(dx: dx, dy: dy)
        case .scrollEnded(let velocity):
            momentum.start(velocity)
            if momentum.isActive {
                startMomentum()
            } else {
                stopMomentum()
                consumeModifiers()
            }
        case .pinch(let factor):
            viewport.zoom(by: factor, keeping: cursor)
            placeLayers()
        }
    }

    /// The tap before a drag has already clicked. Pressing again on the same spot would count as a
    /// double click and open the item, so start a few pixels to the side.
    private func avoidDoubleClick() {
        guard now - lastClick < 0.6 else { return }
        var next = cursor
        next.move(dx: cursor.x < 0.5 ? 6 : -6, dy: 0, on: viewport.screen)
        setCursor(next, follow: false)
    }

    private func sendWheel(dx: Double, dy: Double) {
        guard let step = scroll.add(dx: dx, dy: dy, natural: input.naturalScroll) else { return }
        sendCursor()
        session.wheel(dx: step.dx, dy: step.dy)
    }

    private func startMomentum() {
        momentumLink?.invalidate()
        momentumTime = CACurrentMediaTime()
        // The link keeps this controller alive, but only until the scroll comes to rest.
        let link = CADisplayLink(target: self, selector: #selector(momentumStep(_:)))
        link.add(to: .main, forMode: .common)
        momentumLink = link
    }

    @objc private func momentumStep(_ link: CADisplayLink) {
        let t = CACurrentMediaTime()
        let travel = momentum.step(t - momentumTime)
        momentumTime = t
        sendWheel(dx: Double(travel.dx), dy: Double(travel.dy))
        if !momentum.isActive {
            stopMomentum()
            consumeModifiers()
        }
    }

    private func stopMomentum() {
        momentum.stop()
        momentumLink?.invalidate()
        momentumLink = nil
        scroll.reset()
    }

    // MARK: Keyboard

    func toggleKeyboard() {
        if keys.isFirstResponder {
            keys.resignFirstResponder()
        } else {
            keys.becomeFirstResponder()
        }
    }

    private func connectKeyboard() {
        keys.onText = { [weak self] text in self?.typed(text) }
        keys.onBackspace = { [weak self] in self?.press(VirtualKey.backspace) }
        keys.onActive = { [weak self] active in self?.model.keyboardShown = active }
        keys.bar.onKeyDown = { [weak self] code in self?.session.keyDown(code) }
        keys.bar.onKeyUp = { [weak self] code in
            self?.session.keyUp(code)
            self?.consumeModifiers()
        }
        keys.bar.onModifier = { [weak self] key in self?.modifierTapped(key) }
        keys.bar.onHide = { [weak self] in self?.keys.resignFirstResponder() }
        keys.bar.show(modifiers)
    }

    private func press(_ code: UInt16) {
        session.send(.press(code))
        consumeModifiers()
    }

    private func typed(_ text: String) {
        var plain = ""
        func flush() {
            guard !plain.isEmpty else { return }
            session.type(plain)
            plain = ""
        }
        for c in text {
            if let code = KeyMap.control(c) {
                flush()
                press(code)
            } else if modifiers.makesShortcuts, let code = KeyMap.shortcut(c) {
                flush()
                press(code)
            } else {
                plain += modifiers.isOn(.shift) ? c.uppercased() : String(c)
                if modifiers != ModifierState() {
                    flush()
                    consumeModifiers()
                }
            }
        }
        flush()
    }

    private func modifierTapped(_ key: ModifierKey) {
        switch modifiers.tap(key, at: now) {
        case .press: session.keyDown(key.virtualKey)
        case .release: session.keyUp(key.virtualKey)
        case .none: break
        }
        keys.bar.show(modifiers)
    }

    private func consumeModifiers() {
        let done = modifiers.consume()
        guard !done.isEmpty else { return }
        for key in done { session.keyUp(key.virtualKey) }
        keys.bar.show(modifiers)
    }

    @objc private func keyboardChanged(_ note: Notification) {
        keyboardFrame = note.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect
        updateLayout()
    }

    @objc private func keyboardHidden() {
        keyboardFrame = nil
        updateLayout()
    }
}
