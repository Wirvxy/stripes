import Combine
import Foundation

struct PairedPC: Codable, Identifiable, Equatable {
    let id: UUID
    var name: String
    var port: UInt16
    /// The IPv4 addresses from the code, then NAME.local, which still works on the same Wi-Fi
    /// after the router has given the PC a new address, and after the user has renamed the entry.
    var addresses: [String]

    /// These details can coincide on different networks. Only suggest a replacement.
    func resembles(_ code: PairingCode) -> Bool {
        port == code.port && addresses.contains("\(code.name).local")
            && code.addresses.contains(where: { addresses.contains($0) })
    }
}

/// List in UserDefaults, keys only in the Keychain (this device only).
@MainActor
final class PCStore: ObservableObject {
    @Published private(set) var pcs: [PairedPC] = []

    private static let listKey = "pairedPCs"
    private let defaults = UserDefaults.standard

    init() {
        if let data = defaults.data(forKey: Self.listKey),
           let saved = try? JSONDecoder().decode([PairedPC].self, from: data) {
            pcs = saved
        }
        if pcs.isEmpty {
            // Keychain items outlive the app, so drop the keys of an earlier installation.
            KeyStore.removeAll()
        }
    }

    /// Only an exact key match identifies a PC without asking.
    func possibleReplacement(for code: PairingCode) -> PairedPC? {
        let matches = pcs.filter { $0.resembles(code) }
        guard matches.count == 1, !pcs.contains(where: { KeyStore.load($0.id) == code.key }) else { return nil }
        return matches.first
    }

    /// Same key as an existing entry: updates it instead of adding a second one.
    @discardableResult
    func add(_ code: PairingCode, replacing confirmed: UUID? = nil) throws -> PairedPC {
        let addresses = code.addresses + ["\(code.name).local"]
        var known = pcs.firstIndex(where: { KeyStore.load($0.id) == code.key })
        if known == nil, let confirmed, let i = pcs.firstIndex(where: { $0.id == confirmed && $0.resembles(code) }) {
            try KeyStore.save(code.key, for: pcs[i].id)
            known = i
        }
        if let i = known {
            // The name stays: the user may have chosen it.
            pcs[i].port = code.port
            pcs[i].addresses = addresses
            save()
            return pcs[i]
        }
        let pc = PairedPC(id: UUID(), name: code.name, port: code.port, addresses: addresses)
        try KeyStore.save(code.key, for: pc.id)
        pcs.append(pc)
        save()
        return pc
    }

    func rename(_ id: UUID, to name: String) {
        guard let i = pcs.firstIndex(where: { $0.id == id }) else { return }
        pcs[i].name = name
        save()
    }

    func remove(_ id: UUID) {
        KeyStore.remove(id)
        pcs.removeAll { $0.id == id }
        save()
    }

    func key(for id: UUID) -> Data? {
        KeyStore.load(id)
    }

    private func save() {
        if let data = try? JSONEncoder().encode(pcs) {
            defaults.set(data, forKey: Self.listKey)
        }
    }
}
