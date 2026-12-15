# Apple VM driver

The Apple VM driver runs Linux and macOS guests on a Mac node through Apple's
Virtualization framework. The driver contract, the helper protocol and the
recovery rules are in the
[VM driver README](../../crates/canaveral-vm/README.md#apple-helper-protocol).
macOS installation and slots are in [macOS install and slot
recovery](macos-guests.md). This page says which parts of release 0.9 carry
over, what they were seen to do on a real Mac, and what only fixtures cover.

## Parts

| Part | Source | Bound to the `Driver` contract |
| --- | --- | --- |
| Driver | `crates/canaveral-vm/src/apple.rs` | Yes. `AppleDriver` implements `Driver`. |
| VM helper | `CanaveralVMHelper` in `VirtualMachines/` | Yes, over helper protocol v1 and v2. The Swift and Rust tests read the same golden frames in `crates/canaveral-vm/tests/`. |
| macOS guest helpers | `CanaveralGuest` and `CanaveralAssignedGuest` in `VirtualMachines/` | No. See [macOS guest helpers](../../VirtualMachines/Documentation/MacGuestHelper.md) and the [desktop image](../../VirtualMachines/Documentation/MacGuestImage.md). |
| 0.9 VM runner | `CanaveralVMRunner` and the `CanaveralMachines` library in `VirtualMachines/` | No. It reads and writes files in a machine directory and has its own lease guard. |
| 0.9 manager apps | `CanaveralMachinesApp` (`Apps/Manager`) and `CanaveralMachineHost` (`Apps/MachineHost`) in `VirtualMachines/`, with the desktop registry in `DesktopModel.swift`, `DesktopsView.swift` and `DesktopTarget` | No. Release 0.9 standalone manager. It registers guests by their Tailscale `.ts.net` address. |
| 0.9 configuration check | `CanaveralVMCheck` (`Tests/VMConfigurationCheck`) in `VirtualMachines/` | No. 0.9 configuration check. |
| Ownership helper | `crates/apple-native`, binary `apple-native-helper` | No. See [ownership helper](#ownership-helper). |

## Evidence

**No record in this repository shows `CanaveralVMHelper` or `AppleDriver`
running a guest on real hardware.** Every 0.9 trial below used
`CanaveralVMRunner`. The trials show that the approach works on a Mac. They do
not accept the new driver, whose own trials are listed in
[Apple driver qualification](../../crates/canaveral-vm/TRIAL-apple.md).

### Seen on real hardware in 0.9

All runs used Apple silicon Macs and a signed runner with the virtualization
entitlement, mostly with one guest at a time.

| Behaviour | What was observed | Record |
| --- | --- | --- |
| Linux direct kernel boot | The guest mounted its EROFS root, its launch medium and its ext4 workspace disk, and found the disks by serial. Both vsock channels connected. | [Native integration, 12 and 13 November 2026][native] |
| Stop at the lease deadline without a controller | The runner's parent was killed before the deadline. In the recorded full runs the runner was gone 86 to 316 ms after the deadline, before any recovery request. | [Native integration][native] |
| Lease renewal | A command succeeded after the original deadline under the renewed lease. | [Native integration][native] |
| Release and expiry cleanup | The runner and framework processes were gone and the machine directory, workspace and relay were removed before capacity was released. | [Native integration][native] |
| Linux EFI boot from a disk image | A desktop image reached ready in 25 to 35 seconds. An Ubuntu 24.04 server image reached running. | [Dashboard desktop][desktop], [0.8.0 host][host-080], [standalone host][standalone] |
| Stop, start and delete of an EFI guest | Stop was confirmed in 5 to 10 seconds. One graceful stop, after about four hours of uptime, had not finished after about eight minutes. An explicit power-off then stopped that guest in 5 seconds. | [0.8.0 host][host-080], [standalone host][standalone] |
| Ownership helper: quarantine and erase | Deleting a machine removed its storage directory and released its reservation. With the helper missing, deletion stayed pending and kept the reservation, and the same request completed once the helper was installed. | [Dashboard desktop][desktop], [standalone host][standalone] |
| Ownership helper: assignment quarantine | Parking a stopped machine removed its storage and assignment directories. The restored disk booted again. | [Cold storage][cold] |

### Fixture evidence only

| Behaviour | Why hardware evidence is missing |
| --- | --- |
| `AppleDriver` and `CanaveralVMHelper`: launch, attach, arm, pause, resume, stop proof, relaunch, upgrade preflight | Covered by the Rust driver tests and the Swift helper tests with fake guests and processes. |
| macOS guests: install, boot, slots, the assigned guest app and its TLS server, display, input, files, shells, accessibility | The 0.9 macOS trial [did not run][macos]. The new install path was merged without a hardware run. |
| Host sleep and wake across a deadline | Not exercised in any record. |
| Host power loss, and a daemon or controller restart during an operation | Listed as open in the 0.9 records. |
| Several VMs at once, and one root disk shared by running VMs | Listed as open in the 0.9 records. |
| Loss of only the data channel, and a relay connection from another user | Listed as open in the 0.9 records. |
| Reconciliation of work held after the parent was lost | The plan and the harness case exist. No native run is recorded. |
| Ownership helper: `process` and `terminate` | No trial record names them, and they have no Rust test. |

Release 0.9 also had a portable check in which the TypeScript provider issued a
launch identity and a Node client reached the Swift TLS server with it. It left
with that provider, so `GuestTLSIdentity` and `BoundTLSServer` have no test
until the new driver issues launch identities.

## Ownership helper

The helper removes a directory only while its device, inode, owner and
ownership receipt match what the caller recorded. It works relative to open
descriptors, never follows a link and never crosses to another device. The
caller keeps the removal journal.

`AppleDriver::destroy` does not use it. It moves the instance into a temporary
directory by path and deletes that. Connecting the two is more than a small
binding:

| Gap | Detail |
| --- | --- |
| No recorded identity | The Apple owner record does not hold the instance directory's device, inode and marker. The helper requires them. |
| No durable removal intent | If the driver stops after the move, the files stay under a temporary name that `list` does not report. Retrying `destroy` with the same handle returns `InstanceNotOwned`, which the contract defines as "no lifecycle change". |
| No inventory of pending removals | `Driver` has no operation that reports a detached instance whose files remain, so a supervisor without the handle cannot find it. |
| Different receipts | The helper accepts `canaveral-owner.json` or `assignment.json`. The driver writes `owner.json`. |
| Signals | `terminate` sends SIGTERM to a 0.9 runner, recognised by its arguments. The new driver never signals a helper that may hold a guest, and a process exit is not stop proof. |

The Windows and Firecracker paths of the QEMU driver already record a directory
identity and a removal intent and finish the removal when `destroy` is retried,
without a change to the trait. The Apple driver can follow them, reusing the
helper's descriptor-relative removal as library code. Only the inventory of
pending removals needs the contract to change.

[native]: https://github.com/seventwo-studio/canaveral/blob/v0.9.0/coordination/native-acceptance/README.md
[desktop]: https://github.com/seventwo-studio/canaveral/blob/v0.9.0/coordination/native-acceptance/dashboard-desktop.md
[macos]: https://github.com/seventwo-studio/canaveral/blob/v0.9.0/coordination/native-acceptance/dashboard-desktop-macos.md
[host-080]: https://github.com/seventwo-studio/canaveral/blob/v0.9.0/coordination/native-acceptance/apple-host-0.8.0.md
[cold]: https://github.com/seventwo-studio/canaveral/blob/v0.9.0/coordination/native-acceptance/cold-storage-apple-linux.md
[standalone]: https://github.com/seventwo-studio/canaveral/blob/740d1e6d/coordination/native-acceptance/standalone-apple-host.md
