import Foundation
import XCTest
@testable import ManageUSB

final class ManageUSBTests: XCTestCase {
    private let code = "ungWv48Bz-pBQUDeAAECAwQFBgcICQoL"
    private let disk = InstallerStatus.Disk(id: "disk-A", model: "SSD", serial: "0123", bytes: 42)

    func testPairingSeparatesEndpointLeafPinAndBearer() throws {
        let pairing = try Pairing(link: "canaveral://usb/192.168.1.20:9443#\(code)")
        XCTAssertEqual(pairing.baseURL.absoluteString, "https://192.168.1.20:9443/usb/v1")
        XCTAssertEqual(pairing.bearer, "AAECAwQFBgcICQoL")
        XCTAssertTrue(pairing.matchesLeaf(Data("abc".utf8)))
        XCTAssertFalse(pairing.matchesLeaf(Data("different certificate".utf8)))

        let urlSafe = try Pairing(address: " 172.16.0.4 ", code: "  \(code.prefix(16))_-\(code.suffix(14))\n")
        XCTAssertEqual(urlSafe.address, "172.16.0.4")
        XCTAssertEqual(urlSafe.bearer, "_-\(code.suffix(14))")
    }

    func testLinkLocalInstallerUsesPinnedHTTPS() throws {
        let link = try Pairing(link: "canaveral://usb/169.254.12.3:9443#\(code)")
        let manual = try Pairing(address: "169.254.12.3", code: code)
        XCTAssertEqual(link.baseURL, manual.baseURL)
        XCTAssertEqual(link.baseURL.absoluteString, "https://169.254.12.3:9443/usb/v1")
        XCTAssertThrowsError(try Pairing(address: "169.253.12.3", code: code))
    }

    func testRejectsInvalidEndpoints() {
        let endpoints = [
            "192.168.1.20:443", "127.0.0.1:9443", "172.15.0.1:9443", "172.32.0.1:9443",
            "192.168.1.020:9443", "192.168.1.256:9443", "192.168.1.20:09443",
            "usb.canaveral.invalid:9443", "[::1]:9443", "192.168.1.20:9443@10.0.0.1",
            "192.168.1.20:9443/path", "192.168.1.20:9443?q=1", "https://10.0.0.2:9443",
        ]
        for endpoint in endpoints {
            XCTAssertThrowsError(try Pairing(address: endpoint, code: code), endpoint) { error in
                XCTAssertEqual(error as? PairingError, .invalidAddress)
            }
        }
    }

    func testRejectsMalformedLinks() {
        let links = [
            "canaveral://usb/10.0.0.2",
            "https://usb/10.0.0.2:9443",
            "canaveral://other/10.0.0.2:9443",
            "canaveral://usb@usb/10.0.0.2:9443",
            "canaveral://usb/10.0.0.2?ip=10.0.0.3:9443",
            "canaveral://usb/10.0.0.2%3A9443",
        ]
        for link in links {
            XCTAssertThrowsError(try Pairing(link: "\(link)#\(code)"), link)
        }
    }

    func testRejectsInvalidCodes() {
        let invalidCodes = [
            "", "ungWv48Bz-pBQUDeAAECAwQFBgcICQo=", "ungWv48Bz+pBQUDeAAECAwQFBgcICQoL",
            "ungWv48Bz-pBQUDeAAECAwQFBgcICQo", "ungWv48Bz-pBQUDeAAECAwQFBgcICQo%4C",
            "ungWv48Bz-pBQUDeAAECAwQFBgcICQoL#",
        ]
        for (index, invalid) in invalidCodes.enumerated() {
            XCTAssertThrowsError(try Pairing(link: "canaveral://usb/10.0.0.2:9443#\(invalid)"), "case \(index)")
        }
    }

