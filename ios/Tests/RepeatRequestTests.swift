import XCTest
@testable import PCRemote

final class RepeatRequestTests: XCTestCase {
    func testNewGapsDoNotWaitForPreviousRetries() {
        let frame = SplitFrame(frame: 1, flags: Spec.flagKey, data: Data(count: 10 * Spec.shard), group: 0)
        var assembler = FrameAssembler()
        func put(_ i: UInt16, at now: UInt64) {
            let (h, body) = frame.shard(i)
            _ = assembler.shard(h, body, now: now)
        }
        func missing(_ now: UInt64, rtt: UInt64 = 24_000, limit: Int = 10) -> [UInt16] {
            assembler.nacks(now: now, rttUs: rtt, max: limit).map { $0.shard }
        }
        put(4, at: 100)
        XCTAssertEqual(missing(100, limit: 0), [])
        XCTAssertEqual(missing(100, limit: 2), [0, 1])
        put(2, at: 200)
        put(6, at: 300)
        XCTAssertEqual(missing(300), [3, 5])
        XCTAssertEqual(missing(301), [])
        put(0, at: 400)
        // RTT drops to 2 ms. Each gap still has its own strict retry deadline.
        XCTAssertEqual(missing(6_100, rtt: 2_000, limit: 1), [7])
        XCTAssertEqual(missing(6_101, rtt: 2_000, limit: 1), [1])
        XCTAssertEqual(missing(6_102, rtt: 2_000), [8, 9])
        XCTAssertEqual(missing(6_300, rtt: 2_000), [])
        XCTAssertEqual(missing(6_301, rtt: 2_000), [3, 5])
        // An arriving shard closes the quiet tail. Its remaining requests must still
        // respect their individual timestamps when silence opens it again.
        put(8, at: 6_400)
        XCTAssertEqual(missing(6_500), [])
        XCTAssertEqual(missing(12_101, rtt: 2_000), [7])
        XCTAssertEqual(missing(12_103, rtt: 2_000), [1, 9])
    }
}
