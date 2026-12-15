#if os(macOS)
import Foundation
import Security

/// Legacy login-Keychain APIs ignore the newer per-query UI flag in some cases.
/// This switch is process-local. Serialize and restore it around every vault operation.
enum MacKeychainInteraction {
    private static let lock = NSRecursiveLock()
    static func perform<T>(allowUI: Bool, _ operation: () throws -> T) throws -> T {
        lock.lock(); defer { lock.unlock() }
        var previous = DarwinBoolean(false)
        let read = SecKeychainGetUserInteractionAllowed(&previous)
        guard read == errSecSuccess else { throw KeychainAccessError(status: read) }
        let changed = SecKeychainSetUserInteractionAllowed(allowUI)
        guard changed == errSecSuccess else { throw KeychainAccessError(status: changed) }
        defer { SecKeychainSetUserInteractionAllowed(previous.boolValue) }
        return try operation()
    }
}

#endif