    func testDecodesStatusAndRecognizesAllTerminalStates() throws {
        let data = Data("""
            {"state":"ready","disks":[{"id":"disk-A","model":"SSD","serial":"0123","bytes":18446744073709551615}],"disk":null}
            """.utf8)
        let status = try JSONDecoder().decode(InstallerStatus.self, from: data)
        XCTAssertEqual(status.state, .ready)
        XCTAssertEqual(status.disks.first?.bytes, UInt64.max)
        XCTAssertNil(status.disk)

        let states: [(InstallerStatus.State, Bool)] = [
            (.ready, false), (.confirm, false), (.writing, false),
            (.complete, true), (.failed, true), (.cancelled, true),
        ]
        for (state, terminal) in states {
            let data = Data("""
                {"state":"\(state.rawValue)","disks":[],"disk":"disk-A"}
                """.utf8)
            let decoded = try JSONDecoder().decode(InstallerStatus.self, from: data)
            XCTAssertEqual(decoded.state, state)
            XCTAssertEqual(decoded.state.terminal, terminal)
            XCTAssertEqual(decoded.disk, disk.id)
        }
    }

    func testInstallRequiresExplicitChoiceFromCurrentDiskList() throws {
        var progress = InstallProgress()
        try progress.receive(InstallerStatus(state: .ready, disks: [disk], disk: nil))
        XCTAssertFalse(progress.queueInstall())
        progress.select("disk-a")
        XCTAssertFalse(progress.queueInstall())
        progress.select(disk.id)
        XCTAssertEqual(progress.selection, disk)
        let changed = InstallerStatus.Disk(id: disk.id, model: disk.model, serial: "4567", bytes: disk.bytes)
        try progress.receive(InstallerStatus(state: .ready, disks: [changed], disk: nil))
        XCTAssertNil(progress.selection)
        XCTAssertFalse(progress.queueInstall())

        progress.select(disk.id)
        XCTAssertTrue(progress.queueInstall())
        XCTAssertEqual(progress.takeInstallRequest(), disk.id)
        progress.acknowledgeInstall()
        XCTAssertEqual(progress.request, .accepted(disk.id))
        XCTAssertNil(progress.takeInstallRequest())
    }

    func testLosingInstallReplyOnlyAllowsStatusRecovery() throws {
        var progress = InstallProgress()
        let ready = InstallerStatus(state: .ready, disks: [disk], disk: nil)
        try progress.receive(ready)
        progress.select(disk.id)
        XCTAssertTrue(progress.queueInstall())
        XCTAssertEqual(progress.takeInstallRequest(), disk.id)
        XCTAssertEqual(progress.request, .uncertain(disk.id))
        XCTAssertFalse(progress.canLeaveUnacknowledgedRequest)

        try progress.receive(ready)
        XCTAssertTrue(progress.canLeaveUnacknowledgedRequest)
        progress.select(disk.id)
        XCTAssertFalse(progress.queueInstall())
        XCTAssertNil(progress.takeInstallRequest())
        XCTAssertThrowsError(try progress.receive(InstallerStatus(state: .confirm, disks: [], disk: "disk-B"))) {
            XCTAssertEqual($0 as? InstallerError, .differentDisk)
        }

        for state: InstallerStatus.State in [.confirm, .writing, .complete] {
            try progress.receive(InstallerStatus(state: state, disks: [], disk: disk.id))
            XCTAssertFalse(progress.canLeaveUnacknowledgedRequest)
            XCTAssertEqual(progress.status?.state, state)
            XCTAssertNil(progress.takeInstallRequest())
        }
    }

    func testFollowsAnExistingInstallationWithoutSendingARequest() throws {
        var progress = InstallProgress()
        try progress.receive(InstallerStatus(state: .confirm, disks: [disk], disk: disk.id))
        progress.select(disk.id)
        XCTAssertFalse(progress.queueInstall())
        XCTAssertNil(progress.takeInstallRequest())
        try progress.receive(InstallerStatus(state: .cancelled, disks: [], disk: disk.id))
        XCTAssertEqual(progress.status?.state.terminal, true)
    }
}
