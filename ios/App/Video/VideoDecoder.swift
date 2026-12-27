import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox

/// Hardware H.264 / HEVC decoding, one frame in and one frame out without buffering.
final class VideoDecoder {
    /// The sample already owns a copy of the compressed picture. Keep only the
    /// identifiers here so queued callbacks don't also retain the original payload.
    struct FrameInfo {
        let frame: UInt32
        let captureUs: UInt64
    }

    /// Called on the decoder's queue, in order. Set before the first `decode`.
    var onFrame: ((CVPixelBuffer, FrameInfo) -> Void)?
    /// Called on any thread when only a keyframe can continue the picture.
    var onNeedKeyframe: (() -> Void)?

    /// Guards the session. Never taken inside VideoToolbox's callback, which may run within the
    /// decode call itself.
    private let lock = NSLock()
    private var session: VTDecompressionSession?
    private var format: CMVideoFormatDescription?
    private var parameterSets: [Data] = []
    private var isHEVC = false

    /// Guards the two values below, which the callback uses too.
    private let errorLock = NSLock()
    /// Counts keyframes, so that an error from before the newest one is ignored.
    private var generation = 0
    private var broken = true

    deinit {
        // On another thread, because the last reference may go away inside VideoToolbox's callback,
        // and closing the session there could wait for that same callback to end.
        if let session = session {
            DispatchQueue.global(qos: .userInitiated).async { VTDecompressionSessionInvalidate(session) }
        }
    }

    /// Forgets everything; the next frame must be a keyframe.
    func reset() {
        lock.lock()
        closeSession()
        lock.unlock()
        errorLock.lock()
        broken = true
        errorLock.unlock()
    }

    func decode(_ frame: CompleteFrame) {
        lock.lock()
        let ok = submit(frame)
        lock.unlock()
        if !ok { fail(nil) }
    }

    // MARK: Errors

    /// `from` is the generation that failed, or nil for "right now".
    private func fail(_ from: Int?) {
        errorLock.lock()
        let current = from == nil || from == generation
        if current { broken = true }
        errorLock.unlock()
        if current { onNeedKeyframe?() }
    }

    /// Returns whether an earlier error is still unrepaired, and the generation of this frame.
    private func begin(isKey: Bool) -> (wasBroken: Bool, generation: Int) {
        errorLock.lock()
        defer { errorLock.unlock() }
        let wasBroken = broken
        if isKey {
            generation += 1
            broken = false
        }
        return (wasBroken: wasBroken, generation: generation)
    }

    // MARK: Decoding (lock held)

    private func submit(_ frame: CompleteFrame) -> Bool {
        let (wasBroken, generation) = begin(isKey: frame.isKey)
        // Frames after a broken one refer to a picture that does not exist.
        if wasBroken && !frame.isKey { return false }

        var sets: [(order: Int, data: Data)] = []
        let picture = frame.data.withUnsafeBytes { (p: UnsafeRawBufferPointer) -> CMBlockBuffer? in
            var pictures: [Range<Int>] = []
            for unit in AnnexB.units(p) {
                switch UnitKind(firstByte: p[unit.lowerBound], hevc: frame.isHEVC) {
                case .parameterSet(let order):
                    sets.append((order: order, data: Data(p[unit])))
                case .picture:
                    pictures.append(unit)
                case .other:
                    break
                }
            }
            return Self.lengthPrefixed(p, pictures)
        }
        guard let block = picture else { return false }

        if frame.isKey {
            let ordered = sets.sorted { $0.order < $1.order }.map { $0.data }
            // After an error the old session may be stuck, so start a new one.
            guard prepare(ordered, hevc: frame.isHEVC, fresh: wasBroken) else { return false }
        }
        guard let session = session, let format = format,
              let sample = Self.sample(block, format, frame: frame.frame)
        else { return false }

        let info = FrameInfo(frame: frame.frame, captureUs: frame.captureUs)
        // Without _1xRealTimePlayback: that allows a power-saving mode which may take a whole frame
        // period for every frame.
        let submitted = VTDecompressionSessionDecodeFrame(
            session,
            sampleBuffer: sample,
            flags: [._EnableAsynchronousDecompression],
            infoFlagsOut: nil,
            outputHandler: { [weak self] status, _, image, _, _ in
                guard let self = self else { return }
                if status == noErr, let image = image {
                    self.onFrame?(image, info)
                } else {
                    self.fail(generation)
                }
            })
        return submitted == noErr
    }

