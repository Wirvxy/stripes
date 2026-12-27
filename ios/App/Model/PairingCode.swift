import Foundation

enum PairingError: LocalizedError {
    case notAPairingCode, unsupportedVersion, damaged

    var errorDescription: String? {
        switch self {
        case .notAPairingCode:
            return "This is not a Stripes code. Use the code that Stripes shows on your PC."
        case .unsupportedVersion:
            return "This code comes from a newer version of Stripes. Update the app on this device, then try again."
        case .damaged:
            return "The code is incomplete or damaged. Scan or copy the whole code again."
        }
    }
}

struct PairingCode: Equatable {
    let name: String
    let port: UInt16
    /// 32 bytes. Whoever has it can control the PC, so it must never be logged.
    let key: Data
    /// IPv4, 1...16.
    let addresses: [String]

    /// PCR1:NAME:PORT:<64 hex>:ip[:ip...]  Strict; trims surrounding whitespace only.
    static func parse(_ text: String) throws -> PairingCode {
        let parts = text.trimmingCharacters(in: .whitespacesAndNewlines)
            .split(separator: ":", omittingEmptySubsequences: false)
            .map(String.init)
        guard let tag = parts.first, tag.hasPrefix("PCR"), isDigits(tag.dropFirst(3)) else {
            throw PairingError.notAPairingCode
        }
        guard tag == "PCR1" else { throw PairingError.unsupportedVersion }
        guard (5...20).contains(parts.count),
              isName(parts[1]),
              let port = UInt16(parts[2]), port > 0, String(port) == parts[2],
              let key = bytes(hex: parts[3]), key.count == 32
        else { throw PairingError.damaged }
        let addresses = Array(parts[4...])
        guard addresses.allSatisfy(isIPv4) else { throw PairingError.damaged }
        return PairingCode(name: parts[1], port: port, key: key, addresses: addresses)
    }

    private static func isDigits<S: StringProtocol>(_ s: S) -> Bool {
        !s.isEmpty && s.utf8.allSatisfy { (48...57).contains($0) }
    }

    /// The PC sends its host name: letters, digits and hyphens, at most 63 characters.
    static func isName(_ s: String) -> Bool {
        guard (1...63).contains(s.utf8.count) else { return false }
        return s.utf8.allSatisfy { (c: UInt8) -> Bool in
            switch c {
            case 48...57, 65...90, 97...122, 45: return true
            default: return false
            }
        }
    }

    static func isIPv4(_ s: String) -> Bool {
        let parts = s.split(separator: ".", omittingEmptySubsequences: false)
        return parts.count == 4 && parts.allSatisfy { part in
            guard isDigits(part), let n = UInt8(part) else { return false }
            return String(n) == part
        }
    }

    private static func bytes(hex: String) -> Data? {
        func value(_ c: UInt8) -> UInt8? {
            switch c {
            case 48...57: return c - 48
            case 65...70: return c - 55
            case 97...102: return c - 87
            default: return nil
            }
        }
        let digits = Array(hex.utf8)
        guard digits.count % 2 == 0 else { return nil }
        var out = Data(capacity: digits.count / 2)
        for i in stride(from: 0, to: digits.count, by: 2) {
            guard let high = value(digits[i]), let low = value(digits[i + 1]) else { return nil }
            out.append(high << 4 | low)
        }
        return out
    }
}
