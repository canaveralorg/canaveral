import Foundation
import Security

enum InstallerError: LocalizedError {
    case unavailable
    case untrusted
    case unauthorized
    case invalidStatus
    case differentDisk

    var errorDescription: String? {
        switch self {
        case .unavailable: "Connection unavailable. Waiting to reconnect."
        case .untrusted: "Couldn’t verify the installer. Check the address and pairing code on the target."
        case .unauthorized: "The installer rejected the pairing code. Check the target for its current code."
        case .invalidStatus: "The installer returned an unexpected status response. Check the target console."
        case .differentDisk: "The installer reported a different disk. Check the target console before proceeding."
        }
    }
}

final class USBInstaller: Sendable {
    private let pairing: Pairing
    private let session: URLSession

    init(pairing: Pairing) {
        self.pairing = pairing
        let configuration = URLSessionConfiguration.ephemeral
        configuration.connectionProxyDictionary = [:]
        configuration.urlCredentialStorage = nil
        configuration.httpCookieStorage = nil
        configuration.urlCache = nil
        configuration.requestCachePolicy = .reloadIgnoringLocalCacheData
        configuration.timeoutIntervalForRequest = 10
        configuration.timeoutIntervalForResource = 10
        session = URLSession(configuration: configuration, delegate: PinnedConnection(pairing), delegateQueue: nil)
    }

    deinit {
        session.invalidateAndCancel()
    }

    func status() async throws -> InstallerStatus {
        let (data, response) = try await send(request("status"))
        switch response.statusCode {
        case 200:
            guard let status = try? JSONDecoder().decode(InstallerStatus.self, from: data) else {
                throw InstallerError.invalidStatus
            }
            return status
        case 401, 403: throw InstallerError.unauthorized
        case 500...599: throw InstallerError.unavailable
        default: throw InstallerError.invalidStatus
        }
    }

    func requestInstall(on disk: String) async throws -> Bool {
        struct Payload: Encodable { let disk: String }

        let body = try JSONEncoder().encode(Payload(disk: disk))
        var request = request("install")
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.setValue(String(body.count), forHTTPHeaderField: "Content-Length")
        request.httpBodyStream = InputStream(data: body)
        let (_, response) = try await send(request)
        return response.statusCode == 202
    }

    private func request(_ endpoint: String) -> URLRequest {
        var request = URLRequest(url: pairing.baseURL.appendingPathComponent(endpoint))
        request.setValue("Bearer \(pairing.bearer)", forHTTPHeaderField: "Authorization")
        return request
    }

    private func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        let (data, response): (Data, URLResponse)
        do {
            (data, response) = try await session.data(for: request)
        } catch {
            try Task.checkCancellation()
            switch (error as? URLError)?.code {
            case .cancelled, .secureConnectionFailed, .serverCertificateUntrusted,
                 .serverCertificateHasUnknownRoot, .serverCertificateHasBadDate,
                 .serverCertificateNotYetValid, .appTransportSecurityRequiresSecureConnection:
                throw InstallerError.untrusted
            default:
                throw InstallerError.unavailable
            }
        }
        guard let response = response as? HTTPURLResponse else { throw InstallerError.invalidStatus }
        return (data, response)
    }
}

private final class PinnedConnection: NSObject, URLSessionTaskDelegate {
    private let pairing: Pairing

    init(_ pairing: Pairing) {
        self.pairing = pairing
    }

    func urlSession(
        _ session: URLSession,
        didReceive challenge: URLAuthenticationChallenge,
        completionHandler: @escaping @Sendable (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) {
        let space = challenge.protectionSpace
        guard space.authenticationMethod == NSURLAuthenticationMethodServerTrust,
              !space.isProxy(), space.host == pairing.address, space.port == Pairing.port,
              let trust = space.serverTrust,
              SecTrustSetNetworkFetchAllowed(trust, false) == errSecSuccess,
              let leaf = (SecTrustCopyCertificateChain(trust) as? [SecCertificate])?.first,
              pairing.matchesLeaf(SecCertificateCopyData(leaf) as Data) else {
            completionHandler(.cancelAuthenticationChallenge, nil)
            return
        }
        // TLS proves possession of the key for the pinned leaf, even though its
        // name is usb.canaveral.invalid and the request uses the target IP.
        completionHandler(.useCredential, URLCredential(trust: trust))
    }

    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        didReceive challenge: URLAuthenticationChallenge,
        completionHandler: @escaping @Sendable (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) {
        urlSession(session, didReceive: challenge, completionHandler: completionHandler)
    }

    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest,
        completionHandler: @escaping @Sendable (URLRequest?) -> Void
    ) {
        completionHandler(nil)
    }

    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        needNewBodyStream completionHandler: @escaping @Sendable (InputStream?) -> Void
    ) {
        // Never provide a replacement body for an install POST.
        completionHandler(nil)
    }
}
