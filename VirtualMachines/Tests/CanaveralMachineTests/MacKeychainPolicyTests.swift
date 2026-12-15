#if os(macOS)
import Foundation
import XCTest
@testable import CanaveralVMCore

/// The Keychain policy trusts only the bundle ids the packaging script signs. A typo there
/// silently turns the shared access list off, so compare the two directly.
final class MacKeychainPolicyTests: XCTestCase {
    func testPolicyIdentifiersMatchPackagedBundles() throws {
        let script = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .appendingPathComponent("../../script/build_and_run.sh").standardizedFileURL
        let text = try String(contentsOf: script, encoding: .utf8)
        let pattern = try NSRegularExpression(pattern: #"^\s*(\S+)\)\s*bundle="([^"]+)";\s*identifier=([A-Za-z0-9.-]+);"#, options: .anchorsMatchLines)
        var bundles: [String: (bundle: String, identifier: String)] = [:]
        for match in pattern.matches(in: text, range: NSRange(text.startIndex..., in: text)) {
            let field = { (index: Int) in String(text[Range(match.range(at: index), in: text)!]) }
            bundles[field(1)] = (field(2), field(3))
        }
        let host = try XCTUnwrap(bundles["CanaveralMachineHost"], "build_and_run.sh no longer packages the Machine Host")
        let manager = try XCTUnwrap(bundles["*"], "build_and_run.sh no longer packages the Machines app")
        XCTAssertEqual(MacKeychainPolicy.machineHostID, host.identifier)
        XCTAssertEqual(MacKeychainPolicy.machinesID, manager.identifier)
        XCTAssertEqual(Set(MacKeychainPolicy.identifiers), [host.identifier, manager.identifier])
        // The policy finds the helper at this path inside the main app.
        XCTAssertTrue(host.bundle.hasSuffix("/Contents/Helpers/CanaveralMachineHost.app"), host.bundle)
    }
}
#endif
