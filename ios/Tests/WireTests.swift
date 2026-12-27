import XCTest
@testable import PCRemote

/// Each message is checked against bytes written out by hand from crates/proto/src/wire.rs, so a
/// swapped field fails even when the app's own read and write agree with each other.
final class WireTests: XCTestCase {
    private func body(_ message: Data) -> Reader {
        Reader(Data(message.dropFirst()))
    }

    // MARK: Video

    private let videoBytes = Data(hex: """
        10 03 04030201 0605 0807 0a09 0e0d0c0b 1615141312111009 1a191817
        """)

    private func video() -> VideoHeader {
        VideoHeader(flags: 3, frame: 0x0102_0304, shard: 0x0506, count: 0x0708, parity: 0x090A,
                    len: 0x0B0C_0D0E, captureUs: 0x0910_1112_1314_1516, encodeUs: 0x1718_191A)
    }

    func testVideoHeaderLayout() throws {
        var out = Data()
        video().write(to: &out)
        XCTAssertEqual(out.hexString, videoBytes.hexString)
        XCTAssertEqual(out.count, Spec.videoHeader)
        var r = body(videoBytes)
        let h = try XCTUnwrap(VideoHeader.read(&r))
        XCTAssertEqual(h.flags, 3)
        XCTAssertEqual(h.frame, 0x0102_0304)
        XCTAssertEqual(h.shard, 0x0506)
        XCTAssertEqual(h.count, 0x0708)
        XCTAssertEqual(h.parity, 0x090A)
        XCTAssertEqual(h.len, 0x0B0C_0D0E)
        XCTAssertEqual(h.captureUs, 0x0910_1112_1314_1516)
        XCTAssertEqual(h.encodeUs, 0x1718_191A)
    }

    // MARK: State

    private let stateBytes = Data(hex: """
        13 0807060504030201 100f0e0d0c0b0a09 14131211 18171615 1c1b1a19 01 201f1e1d
        2221 2423 8007 3804 204e0000
        """)

    func testHostStateLayout() throws {
        let s = HostState(echoUs: 0x0102_0304_0506_0708, hostUs: 0x090A_0B0C_0D0E_0F10, inputAck: 0x1112_1314,
                          cursorAck: 0x1516_1718, lastFrame: 0x191A_1B1C, cursorVisible: true,
                          cursorShape: 0x1D1E_1F20, cursorX: 0x2122, cursorY: 0x2324, width: 1920, height: 1080,
                          kbps: 20000)
        var out = Data()
        s.write(to: &out)
        XCTAssertEqual(out.hexString, stateBytes.hexString)
        var r = body(stateBytes)
        let t = try XCTUnwrap(HostState.read(&r))
        XCTAssertEqual(t.echoUs, s.echoUs)
        XCTAssertEqual(t.hostUs, s.hostUs)
        XCTAssertEqual(t.inputAck, s.inputAck)
        XCTAssertEqual(t.cursorAck, s.cursorAck)
        XCTAssertEqual(t.lastFrame, s.lastFrame)
        XCTAssertTrue(t.cursorVisible)
        XCTAssertEqual(t.cursorShape, s.cursorShape)
        XCTAssertEqual(t.cursorX, 0x2122)
        XCTAssertEqual(t.cursorY, 0x2324)
        XCTAssertEqual(t.width, 1920)
        XCTAssertEqual(t.height, 1080)
        XCTAssertEqual(t.kbps, 20000)
    }

    // MARK: Feedback

    private let feedbackBytes = Data(hex: """
        20 0807060504030201 100f0e0d0c0b0a09 14131211 18171615 1c1b1a19 01 0005 409c0000 01
        02 01000000 0200 03000000 ffff
        """)

    private func feedback(nacks: [(frame: UInt32, shard: UInt16)]) -> Feedback {
        Feedback(clientUs: 0x0102_0304_0506_0708, highestSeq: 0x090A_0B0C_0D0E_0F10, received: 0x1112_1314,
                 rttUs: 0x1516_1718, haveShape: 0x191A_1B1C, wantKey: true, maxWidth: 1280, maxKbps: 40000,
                 hevc: true, nacks: nacks)
    }

    func testFeedbackLayout() throws {
        var out = Data()
        feedback(nacks: [(frame: 1, shard: 2), (frame: 3, shard: Spec.allShards)]).write(to: &out)
        XCTAssertEqual(out.hexString, feedbackBytes.hexString)
        var r = body(feedbackBytes)
        let f = try XCTUnwrap(Feedback.read(&r))
        XCTAssertEqual(f.clientUs, 0x0102_0304_0506_0708)
        XCTAssertEqual(f.highestSeq, 0x090A_0B0C_0D0E_0F10)
        XCTAssertEqual(f.received, 0x1112_1314)
        XCTAssertEqual(f.rttUs, 0x1516_1718)
        XCTAssertEqual(f.haveShape, 0x191A_1B1C)
        XCTAssertTrue(f.wantKey)
        XCTAssertEqual(f.maxWidth, 1280)
        XCTAssertEqual(f.maxKbps, 40000)
        XCTAssertTrue(f.hevc)
        XCTAssertEqual(f.nacks.map { $0.frame }, [1, 3])
        XCTAssertEqual(f.nacks.map { $0.shard }, [2, Spec.allShards])
    }

