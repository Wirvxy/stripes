import CoreVideo
import Foundation
import Metal
import QuartzCore

/// Draws decoded frames the moment they arrive.
///
/// At most one frame is sent per display refresh; see `FramePacer`. A frame that arrives too early
/// waits in `pending`, where a newer one replaces it, so a backlog can never add delay.
final class VideoRenderer {
    let layer = CAMetalLayer()
    /// Called on any thread: when the frame reached the display, and its capture time on the PC.
    var onShown: ((_ atUs: UInt64, _ captureUs: UInt64) -> Void)?

    private struct Picture {
        let buffer: CVPixelBuffer
        let captureUs: UInt64
        let generation: UInt64
    }

    private struct Pipeline {
        let queue: MTLCommandQueue
        let state: MTLRenderPipelineState
        let textures: CVMetalTextureCache
    }

    private let renderQueue = DispatchQueue(label: "Stripes rendering", qos: .userInteractive)

    /// Guards everything below, except `ticker`.
    private let lock = NSLock()
    private var pipeline: Pipeline?
    private var pending: Picture?
    private var running = false
    private var generation: UInt64 = 0
    private var drawScheduled = false
    private var pacer = FramePacer()
    private var size = CGSize.zero

    /// Main thread only.
    private var ticker: Ticker?

    init() {
        layer.pixelFormat = .bgra8Unorm
        layer.framebufferOnly = true
        layer.isOpaque = true
        layer.colorspace = CGColorSpace(name: CGColorSpace.sRGB)
        // Replaced when the first frame shows the real size.
        layer.drawableSize = CGSize(width: 1280, height: 720)
        // One on screen, one on its way, one to draw into. Fewer would make nextDrawable wait;
        // the delay is limited by `pacer`, not by this number.
        layer.maximumDrawableCount = 3
        // Following a zoom or a rotation must not animate.
        layer.actions = ["bounds": NSNull(), "position": NSNull(), "contents": NSNull(), "contentsScale": NSNull()]

        guard let device = MTLCreateSystemDefaultDevice() else { return }
        layer.device = device
        // Compiling the shader takes a while; the connection is being set up meanwhile.
        DispatchQueue.global(qos: .userInteractive).async { [weak self] in
            guard let pipeline = VideoRenderer.makePipeline(device), let self = self else { return }
            self.lock.lock()
            self.pipeline = pipeline
            self.scheduleDraw()
            self.lock.unlock()
        }
    }

    deinit {
        ticker?.stop()
    }

    /// Size of the newest frame, `.zero` before the first one.
    var videoSize: CGSize {
        lock.lock()
        defer { lock.unlock() }
        return size
    }

    /// Begin drawing on the main thread. The decoder keeps this token until it goes away.
    func start() -> UInt64 {
        lock.lock()
        running = true
        let token = generation
        lock.unlock()
        if ticker == nil { ticker = Ticker(TickTarget(self)) }
        return token
    }

    /// Frames are dropped from now on; the last one stays visible. Also needed when the app goes
    /// to the background, where Metal may not be used.
    func stop() {
        lock.lock()
        running = false
        generation &+= 1
        pending = nil
        size = .zero
        pacer = FramePacer()
        lock.unlock()
        ticker?.stop()
        ticker = nil
    }

    func submit(_ buffer: CVPixelBuffer, captureUs: UInt64, generation: UInt64) {
        let newSize = CGSize(width: CVPixelBufferGetWidth(buffer), height: CVPixelBufferGetHeight(buffer))
        lock.lock()
        defer { lock.unlock() }
        guard running, generation == self.generation else { return }
        // Never read the layer from the decoder thread. Zoom changes its frame, while the
        // drawable size should always follow the video dimensions alone.
        if size != newSize {
            size = newSize
            DispatchQueue.main.async { [weak self] in
                guard let self, self.isCurrent(generation), self.videoSize == newSize else { return }
                self.layer.drawableSize = newSize
            }
        }
        pending = Picture(buffer: buffer, captureUs: captureUs, generation: generation)
        pacer.arrived(at: CACurrentMediaTime())
        scheduleDraw()
    }

