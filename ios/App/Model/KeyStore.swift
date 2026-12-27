import Foundation
import Security

struct KeychainError: LocalizedError {
    let status: OSStatus

    var errorDescription: String? {
        let detail = SecCopyErrorMessageString(status, nil) as String? ?? "error \(status)"
        return "The key could not be stored in the Keychain (\(detail))."
    }
}

/// Pairing keys, one Keychain item per PC. They never leave this device, not even in a backup.
enum KeyStore {
    private static let service = "app.pcremote.client.pairing"

    private static func query(_ id: UUID?) -> [CFString: Any] {
        var q: [CFString: Any] = [kSecClass: kSecClassGenericPassword, kSecAttrService: service]
        if let id { q[kSecAttrAccount] = id.uuidString }
        return q
    }

    static func save(_ key: Data, for id: UUID) throws {
        // Keep the existing key if saving a replacement fails.
        let changes: [CFString: Any] = [kSecValueData: key]
        let update = SecItemUpdate(query(id) as CFDictionary, changes as CFDictionary)
        if update == errSecSuccess { return }
        guard update == errSecItemNotFound else { throw KeychainError(status: update) }
        var item = query(id)
        item[kSecValueData] = key
        item[kSecAttrAccessible] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        let status = SecItemAdd(item as CFDictionary, nil)
        guard status == errSecSuccess else { throw KeychainError(status: status) }
    }

    static func load(_ id: UUID) -> Data? {
        var q = query(id)
        q[kSecReturnData] = true
        q[kSecMatchLimit] = kSecMatchLimitOne
        var result: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &result) == errSecSuccess else { return nil }
        return result as? Data
    }

    static func remove(_ id: UUID) {
        SecItemDelete(query(id) as CFDictionary)
    }

    static func removeAll() {
        SecItemDelete(query(nil) as CFDictionary)
    }
}
