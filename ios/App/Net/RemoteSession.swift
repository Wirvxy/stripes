import CoreGraphics
import Foundation
import QuartzCore
import UIKit

enum SessionStatus: Equatable {
    case connecting, connected, reconnecting, failed(String)
}

struct SessionStats: Equatable {
    var fps: Double
    /// Megabits per second.
    var mbps: Double
    var roundTripMs: Double
    /// nil until a frame has really been shown.
    var captureToDisplayMs: Double?
    var videoSize: CGSize
}

struct CursorState: Equatable {
    /// 0...65535 across the PC screen.
    var x: UInt16
    var y: UInt16
    var visible: Bool
    /// True when the host has applied every move sent so far, so x and y may be adopted.
    var settled: Bool
}

enum MouseButton: UInt16 {
    case left = 0, right = 1, middle = 2
}

/// Both edges of a complete tap are known now. Queue them together without waiting for a timer.
enum InputTap {
    case click(MouseButton)
    case press(UInt16)

    func events(heldButtons: inout Set<UInt16>, heldKeys: inout Set<UInt16>)
        -> [(kind: UInt8, code: UInt16, value: Int32)] {
        switch self {
        case .click(let button):
            heldButtons.remove(button.rawValue)
            return [(Wire.buttonDown, button.rawValue, 0), (Wire.buttonUp, button.rawValue, 0)]
        case .press(let key):
            heldKeys.remove(key)
            return [(Wire.keyDown, key, 0), (Wire.keyUp, key, 0)]
        }
    }
}

/// One PC on screen: video, cursor and input. Use from the main thread; callbacks arrive there too,
/// and never after `stop`.
///
/// Leaves the PC when the app goes to the background and comes back by itself afterwards.
/// After `.failed` it keeps trying, so `.connected` can still follow.
final class RemoteSession {
    /// Add to a view and keep `frame` and `contentsScale` up to date. The video fills the layer.
    let videoLayer: CAMetalLayer
    /// PC pixels, `.zero` until known.
    private(set) var screenSize: CGSize = .zero

    var onStatus: ((SessionStatus) -> Void)?
    /// About twice a second.
    var onStats: ((SessionStats) -> Void)?
    var onScreenSize: ((CGSize) -> Void)?
    var onCursor: ((CursorState) -> Void)?
    /// The image in PC pixels and its hot spot.
    var onCursorShape: ((CGImage, CGPoint) -> Void)?

    /// Takes effect live.
    var settings: StreamSettings {
        didSet { connection?.update(settings) }
    }

    private let port: UInt16
    private let key: Data
    private let hosts: [String]
    private let renderer: VideoRenderer
    private let meter = StreamMeter()
    private var connection: Connection?
    private var status: SessionStatus?
    private var cursor: CursorState?
    private var heldButtons = Set<UInt16>()
    private var heldKeys = Set<UInt16>()
    private var statsTimer: Timer?
    private var statsAt: UInt64 = 0
    /// Started by the user and not stopped since.
    private var wanted = false
    private var observers: [NSObjectProtocol] = []

    init(name: String, port: UInt16, key: Data, addresses: [String], settings: StreamSettings) {
        self.port = port
        self.key = key
        self.settings = settings
        // Windows answers to NAME.local on the same network, whatever address it has today.
        let local = "\(name).local"
        hosts = PairingCode.isName(name) && !addresses.contains(local) ? addresses + [local] : addresses
        let renderer = VideoRenderer()
        self.renderer = renderer
        videoLayer = renderer.layer

        let meter = self.meter
        renderer.onShown = { at, captureUs in
            meter.shown(atUs: at, captureUs: captureUs)
        }
        let center = NotificationCenter.default
        observers.append(center.addObserver(
            forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: nil
        ) { [weak self] _ in self?.enteredBackground() })
        observers.append(center.addObserver(
            forName: UIApplication.willEnterForegroundNotification, object: nil, queue: nil
        ) { [weak self] _ in self?.enteringForeground() })
        observers.append(center.addObserver(
            forName: UIApplication.didBecomeActiveNotification, object: nil, queue: nil
        ) { [weak self] _ in self?.becameActive() })
    }

