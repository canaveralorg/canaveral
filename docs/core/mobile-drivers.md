# Mobile drivers

The lease logic for Android emulators and iOS simulators, ported to Rust from
the release 0.9 providers. **No real lease has run through this library, on a
Mac host or any other.** Nothing in the daemon calls it yet. See [what is
proven](#what-is-proven).

## Layout

| Crate | Role |
| --- | --- |
| `crates/canaveral-mobile` | The library. Decides what to create, launch, fence and remove. |
| `crates/mobile-native` | The lease supervisor; its behaviour is unchanged. A small process per device that outlives the daemon and stops the device at its deadline. |

The library is a separate crate so that the supervisor stays small. They share
JSON files in the device's private storage and one request line, not Rust
types. `crates/mobile-native/tests/drivers.rs` runs the library against the
real supervisor binary, so the two cannot drift apart unnoticed.

The library does not depend on `crates/canaveral-vm`. Tool commands go through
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
  refused. A fence is final.
- A stop fences first, then waits for proof. A lost supervisor fences at once.
- A creation or launch with an unknown outcome is never repeated. One that
  provably never started is.
- Removal needs an ended lease and a proven stop. It is journalled, checks that
  it deletes what it created, and resumes after a crash at any step.
- Storage that vanished without a removal is reported `Unknown`. It is neither
  recreated nor called stopped.

Android: the emulator starts with its network isolation flags. It becomes ready
only after it booted, answers under its own AVD name, is a `user` build, could
not reach the host's loopback ports, and has no adb port mapping. A device that
fails one of the last three checks is fenced and the reason is kept.

iOS: each lease gets a private CoreSimulator device set with one simulator,
controlled through its own `idb_companion` socket. **The isolation class is
`shared-host`:** an app runs as the host's macOS account, with its files and
network. Each image therefore needs the operator's opt-in, and every report
surface must show the class. Without a supervisor receipt, a stop counts only
after the simulator's processes were seen once and then stayed absent for five
seconds over three looks.

## Changed from 0.9

| 0.9 | Now |
| --- | --- |
| A leftover lock file blocked a device until an operator removed it | Kernel locks, released when the holder exits |
| A port reservation without a launch, or a tool that never started, blocked the device | Tried again |
| An AVD creation without a confirmed outcome needed an operator | Can be removed once no process names the device |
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

The reference for the 0.9 behaviour is tag `v0.9.0` plus commit `95ddff64`, the
last one on `main` that still contains `coordination/`. Which area owns this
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
| The Rust library with the real supervisor and stand-in tools: deadline, renewal, fence, supervisor loss, refusal | Automated, on macOS |
| **The Rust library with a real emulator or simulator** | **None** |

Known limit: if the supervisor dies during an iOS teardown it can leave
`lease-tree.dirty`. The device then stays fenced and an operator has to recover
it.

## What the driver contract needs

Today's `canaveral_vm::Driver` cannot carry a mobile lease without changes, so
there is no adapter. The contract needs:

- A device spec with the exact SDK identifiers, beside the machine spec.
- A readiness state with a reason. "Process started" is not "ready".
- An isolation class, `isolated` or `shared-host`, with the operator's opt-in.
- A state for "fenced, stop not proven", distinct from failure, that keeps the
  capacity reserved.
- Removal with a stable request id and the reason the lease ended.
- A grant per lease with a revision and remaining seconds, and a call to
  `refresh` on every change that does not wait for a running `reconcile`.
- An access check before every command: `serial()` for Android, `target()` for
  iOS.

The calls belong on blocking threads. On Linux, restarting the daemon's service
must not kill the supervisors (`KillMode=process` with systemd).

## The 0.9 tests

Paths are under `coordination/test/` at commit `95ddff64`.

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
