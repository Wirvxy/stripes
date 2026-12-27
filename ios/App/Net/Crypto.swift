import CryptoKit
import Foundation

/// Handshake (X25519 + 256-bit pairing key). Mirrors crates/proto/src/crypto.rs; the shared
/// vectors in crates/proto/vectors.txt keep the two in step.
enum Handshake {
    static let length = 84
    static let signedLength = 52

    private static func hkdf(salt: Data, ikm: Data, info: String, count: Int) -> Data {
        let key = HKDF<SHA256>.deriveKey(inputKeyMaterial: SymmetricKey(data: ikm), salt: salt,
                                         info: Data(info.utf8), outputByteCount: count)
        return key.withUnsafeBytes { Data($0) }
    }

    private static func authKey(_ psk: Data) -> SymmetricKey {
        SymmetricKey(data: hkdf(salt: Data(), ikm: psk, info: "pcr1 auth", count: 32))
    }

    static func helloTag(psk: Data, signed: Data) -> Data {
        Data(HMAC<SHA256>.authenticationCode(for: Data("pcr1 hello".utf8) + signed, using: authKey(psk)))
    }

    static func welcomeTag(psk: Data, hello: Data, signed: Data) -> Data {
        Data(HMAC<SHA256>.authenticationCode(for: Data("pcr1 welcome".utf8) + hello + signed, using: authKey(psk)))
    }

    static func isWelcome(_ welcome: Data, psk: Data, hello: Data) -> Bool {
        let welcome = Data(welcome)
        guard welcome.count == length, welcome[0] == Wire.kindWelcome, welcome[1] == Wire.version else {
            return false
        }
        // CryptoKit compares in constant time.
        return HMAC<SHA256>.isValidAuthenticationCode(
            Data(welcome.suffix(from: signedLength)),
            authenticating: Data("pcr1 welcome".utf8) + hello + welcome.prefix(signedLength),
            using: authKey(psk))
    }

    static func deriveKeys(dh: Data, psk: Data, hello: Data, welcome: Data) -> (c2s: Data, s2c: Data) {
        let salt = Data(SHA256.hash(data: hello + welcome))
        let okm = hkdf(salt: salt, ikm: dh + psk, info: "pcr1 keys", count: 64)
        return (c2s: Data(okm.prefix(32)), s2c: Data(okm.suffix(32)))
    }
}

final class ClientHandshake {
    private let psk: Data
    private let privateKey = Curve25519.KeyAgreement.PrivateKey()
    let hello: Data

    init(psk: Data) {
        self.psk = psk
        var random = SystemRandomNumberGenerator()
        var m = Data([Wire.kindHello, Wire.version, 0, 0])
        m.append(privateKey.publicKey.rawRepresentation)
        m.put(random.next())
        m.put(random.next())
        hello = m + Handshake.helloTag(psk: psk, signed: m)
    }

    /// Returns nil for anything that is not a genuine answer to this HELLO.
    func finish(_ welcome: Data) -> (sealer: Sealer, opener: Opener)? {
        guard Handshake.isWelcome(welcome, psk: psk, hello: hello),
              let peer = try? Curve25519.KeyAgreement.PublicKey(rawRepresentation: Data(welcome.dropFirst(4).prefix(32))),
              let secret = try? privateKey.sharedSecretFromKeyAgreement(with: peer)
        else { return nil }
        let dh = secret.withUnsafeBytes { Data($0) }
        let keys = Handshake.deriveKeys(dh: dh, psk: psk, hello: hello, welcome: welcome)
        return (sealer: Sealer(key: keys.c2s), opener: Opener(key: keys.s2c))
    }
}

private func nonce(_ seq: UInt64) throws -> AES.GCM.Nonce {
    var n = Data(count: 4)
    n.put(seq)
    return try AES.GCM.Nonce(data: n)
}

/// Encrypts outgoing datagrams with AES-256-GCM. Safe to use from several threads.
final class Sealer {
    private let key: SymmetricKey
    private let lock = NSLock()
    private var last: UInt64 = 0

