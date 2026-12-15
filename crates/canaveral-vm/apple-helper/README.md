# Canaveral Apple helper

This Swift package, `CanaveralAppleHelper`, targets macOS 26+. It holds three things:

| Product | What it is |
| --- | --- |
| `CanaveralVMHelper` | The helper process of the [Apple VM driver](../../../docs/core/apple-vms.md), with its targets `CanaveralVMHelperCore`, `CanaveralVMHelperPower` and `CanaveralVMSlotAnchor`. |
| `CanaveralVMCore` | The library the guest helpers share, with `CanaveralGuestPTYSupport`. |
| `CanaveralGuest`, `CanaveralAssignedGuest` | The macOS guest helpers, built on `CanaveralGuestDesktop`. The signed guest bundle runs inside macOS guests. |

The release 0.9 runner, manager apps and configuration check were deleted on
15 December 2026 and remain at tag `v0.9.0`. See `Package.swift` for targets
and dependencies.

Guest-helper HTTP endpoints are distinct from the Canaveral API; see [macOS guest helpers](../../../docs/macos-guest-helper.md) and how to prepare a [macOS desktop image](../../../docs/macos-desktop-image.md).

The [Apple VM driver](../../../docs/core/apple-vms.md) page also records what was proven on real hardware. The helper's tests read the shared protocol vectors in `crates/canaveral-vm/tests/`. The guest vectors are in `Tests/CanaveralVMCoreTests/Fixtures/`.

Build and test with `swift test --package-path crates/canaveral-vm/apple-helper` on macOS 26 or later.

Native boots, display/input, signing, guest connectivity and provider binding require target-platform acceptance. Existing disks, credential namespaces and persisted helper state are not migrated automatically.
