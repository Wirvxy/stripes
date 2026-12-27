import XCTest
@testable import PCRemote

/// The Rust test `crypto::tests::vectors` writes crates/proto/vectors.txt; both sides must agree on it.
final class VectorTests: XCTestCase {
    private let psk = patterned(32)
    private let dh = patterned(32, xor: 0xA0)
    private let hello = patterned(84, xor: 0x11)
    private let welcome = patterned(84, xor: 0x22)

    private func lines() throws -> [String] {
        let text = try XCTUnwrap(String(data: try resource("vectors", "txt"), encoding: .utf8))
        let lines = text.replacingOccurrences(of: "\r", with: "")
            .split(separator: "\n").map(String.init)
        XCTAssertEqual(lines.count, 5)
        return lines
    }

    func testHandshakeTags() throws {
        let v = try lines()
        XCTAssertEqual(Handshake.helloTag(psk: psk, signed: hello.prefix(52)).hexString, v[0])
        XCTAssertEqual(Handshake.welcomeTag(psk: psk, hello: hello, signed: welcome.prefix(52)).hexString, v[1])
    }

    func testDerivedKeys() throws {
        let v = try lines()
        let keys = Handshake.deriveKeys(dh: dh, psk: psk, hello: hello, welcome: welcome)
        XCTAssertEqual(keys.c2s.hexString, v[2])
        XCTAssertEqual(keys.s2c.hexString, v[3])
    }

    func testSealsTheSamePacketAsRust() throws {
        let v = try lines()
        let packet = Sealer(key: Data(hex: v[2])).seal(Data("hello from rust".utf8))
        XCTAssertEqual(packet.hexString, v[4])
    }

    func testOpensThePacketFromRust() throws {
        let v = try lines()
        let opened = try XCTUnwrap(Opener(key: Data(hex: v[2])).open(Data(hex: v[4])))
        XCTAssertEqual(opened.seq, 1)
        XCTAssertEqual(String(data: opened.plain, encoding: .utf8), "hello from rust")
    }
}