    init(key: Data) {
        self.key = SymmetricKey(data: key)
    }

    func seal(_ plain: Data) -> Data {
        lock.lock()
        last += 1
        let seq = last
        lock.unlock()
        var header = Data(capacity: Wire.header)
        header.put(Wire.kindData)
        header.put(seq)
        guard let box = try? AES.GCM.seal(plain, using: key, nonce: nonce(seq), authenticating: header),
              var packet = box.combined
        else {
            // Only possible with a key of the wrong size; the PC drops an empty datagram.
            return Data()
        }
        // This is nonce, ciphertext and tag. The nonce is four zero bytes and the sequence number,
        // so with the kind in place of the last zero, everything from there on is the datagram.
        packet[packet.startIndex + 3] = Wire.kindData
        // Copied, because a slice would not start at index 0.
        return Data(packet.dropFirst(3))
    }
}

/// Decrypts incoming datagrams; rejects forgeries, replays and very old packets.
final class Opener {
    private let key: SymmetricKey
    private var window = ReplayWindow()
    /// Nonce, ciphertext and tag of the packet at hand. The first four bytes are always zero.
    private var scratch = [UInt8](repeating: 0, count: 2048)

    init(key: Data) {
        self.key = SymmetricKey(data: key)
    }

    func open(_ packet: Data) -> (seq: UInt64, plain: Data)? {
        packet.withUnsafeBytes { (bytes: UnsafeRawBufferPointer) in open(bytes: bytes) }
    }

    func open(bytes packet: UnsafeRawBufferPointer) -> (seq: UInt64, plain: Data)? {
        guard packet.count > Wire.header + Wire.tag, packet[0] == Wire.kindData else { return nil }
        var seq: UInt64 = 0
        for i in 0..<8 {
            seq |= UInt64(packet[1 + i]) << UInt64(8 * i)
        }
        guard window.fresh(seq) else { return nil }
        // CryptoKit wants nonce, ciphertext and tag in one piece. The packet has them in that order
        // already, only the nonce lacks its leading zeros.
        let size = 3 + packet.count
        if scratch.count < size { scratch = [UInt8](repeating: 0, count: size) }
        let header = UnsafeRawBufferPointer(rebasing: packet[0..<Wire.header])
        let sealed = UnsafeRawBufferPointer(rebasing: packet[1..<packet.count])
        let opened = scratch.withUnsafeMutableBytes { (buffer: UnsafeMutableRawBufferPointer) -> Data? in
            UnsafeMutableRawBufferPointer(rebasing: buffer[4..<size]).copyMemory(from: sealed)
            let combined = UnsafeRawBufferPointer(rebasing: buffer[0..<size])
            guard let box = try? AES.GCM.SealedBox(combined: combined) else { return nil }
            return try? AES.GCM.open(box, using: key, authenticating: header)
        }
        guard let plain = opened else { return nil }
        window.mark(seq)
        return (seq: seq, plain: plain)
    }
}

/// Sliding window over the last 2048 sequence numbers.
struct ReplayWindow {
    private static let size: UInt64 = 2048
    private var top: UInt64 = 0
    private var bits = [UInt64](repeating: 0, count: 32)

    init() {}

    func fresh(_ seq: UInt64) -> Bool {
        if seq == 0 { return false }
        if seq > top { return true }
        if top - seq >= Self.size { return false }
        let i = seq % Self.size
        return bits[Int(i / 64)] & (UInt64(1) << (i % 64)) == 0
    }

    mutating func mark(_ seq: UInt64) {
        if seq > top {
            if seq - top >= Self.size {
                bits = [UInt64](repeating: 0, count: 32)
            } else {
                for s in (top + 1)...seq {
                    let i = s % Self.size
                    bits[Int(i / 64)] &= ~(UInt64(1) << (i % 64))
                }
            }
            top = seq
        }
        let i = seq % Self.size
        bits[Int(i / 64)] |= UInt64(1) << (i % 64)
    }
}