    private func closeSession() {
        if let session = session { VTDecompressionSessionInvalidate(session) }
        session = nil
        format = nil
        parameterSets = []
    }

    /// Makes sure there is a session for these parameter sets.
    private func prepare(_ sets: [Data], hevc: Bool, fresh: Bool) -> Bool {
        if session != nil, !fresh, hevc == isHEVC, sets.isEmpty || sets == parameterSets {
            return true
        }
        closeSession()
        guard sets.count >= (hevc ? 3 : 2), let description = Self.format(sets, hevc: hevc) else { return false }
        let attributes: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            kCVPixelBufferMetalCompatibilityKey: true,
            kCVPixelBufferIOSurfacePropertiesKey: [String: Any](),
        ]
        var created: VTDecompressionSession?
        let status = VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            formatDescription: description,
            decoderSpecification: nil,
            imageBufferAttributes: attributes as CFDictionary,
            outputCallback: nil,
            decompressionSessionOut: &created)
        guard status == noErr, let decompressor = created else { return false }
        VTSessionSetProperty(decompressor, key: kVTDecompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        session = decompressor
        format = description
        parameterSets = sets
        isHEVC = hevc
        return true
    }

    private static func format(_ sets: [Data], hevc: Bool) -> CMVideoFormatDescription? {
        var joined: [UInt8] = []
        var offsets: [Int] = []
        for set in sets {
            offsets.append(joined.count)
            joined.append(contentsOf: set)
        }
        let sizes = sets.map { $0.count }
        var format: CMVideoFormatDescription?
        let status = joined.withUnsafeBufferPointer { (buffer: UnsafeBufferPointer<UInt8>) -> OSStatus in
            guard let base = buffer.baseAddress else { return OSStatus(-1) }
            let pointers = offsets.map { base + $0 }
            if hevc {
                return CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    allocator: kCFAllocatorDefault,
                    parameterSetCount: pointers.count,
                    parameterSetPointers: pointers,
                    parameterSetSizes: sizes,
                    nalUnitHeaderLength: 4,
                    extensions: nil,
                    formatDescriptionOut: &format)
            }
            return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                allocator: kCFAllocatorDefault,
                parameterSetCount: pointers.count,
                parameterSetPointers: pointers,
                parameterSetSizes: sizes,
                nalUnitHeaderLength: 4,
                formatDescriptionOut: &format)
        }
        return status == noErr ? format : nil
    }

    /// Copies the picture units into one block, each with a 4-byte length instead of a start code.
    private static func lengthPrefixed(_ p: UnsafeRawBufferPointer, _ units: [Range<Int>]) -> CMBlockBuffer? {
        let size = units.reduce(0) { $0 + 4 + $1.count }
        guard size > 0, let source = p.baseAddress else { return nil }
        var created: CMBlockBuffer?
        let status = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: size,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: size,
            flags: kCMBlockBufferAssureMemoryNowFlag,
            blockBufferOut: &created)
        guard status == noErr, let block = created else { return nil }
        var target: UnsafeMutablePointer<CChar>?
        guard CMBlockBufferGetDataPointer(block, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: nil,
                                          dataPointerOut: &target) == noErr,
              let start = target
        else { return nil }
        let out = UnsafeMutableRawPointer(start)
        var offset = 0
        for unit in units {
            var length = UInt32(unit.count).bigEndian
            memcpy(out + offset, &length, 4)
            memcpy(out + offset + 4, source + unit.lowerBound, unit.count)
            offset += 4 + unit.count
        }
        return block
    }

    private static func sample(_ block: CMBlockBuffer, _ format: CMVideoFormatDescription, frame: UInt32) -> CMSampleBuffer? {
        var timing = CMSampleTimingInfo(
            duration: .invalid,
            presentationTimeStamp: CMTime(value: CMTimeValue(frame), timescale: 60),
            decodeTimeStamp: .invalid)
        var size = CMBlockBufferGetDataLength(block)
        var sample: CMSampleBuffer?
        let status = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: block,
            formatDescription: format,
            sampleCount: 1,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &size,
            sampleBufferOut: &sample)
        return status == noErr ? sample : nil
    }
}