    deinit {
        for observer in observers {
            NotificationCenter.default.removeObserver(observer)
        }
        connection?.stop()
        renderer.stop()
    }

    func start() {
        wanted = true
        close()
        status = nil
        open(.connecting)
    }

    /// Releases held input and says goodbye. `start` works again afterwards.
    func stop() {
        wanted = false
        close()
        status = nil
    }

    // MARK: Input

    func moveCursor(x: UInt16, y: UInt16) {
        connection?.moveCursor(x: x, y: y)
    }

    func send(_ tap: InputTap) {
        let events = tap.events(heldButtons: &heldButtons, heldKeys: &heldKeys)
        connection?.send(events)
    }

    func buttonDown(_ b: MouseButton) {
        heldButtons.insert(b.rawValue)
        connection?.send([(kind: Wire.buttonDown, code: b.rawValue, value: 0)])
    }

    func buttonUp(_ b: MouseButton) {
        heldButtons.remove(b.rawValue)
        connection?.send([(kind: Wire.buttonUp, code: b.rawValue, value: 0)])
    }

    /// 120 = one notch. Positive `dy` scrolls up, positive `dx` scrolls right.
    func wheel(dx: Int, dy: Int) {
        guard dx != 0 || dy != 0 else { return }
        let value = InputEvent.wheelValue(vertical: Int16(clamping: dy), horizontal: Int16(clamping: dx))
        connection?.send([(kind: Wire.wheel, code: 0, value: value)])
    }

    /// Windows virtual key code. Repeated calls without `keyUp` are key repeats.
    func keyDown(_ vk: UInt16) {
        heldKeys.insert(vk)
        connection?.send([(kind: Wire.keyDown, code: vk, value: 0)])
    }

    func keyUp(_ vk: UInt16) {
        heldKeys.remove(vk)
        connection?.send([(kind: Wire.keyUp, code: vk, value: 0)])
    }

    /// Unicode text, no virtual keys.
    func type(_ text: String) {
        var events: [(kind: UInt8, code: UInt16, value: Int32)] = []
        for unit in text.utf16 { events.append((kind: Wire.char, code: unit, value: 0)) }
        connection?.send(events)
    }

    func releaseAll() {
        var events: [(kind: UInt8, code: UInt16, value: Int32)] = []
        for button in heldButtons { events.append((kind: Wire.buttonUp, code: button, value: 0)) }
        for key in heldKeys { events.append((kind: Wire.keyUp, code: key, value: 0)) }
        heldButtons = []
        heldKeys = []
        connection?.send(events)
    }

    // MARK: Connection

    private func open(_ first: SessionStatus) {
        meter.reset()
        cursor = nil
        let connection = Connection(key: key, port: port, hosts: hosts, settings: settings, meter: meter)
        self.connection = connection
        // One decoder per connection, so nothing left over from the last one gets into this one.
        let decoder = VideoDecoder()
        let renderer = self.renderer
        let generation = renderer.start()

        // A callback already on its way to the main queue may outlive its connection; it is
        // dropped there.
        let onMain: (@escaping (RemoteSession, Connection) -> Void) -> Void = { [weak self, weak connection] action in
            DispatchQueue.main.async {
                guard let self = self, let connection = connection, self.connection === connection else { return }
                action(self, connection)
            }
        }
        decoder.onFrame = { buffer, frame in
            renderer.submit(buffer, captureUs: frame.captureUs, generation: generation)
        }
        decoder.onNeedKeyframe = { [weak connection] in
            connection?.requestKeyframe()
        }
        connection.onStatus = { new in
            if case .lost = new { decoder.reset() }
            onMain { session, _ in session.connectionChanged(new) }
        }
        connection.onFrame = { frame in
            decoder.decode(frame)
        }
        connection.onState = {
            onMain { session, connection in session.stateChanged(connection) }
        }
        connection.onCursorBitmap = { bitmap in
            guard let image = RemoteSession.image(bitmap) else { return }
            let hotSpot = CGPoint(x: bitmap.hotX, y: bitmap.hotY)
            onMain { session, _ in session.onCursorShape?(image, hotSpot) }
        }
        connection.start()
        startStats()
        // Last, because the interface may call back into this session from here.
        report(first)
    }

