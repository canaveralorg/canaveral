# Apple VM driver

The Apple VM driver runs Linux and macOS guests on a Mac node through Apple's
Virtualization framework. The driver contract, the helper protocol and the
recovery rules are in the
[VM driver README](../../README.md#apple-helper-protocol).
macOS installation and slots are in [macOS install and slot
recovery](macos-guests.md). This page says which parts of release 0.9 carry
over, what they were seen to do on a real Mac, and what only fixtures cover.

## Parts

| Part | Source | Bound to the `Driver` contract |
| --- | --- | --- |
| Driver | `src/core/compute/backends/vm/providers/apple/mod.rs` | Yes. `AppleDriver` implements `Driver`. |
| VM helper | `CanaveralVMHelper` in `src/core/compute/backends/vm/providers/apple/helper/` | Yes, over helper protocol v2. The Swift and Rust tests read the same golden frames in `src/core/compute/backends/vm/tests/`. |
| macOS guest helpers | `CanaveralGuest` and `CanaveralAssignedGuest` in `src/core/compute/backends/vm/providers/apple/helper/` | No. See [macOS guest helpers](guest-helpers.md) and the [desktop image](desktop-image.md). |
| Ownership helper | `src/core/compute/backends/vm/providers/apple/ownership`, binary `apple-native-helper` | No. See [ownership helper](#ownership-helper). |

The 0.9 runner `CanaveralVMRunner`, its `CanaveralMachines` library, the
manager apps and the configuration check were deleted on 15 December 2026.
They are at tag `v0.9.0`.

## Evidence

The [20 December Linux guest rehearsal](../../../../../../../tools/lab/cluster-results.md#apple-helper-on-20-december-2026)
ran `AppleDriver` and a development-signed `CanaveralVMHelper` on one
Apple silicon Mac. All four modes booted. Three exercised the vsock relay
and the fourth omitted the socket device. After the launcher exited, a
fresh driver checked the stop proof against the generation and helper PID
and verified cleanup. [Apple driver qualification](../../TRIAL-apple.md)
still requires the wider hardware trials, including sleep and wake.

On [21 December](../../../../../../../tools/lab/cluster-results.md#supervised-apple-host-on-21-december-2026)
the supervisor started a protected Linux guest on the physical Mac with
its reserved generation. It armed that generation before resuming it.
The guest answered over vsock after the first deadline and the helper
recorded a framework stop at expiry of the later grant. Further cases
covered an unacknowledged offer, an installed extension, a test voter
restart and moves in both directions with nested KVM. The Mac stayed awake.

The 0.9 trials below used `CanaveralVMRunner`, which was deleted on
15 December 2026 and is available at tag `v0.9.0`.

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
| Reattachment to a running instance | The protected renewal kept the same helper and supervisor throughout. |
| macOS guests: install, boot, slots, the assigned guest app and its TLS server, display, input, files, shells, accessibility | The 0.9 macOS trial [did not run][macos]. The new install path was merged without a hardware run. |
| `AppleDriver` removal after a crash | Covered by the Rust driver tests, which interrupt a destroy. |
| Host sleep and wake across a deadline | Not exercised in any record. |
| Host power loss and installed daemon restart | Only the test voter's store and listener restarted during the Apple maintenance trial. |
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

`AppleDriver::destroy` reuses that removal as library code, in
`src/core/compute/backends/vm/providers/apple/removal.rs`, and is crash-safe:

| Step | Detail |
| --- | --- |
| Recorded identity | Prepare writes an owner marker, `owner.marker`, into the new instance directory and records the directory's device, inode and marker in the owner record, protected for a supervised instance. |
| Durable removal intent | Destroy checks that identity, writes `.removal-<id>.json` in the driver root and only then moves the directory to `.removing-<id>`. A destroy retried with the same handle finishes the removal, and a prepare of the same ID is refused until it has. |
| Inventory of pending removals | `Driver::pending_removals` lists the handles whose destroy began and did not finish, so a supervisor that restarts can find them. See [Removal](../../README.md#removal). |
| Descriptor-relative removal | The detached directory is removed relative to open descriptors, only while its device and inode match; a link is unlinked, never followed, and a directory on another device is refused. |

This is fixture-verified: the Rust driver tests interrupt a destroy before and
after the move and part way through the removal. No real-hardware run is
recorded.

The helper binary stays until a real-hardware Apple trial. It accepts other
receipts, `canaveral-owner.json` or `assignment.json`, and its `terminate`
sends SIGTERM to a 0.9 runner, recognised by its arguments. The new driver
never signals a helper that may hold a guest, and a process exit is not stop
proof.

`src/core/compute/backends/vm/providers/apple/ownership` is kept until
[Apple driver qualification](../../TRIAL-apple.md) records
a real-hardware run of `AppleDriver` and `CanaveralVMHelper`. Retiring it,
CVRL-97 slice J, waits for that trial; no agent run counts as one.

[native]: https://github.com/seventwo-studio/canaveral/blob/v0.9.0/coordination/native-acceptance/README.md
[desktop]: https://github.com/seventwo-studio/canaveral/blob/v0.9.0/coordination/native-acceptance/dashboard-desktop.md
[macos]: https://github.com/seventwo-studio/canaveral/blob/v0.9.0/coordination/native-acceptance/dashboard-desktop-macos.md
[host-080]: https://github.com/seventwo-studio/canaveral/blob/v0.9.0/coordination/native-acceptance/apple-host-0.8.0.md
[cold]: https://github.com/seventwo-studio/canaveral/blob/v0.9.0/coordination/native-acceptance/cold-storage-apple-linux.md
[standalone]: https://github.com/seventwo-studio/canaveral/blob/740d1e6d/coordination/native-acceptance/standalone-apple-host.md
