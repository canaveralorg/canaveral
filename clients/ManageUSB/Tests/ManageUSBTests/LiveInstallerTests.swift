#if DEBUG
import Darwin
import Foundation
import XCTest
@testable import ManageUSB

final class LiveInstallerTests: XCTestCase {
    @MainActor
    func testRequestsInstallationAndObservesConsoleCancellation() async throws {
        guard let path = ProcessInfo.processInfo.environment["MANAGE_USB_VM_PAIRING_FILE"],
              !path.isEmpty else {
            throw XCTSkip("Set MANAGE_USB_VM_PAIRING_FILE to run the QEMU installer test.")
        }
        guard let code = Self.readPrivateCode(at: path) else {
            XCTFail("Could not read the private QEMU pairing file.")
            return
        }
        guard let guest = try? Pairing(address: "10.0.2.15:9443", code: code) else {
            XCTFail("The QEMU pairing file did not contain a valid installer code.")
            return
        }
        let installer = USBInstaller(pairing: Pairing(testLoopbackForwarding: guest))
        guard let initial = try? await installer.status() else {
            XCTFail("Could not read the initial QEMU installer status.")
            return
        }
        guard initial.state == .ready else {
            XCTFail("The QEMU installer must be ready before requesting installation.")
            return
        }
        guard initial.disks.count == 1, let disk = initial.disks.first,
              disk.serial == "CANAVERALTEST" else {
            XCTFail("Expected exactly one eligible disk with serial CANAVERALTEST.")
            return
        }

        let clock = ContinuousClock()
        let deadline = clock.now + .seconds(30)
        do {
            try await withThrowingTaskGroup(of: Void.self) { group in
                group.addTask {
                    guard try await installer.requestInstall(on: disk.id) else {
                        throw CancellationFailure.requestRejected
                    }
                    while true {
                        let status = try await installer.status()
                        guard clock.now < deadline else { throw CancellationFailure.timedOut }
                        guard status.state == .confirm || status.state == .cancelled else {
                            throw CancellationFailure.unexpectedState
                        }
                        guard status.disk?.utf8.elementsEqual(disk.id.utf8) == true else {
                            throw CancellationFailure.differentDisk
                        }
                        if status.state == .cancelled { return }
                        try await Task.sleep(for: .milliseconds(250))
                    }
                }
                group.addTask {
                    try await clock.sleep(until: deadline)
                    throw CancellationFailure.timedOut
                }
                defer { group.cancelAll() }
                _ = try await group.next()
            }
        } catch let failure as CancellationFailure {
            XCTFail(failure.rawValue)
        } catch {
            XCTFail("Could not request installation or read cancellation status.")
        }
    }

    private enum CancellationFailure: String, Error {
        case requestRejected = "The QEMU installer did not accept the installation request."
        case timedOut = "The QEMU installer did not report cancellation within 30 seconds."
        case unexpectedState = "Expected the QEMU installer to await confirmation or report cancellation."
        case differentDisk = "The QEMU installer reported a different disk after the installation request."
    }

    private static func readPrivateCode(at path: String) -> String? {
        let descriptor = open(path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        guard descriptor >= 0 else { return nil }
        let file = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)
        var metadata = stat()
        guard fstat(descriptor, &metadata) == 0,
              metadata.st_mode & S_IFMT == S_IFREG,
              metadata.st_mode & 0o077 == 0,
              metadata.st_uid == geteuid() else {
            return nil
        }
        // A 32-byte code may end with a newline or CRLF.
        guard let data = try? file.read(upToCount: 35), data.count <= 34 else { return nil }
        return String(data: data, encoding: .utf8)
    }
}
#endif
