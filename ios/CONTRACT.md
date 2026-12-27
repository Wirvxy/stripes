# iPhone app: interface between the parts

Swift language mode 5, iOS 16.0, one app module `PCRemote`. Names and signatures below are fixed.
Anything not listed is private to the part that owns it.

| Part | Files |
|---|---|
| Core | `ios/project.yml`, `ios/App/Net/**`, `ios/App/Video/**`, `ios/App/Model/**`, `ios/App/Resources/**` |
| Interface | `ios/App/PCRemoteApp.swift`, `ios/App/UI/**` |
| Tests | `ios/Tests/**` (fixtures come from the host), `ios/UITests/**` |

## Model (Core)

```swift
struct PairingCode: Equatable {
    let name: String
    let port: UInt16
    let key: Data            // 32 bytes
    let addresses: [String]  // IPv4, 1...16
    /// PCR1:NAME:PORT:<64 hex>:ip[:ip...]  Strict; trims surrounding whitespace only.
    static func parse(_ text: String) throws -> PairingCode
}
enum PairingError: LocalizedError { case notAPairingCode, unsupportedVersion, damaged }

struct PairedPC: Codable, Identifiable, Equatable {
    let id: UUID
    var name: String
    var port: UInt16
    var addresses: [String]
}

/// List in UserDefaults, keys only in the Keychain (this device only).
@MainActor final class PCStore: ObservableObject {
    @Published private(set) var pcs: [PairedPC]
    init()
    /// Same key as an existing entry: updates it instead of adding a second one.
    @discardableResult func add(_ code: PairingCode) throws -> PairedPC
    func rename(_ id: UUID, to name: String)
    func remove(_ id: UUID)
    func key(for id: UUID) -> Data?
}

struct StreamSettings: Codable, Equatable {
    var maxKbps: Int = 0     // 0 = automatic
    var maxWidth: Int = 0    // 0 = native
    var hevc: Bool = false
}
```

## Session (Core)

All callbacks arrive on the main queue. All methods are called on the main thread.

```swift
enum SessionStatus: Equatable { case connecting, connected, reconnecting, failed(String) }

struct SessionStats: Equatable {
    var fps: Double
    var mbps: Double
    var roundTripMs: Double
    var captureToDisplayMs: Double?   // nil until a frame has really been shown
    var videoSize: CGSize
}

struct CursorState: Equatable {
    var x: UInt16                     // 0...65535 across the PC screen
    var y: UInt16
    var visible: Bool
    /// True when the host has applied every move sent so far, so x and y may be adopted.
    var settled: Bool
}

enum MouseButton: UInt16 { case left = 0, right = 1, middle = 2 }

final class RemoteSession {
    init(name: String, port: UInt16, key: Data, addresses: [String], settings: StreamSettings)

    /// Add to a view and keep `frame` and `contentsScale` up to date. Video fills the layer,
    /// so the view gives it the aspect ratio of `screenSize`. Zoom by changing its frame.
    let videoLayer: CAMetalLayer
    private(set) var screenSize: CGSize       // PC pixels, .zero until known

    var onStatus: ((SessionStatus) -> Void)?
    var onStats: ((SessionStats) -> Void)?    // about twice a second
    var onScreenSize: ((CGSize) -> Void)?
    var onCursor: ((CursorState) -> Void)?
    var onCursorShape: ((CGImage, CGPoint) -> Void)?   // image in PC pixels, hot spot

    func start()
    func stop()                               // releases held input, sends BYE; start() works again
    var settings: StreamSettings { get set }  // takes effect live

    func moveCursor(x: UInt16, y: UInt16)     // sent at once
    func buttonDown(_ b: MouseButton)         // at the last cursor position
    func buttonUp(_ b: MouseButton)
    func wheel(dx: Int, dy: Int)              // 120 = one notch, positive dy scrolls up
    func keyDown(_ vk: UInt16)                // Windows virtual key code
    func keyUp(_ vk: UInt16)
    func type(_ text: String)                 // Unicode text, no virtual keys
    func releaseAll()
}
```

## Test classes the Tests part may use (Core, internal)

```swift
struct Reader; struct VideoHeader; struct HostState; struct Feedback; struct InputEvent; struct InputMessage
//   each with  func write(to: inout Data)  and  static func read(_ r: inout Reader) -> Self?
//   field names are the camelCase form of crates/proto/src/wire.rs
enum Handshake {
    static func helloTag(psk: Data, signed: Data) -> Data
    static func welcomeTag(psk: Data, hello: Data, signed: Data) -> Data
    static func deriveKeys(dh: Data, psk: Data, hello: Data, welcome: Data) -> (c2s: Data, s2c: Data)
}
final class Sealer { init(key: Data); func seal(_ plain: Data) -> Data }
final class Opener { init(key: Data); func open(_ packet: Data) -> (seq: UInt64, plain: Data)? }
struct ReplayWindow { init(); func fresh(_ seq: UInt64) -> Bool; mutating func mark(_ seq: UInt64) }
struct CompleteFrame { let frame: UInt32; let flags: UInt8; let captureUs: UInt64; let encodeUs: UInt32; let data: Data }
struct FrameAssembler {
    init()
    var wantKey: Bool { get }
    var lost: UInt32 { get }
    mutating func announce(last: UInt32, now: UInt64)
    mutating func shard(_ h: VideoHeader, _ payload: Data, now: UInt64) -> [CompleteFrame]
    mutating func nacks(now: UInt64, rttUs: UInt64, max: Int) -> [(frame: UInt32, shard: UInt16)]
}
final class VideoDecoder {
    /// Called on the decoder's queue, in order.
    var onFrame: ((CVPixelBuffer, CompleteFrame) -> Void)?
    var onNeedKeyframe: (() -> Void)?
    func decode(_ frame: CompleteFrame)
    func reset()
}
```

## Agreed values

- Launch environment `PCR_PAIR` (DEBUG builds only): pairing string to connect to at launch, not saved.
- Accessibility identifiers: `screen` (session view), `status` (value `connecting`, `connected`,
  `reconnecting` or `failed`), `stats`, `keyboardButton`, `disconnectButton`, `addButton`, `pasteField`.
- Bundle id `app.pcremote.client`; scheme `PCRemote`; targets `PCRemote`, `PCRemoteTests`, `PCRemoteUITests`.