    private func isCurrent(_ token: UInt64) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return running && token == generation
    }

    fileprivate func ticked(_ link: CADisplayLink) {
        lock.lock()
        pacer.ticked(at: link.timestamp, period: link.targetTimestamp - link.timestamp)
        scheduleDraw()
        lock.unlock()
    }

    /// Lock held. Never block the decoder or a display tick in nextDrawable(). Only queue
    /// one wakeup, without capturing a buffer. The newest pending frame wins at draw time.
    private func scheduleDraw() {
        guard !drawScheduled, running, pending != nil, pipeline != nil else { return }
        drawScheduled = true
        renderQueue.async { [weak self] in self?.drawNext() }
    }

    private func drawNext() {
        lock.lock()
        while running, let pipeline = pipeline, let picture = pending,
              let id = pacer.commit(at: CACurrentMediaTime()) {
            pending = nil
            lock.unlock()
            var selected = picture
            let sent = autoreleasepool { draw(&selected, pipeline, id: id) }
            lock.lock()
            guard picture.generation == generation else { continue }
            if !sent {
                pacer.finished(id)
                // No drawable was free. The next tick tries again, because on a still screen no
                // other frame would follow and the old picture would stay.
                if running, pending == nil { pending = selected }
                break
            }
        }
        drawScheduled = false
        lock.unlock()
    }

    /// Core Animation can hold a drawable lock while calling us. Drawing here would enter
    /// nextDrawable or addPresentedHandler with that lock held. Hand off just the numbers,
    /// without retaining the drawable or waiting for the next refresh.
    func presentationHandler(id: UInt64, captureUs: UInt64, generation: UInt64) -> @Sendable (UInt64) -> Void {
        { [weak self, queue = renderQueue] atUs in
            queue.async { [weak self] in
                guard let self else { return }
                self.lock.lock()
                guard self.running, self.generation == generation else {
                    self.lock.unlock()
                    return
                }
                self.pacer.finished(id)
                self.scheduleDraw()
                self.lock.unlock()
                if atUs > 0 { self.onShown?(atUs, captureUs) }
            }
        }
    }

    private func draw(_ picture: inout Picture, _ pipeline: Pipeline, id: UInt64) -> Bool {
        // nextDrawable can wait for a previous presentation. Do this off the
        // decoder thread and outside the lock, before choosing the textures.
        guard isCurrent(picture.generation), let drawable = layer.nextDrawable() else { return false }
        lock.lock()
        guard running, generation == picture.generation else {
            lock.unlock()
            return false
        }
        if let newest = pending {
            picture = newest
            pending = nil
            pacer.replacedWhileWaiting(at: CACurrentMediaTime())
        }
        lock.unlock()
        guard let luma = VideoRenderer.texture(picture.buffer, plane: 0, .r8Unorm, pipeline.textures),
              let chroma = VideoRenderer.texture(picture.buffer, plane: 1, .rg8Unorm, pipeline.textures),
              let commands = pipeline.queue.makeCommandBuffer()
        else { return false }

        let pass = MTLRenderPassDescriptor()
        pass.colorAttachments[0].texture = drawable.texture
        pass.colorAttachments[0].loadAction = .dontCare
        pass.colorAttachments[0].storeAction = .store
        guard let encoder = commands.makeRenderCommandEncoder(descriptor: pass) else { return false }
        encoder.setRenderPipelineState(pipeline.state)
        encoder.setFragmentTexture(CVMetalTextureGetTexture(luma), index: 0)
        encoder.setFragmentTexture(CVMetalTextureGetTexture(chroma), index: 1)
        encoder.drawPrimitives(type: .triangle, vertexStart: 0, vertexCount: 3)
        encoder.endEncoding()

        let finished = presentationHandler(id: id, captureUs: picture.captureUs, generation: picture.generation)
        #if targetEnvironment(simulator)
        // The simulator does not report when a frame was shown; the end of the GPU work is close.
        commands.addCompletedHandler { _ in
            withExtendedLifetime((luma, chroma)) {}
            finished(nowUs())
        }
        #else
        commands.addCompletedHandler { _ in
            // The GPU reads these textures until now.
            withExtendedLifetime((luma, chroma)) {}
        }
        drawable.addPresentedHandler { shown in
            // 0 means the frame was never shown.
            let time = shown.presentedTime
            finished(time > 0 ? UInt64(time * 1_000_000) : 0)
        }
        #endif
        guard isCurrent(picture.generation) else { return false }
        commands.present(drawable)
        commands.commit()
        return true
    }

    private static func texture(_ buffer: CVPixelBuffer, plane: Int, _ format: MTLPixelFormat,
                                _ cache: CVMetalTextureCache) -> CVMetalTexture? {
        guard CVPixelBufferGetPlaneCount(buffer) > plane else { return nil }
        var texture: CVMetalTexture?
        let status = CVMetalTextureCacheCreateTextureFromImage(
            kCFAllocatorDefault, cache, buffer, nil, format,
            CVPixelBufferGetWidthOfPlane(buffer, plane), CVPixelBufferGetHeightOfPlane(buffer, plane),
            plane, &texture)
        return status == kCVReturnSuccess ? texture : nil
    }

    private static func makePipeline(_ device: MTLDevice) -> Pipeline? {
        var cache: CVMetalTextureCache?
        guard CVMetalTextureCacheCreate(kCFAllocatorDefault, nil, device, nil, &cache) == kCVReturnSuccess,
              let textures = cache, let queue = device.makeCommandQueue()
        else { return nil }
        do {
            // Compiled here instead of from a .metal file, because Xcode 26 needs a separate
            // download to compile those.
            let library = try device.makeLibrary(source: shader, options: nil)
            let descriptor = MTLRenderPipelineDescriptor()
            descriptor.vertexFunction = library.makeFunction(name: "screen_vertex")
            descriptor.fragmentFunction = library.makeFunction(name: "nv12_fragment")
            descriptor.colorAttachments[0].pixelFormat = .bgra8Unorm
            let state = try device.makeRenderPipelineState(descriptor: descriptor)
            return Pipeline(queue: queue, state: state, textures: textures)
        } catch {
            NSLog("Stripes: cannot set up Metal: %@", error.localizedDescription)
            return nil
        }
    }

    /// One triangle that covers the screen, and BT.709 limited range to RGB.
    private static let shader = """
    #include <metal_stdlib>
    using namespace metal;

    struct Corner {
        float4 position [[position]];
        float2 uv;
    };

    vertex Corner screen_vertex(uint id [[vertex_id]]) {
        float2 uv = float2((id << 1) & 2, id & 2);
        Corner out;
        out.position = float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
        out.uv = uv;
        return out;
    }

    fragment float4 nv12_fragment(Corner in [[stage_in]],
                                  texture2d<float> luma [[texture(0)]],
                                  texture2d<float> chroma [[texture(1)]]) {
        constexpr sampler s(filter::linear, address::clamp_to_edge);
        float y = (luma.sample(s, in.uv).r - 16.0 / 255.0) * (255.0 / 219.0);
        float2 c = (chroma.sample(s, in.uv).rg - 128.0 / 255.0) * (255.0 / 224.0);
        float3 rgb = float3(y + 1.5748 * c.y, y - 0.1873 * c.x - 0.4681 * c.y, y + 1.8556 * c.x);
        return float4(saturate(rgb), 1.0);
    }
    """
}

