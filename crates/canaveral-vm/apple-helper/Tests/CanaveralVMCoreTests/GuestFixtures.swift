import Foundation

/// Reads a guest vector from this test target's `Fixtures` directory.
func guestFixture(_ name: String) throws -> Data {
    try Data(contentsOf: URL(fileURLWithPath: #filePath).deletingLastPathComponent()
        .appendingPathComponent("Fixtures").appendingPathComponent(name))
}
