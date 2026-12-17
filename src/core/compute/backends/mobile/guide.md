# Mobile drivers

The lease logic for Android emulators and iOS simulators, ported to Rust from
the release 0.9 providers. **No real lease has run through this library, on a
Mac host or any other.** Nothing in the daemon calls it yet. See [what is
proven](#what-is-proven).

## Layout

| Crate | Role |
| --- | --- |
| `src/core/compute/backends/mobile` | The library. Decides what to create, launch, fence and remove. |
| `src/core/compute/backends/mobile/native` | The lease supervisor. A small process per device that outlives the daemon and stops the device at its deadline. |

The library is a separate crate so that the supervisor stays small. They share
JSON files in the device's private storage and one request line, not Rust
types. `src/core/compute/backends/mobile/native/tests/drivers.rs` runs the library against the
real supervisor binary, so the two cannot drift apart unnoticed.

The supervisor changed in two ways since 0.9. It publishes the deadline it
enforces in `lease-enforced.json`, and two status probes at the same moment no
longer take each other for a live supervisor. When and how it stops a device is
unchanged.

The library does not depend on `src/core/compute/backends/vm`. Tool commands go through
`CommandRunner`; clocks, processes and the supervisor go through `Host`. Tests
replace both. All calls block, and the drivers keep no authority in memory, so
a restarted daemon continues from the records in storage.

## Rules

Both device kinds:

- A device belongs to one lease, is launched at most once and is never handed to
  another lease. Any change to its assignment is an ownership error.
- A device definition names exact SDK identifiers. Nothing is resolved or
  defaulted, and a device the host does not offer is refused before anything is
  created.
- The deadline is published on the host's continuous clock. The same grant
  revision can only shorten it, a newer one replaces it, an older one is
  refused.
- A renewal after the deadline does nothing. One before it opens access only
  once the supervisor enforces it, because the supervisor may already be
  stopping the device.
- A fence is final, also before the device exists. It is recorded outside the
  device's storage and needs no clock, no valid revision and no lock that a
  running `reconcile` holds. Every access, launch and renewal checks it.
- Access is checked before every readiness command and again after the last
  one, so an answer that arrives after the lease ended counts for nothing. A
  command that is already running is not interrupted; the supervisor stops the
  device under it.
- A stop fences first, then waits for proof. `Stopped` is reported only with the
  proof that a removal needs. A lost supervisor ends access at once.
- A creation or launch with an unknown outcome is never repeated. One that
  provably never started is.
- Removal needs an ended lease and a proven stop. It is journalled before
  anything is deleted, deletes only what this lease created, and resumes after
  a crash at any step. A journal that is empty, of another version or of another
  assignment proves nothing.
- `forget` drops an assignment's records, its fence included. It needs a
  completed removal and no storage that came back. Call it only when control can
  no longer ask for this device.
- Storage that vanished without a removal is reported `Unknown`. It is neither
  recreated nor called stopped.

Android: the emulator starts with its network isolation flags. It becomes ready
only after it booted, answers under its own AVD name, is a `user` build, could
not reach the host's loopback ports, and has no adb port mapping. A device that
fails one of the last three checks is fenced and the reason is kept.

iOS: each lease gets a private CoreSimulator device set with one simulator,
controlled through its own `idb_companion` socket. **The isolation class is
`shared-host`:** an app runs as the host's macOS account, with its files and
network. Each image therefore needs the operator's opt-in, and every offer and
report carries the class. When the operator withdraws the opt-in, access and
renewal end at once and the device runs out at its current deadline; stopping
and removing it still work.

Without a supervisor receipt, a simulator's stop counts only after its processes
were seen once and then stayed absent for five seconds over three looks. A
simulator whose creation was not confirmed counts as stopped only after the same
five seconds in which no process names its device set.

A removal deletes one simulator: the one whose identifier the creation returned.
Without a confirmed creation it is the only one in the set, and only if its name,
type, runtime and data path are what the lease asked for.

### Private storage

A device's storage and the journals must be private: directories of the
daemon's account that nobody else can enter. The store opens them one name at
a time from `/`, never through a link. It checks the owner, the mode and, on
macOS, the access control list on the directory it opened. Three layers keep a
later use on that same directory.

- **Held descriptors.** Finding or opening storage returns the checked
  directory itself, not a path. Every record, owner receipt, lock, fence and
  journal is read, written and deleted relative to a held directory. This also
  covers the port reservation, the AVD's disk size and the listing of
  reservations, which reads endpoint records only from private device
  directories and refuses one that another account owns. A
  directory is made private only by changing the mode of a descriptor held on
  it, never by name. On Linux that goes through its `/proc/self/fd` link, so
  any mode is repaired. Without `/proc`, the owner needs read access to the
  directory. macOS holds a directory for search, or for reading when the
  owner's search bit is missing, so `0300` or `0600` is repaired. A directory
  that can be held neither way, such as one of mode `0000`, is refused as not
  private and keeps its mode. Before anything changes, a directory that group
  or others could write, or that an ACL opens to others, is refused and keeps
  its mode and contents: it may already hold what they put there. One that
  others could only read or enter, such as a `0755` root from an earlier
  release, is tightened to `0700`. Driver construction repairs or refuses
  existing storage and journal roots the same way.
- **Removal.** One journal directory is held from the first look to the
  completion. The Android driver reads the registration in the held AVD home
  and hands that directory and the identity of the file it read to the
  removal. The removal journals that identity and deletes the file only while
  its name is still that file, also when it resumes. Storage is renamed to its
  quarantine name within the held storage root, never over an existing name
  (`renameatx_np` with `RENAME_EXCL` on macOS, `renameat2` with
  `RENAME_NOREPLACE` on Linux). Its contents are deleted through the held
  directory.
- **Trusted roots.** `xcrun simctl --set`, `avdmanager --path`,
  `ANDROID_AVD_HOME`, the supervisor and the control companion only take a
  path. At startup, and again whenever a root is opened, every directory from
  `/` to the storage and journal roots has to be owned by root or the daemon's
  account and not writable by group or others, as sshd's `StrictModes`
  requires. A root-owned sticky directory such as `/tmp` is accepted, because
  others cannot rename or remove a name of the daemon's in it. On macOS each
  ACL allow entry is read with its full rights mask, which the kernel also
  expands from generic rights. It is accepted only when every bit is on a
  read-only list: list, search, and reading attributes, extended attributes or
  the ACL. A mutating, generic or unknown bit is refused, and so is an entry
  kind other than allow and deny; deny entries are fine. Private storage
  refuses any allow entry. On Linux a POSIX ACL's named
  entries are limited by its mask, which the group bits of the mode show, so
  the mode check covers them. So only root and the daemon's account can make
  such a path name something else. A root that fails the check is refused
  with the same "real, private directory" ownership error as storage that is
  not private.

As a backstop, the path of each held directory a tool uses is checked to
still name that directory, by device and inode, at every handoff:

- the storage, the AVD home and the device set before the supervisor starts.
  Launch passes the AVD home and device set that provisioning held, never a
  reopened one;
- the AVD home and the storage before `avdmanager`;
- the device set before each `simctl` call and each look at the simulator's
  processes;
- the storage before the control companion is asked.

What remains open, and what it can cost:

- A path can still be swapped after its check and before the tool resolves
  it. The trusted roots leave that to root and the daemon's account.
- Renaming storage to its quarantine name has no form that takes a
  descriptor. A swap between the check and the rename moves the other
  directory to the quarantine name, but nothing of it is deleted: deletion
  compares the name with the held directory first, and the removal stops with
  `StorageChanged`.
- Taking away the emptied directory's name has no such form either. A swap
  just before it removes only an empty directory, because `rmdir` refuses one
  that holds anything.
- An identity is a device and inode number. A file deleted and made again in
  the AVD home can get the old number back, so the registration check catches
  a replacement by rename, not that one. Only the daemon's account and root
  can write there.

## Changed from 0.9

| 0.9 | Now |
| --- | --- |
| A leftover lock file blocked a device until an operator removed it | Kernel locks, released when the holder exits |
| A port reservation without a launch, or a tool that never started, blocked the device | Tried again |
| A creation without a confirmed outcome needed an operator | Can be removed once nothing of it runs |
| A renewal on disk opened access even if the supervisor had already seen the deadline pass | Opens access once the supervisor enforces it |
| A fence needed a clock, a current revision and existing storage, and could wait for a running reconcile | Needs none of them |
| Access was checked once, at the start of a readiness pass | Checked around every command |
| An iOS removal deleted every simulator in the set before its journal was written | Journal first, then only this lease's simulator |
| iOS reported a stop that a removal did not accept | One proof for both |
| Withdrawing the iOS opt-in ended access but not renewal | Ends both |
| Android stop proof was derived again at every look | Recorded once, because process ids are reused |
| adb port mappings were checked only with tunnels enabled | Always checked, on every readiness pass |
| Tools inherited the host's environment | The caller supplies it |

## Not carried over

| Part | Reason |
| --- | --- |
| Warm pools, baselines | Warm pools stay out (D33); snapshots replace baselines. The supervisor still holds its unused warm-adoption code |
| Recording, live view, port tunnels | Set aside by the owner (D33) |
| Persistent and account-owned devices: restart, power operations, adoption | A mobile device is only an ephemeral environment |
| Screen, input, accessibility, apps, files, shells | Return together with the mobile drivers, as capability operations (D70). **Not ported yet** |
| Installing runtimes and images, idle and storage upkeep | Host upkeep |
| Queues, HTTP, SDK, CLI, dashboard, MCP | Replaced by the new control plane |
| Physical devices | Out of scope |

The reference for the 0.9 behaviour is tag `v0.9.0` plus commit `740d1e6d`, as
in the [architecture](../../../../../docs/architecture.md#existing-code). Which area owns this
crate is decided by the ownership map once it merges.

## What is proven

All native evidence is from release 0.9: its TypeScript providers with this
supervisor, on one arm64 Mac. It shows that the approach works, not that the
port does.

| Behaviour | Evidence |
| --- | --- |
| Android: boot to ready, isolation flags and probe, expiry at the deadline, proven cleanup, a clean device for the next lease | Native in 0.9, 19 November 2026 (emulator 37.2.13, Android 36) |
| Android: a killed supervisor fences the lease and blocks removal until the emulator is gone | Native in 0.9, same trial |
| Android: a foreign adb mapping fences the lease | Native in 0.9, 21 November 2026 |
| iOS: private device set, boot, readiness, release, proven cleanup | Native in 0.9, 21 November 2026 (Xcode 27.2, idb companion 1.7.8) |
| Android: daemon loss, renewal, restart during a lease, crash around the launch, Linux hosts, other emulator versions | Fixtures only |
| iOS: expiry, forced shutdown, interrupted boot, supervisor loss and recovery, several devices at once | Fixtures only |
| iOS: processes found by their `launchd_sim` name, and the five-second settling period | Fixtures only; both are assumptions about CoreSimulator |
| The Rust library with the real supervisor and stand-in tools: deadline, renewal, a renewal that comes too late, fence, supervisor loss, refusal | Automated, on macOS |
| **The Rust library with a real emulator or simulator** | **None** |

Known limits:

- If the supervisor dies during an iOS teardown it can leave `lease-tree.dirty`.
  The device then stays fenced and an operator has to recover it.
- If the host stops between an Android launch and the supervisor's first record,
  the stop is proven by a process list without the device's name in it. In the
  0.9 trial of 19 November the running emulator kept the launcher's arguments, so
  the name was there. That is one macOS host and one emulator version; Linux and
  the moment before the record were not observed.
- CoreSimulator does its work outside `simctl`, so a creation may go on after
  its `simctl` client is gone. Nobody has tested how long. The five seconds
  above are a margin, not a proof. If a simulator is written after its removal,
  `forget` refuses and an operator has to look.

## What the driver contract needs

Binding this library to a driver contract left CVRL-97. It is a future
Environment adapter: CVRL-101 keeps the mobile logic mapped as a future
adapter and adds no device port, and the work itself is phase 2 ephemeral work
with no issue yet. `canaveral_vm::Driver` stays VM-only.

Today's `canaveral_vm::Driver` cannot carry a mobile lease without changes, so
there is no adapter. Whichever contract Environment binds it to needs:

- A device spec with the exact SDK identifiers, beside the machine spec.
- A readiness state with a reason. "Process started" is not "ready".
- An isolation class, `isolated` or `shared-host`, with the operator's opt-in.
  Offers and reports of this library carry it.
- A state for "fenced, stop not proven", distinct from failure, that keeps the
  capacity reserved.
- Removal with a stable request id and the reason the lease ended.
- A grant per lease with a revision and remaining seconds, and a call to
  `refresh` or `stop` on every change that does not wait for a running
  `reconcile`.
- A retryable answer to an access check, for the moment in which the supervisor
  has not accepted a renewal yet.
- An access check before every command: `serial()` for Android, `target()` for
  iOS.

The calls belong on blocking threads. On Linux, restarting the daemon's service
must not kill the supervisors (`KillMode=process` with systemd).

Binding the mobile lease library to a driver contract has moved out of
CVRL-97 and waits for ephemeral execution.

## The 0.9 tests

Paths are under `coordination/test/` at commit `740d1e6d`.

Carried over, for the lease rules above:

| 0.9 file | Now in |
| --- | --- |
| `control/android-leases`, `control/android-fixture` | `canaveral-mobile/tests/android.rs`, `mobile-native/tests/drivers.rs` |
| `control/ios-leases` | `canaveral-mobile/tests/ios.rs`, `mobile-native/tests/drivers.rs` |
| `control/mobile-providers`, `control/mobile-provider-fixture` | Both `canaveral-mobile` test files. Not its restart, terminal and file cases |
| `control/mobile-contracts` | Unit tests in `assignment.rs` and `store.rs`. Not its device-operation cases |

Not carried over:

| 0.9 files | Reason |
| --- | --- |
| `control/android-warm-{contention,lifetime,pool,recovery}`, `control/android-{baselines,baseline-safety}` | Warm pools and baselines |
| `control/{android,ios,mobile}-video`, `control/mobile-video-{runner,sessions}`, `control/mobile-live`, `control/mobile-live-{android,leases,owned,views}`, `control/live-fixture`, `control/live-view-lease-end`, `control/lease-tunnels`, `control/mobile-native-interrupt` | Recording, live view and tunnels |
| `control/mobile-{accessibility,screen,transfers}`, `control/android-artifact-install`, `control/ios-artifact`, `control/install-resolution`, `control/app-artifacts`, `control/app-artifact-runner`, `control/transfers`, `control/display-sessions`, `control/sessions`, `capabilities/**` | Capability operations, which return with the drivers (D70) |
| `control/{runtime,idle,storage}-upkeep`, `control/upkeep-{cli,fixture}`, `control/cold-storage`, `control/pressure`, `control/maintenance-controller` | Host upkeep |
| `control/devices`, `control/lifecycle`, `control/leases-fixture`, `control/machines`, `control/host-runner`, `control/templates`, `control/infrastructure`, `control/consumer-operations`, `host-modules/**`, `standalone-host/**`, `error-catalogue`, `consumer-client` | 0.9 control plane and host runner |
| `control/cli`, `control/cli-local`, `control/sdk`, `control/sdk-files`, `sdk-capabilities`, `control/dashboard`, `control/dashboard-{desktop,terminals,video}`, `control/agent-{fixture,mcp,session}` | 0.9 clients |
| `control/libvirt`, `control/libvirt-leases`, `control/guest-linux-services`, `control/inference-runtime`, `control/deployment-smoke`, `control/observability-{doctor,http}`, `control/update-{completion-system,guest,native-helper}` | Name a mobile platform only in passing |