/// A display link keeps its target alive, so this stands between it and the renderer.
private final class TickTarget: NSObject {
    private weak var renderer: VideoRenderer?

    init(_ renderer: VideoRenderer) {
        self.renderer = renderer
        super.init()
    }

    @objc func tick(_ link: CADisplayLink) {
        guard let renderer = renderer else {
            link.invalidate()
            return
        }
        renderer.ticked(link)
    }
}

/// Runs the display link on a thread of its own. The main thread is busiest right when the display
/// refreshes, because touches are delivered then: a waiting frame would be held up by them, and
/// drawing it would hold up the touches.
private final class Ticker {
    private let target: TickTarget
    private let lock = NSLock()
    private var link: CADisplayLink?
    private var stopped = false

    init(_ target: TickTarget) {
        self.target = target
        let thread = Thread { self.run() }
        thread.name = "Stripes display"
        thread.qualityOfService = .userInteractive
        thread.start()
    }

    /// The link lets go of the renderer at once; the thread ends within a second.
    func stop() {
        lock.lock()
        stopped = true
        let ticks = link
        link = nil
        lock.unlock()
        ticks?.invalidate()
    }

    private var isStopped: Bool {
        lock.lock()
        defer { lock.unlock() }
        return stopped
    }

    private func run() {
        lock.lock()
        if !stopped {
            let ticks = CADisplayLink(target: target, selector: #selector(TickTarget.tick(_:)))
            ticks.preferredFrameRateRange = CAFrameRateRange(minimum: 60, maximum: 120, preferred: 120)
            ticks.add(to: .current, forMode: .common)
            link = ticks
        }
        lock.unlock()
        while !isStopped {
            autoreleasepool {
                // False means that there is nothing to wait for; do not spin then.
                if !RunLoop.current.run(mode: .default, before: Date(timeIntervalSinceNow: 1)) {
                    Thread.sleep(forTimeInterval: 0.01)
                }
            }
        }
    }
}
