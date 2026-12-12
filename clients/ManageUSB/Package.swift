// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "ManageUSB",
    platforms: [.iOS(.v17), .macOS(.v14)],
    products: [.library(name: "ManageUSB", targets: ["ManageUSB"])],
    targets: [
        .target(name: "ManageUSB"),
        .testTarget(name: "ManageUSBTests", dependencies: ["ManageUSB"]),
    ]
)
