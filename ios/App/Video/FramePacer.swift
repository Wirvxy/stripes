import Foundation

/// Decides when a frame may be sent to the display: at once if the current refresh has not been
/// used yet, otherwise not before the next one.
///
/// A frame is seen one or two refreshes after it was sent, so waiting for that would halve the
/// rate. Frames also arrive as fast as the display refreshes, so a second one sent within the same
/// refresh would stay queued for good. The start of the current refresh is worked out from the
/// last tick and the clock, so that a late tick does not hold up drawing.
///
/// Two frames in one refresh, which Wi-Fi causes all the time, push the second into the next one.
/// At equal rates every later frame would then find its refresh taken and be up to a whole refresh
/// late, for good. So when frames keep waiting, one is skipped, which puts the rest back on time.
///
/// All times are seconds on the clock of CACurrentMediaTime.
struct FramePacer {
    /// Only a safety net: the display is not keeping up if this many frames are on their way.
    private static let maxInFlight = 2
    /// A normal presentation takes one or two refreshes. Give a missing callback
    /// at least four, with a 60 Hz floor even on a variable-rate display.
    private var giveUpAfter: Double { min(0.25, max(4.0 / 60, 4 * period)) }
    /// A frame that waited longer than this part of a refresh was late. Less than that is jitter,
    /// and skipping a frame would not help.
    private static let lateShare = 0.1
    /// A sustained half-refresh backlog should clear in about 50 ms at 60 Hz.
    /// Allow more time for a small phase mismatch that may resolve on its own.
    private static let lateFrames = 6

    /// Start of some refresh, and the time between two. Good enough until the first tick.
    private var tick = 0.0
    private var period = 1.0 / 60
    private var lastCommit = -Double.infinity
    private var lastID: UInt64 = 0
    private var inFlight: [(id: UInt64, since: Double)] = []
    /// When the frame that is waiting to be sent arrived.
    private var arrival: Double?
    private var late = 0
    private var holdUntil = -Double.infinity

    init() {}

    /// There is a new frame to send. It replaces the one that was waiting, if any.
    mutating func arrived(at now: Double) {
        arrival = now
        holdUntil = -Double.infinity
    }

    /// The display link fired for the refresh that began at `start`.
    mutating func ticked(at start: Double, period: Double) {
        tick = start
        if period > 0 { self.period = period }
    }

    /// Returns a number for the frame if one may be sent now, and counts it as sent.
    mutating func commit(at now: Double) -> UInt64? {
        let refresh = tick + ((now - tick) / period).rounded(.down) * period
        let expiry = giveUpAfter
        inFlight.removeAll { now - $0.since >= expiry }
        guard lastCommit < refresh, now >= holdUntil, inFlight.count < Self.maxInFlight else { return nil }
        if isAlwaysLate(at: now) {
            // The next frame replaces this one and is sent the moment it arrives. If none comes,
            // this one is sent at the next refresh after all.
            holdUntil = refresh + period
            return nil
        }
        arrival = nil
        lastCommit = now
        lastID += 1
        inFlight.append((id: lastID, since: now))
        return lastID
    }

    private mutating func isAlwaysLate(at now: Double) -> Bool {
        guard let arrival = arrival else { return false }
        let waited = now - arrival
        if waited <= period * Self.lateShare {
            late = 0
            return false
        }
        late += waited >= period / 3 ? 2 : 1
        guard late >= Self.lateFrames else { return false }
        late = 0
        return true
    }

    /// A newer decoded picture arrived while Metal was providing a drawable.
    /// Use the slot already reserved and count it against this refresh.
    mutating func replacedWhileWaiting(at now: Double) {
        lastCommit = now
        arrival = nil
        late = 0
        if !inFlight.isEmpty { inFlight[inFlight.count - 1].since = now }
    }

    /// The frame was shown, or never will be.
    mutating func finished(_ id: UInt64) {
        inFlight.removeAll { $0.id == id }
    }
}
