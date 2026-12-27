import XCTest
@testable import PCRemote

final class CryptoTests: XCTestCase {
    private let key = patterned(32, xor: 0x5A)

    func testReplayWindow() {
        var w = ReplayWindow()
        XCTAssertFalse(w.fresh(0), "0 is never a valid sequence number")
        let order: [UInt64] = [1, 3, 2, 5000, 4999, 2953]
        for s in order {
            XCTAssertTrue(w.fresh(s), "\(s)")
            w.mark(s)
            XCTAssertFalse(w.fresh(s), "\(s) must not be accepted twice")
        }
        XCTAssertFalse(w.fresh(2952), "older than the window")
        XCTAssertTrue(w.fresh(4000))
    }

    func testReplayWindowSlidesOverOldMarks() {
        var w = ReplayWindow()
        for s in UInt64(1)...6000 {
            XCTAssertTrue(w.fresh(s), "\(s)")
            w.mark(s)
        }
        XCTAssertFalse(w.fresh(6000))
        XCTAssertFalse(w.fresh(3953))
        XCTAssertTrue(w.fresh(6001))
    }

    func testRoundTripAndSequenceNumbers() throws {
        let sealer = Sealer(key: key)
        let opener = Opener(key: key)
        for i in 1...5 {
            let text = Data("message \(i)".utf8)
            let packet = sealer.seal(text)
            XCTAssertEqual(packet.count, text.count + Spec.header + Spec.tag)
            XCTAssertEqual(packet.first, 3, "data packets start with kind 3")
            let opened = try XCTUnwrap(opener.open(packet))
            XCTAssertEqual(opened.seq, UInt64(i))
            XCTAssertEqual(opened.plain, text)
        }
    }

    func testReplayIsRejected() {
        let packet = Sealer(key: key).seal(Data("once".utf8))
        let opener = Opener(key: key)
        XCTAssertNotNil(opener.open(packet))
        XCTAssertNil(opener.open(packet))
    }

    func testReorderedPacketsAreAccepted() {
        let sealer = Sealer(key: key)
        let first = sealer.seal(Data([1]))
        let second = sealer.seal(Data([2]))
        let opener = Opener(key: key)
        XCTAssertNotNil(opener.open(second))
        XCTAssertNotNil(opener.open(first))
    }

    func testTamperingAnywhereIsRejected() {
        let packet = Sealer(key: key).seal(Data("payload".utf8))
        for i in 0..<packet.count {
            var bad = packet
            bad[bad.startIndex + i] ^= 1
            XCTAssertNil(Opener(key: key).open(bad), "byte \(i)")
        }
    }

    func testForgeryDoesNotUseUpTheSequenceNumber() {
        let packet = Sealer(key: key).seal(Data("payload".utf8))
        var bad = packet
        bad[bad.startIndex + packet.count - 1] ^= 1
        let opener = Opener(key: key)
        XCTAssertNil(opener.open(bad))
        XCTAssertNotNil(opener.open(packet), "the real packet must still get through")
    }

    func testWrongKeyIsRejected() {
        let packet = Sealer(key: key).seal(Data("payload".utf8))
        XCTAssertNil(Opener(key: patterned(32)).open(packet))
    }

    func testOldPacketIsRejected() {
        let sealer = Sealer(key: key)
        let old = sealer.seal(Data([0]))
        var last = old
        for _ in 0..<2048 {
            last = sealer.seal(Data([1]))
        }
        let opener = Opener(key: key)
        XCTAssertNotNil(opener.open(last))
        XCTAssertNil(opener.open(old), "2048 packets behind is outside the window")
    }

    func testShortPacketsAreRejected() {
        let packet = Sealer(key: key).seal(Data([7]))
        for n in 0..<packet.count {
            XCTAssertNil(Opener(key: key).open(Data(packet.prefix(n))), "\(n) bytes")
        }
    }

    /// Straight from the receive buffer, without a copy in between.
    func testOpensFromABuffer() throws {
        let sealer = Sealer(key: key)
        let opener = Opener(key: key)
        for size in [1, 1000, 1175, 5000] {
            let text = patterned(size)
            let packet = [UInt8](sealer.seal(text))
            let opened = packet.withUnsafeBytes { (p: UnsafeRawBufferPointer) in opener.open(bytes: p) }
            XCTAssertEqual(try XCTUnwrap(opened).plain, text, "\(size) bytes")
        }
        XCTAssertNil(opener.open(bytes: UnsafeRawBufferPointer(start: nil, count: 0)))
    }

    /// Slices keep the indices of what they were cut from.
    func testOpensASlice() throws {
        let packet = Data([9, 9, 9]) + Sealer(key: key).seal(Data("slice".utf8))
        let opened = try XCTUnwrap(Opener(key: key).open(packet.dropFirst(3)))
        XCTAssertEqual(opened.plain, Data("slice".utf8))
    }
}
