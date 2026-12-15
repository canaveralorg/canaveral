import XCTest
import Foundation
import CanaveralVMCore

private struct BootstrapDevice: GuestDesktopDevice {
    func capture() async throws -> DesktopFrame { throw CanaveralError.interrupted }
    func perform(_ action: DesktopAction) async throws { XCTFail("Unexpected native input") }
}
@MainActor final class GuestBootstrapTests: XCTestCase {
    func payload() throws -> Data { try guestFixture("guest-bootstrap-v2.json") }
    func testStrictPayloadAndSelectorNoFallback() throws {
        let bytes = try payload(), valid = GuestBootstrapMount(path: "/fixture", filesystem: "cd9660", label: "CANAVERAL_BOOT", readOnly: true)
        XCTAssertNoThrow(try GuestBootstrapSelector.select(mounts: { [valid] }, read: { _ in bytes }))
        for mounts in [[], [valid, valid], [.init(path: "/fixture", filesystem: "cd9660", label: "OTHER", readOnly: true)], [.init(path: "/fixture", filesystem: "cd9660", label: "CANAVERAL_BOOT", readOnly: false)]] {
            var started = false
            XCTAssertThrowsError(try AssignedGuestStartup.start(isVirtualGuest: true, mounts: { mounts }, read: { _ in bytes }) { _ in started = true })
            XCTAssertFalse(started)
        }
        XCTAssertThrowsError(try AssignedGuestStartup.start(isVirtualGuest: false, mounts: { [valid] }, read: { _ in bytes }) { _ in XCTFail() })
        let duplicate = String(decoding: bytes, as: UTF8.self).replacingOccurrences(of: "\"version\": 2", with: "\"version\": 2, \"version\": 2")
        XCTAssertThrowsError(try GuestBootstrap(data: Data(duplicate.utf8)))
        var object = try JSONSerialization.jsonObject(with: bytes) as! [String: Any]
        for (key, value) in [("extra", 1 as Any), ("version", true), ("credential", "not-canonical")] {
            var bad = object; bad[key] = value
            XCTAssertThrowsError(try GuestBootstrap(data: JSONSerialization.data(withJSONObject: bad)))
        }
        object["assignment"] = ["version": 1]
        XCTAssertThrowsError(try GuestBootstrap(data: JSONSerialization.data(withJSONObject: object)))
        XCTAssertThrowsError(try GuestBootstrap(data: Data(repeating: 32, count: 4097)))
    }
    func testReadRejectsExtraFilesSymlinksAndMountSubstitution() throws {
        let root = FileManager.default.temporaryDirectory.resolvingSymlinksInPath().appendingPathComponent("BootstrapRead-\(UUID())")
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let path = root.resolvingSymlinksInPath(), file = path.appendingPathComponent("assignment.json")
        try payload().write(to: file)
        let mount = GuestBootstrapMount(path: path.path, filesystem: "cd9660", label: "CANAVERAL_BOOT", readOnly: true)
        XCTAssertNoThrow(try GuestBootstrapSelector.read(mount))
        let extra = path.appendingPathComponent("extra"); try Data().write(to: extra)
        XCTAssertThrowsError(try GuestBootstrapSelector.read(mount)); try FileManager.default.removeItem(at: extra)
        try FileManager.default.removeItem(at: file); try FileManager.default.createSymbolicLink(at: file, withDestinationURL: extra)
        XCTAssertThrowsError(try GuestBootstrapSelector.read(mount))
    }
    func testStartupBridgeServesBoundIdentityOnly() async throws {
        let bytes = try payload()
        let root = FileManager.default.temporaryDirectory.resolvingSymlinksInPath().appendingPathComponent("BootstrapBridge-\(UUID())")
        defer { try? FileManager.default.removeItem(at: root) }
        let mount = GuestBootstrapMount(path: "/fixture", filesystem: "cd9660", label: "CANAVERAL_BOOT", readOnly: true)
        let bootstrap = try AssignedGuestStartup.start(isVirtualGuest: true, mounts: { [mount] }, read: { _ in bytes }) { $0 }
        try GuestAssignedLaunchAttempt.consume(state: root.appendingPathComponent(bootstrap.assignment.launchId))
        XCTAssertThrowsError(try GuestAssignedLaunchAttempt.consume(state: root.appendingPathComponent(bootstrap.assignment.launchId)))
        let bridge = try DesktopBridge(token: bootstrap.credential, device: BootstrapDevice(), journalURL: root.appendingPathComponent(bootstrap.assignment.launchId + "/inputs.json"), assignment: bootstrap.assignment)
        let nonce = Data(repeating: 7, count: 32).base64URL
        let response = await bridge.handle(.init(method: "GET", target: "/v1/identity", headers: ["authorization": try bootstrap.assignment.authorization(credential: bootstrap.credential, nonce: nonce)], body: Data()))
        XCTAssertEqual(response.status, 200)
        let legacy = await bridge.handle(.init(method: "GET", target: "/v1/identity", headers: ["authorization": "Bearer " + bootstrap.credential], body: Data()))
        XCTAssertEqual(legacy.status, 401)
    }
}