    // MARK: Input

    private let inputBytes = Data(hex: """
        21 04030201 0605 0807 02
        0c0b0a09 03 0000 88ffffff 0e0d 100f
        0d0b0a09 06 6800 00000000 1211 1413
        """)

    private func input() -> InputMessage {
        InputMessage(cursorSeq: 0x0102_0304, x: 0x0506, y: 0x0708, events: [
            InputEvent(id: 0x090A_0B0C, kind: 3, code: 0, value: -120, x: 0x0D0E, y: 0x0F10),
            InputEvent(id: 0x090A_0B0D, kind: 6, code: 0x68, value: 0, x: 0x1112, y: 0x1314),
        ])
    }

    func testInputLayout() throws {
        var out = Data()
        input().write(to: &out)
        XCTAssertEqual(out.hexString, inputBytes.hexString)
        var r = body(inputBytes)
        let i = try XCTUnwrap(InputMessage.read(&r))
        XCTAssertEqual(i.cursorSeq, 0x0102_0304)
        XCTAssertEqual(i.x, 0x0506)
        XCTAssertEqual(i.y, 0x0708)
        XCTAssertEqual(i.events.count, 2)
        guard i.events.count == 2 else { return }
        XCTAssertEqual(i.events[0].id, 0x090A_0B0C)
        XCTAssertEqual(i.events[0].kind, 3)
        XCTAssertEqual(i.events[0].value, -120)
        XCTAssertEqual(i.events[0].x, 0x0D0E)
        XCTAssertEqual(i.events[0].y, 0x0F10)
        XCTAssertEqual(i.events[1].kind, 6)
        XCTAssertEqual(i.events[1].code, 0x68)
    }

    // MARK: Damaged and oversized messages

    func testTruncatedMessagesAreRejected() {
        for n in 1..<videoBytes.count {
            var r = body(Data(videoBytes.prefix(n)))
            XCTAssertNil(VideoHeader.read(&r), "video, \(n) bytes")
        }
        for n in 1..<stateBytes.count {
            var r = body(Data(stateBytes.prefix(n)))
            XCTAssertNil(HostState.read(&r), "state, \(n) bytes")
        }
        for n in 1..<feedbackBytes.count {
            var r = body(Data(feedbackBytes.prefix(n)))
            XCTAssertNil(Feedback.read(&r), "feedback, \(n) bytes")
        }
        for n in 1..<inputBytes.count {
            var r = body(Data(inputBytes.prefix(n)))
            XCTAssertNil(InputMessage.read(&r), "input, \(n) bytes")
        }
    }

    /// Decrypted messages are often slices, whose indices do not start at 0.
    func testReadsFromASlice() throws {
        var r = Reader(videoBytes.dropFirst())
        let h = try XCTUnwrap(VideoHeader.read(&r))
        XCTAssertEqual(h.frame, 0x0102_0304)
        XCTAssertEqual(h.encodeUs, 0x1718_191A)
    }

    func testVideoHeaderConsumesExactlyOneBodyAtAnyAlignment() throws {
        let payload = patterned(Spec.shard)
        for offset in 0..<8 {
            let packet = Data(count: offset) + videoBytes + payload
            var reader = Reader(packet.dropFirst(offset))
            XCTAssertEqual(reader.int(UInt8.self), Wire.msgVideo)
            let h = try XCTUnwrap(VideoHeader.read(&reader))
            XCTAssertEqual(h.frame, video().frame)
            XCTAssertEqual(h.len, video().len)
            XCTAssertEqual(h.captureUs, video().captureUs)
            XCTAssertEqual(h.encodeUs, video().encodeUs)
            XCTAssertEqual(reader.rest(), payload)
        }
    }

    func testBiggestMessagesFitOneDatagram() throws {
        var out = Data()
        feedback(nacks: Array(repeating: (frame: UInt32(1), shard: UInt16(2)), count: 500)).write(to: &out)
        XCTAssertLessThanOrEqual(out.count + Spec.header + Spec.tag, Spec.maxDatagram)
        var r = body(out)
        XCTAssertEqual(try XCTUnwrap(Feedback.read(&r)).nacks.count, 180)

        out = Data()
        let event = InputEvent(id: 1, kind: 1, code: 0, value: 0, x: 0, y: 0)
        InputMessage(cursorSeq: 1, x: 0, y: 0, events: Array(repeating: event, count: 500)).write(to: &out)
        XCTAssertLessThanOrEqual(out.count + Spec.header + Spec.tag, Spec.maxDatagram)
        r = body(out)
        XCTAssertEqual(try XCTUnwrap(InputMessage.read(&r)).events.count, 70)
    }
}
