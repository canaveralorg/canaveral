# Canaveral Virtual Machines

This Swift package targets macOS 26+. Its `CanaveralVMHelper` is the helper of the Apple VM driver; it also holds the macOS guest helpers and parts of release 0.9 described in [Apple VM driver](../docs/core/apple-vms.md#parts). See `Package.swift` for products and dependencies. The signed guest bundle runs inside macOS guests.

Guest-helper HTTP endpoints are distinct from the Canaveral API; see [macOS guest helpers](Documentation/MacGuestHelper.md), how to prepare a [macOS desktop image](Documentation/MacGuestImage.md) and the 0.9 runner's [direct Linux boot](Documentation/DirectBoot.md).

`CanaveralVMHelper` is the helper process of the [Apple VM driver](../docs/core/apple-vms.md), which also records what was proven on real hardware. Its tests read the shared protocol vectors in `crates/canaveral-vm/tests/`. The guest vectors are in `Tests/CanaveralMachineTests/Fixtures/`.

Build and test with `swift test --package-path VirtualMachines` on macOS 26 or later.

Native boots, display/input, signing, guest connectivity and provider binding require target-platform acceptance. Existing disks, credential namespaces and persisted helper state are not migrated automatically.
