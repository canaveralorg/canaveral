import CryptoKit
import Foundation

enum PairingError: LocalizedError {
    case invalidLink
    case invalidAddress
    case invalidCode

    var errorDescription: String? {
        switch self {
        case .invalidLink: "Open or paste the USB pairing link shown on the target."
        case .invalidAddress: "Enter the target’s private IPv4 address, with port 9443 if shown."
        case .invalidCode: "Enter the 32-character pairing code shown on the target."
        }
    }
}

struct Pairing: Sendable {
    static let port = 9443

    let address: String
    let baseURL: URL
    let bearer: String
    private let pin: Data

    init(link: String) throws {
        let prefix = "canaveral://usb/"
        let link = link.trimmingCharacters(in: .whitespacesAndNewlines)
        guard link.prefix(prefix.count).lowercased() == prefix else {
            throw PairingError.invalidLink
        }
        let parts = link.dropFirst(prefix.count).split(separator: "#", omittingEmptySubsequences: false)
        guard parts.count == 2, parts[0].hasSuffix(":9443") else {
            throw PairingError.invalidLink
        }
        try self.init(endpoint: parts[0], code: parts[1])
    }

    init(address: String, code: String) throws {
        try self.init(
            endpoint: address.trimmingCharacters(in: .whitespacesAndNewlines)[...],
            code: code.trimmingCharacters(in: .whitespacesAndNewlines)[...]
        )
    }

    #if DEBUG
    // The QEMU integration test connects through a fixed, private loopback forward.
    init(testLoopbackForwarding pairing: Pairing) {
        address = "127.0.0.1"
        baseURL = URL(string: "https://127.0.0.1:9443/usb/v1")!
        pin = pairing.pin
        bearer = pairing.bearer
    }
    #endif

    private init(endpoint: Substring, code: Substring) throws {
        let parts = endpoint.split(separator: ":", omittingEmptySubsequences: false)
        guard let host = parts.first, Self.isPrivateIPv4(host),
              parts.count == 1 || (parts.count == 2 && parts[1] == "9443"),
              let url = URL(string: "https://\(host):\(Self.port)/usb/v1") else {
            throw PairingError.invalidAddress
        }
        guard code.utf8.count == 32, code.utf8.allSatisfy({ byte in
            (65...90).contains(byte) || (97...122).contains(byte) ||
            (48...57).contains(byte) || byte == 45 || byte == 95
        }), let bytes = Data(base64Encoded: String(code)
            .replacingOccurrences(of: "-", with: "+")
            .replacingOccurrences(of: "_", with: "/")), bytes.count == 24 else {
            throw PairingError.invalidCode
        }

        address = String(host)
        baseURL = url
        pin = bytes.prefix(12)
        bearer = bytes.suffix(12).base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
    }

    func matchesLeaf(_ der: Data) -> Bool {
        let prefix = SHA256.hash(data: der).prefix(12)
        return zip(prefix, pin).reduce(UInt8(0)) { $0 | ($1.0 ^ $1.1) } == 0
    }

    private static func isPrivateIPv4(_ host: Substring) -> Bool {
        let parts = host.split(separator: ".", omittingEmptySubsequences: false)
        let octets = parts.compactMap { UInt8($0) }
        guard parts.count == 4, octets.count == 4,
              zip(octets, parts).allSatisfy({ String($0.0) == $0.1 }) else {
            return false
        }
        return octets[0] == 10 ||
            (octets[0] == 169 && octets[1] == 254) ||
            (octets[0] == 172 && (16...31).contains(octets[1])) ||
            (octets[0] == 192 && octets[1] == 168)
    }
}