    private func close() {
        statsTimer?.invalidate()
        statsTimer = nil
        releaseAll()
        connection?.stop()
        connection = nil
        renderer.stop()
    }

    private func enteredBackground() {
        close()
    }

    private func enteringForeground() {
        if wanted, connection == nil { open(.reconnecting) }
    }

    /// Something covered the app: perhaps the question about the local network, or Control Center.
    /// The answer may have changed what is wrong, so start over instead of showing old advice.
    private func becameActive() {
        guard wanted, case .some(.failed(_)) = status else { return }
        close()
        open(.connecting)
    }

    private func report(_ new: SessionStatus) {
        guard new != status else { return }
        status = new
        onStatus?(new)
    }

    private func connectionChanged(_ new: Connection.Status) {
        switch new {
        case .connected:
            report(.connected)
        case .lost:
            // The PC lets go of everything when a session ends.
            heldButtons = []
            heldKeys = []
            report(.reconnecting)
        case .unreachable(let blocked):
            report(.failed(blocked ? RemoteSession.blockedMessage : RemoteSession.silentMessage))
        }
    }

    private static let blockedMessage = "This device could not reach your PC on this network. "
        + "Allow Local Network for Stripes in Settings, under Privacy & Security, "
        + "and check that the PC is on."
    private static let silentMessage = "Your PC is not answering. "
        + "Check that Stripes is running on it, and that both devices are on the same Wi-Fi or the same VPN. "
        + "If the pairing code was replaced on the PC, close this, tap + and scan the new code."

    private func stateChanged(_ connection: Connection) {
        guard let (state, settled) = connection.takeState() else { return }
        let size = CGSize(width: Int(state.width), height: Int(state.height))
        if size != screenSize, size.width > 0, size.height > 0 {
            screenSize = size
            onScreenSize?(size)
        }
        let new = CursorState(x: state.cursorX, y: state.cursorY, visible: state.cursorVisible, settled: settled)
        if new != cursor {
            cursor = new
            onCursor?(new)
        }
    }

    // MARK: Statistics

    private func startStats() {
        statsAt = nowUs()
        let timer = Timer(timeInterval: 0.5, repeats: true) { [weak self] timer in
            guard let self = self else {
                timer.invalidate()
                return
            }
            self.reportStats()
        }
        // .common, so that the figures keep moving while a finger is down.
        RunLoop.main.add(timer, forMode: .common)
        statsTimer = timer
    }

    private func reportStats() {
        let now = nowUs()
        let seconds = Double(now - statsAt) / 1_000_000
        statsAt = now
        let sample = meter.take()
        guard seconds > 0, status == .connected else { return }
        onStats?(SessionStats(fps: Double(sample.shown) / seconds,
                              mbps: Double(sample.bytes) * 8 / seconds / 1_000_000,
                              roundTripMs: Double(sample.rttUs) / 1000,
                              captureToDisplayMs: sample.displayMs,
                              videoSize: renderer.videoSize))
    }

    private static func image(_ bitmap: CursorBitmap) -> CGImage? {
        guard let space = CGColorSpace(name: CGColorSpace.sRGB),
              let provider = CGDataProvider(data: bitmap.bgra as CFData)
        else { return nil }
        let layout = CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.premultipliedFirst.rawValue
        return CGImage(width: bitmap.width, height: bitmap.height, bitsPerComponent: 8, bitsPerPixel: 32,
                       bytesPerRow: bitmap.width * 4, space: space, bitmapInfo: CGBitmapInfo(rawValue: layout),
                       provider: provider, decode: nil, shouldInterpolate: true, intent: .defaultIntent)
    }
}
