import Foundation

/// Collects the figures behind SessionStats from the network, decoder and display threads.
final class StreamMeter {
    struct Sample {
        var shown: Int
        var bytes: Int
        var rttUs: UInt32
        var displayMs: Double?
    }

    private let lock = NSLock()
    private var shownCount = 0
    private var byteCount = 0
    private var rttUs: UInt32 = 0
    /// PC clock minus phone clock.
    private var offsetUs: Int64?
    private var delaySumUs: Int64 = 0
    private var delays = 0
    private var displayMs: Double?

    func reset() {
        lock.lock()
        defer { lock.unlock() }
        shownCount = 0
        byteCount = 0
        rttUs = 0
        offsetUs = nil
        delaySumUs = 0
        delays = 0
        displayMs = nil
    }

    func received(bytes count: Int) {
        lock.lock()
        byteCount += count
        lock.unlock()
    }

    func clock(rttUs: UInt32, offsetUs: Int64?) {
        lock.lock()
        self.rttUs = rttUs
        self.offsetUs = offsetUs
        lock.unlock()
    }

    /// `atUs` is on the phone's clock, `captureUs` on the PC's.
    func shown(atUs: UInt64, captureUs: UInt64) {
        lock.lock()
        defer { lock.unlock() }
        shownCount += 1
        guard let offsetUs = offsetUs else { return }
        let delay = Int64(bitPattern: atUs) &+ offsetUs &- Int64(bitPattern: captureUs)
        // Anything else is a clock that has not settled yet.
        guard (0..<10_000_000).contains(delay) else { return }
        delaySumUs += delay
        delays += 1
    }

    /// Returns the totals since the last call. The delay keeps its last value while nothing moves.
    func take() -> Sample {
        lock.lock()
        defer { lock.unlock() }
        if delays > 0 {
            displayMs = Double(delaySumUs) / Double(delays) / 1000
        }
        let sample = Sample(shown: shownCount, bytes: byteCount, rttUs: rttUs, displayMs: displayMs)
        shownCount = 0
        byteCount = 0
        delaySumUs = 0
        delays = 0
        return sample
    }
}

/// Measures the round trip and estimates the PC's clock from it. The fastest round trip has the least
/// queueing in it, so its midpoint is the best guess.
struct ClockSync {
    /// Longer round trips are leftovers from a suspended app, not measurements.
    private static let maxRttUs: UInt64 = 5_000_000

    /// Smoothed; 0 until the first sample.
    private(set) var rttUs: UInt32 = 0
    /// PC clock minus phone clock.
    private(set) var offsetUs: Int64?
    private var bestUs = UInt32.max

    mutating func add(echoUs: UInt64, hostUs: UInt64, now: UInt64) {
        let sample = UInt32(min(now > echoUs ? now - echoUs : 0, Self.maxRttUs))
        rttUs = rttUs == 0 ? sample : UInt32((UInt64(rttUs) * 7 + UInt64(sample)) / 8)
        // Age the record slowly, or clock drift would spoil the offset within an hour.
        if bestUs < UInt32.max { bestUs += 1 }
        if sample <= bestUs {
            bestUs = sample
            offsetUs = Int64(bitPattern: hostUs) &- (Int64(bitPattern: now) &- Int64(sample / 2))
        }
    }
}
