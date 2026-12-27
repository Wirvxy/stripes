import XCTest
@testable import PCRemote

final class PairingCodeTests: XCTestCase {
    private let key = "000102030405060708090A0B0C0D0E0F101112131415161718191A1B1C1D1E1F"

    private func code(prefix: String = "PCR1", name: String = "MY-PC", port: String = "47800", key: String? = nil,
                      addresses: [String] = ["192.168.1.5", "100.64.0.1"]) -> String {
        ([prefix, name, port, key ?? self.key] + addresses).joined(separator: ":")
    }

    private func error(_ text: String) -> PairingError? {
        do {
            _ = try PairingCode.parse(text)
            return nil
        } catch {
            return error as? PairingError
        }
    }

    private func assertRejected(_ text: String, _ why: String, line: UInt = #line) {
        XCTAssertThrowsError(try PairingCode.parse(text), why, line: line) { error in
            XCTAssertTrue(error is PairingError, "\(why): unexpected error \(error)", line: line)
        }
    }

    func testValidCode() throws {
        let c = try PairingCode.parse(code())
        XCTAssertEqual(c.name, "MY-PC")
        XCTAssertEqual(c.port, 47800)
        XCTAssertEqual(c.key, patterned(32))
        XCTAssertEqual(c.addresses, ["192.168.1.5", "100.64.0.1"])
    }

    func testLowercaseKeyIsTheSameKey() throws {
        XCTAssertEqual(try PairingCode.parse(code(key: key.lowercased())).key, patterned(32))
    }

    func testSurroundingWhitespaceIsTrimmed() throws {
        XCTAssertEqual(try PairingCode.parse("  \n" + code() + " \r\n"), try PairingCode.parse(code()))
    }

    func testWhitespaceInsideIsRejected() {
        assertRejected(code(name: "MY PC", port: " 47800"), "space before the port")
        assertRejected(code(key: String(key.prefix(32)) + " " + String(key.suffix(31))), "space in the key")
        assertRejected(code(addresses: ["192.168.1.5", " 100.64.0.1"]), "space before an address")
    }

    func testOtherTextIsNotAPairingCode() {
        XCTAssertEqual(error("https://example.com"), .notAPairingCode)
        XCTAssertEqual(error(""), .notAPairingCode)
        XCTAssertEqual(error("hello"), .notAPairingCode)
    }

    func testNewerVersionIsNamedAsSuch() {
        XCTAssertEqual(error(code(prefix: "PCR2")), .unsupportedVersion)
    }

    func testPort() throws {
        XCTAssertEqual(try PairingCode.parse(code(port: "1")).port, 1)
        XCTAssertEqual(try PairingCode.parse(code(port: "65535")).port, 65535)
        for port in ["", "0", "65536", "-1", "+47800", "047800", "abc", "47800x"] {
            assertRejected(code(port: port), "port '\(port)'")
        }
    }

    func testKey() {
        assertRejected(code(key: ""), "no key")
        assertRejected(code(key: String(key.dropLast())), "63 digits")
        assertRejected(code(key: String(key.dropLast(2))), "62 digits")
        assertRejected(code(key: key + "0"), "65 digits")
        assertRejected(code(key: key + "00"), "66 digits")
        assertRejected(code(key: "G" + key.dropFirst()), "not hexadecimal")
        assertRejected(code(key: "+1" + key.dropFirst(2)), "sign in the key")
    }

    func testAddresses() throws {
        for address in ["", "1.2.3", "1.2.3.4.5", "256.1.1.1", "1.2.3.-4", "a.b.c.d", "pc.local", "1.2.3.4x", "01.2.3.4"] {
            assertRejected(code(addresses: [address]), "address '\(address)'")
            assertRejected(code(addresses: ["192.168.1.5", address]), "second address '\(address)'")
        }
        assertRejected(code(addresses: []), "no address")
        let many = (1...17).map { "10.0.0.\($0)" }
        XCTAssertEqual(try PairingCode.parse(code(addresses: Array(many.prefix(16)))).addresses.count, 16)
        assertRejected(code(addresses: many), "17 addresses")
    }

    func testWhenToSuggestReplacingAPairing() throws {
        let pc = PairedPC(id: UUID(), name: "Living room", port: 47800,
                          addresses: ["192.168.1.5", "100.64.0.1", "MY-PC.local"])
        let other = String(repeating: "AB", count: 32)
        let replaced = try PairingCode.parse(code(key: other, addresses: ["192.168.1.9", "100.64.0.1"]))
        XCTAssertTrue(pc.resembles(replaced), "new key and one new address")
        let otherPort = try PairingCode.parse(code(port: "47801", key: other))
        XCTAssertFalse(pc.resembles(otherPort), "a different host on the same machine")
        let namesake = try PairingCode.parse(code(key: other, addresses: ["10.0.0.5"]))
        XCTAssertFalse(pc.resembles(namesake), "another PC with the same name")
        let successor = try PairingCode.parse(code(name: "NEW-PC", key: other, addresses: ["192.168.1.5"]))
        XCTAssertFalse(pc.resembles(successor), "another PC that was given the old address")
    }

    func testCutOffCodesAreRejected() {
        let full = code(addresses: ["192.168.1.5"])
        for n in 0..<full.count {
            assertRejected(String(full.prefix(n)), "first \(n) characters")
        }
    }
}
