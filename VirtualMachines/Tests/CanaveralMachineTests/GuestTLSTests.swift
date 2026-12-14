import XCTest
import Foundation
@testable import CanaveralVMCore
import CanaveralMachines
@MainActor final class GuestTLSTests: XCTestCase {
    func testMACAndInterfaceSelection() throws {
        let vectors = try JSONSerialization.jsonObject(with: guestFixture("guest-mac.json")) as! [[String: String]]
        for row in vectors { XCTAssertEqual(GuestInterface.expectedMAC(machineId: row["machineId"]!), row["mac"]!) }
        let machine = Machine(name: "fixture", os: .macOS)
        XCTAssertEqual(GuestInterface.expectedMAC(machineId: machine.id.uuidString.lowercased()), machine.macAddress.lowercased())
        XCTAssertThrowsError(try GuestBootstrap(data: guestFixture("guest-bootstrap-v1.json")))
        let mac = GuestInterface.expectedMAC(machineId: "12345678-9abc-4def-8123-123456789abc")
        XCTAssertEqual(mac, "02:12:34:56:78:9a")
        let row = GuestInterfaceAddress(name: "en9", mac: mac, address: "192.168.64.3")
        XCTAssertEqual(try GuestInterface.select([row], mac: mac), row.address)
        XCTAssertThrowsError(try GuestInterface.select([row, row], mac: mac))
        XCTAssertThrowsError(try GuestInterface.select([.init(name: "en0", mac: mac, address: "169.254.1.1")], mac: mac))
    }
}
