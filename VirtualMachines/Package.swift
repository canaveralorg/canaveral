// swift-tools-version: 6.0
import PackageDescription
let package = Package(
    name: "CanaveralVirtualMachines", platforms: [.macOS("26.0")],
    products: [
        .library(name: "CanaveralVMCore", targets: ["CanaveralVMCore"]),
        .executable(name: "CanaveralAssignedGuest", targets: ["CanaveralAssignedGuest"]),
        .executable(name: "CanaveralGuest", targets: ["CanaveralGuest"]),
        .executable(name: "CanaveralVMHelper", targets: ["CanaveralVMHelper"])
    ], targets: [
        .target(name: "CanaveralGuestPTYSupport"),
        .target(name: "CanaveralVMCore", dependencies: ["CanaveralGuestPTYSupport"]),
        .target(name: "CanaveralGuestDesktop", dependencies: ["CanaveralVMCore"]),
        .executableTarget(name: "CanaveralAssignedGuest", dependencies: ["CanaveralVMCore", "CanaveralGuestDesktop"], path: "Apps/AssignedGuest"),
        .executableTarget(name: "CanaveralGuest", dependencies: ["CanaveralVMCore", "CanaveralGuestDesktop"], path: "Apps/GuestHelper"),
        .target(name: "CanaveralVMHelperCore"),
        .target(name: "CanaveralVMSlotAnchor"),
        .target(name: "CanaveralVMHelperPower", linkerSettings: [.linkedFramework("IOKit")]),
        .executableTarget(name: "CanaveralVMHelper", dependencies: ["CanaveralVMHelperCore", "CanaveralVMHelperPower", "CanaveralVMSlotAnchor"]),
        .executableTarget(name: "CanaveralVMWatchdogFixture", dependencies: ["CanaveralVMHelperCore"],
                          path: "Tests/VMWatchdogFixture"),
        .testTarget(name: "CanaveralVMHelperTests", dependencies: [
            "CanaveralVMHelper", "CanaveralVMHelperCore", "CanaveralVMWatchdogFixture"
        ]),
        .testTarget(name: "CanaveralVMCoreTests", dependencies: ["CanaveralVMCore", "CanaveralGuestDesktop"],
                    exclude: ["Fixtures"])
    ])
