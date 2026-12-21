# Three-guest Linux cluster rehearsal

This recipe uses `tools/ci/host-executor-fixture.sh`, the
`canaveral-network` crate, the daemon `mesh_linux_wire` test,
`tools/lab/mesh/provision-linux.sh` and `tools/lab/mesh/linux-links.sh`
from the ref it syncs. The `networks-native`, `mesh-native` and
`executor-native` commands check their own files in the ref and stop before
syncing when one is missing. The other steps below do not check the ref
first; check it yourself before running them. Earlier runs are in the
[results log](cluster-results.md).

## Phase 1 capacity preflight

Use the separate [phase1 profile](../../docs/lab.md#phase-1-nested-kvm-profile)
for the nested KVM rehearsals allowed by D106. Use an Apple silicon Mac
with nested virtualisation support and a new private Lima home. From the
repository root in Bash, set the profile and home, then create the three
control slots and two host-only slots. Include `cvl-lab-c4` in the loop
when the scenario needs four voters. A home that still holds `cnv-lab-` guests
from before D125 is refused; finish those with the checkout that created
them.

```bash
set -euo pipefail
export CANAVERAL_LAB_PROFILE=phase1
export CANAVERAL_LAB_HOME="$HOME/.lima-cvl-p1"
lab=tools/lab/lab
for guest in cvl-lab-c1 cvl-lab-c2 cvl-lab-c3 cvl-lab-h1 cvl-lab-h2; do
  "$lab" create "$guest"
  "$lab" run "$guest" --root -- sh -ec 'test -c /dev/kvm; exec 3<>/dev/kvm'
done
"$lab" list
```

The first create checks the full six-slot layout and host reserves.
Fix any capacity refusal before creating more guests. Use `lab start NAME`
with the same profile and home for a retained guest. Use `lab stop NAME`
to shut it down and retain its disk. The three-guest build recipe below
uses the `cluster` profile and its own dedicated home.

## Stage the phase 1 runtime

Use a separate, trusted Linux ARM64 builder at the intended commit. Use
the [release build environment](../../.github/workflows/release-candidate.yaml)
with Debian 12, the pinned Rust toolchain, Node 24, jq and Git. From a
clean checkout, set `COMMIT` to the reviewed full Git SHA and run

```bash
bash tools/lab/build-phase1.sh "$COMMIT"
```

The builder uses two Cargo jobs. It builds the lab daemon and CLI, the
QEMU watchdog helper and the existing [native KVM boot test](../../src/core/compute/backends/vm/tests/native.rs).
It lists the test without booting a VM. The daemon must return the exact
OpenAPI document from the checkout. The builder also checks the staged
daemon for `serve --loss-timing-lab` and the Raft fault hook. Each capability
still requires its own opt-in on the disposable guests. The builder writes a lab-only
`phase1.json` alongside the release tool's two-binary `build.json`.
Keep the commit and the printed SHA-256 of `phase1.json` with the build
evidence. The digest identifies trusted output. It cannot authenticate
an unknown builder.

To include the [renewal probe](#check-renewal-and-watchdog-expiry-on-both-hosts),
use the following build command instead. The reviewed commit must contain
both the lab harness and the separate-process supervisor test. The builder
requires the exact ignored test in the daemon test binary. It leaves the
lab daemon and CLI unchanged.

```bash
bash tools/lab/build-phase1.sh "$COMMIT" --supervised
```

Copy the printed runtime directory to the Mac. Use the commit and digest
from the trusted build log as `COMMIT` and `PIN`. Set `BUILD_DIR` to the
local directory. Reuse the profile, home and running guests from the
[capacity preflight](#phase-1-capacity-preflight). Add `cvl-lab-c4` to
the list for the four-voter case. Store the receipts in a new directory.

```bash
set -euo pipefail
lab=tools/lab/lab
evidence=$(mktemp -d "$HOME/phase1-runtime.XXXXXXXX")
printf 'Runtime receipts in %s\n' "$evidence"
for guest in cvl-lab-c1 cvl-lab-c2 cvl-lab-c3 cvl-lab-h1 cvl-lab-h2; do
  "$lab" stage "$guest" "$BUILD_DIR" "$COMMIT" "$PIN" > "$evidence/$guest.json"
done
runtime="/opt/canaveral-lab/runtimes/$PIN"
binary="$runtime/canaverald"
"$lab" run cvl-lab-h1 -- "$binary" --state-format-version
```

Staging requires a running, owned, provisioned slot with its recorded
role and effective configuration. The Mac checks the pinned record, all
file sizes and digests, Linux ARM64 headers and the glibc 2.36
floor. The record is limited to 64 KiB and all executables together
to 256 MiB. The guest verifies all bytes before running version, state
format, OpenAPI and test inventory probes as the lab user. It publishes
the directory only after every check passes. A replay verifies the
existing copy. A different build gets a separate directory and leaves
running daemons alone. An interrupted connection may lose the receipt
after publication. Repeat the same command to verify the result. A guest
crash can leave an unused `.incoming.*` directory. Account for that space
before another run or recreate the disposable slot.

## Deploy the six-guest cluster

Stage the same pinned runtime on c1 through c4 and h1 through h2. Use
the same phase1 profile and home to form the cluster and record its
live fault topology.

```bash
tools/lab/lab deploy "$PIN" "$BUILD_DIR/phase1.json" > "$evidence/fault-topology.json"
```

### Choose the voter count

Pass `--voters=N`, with N from 1 to 4, to form N control voters on
`cvl-lab-c1` through `cvl-lab-cN` with both hosts. The default is
four, the six-guest topology this section describes. Stage the runtime
on the active slots only. Each slot keeps its mesh endpoint in every
topology: c1 to c4 use `198.18.124.1` to `.4`, h1 uses `.5` and h2
uses `.6`. With one voter the seed already forms the target voter set,
and deploy still enrols both hosts. The receipt records `voters`, and
each guest pings one overlay address per peer in its topology.

A control slot above N is a spare. Deploy ignores a spare that does not
exist in the lab home. A spare that exists must be owned, provisioned,
running and unaltered, and must hold no lab deployment or installer
state. Deploy refuses before it changes anything when a spare holds a
deployment or when a guest's provisioned mesh records a different
topology. It reads the roster only after the seed is active and the lab
operator has signed in, so by then it may have repaired an inactive seed
service, installed the CLI on c1, redeemed the setup credential and
registered the recovery key. It refuses there, before enrolling a member
or changing membership, when the roster has a voter, learner or enrolled
node outside the active slots. Use the voter count the installation was
deployed with, or reset with that count first. A deploy never removes a
voter. Proof 4 still requires a four-voter receipt.

To deploy with protected VM failover, pass `--ordinary-renewal` and
`--protected-host-failover` on the first deploy. Add `--lab-loss-timing`
to commit eligibility for measured-lab timing profiles. Pass the same
options on subsequent deploys. The four control services enable ordinary
renewal, and c1 commits the loss policy at bootstrap. Deploy reads
`bootstrapOptions` from live control status, checks each value against the
requested options, and records the result as `bootstrap_options` in the
receipt. Submit the qualified timing profile separately as described in the
[daemon loss timing guide](../../src/apps/daemon/README.md#protected-execution-heartbeats).
Before it claims readiness, deploy also checks every voter's renewal
roster pin, as [renewal roster pins](#renewal-roster-pins) describes.

### Lab control settings

Two further options install lab-only capabilities on every control
service, the seed and each control join, never on a host. Both are off by
default, and without them the installer receives the same network settings
as before.

| Option | Installed setting | Effect |
| --- | --- | --- |
| `--lab-raft-cuts` | `"lab_raft_cuts": true` | The installer adds `Environment=CANAVERAL_LAB_RAFT_CUTS=1` to the unit it owns, which the Raft message cut requires. |
| `--lab-loss-profile` | `"lab_loss_timing_profile": true` | Each control daemon reads a measured-lab timing profile from `/run/canaveral-lab/loss-timing.json` at startup. It requires `--lab-loss-timing`, `--ordinary-renewal` and `--protected-host-failover`. |

The settings are described in
[the installer's lab-only settings](../../src/apps/daemon/install/INTEGRATION.md#install-a-member-into-an-existing-cluster).
They are not bootstrap options: the receipt records them separately as
`lab_controls`, with the booleans `raftCuts` and `lossTimingProfile`,
and `bootstrap_options` keeps only the committed control options. Deploy
writes no profile file; apply a profile separately.

The installer fixes the settings at the first install, so pass the same
options on every later deploy. Deploy refuses before it changes anything
when a guest's installed configuration records other settings, when a
control slot lacks the `/etc/canaveral-lab-guest` marker the settings
need, or when an `--after` receipt records other `lab_controls`. Reset
first to change them. Before it claims readiness, deploy reads back each
running service: the configuration, the unit file, the loaded unit and the
running daemon's environment must all carry the requested Raft cut
setting, and the configuration the requested profile setting. A host must
carry neither. Only the two booleans leave the guest.

The command holds the lab lifecycle lock. It checks every active slot
and existing spare for ownership, role, readiness and effective Lima configuration before
opening guest shells. It verifies the pinned manifest and every staged
executable before installing any service.

| Slots | Deployment |
| --- | --- |
| c1 | The installer bootstraps a replicated control-only service. The lab redeems the setup credential and uses the CLI to enrol the other slots. |
| c2–c4 | The installer stages each control join. The lab enrols the node, grants control, commits learner admission, activates the managed service and commits its API endpoint. After catch-up, it promotes all three in one joint consensus transition. |
| h1–h2 | The installer stages each host join and activates the enrolled VM host. Each reports over mTLS and holds no Raft store. |
| All six | A guest-local systemd unit provisions the routed underlay and runs the mesh worker with the daemon account. Deploy checks the open gate and five verified direct paths on each node, then pings their overlay addresses. |

The installer owns `canaveral-core.service` and
`/usr/lib/canaveral-core/canaverald`. Control replication and enrolment
bind to the pinned Lima network. Each control API stays on its own
loopback port for lab CLI access. Each guest's deployment owner stamp
includes its DHCP management address. A changed address causes deploy
to refuse the guest because the installed bindings and routes use the
original address. For the supported join stages, see
the [installer integration](../../src/apps/daemon/install/INTEGRATION.md).

A successful command emits one `status: "deployed"` JSON record with
the build commit and pin, installation and node IDs, boot IDs, roles,
unit states, voter roster and mesh read-back. The live `raft_leader`
comes from `canaverald status --local` on every voter. Their reported
leader and term must agree. The roster records the author and term of
its committed membership revision. Each guest's `mesh.ping` records five
successful overlay pings and the addresses that replied. Label any values checked separately by
hand as hand-observed when reporting the run.

Save the deploy receipt before restarting. Match its `raft_leader.nodeId`
to a guest's `node_id`, then restart that guest's daemon unit and verify
the election against the saved receipt:

```bash
tools/lab/lab run "$LEADER_SLOT" --root -- systemctl restart canaveral-core.service
tools/lab/lab deploy "$PIN" "$BUILD_DIR/phase1.json" --after "$PREVIOUS_RECEIPT" > after.json
```

Every voter must agree on a higher term for the same installation
and nodes. Right after a restart a voter can still report the previous
term, so deploy rereads every voter for up to 30 seconds before it
refuses. The refusal names the term and leader slot each voter last
reported. The new receipt's `leader_change` records both observations
and whether the leader ID changed.

Deploy retries a matching inactive installation for the seed and members
still joining the control set. To resume an interrupted deployment with a corrected
runtime before mesh provisioning, stage it on every active guest and pass the
previous manifest digest as the third argument:

```bash
tools/lab/lab deploy "$PIN" "$BUILD_DIR/phase1.json" "$PREVIOUS_PIN"
```

Deploy verifies the exact previous owner and staged manifest on each guest
that still uses the previous build. The installer upgrades in place and the
lab advances each owner stamp after installation succeeds. A retry accepts
guests already using the new pin. Use the ordinary two-argument command once
the transition finishes. A service that stays inactive, mismatched build or
installation, unavailable quorum, or incomplete mesh prevents a
successful receipt. If the final service and mesh check times out, the
last observation names each waiting slot and its missing checks, including
which peers still lack a verified direct path. Capture standard error
alongside the receipt. Invalid arguments exit with status 2. A failed
deployment or verification exits with status 1.

An interrupted join with pending local enrolment needs its original
offer. Preserve the staged guest state and inspect the refusal before
retrying. A prepared membership change for the same deployment resumes
under its original operation ID. The lab keeps the operator password and
session in private files on c1 under the daemon account. Each deploy
signs in again, including after the previous session expires. The receipt
contains no password, session, join string or key.

The installation recovery key stays on the Mac (D124). The first deploy
generates it as `phase1-recovery-key.txt` in the lab home, a user-only
file in the CLI's key file format, and sends c1 only the public key. The
operator's setup registers that public key, and a later deploy registers
it if the installation has none. Each deploy fails unless the registered
fingerprint matches the key in the lab home. No guest ever holds the
private key.

With `--ordinary-renewal`, deploy installs every control service with
ordinary renewal enabled from the start, including c2 to c4 while they
join as learners. The daemon runs it in lease-aware mode, which requires
quorum evidence before issuing protected grants. The enrolled daemon
composes protected VM dispatch and leader-side placement reconciliation
when ordinary renewal is enabled. Ephemeral admission still has a separate
[single-voter guard](../../src/apps/daemon/src/control_features.rs).
Use the workload and fault recipes below for live protected-execution
evidence.

### Renewal roster pins

With `--ordinary-renewal`, deploy claims readiness only when every voter's
`canaverald status --local` reports a `renewalRosterPin` whose `revision`
equals the settled roster revision in the receipt, with `membershipChanged`
false. The receipt records the result as `renewal_pins`.

A voter's daemon pins the roster only when its service starts as a voter of
a settled roster. The seed pins at bootstrap. The lab starts c2 to c4 while
they are still learners, so after promotion they report a null pin until
their services start again. A pin is durable: once a voter has one, it keeps
it across restarts, and on these lease-aware services it then reports the
roster revision it has applied. A latched `membershipChanged` also survives
a restart.

Deploy waits up to 20 seconds for a voter that is still applying the settled
roster. It then refuses with the slot and state of each voter that differs:

| State | Meaning | What deploy does |
| --- | --- | --- |
| No renewal pin | The service started before the voter was promoted. | Without `--prepare-renewal-pins`, it restarts nothing and prints one restart command per voter. |
| Earlier or different revision | The voter has not applied the settled roster, or it pinned another one. | Refuses. A restart cannot change a pin. |
| Latched membership refusal | The voter recorded a membership change against its pin. | Refuses. Reset the deployment. |

To let deploy restart the unpinned voters, add `--prepare-renewal-pins`.
It requires `--ordinary-renewal`, and you can pass it on the first deploy
of a new installation:

```bash
tools/lab/lab deploy "$PIN" "$BUILD_DIR/phase1.json" --ordinary-renewal \
  --protected-host-failover --prepare-renewal-pins > "$evidence/fault-topology.json"
```

Deploy first checks that every voter is active with a healthy mesh and
agrees on one leader, and that the roster is unchanged. It then restarts
one unpinned voter at a time and waits for it to come back active and
report the settled revision before the next one. It never restarts the
current leader. With two voters, pass the flag on the **first** deploy.
Restarting either voter interrupts quorum, so the automatic restart is
only available while forming a new pair. After formation, restart a
missing voter's service manually when no protected work depends on
renewal, then repeat the readiness check. The guest also refuses unless the
voter still has no pin, follows a known leader other than itself, and
runs no supervisor or host executor and no populated `canaveral.slice`.
If membership changes during preparation, deploy stops before the next
voter. The receipt lists the restarted slots in `renewal_pins.prepared`.
An installation whose voters already report the pin passes without the
flag and without a restart.

### Reset the managed deployment

Run `tools/lab/lab reset --confirm > reset.json` with the phase1 profile
and its dedicated Lima home. Add `--voters=N` for a deployment formed
with fewer than four voters. Every active slot must be owned and running,
with the same spare rule as deploy. Reset first asks each existing spare
whether it holds a deployment. If one does, reset changes nothing, keeps
the recovery key, reports `reset_failed` and exits nonzero. Reset
takes the lifecycle lock, removes the installation's own lab timing
profile, runs the installer purge for each managed installation, removes the lab-owned deployment directory and mesh unit
(including its enablement link), then reloads systemd. The staged build,
guests and their OS disks stay in place. The receipt lists the purge
result and removed lab paths per guest. Once every guest is reset, reset
removes the lab recovery key from the lab home and reports
`recovery_key` as `removed` or `absent`. It removes only the lab's own
file: a regular file of yours with mode 0600 and the lab's header, never
a symlink. Anything else at that path stays and fails the reset. A guest
failure yields `reset_failed`, keeps the key and exits nonzero.

Reset removes `/run/canaveral-lab/loss-timing.json` only when it belongs
to the installation being purged: a root-owned regular file, not a link,
in a root-owned directory, neither writable by group or other, whose
`installationId` names the replicated installation in that guest's
control store. It does so before the purge, so a retry cannot leave the
file behind, and lists the path among the removed paths. Any other file
there, and the directory itself, stay in place.

## Record the fault topology

Pass the live deploy record directly to `lab fault-group`. The command
uses each slot’s management address, Raft listener (or `null` on hosts)
and routed WireGuard endpoint and interface. It checks the root-owned
mesh marker, active listeners, and live peer endpoints and routes before
starting a cut.

### Collect live evidence for the asymmetric cut

Run this check on the formed, healthy four-voter fixture. Use a phase1
build with the fault hook and opt in on each daemon unit. Record the
leader, term, workload identity and healthy replication before the cut.

1. With c1 leading, apply `raft-requests-one-way` from c1 to c2 for 60
   seconds with `lab fault-group`. Capture a fresh write and c1's
   `lab dropped outbound Raft request` event with `frame_type=Append`
   for c2 and the cut ID.
   Record the control and workload progress on the other nodes.
2. With the cut still applied, exercise a leader transition to c2 while
   keeping c1 running for the reverse exchange. Record a fresh write
   under c2 and its `lab received a Raft AppendEntries suffix reply` event
   with c1 as peer. That event follows receipt of an accepted reply to
   an AppendEntries carrying entries. A successful
   ping or TCP handshake alone does not establish reverse Raft delivery.
3. Heal the cut by ID. Confirm that c1 can replicate to c2 again when
   c1 leads. Save both daemon journals with UTC timestamps, the group
   evidence, and both hosts' workload and supervisor timestamps.
   Preserve the exact frame lists in `run.log`. `Append`, `Vote`,
   `Progress`, `ActiveLeafPin`, `Barrier`, `Propose`, `MeshReadBack`, `Voters`,
   `SnapshotBegin`, `SnapshotChunk` and `SnapshotFinish` are suppressed
   c1→c2 and pass c2→c1. Replies `Vote`, `Append`, `Boundary`,
   `Progress`, `ActiveLeafPin`, `Outcome`, `Voters`, `Snapshot`,
   `Unit`, `Refused`, `Deferred`, `MissingHistory` and `Failed` pass in
   both directions, as does `Keepalive`. Include each `lab sent permitted
   Raft frame` event from c1 to show the actual reply and keepalive types
   sent during the cut. Use the clock-offset bounds and the applied
   interval to assess proof 5. An election that selects a different
   leader leaves the reverse exchange unproven for this run.

`tools/lab/proof5.mjs` runs these steps and grades the evidence. See
[prove leader churn under a one-way split](#prove-leader-churn-under-a-one-way-split-proof-5).

For proofs 7 and 8, use `paths` between c1,c2 and c3,c4,h1. Capture the
counter evidence for the dedicated Raft and WireGuard rules alongside the
recovery attempts. A successful cut alone supplies no failover result.

## Probe the stateless VM on both hosts

Run this only with operator approval for a native Linux KVM rehearsal.
Keep the same lab home, profile, `PIN`, `COMMIT` and `evidence` directory as
the staging step. Supply two regular files on the Mac and their SHA-256
digests from a trusted ARM64 build. Use the same files on both hosts.

| Variables | Input |
| --- | --- |
| `IMAGE`, `IMAGE_SHA256` | Uncompressed little-endian Linux arm64 `Image` up to 128 MiB. Build in initramfs support, script execution and the PL011 serial console for QEMU's `virt` machine. |
| `BUSYBOX`, `BUSYBOX_SHA256` | Static Linux arm64 BusyBox up to 16 MiB with the `sh`, `printf` and `sleep` applets. |

The host builds an uncompressed initramfs with a tiny `/init`. It prints
a marker derived from the two input digests on the serial console and
a heartbeat every five seconds. The command line never contains the
marker. The driver uses a read-only 1 MiB zero-filled raw base and a
disposable overlay. All workload state lives in memory or that overlay.

```bash
set -euo pipefail
probe=$(mktemp -d "$evidence/boot.XXXXXXXX")
for host in cvl-lab-h1 cvl-lab-h2; do
  "$lab" boot-probe "$host" "$PIN" "$IMAGE" "$IMAGE_SHA256" \
    "$BUSYBOX" "$BUSYBOX_SHA256" > "$probe/$host.json"
done
jq -se --arg commit "$COMMIT" --arg pin "$PIN" '
  length == 2 and (map(.guest) | sort == ["cvl-lab-h1","cvl-lab-h2"]) and
  (map(.run_id) | unique | length == 2) and
  all(.[]; .commit == $commit and .build_sha256 == $pin and
           .result == "real_qemu_kvm_boot passed") and
  (map([.kernel_sha256,.busybox_sha256,.initrd_sha256,.base_sha256,.marker]) | unique | length == 1)
' "$probe/cvl-lab-h1.json" "$probe/cvl-lab-h2.json"
```

The guest verifies the pinned manifest, the two QEMU test executables
and the incoming media. It runs the [native test](../../src/core/compute/backends/vm/tests/native.rs)
as the lab user with supplementary group `kvm` for one transient systemd
service. The test requires KVM and runs one vCPU with 1 GiB of RAM. It
has 30 seconds to observe the marker, then checks pause, resume and stop.
A zero-test run fails. The receipt includes the guest kernel release,
QEMU package version, worker UID, media digests, guest wall times and
the host's transfer interval. These times bracket the probe. They cannot
establish a physical stop deadline or compare two hosts' clocks.

On failure, retain stderr. An interrupted worker requests a stop of
its own `canaveral-lab-boot-<run_id>.service`. If SSH drops, the guest
service holds the probe lock and has a 90-second runtime limit plus
five seconds for shutdown. Check the unit before retrying. A hard
interruption can leave a private `.boot.*` directory in the lab root.
Recreate the disposable slot if its state is uncertain.

A pass demonstrates an isolated local boot under the lab identity.
The probe has no workload network and does not check the daemon worker's
device access or delegated cgroup layout. The [daemon](../../src/apps/daemon/src/config/compose.rs)
leaves the VM reconciler inactive. Enrolment, protected dispatch,
placement, movement and failover still require integrated runs. D106 also
requires fault evidence and timestamps from both sides. D104 still governs
release trials.

## Check renewal and watchdog expiry on both hosts

For a managed rehearsal, deploy with `--ordinary-renewal` and follow
[renewal roster pins](#renewal-roster-pins). Keep membership fixed after
the pins match. Before starting
protected workloads, run `canaverald status --local` on each voter. Record the
matching `renewalRosterPin.revision` on all voters with `membershipChanged`
false. Use a single agreed `renewal_freshness_seconds` value throughout the
rehearsal. See the [protected heartbeat settings](../../src/apps/daemon/README.md#protected-execution-heartbeats)
for the D109 default and the setting's bounds.

Use the supervised build above. Stage that build on both hosts and run
the boot probe first. With operator approval for this KVM rehearsal,
reuse the same media, manifest, pins and evidence directory. Run the
hosts in sequence.

```bash
set -euo pipefail
renewal=$(mktemp -d "$evidence/renewal.XXXXXXXX")
for host in cvl-lab-h1 cvl-lab-h2; do
  "$lab" renewal-probe "$host" "$PIN" "$IMAGE" "$IMAGE_SHA256" \
    "$BUSYBOX" "$BUSYBOX_SHA256" "$BUILD_DIR/phase1.json" > "$renewal/$host.json"
done
jq -se --arg commit "$COMMIT" --arg pin "$PIN" '
  length == 2 and (map(.guest) | sort == ["cvl-lab-h1","cvl-lab-h2"]) and
  all(.[]; .commit == $commit and .build_sha256 == $pin and
           (.result | endswith("::separate_supervisor_confirms_real_kvm_watchdog_halt passed")) and
           .generation != null and .boot_clock_ns.halt_record != null) and
  (map(.run_id) | unique | length == 2) and
  (map(.generation) | unique | length == 2) and
  (map([.kernel_sha256,.busybox_sha256,.initrd_sha256,.base_sha256,.marker,
        .supervisor_sha256,.helper_sha256]) | unique | length == 1)
' "$renewal/cvl-lab-h1.json" "$renewal/cvl-lab-h2.json"
```

The parent runs one SQLite voter and forwards grants over a local socket.
The child supervises one stateless VM. After a successful renewal the
parent closes its grant channel and stays alive to report the halt.
Both test processes must pass. The parent checks that Control keeps the
reservation until it commits the matching stop.

The Mac checks the test and helper digests against the pinned manifest.
Each receipt names the VM generation and stores boot-clock nanoseconds as
decimal strings to preserve precision. Compare times within one receipt.

| Observation | Check |
| --- | --- |
| Boot and renewal | The marker arrives within 30 seconds. At least 12 seconds separate the initial and renewal requests. |
| Running | QEMU confirms that generation is running after the first deadline and before the renewed deadline, 90 seconds after the renewal request. |
| Halt | With supervisor ticks withheld, the child sees the watchdog halt record and confirms the same generation stopped by the renewed deadline plus 2.2 seconds. These are observation times. |

The transient service has a 420-second limit plus five seconds for
shutdown. The host allows 510 seconds including transfer. On interruption
check `canaveral-lab-renewal-<run_id>.service` in the guest. The worker's
private `/tmp` maps to a per-run `.renewal-*` directory in the lab root.
Keep any remaining state private for recovery and verify cleanup before
reusing the guest. The probe exercises one local voter and an independent
watchdog on each host. Neither run moves a workload between hosts or
tests daemon death, partitions or failover.

## Move the stateless VM between workers

This rehearsal needs approval for a native KVM run. Use the same
supervised build, manifest, media and pins as the renewal probes. The
reviewed revision must include the ignored daemon test
`real_kvm_move_between_supervisors`. Stage it on `cvl-lab-c1`,
`cvl-lab-h1` and `cvl-lab-h2`. Use Node 24.11 or later on the Mac.
New phase 1 guests include the Ubuntu Node runtime for relaying the
supervisor connections and `adjtimex` and `procps` for inspecting their
clocks. A retained guest missing these tools needs fresh provisioning.
The probe checks the runtime, ignored test and three
distinct Linux boot IDs before sending the kernel and initramfs.

```bash
set -euo pipefail
move="$evidence/move-$(uuidgen)"
"$lab" move-probe cvl-lab-c1 "$PIN" "$IMAGE" "$IMAGE_SHA256" \
  "$BUSYBOX" "$BUSYBOX_SHA256" "$BUILD_DIR/phase1.json" "$move"
jq -e --arg pin "$PIN" --arg commit "$COMMIT" '
  .pin == $pin and .commit == $commit and
  .guests.source == "cvl-lab-h1" and .guests.destination == "cvl-lab-h2" and
  .evidence.control.run == .run and .evidence.cross_guest_ordering.status == "pass"
' "$move/move.json"
```

The last argument must be a new directory under a private evidence
directory. The launcher creates it and holds the phase 1 lifecycle lock.
It contacts only the three named, ready slots via Lima's management
connections. Each guest runs a non-root service with a private temporary
directory, a read-only runtime and read-only media. Both hosts hash the
same raw base, kernel, initramfs, architecture, command line and boot
marker. A relay check on both private Unix socket paths requires a reply
after the grant direction closes. The guests start the native test only
after both checks pass.

| Guest | Required evidence |
| --- | --- |
| c1 | Four local SQLite voters with in-memory Raft links. The coordinator forwards signed placement and renewal over loopback mTLS. It checks refusal of early reassignment, applies the source stop on all voters, issues a new permit and verifies that replaying the source stop leaves the new admission intact. |
| h1 | The source supervisor boots and renews the stateless VM. After grant delivery ends it observes the watchdog halt and reports the confirmed stop over the return path. |
| h2 | The destination supervisor waits for a new permit for the same workload, boots a fresh execution and repeats the expiry and reporting checks. |

Require exit zero and retain the whole directory. `inputs.json` identifies
the requested run. The three raw records are `control.json`, `source.json`
and `destination.json`. The launcher writes `move.json` only after all
three tests pass and the receipts agree on their run, media, boot IDs,
execution identities, permits and workload. Control's grant indices and
subsequent read barriers still check the placement sequence. The report
also includes `evidence.cross_guest_ordering`.

Immediately before workload launch and after each guest reports completion,
the Mac brackets five clock requests per guest over the same Lima management
streams and keeps the shortest round trip from each set. Each sample records
the Linux boot ID, `CLOCK_MONOTONIC` around the `CLOCK_BOOTTIME` read and a
`CLOCK_REALTIME` sample. Node reads the boot clock through `/proc/uptime`
(truncated to 10 ms) and realtime through `Date.now()` (millisecond precision).
The Mac bounds each boot-clock offset with the request and reply timestamps
and includes the full 10 ms of guest quantization. The report retains the
raw selected brackets, offset midpoints and uncertainty radii. All clock
nanoseconds use decimal strings.

The relay requests a third bracket from the destination after forwarding the
complete permit frame, which follows the session echo. It forwards the frame
without waiting for calibration and exchanges clock frames alongside the running guest's
traffic. The report stores this extra anchor as `calibrations.destination.permit`.

For two Linux owners the harness projects the before and after anchors
onto the Mac's monotonic timeline and intersects their intervals. A
[mixed move](#move-between-an-apple-host-and-nested-kvm) requires the
Mac's continuous clock for every sample. The destination
also intersects the permit anchor's projection when it is available.
Without that sample, the before and after bounds alone must establish
ordering. Each projection widens by up to
2,000 ppm of elapsed guest time in either direction. A change of boot ID,
inconsistent endpoint drift, a detected suspension or an event outside the
calibration window invalidates the run. Realtime is retained for log
correlation. Realtime steps do not enter the ordering calculation.

The source bound uses the later of the native stopped observation and the
supervisor's last-execution bound. The destination bound uses the initial
lease request, which precedes VM launch. The run passes only if the
source's latest possible time is strictly before the destination's earliest
possible time. If the intervals touch, overlap or appear in reverse order,
`move.json` records `inconclusive` and the command exits nonzero. Its
`minimum_gap_ns` is the difference between those two bounds.

Before each calibration stage's timed requests, the harness reads the
recognized time daemons from the process list, the Linux tick in microseconds
and the kernel frequency correction from the read-only `adjtimex --print`
query. The selected bracket records those settings. The harness refuses
chrony and other recognized NTP or PTP daemons besides `systemd-timesyncd`. It also
requires the default 10,000 µs tick and a frequency correction within
±500 ppm at each sampled stage. See the
[Ubuntu adjtimex manual](https://manpages.ubuntu.com/manpages/noble/man8/adjtimex.8.html)
for the tick and frequency units.

The 2,000 ppm allowance still assumes continuous clocks on the awake Mac
and guests. Sampled configuration and rate checks can reject incompatible
clocks. They cannot detect every temporary clock disturbance or a custom
time daemon absent from the process check. Keep time configuration fixed
throughout the rehearsal. A powered-off guest
cannot supply the second anchor. Retain external observations for such
faults and do not extrapolate this mapping across a shutdown or reboot.

Allow 670 seconds per transient service, five seconds for shutdown and
830 seconds overall including transfer. On failure check
`canaveral-lab-move-<run>.service` on all three guests using the UUID
in `inputs.json`. Retain any reported private `.move-*` directory under
`/opt/canaveral-lab` until disposal is confirmed. Use a fresh evidence
directory for the next run. This rehearsal relies on a cooperative
source, has no workload network or persistent disk, and leaves host loss,
independent voter machines and production dispatch unverified.

## Move between an Apple host and nested KVM

The [mixed-owner trial](cluster-results.md#supervised-apple-host-on-21-december-2026)
uses the same coordinator and two supervisor connections. This is a
manual use of the ignored tests. The `move-probe` command above continues
to require two Linux workers. Run only on an approved, awake Apple
silicon Mac with the [signed helper and pinned guest](../../docs/lab.md#protected-renewal-on-an-apple-host).
Use fresh private state for each direction.

1. Build the `canaverald` test binary with `native-host-fixture` at the
   same revision on the Mac and on arm64 Linux. Stage the Linux binary on
   c1 and h1 and the QEMU helper on h1. Keep the executable hashes. Run
   the Mac test in the signing user's session. Run the Linux tests as
   unprivileged transient services, with KVM access only on h1.
2. Supply *identical* `base.raw`, `kernel` and `rehearsal-initrd` on
   both hosts. Make the raw disk's first partition a read-only guest
   root labelled `cloudimg-rootfs`. The initramfs needs the virtio
   devices and vsock transport for both platforms. Have `/cvl-lab-init`
   mount the root read-only, print the agreed boot marker on the actual
   serial device (`ttyAMA0` for QEMU and `hvc0` for Apple) and start the
   [echo service](apple-echo.S). Both owners use
   `root=LABEL=cloudimg-rootfs ro console=hvc0 rdinit=/cvl-lab-init`.
   Check the three file hashes before and after each run.
3. Use a fresh UUID as `CNV_TEST_MOVE_RUN`, a short private directory
   per process as `CNV_TEST_MOVE_DIRECTORY` and a common
   `CNV_TEST_MOVE_MEDIA_SHA256`. Compute it with
   [the ordered media digest](../../src/apps/daemon/src/node_enrolment/vm_placement_tests/process/move_tests.rs).
   Set `CNV_TEST_MOVE_ROLE` to `control` on c1 and to `source` and
   `destination` on the two owners. Supply the renewal inputs and
   `CNV_APPLE_MOVE_MARKER` on the Mac. Use the same marker for
   `CNV_QEMU_SERIAL_MARKER` on h1 along with its usual QEMU inputs.
4. Select each entry by its full name with
   `--ignored --exact --nocapture --test-threads=1`. Under
   `node_enrolment::control::renewal_tests::vm_placement_tests::process::handoff`
   use `real_kvm_move_between_supervisors` on both Linux guests and
   `real_apple_owner_moves_between_supervisors` on the Mac.
   Use [the duplex relay](move-channel.mjs) over the existing management
   pipes. Verify the half-close in both directions for each socket before
   starting Control. Wait until it binds both sockets before starting the
   owners. Forward frames by owner and preserve end-of-stream. Keep one
   successful exact-test summary and one original JSON receipt per role.
5. Call [`mixedMoveEvidence`](move-evidence.mjs) with `run`, `media`,
   `apple` (the Mac's assigned role) and `receipts` (three original JSON
   **strings** keyed by role). A successful grade binds the permits and
   executions to the same workload and checks the committed retirement,
   destination admission and release. The completion allowance is exactly
   3.2 s on Apple and 2.2 s on KVM. Exchanging the roles must fail.
6. To check for separation in time, take `mac.before` and `mac.after`
   samples around the entire run. Each has the lower-case boot session
   UUID as `boot` and continuous nanoseconds as the decimal string `ns`.
   Convert `mach_continuous_time()` ticks with the Mach timebase using
   integer arithmetic, as in the [supervisor clock](../../src/core/compute/supervisor/src/clock.rs).
   Explicitly pass that same continuous clock to `phase1ClockCapture`
   for both sides of each exchange with h1. The default Node clock can
   exclude earlier host sleep. Take the two outer samples within a second
   of the first and last brackets. The grader widens each Linux projection
   by the full outer sampling delays in the respective directions.
   Record the clock source and hashes of the sampler and relay. Keep the
   Apple test's `APPLE_RENEWAL` line and check its echo against both
   deadlines for the same owner.
   Keep the `linux.before`, `linux.permit` and `linux.after`
   anchors. Sample the middle anchor as soon as the relay forwards the
   [destination setup frame](phase1-evidence-permit.mjs).
   Pass the receipt inputs and `{ mac, linux }` to `mixedMoveOrdering`.
   Require `status === 'pass'` and retain both intervals and
   `minimum_gap_ns`. Only the Linux times need projection. Wall-clock
   timestamps cannot establish this order.
7. Check the two services, test processes, helper and driver inventories
   have cleared. Repeat with the owners reversed. A planned cold move
   exercises stop and placement. It does not simulate loss of the Mac,
   resume guest memory or transfer a persistent volume.

## Declare the lab VM

`lab workload` declares the lab's protected Linux VM on a deployed
phase 1 cluster. `lab workload-status` reads it back. Both take the
lifecycle lock and the phase1 profile. They read `voters` from the
deployment receipt and check exactly `cvl-lab-c1` through `cvl-lab-cN`
and both hosts: each must be owned, provisioned, ready, running with
loopback SSH and unaltered. A receipt without `voters`, from before the
1 to 4 voter topology, is refused.

```bash
tools/lab/lab workload DEPLOY_RECEIPT DESCRIPTOR VM_UUID --prepare-host=cvl-lab-h1 > workload.json
tools/lab/lab workload DEPLOY_RECEIPT DESCRIPTOR VM_UUID --prepare-host=cvl-lab-h2 > survivor.json
tools/lab/lab workload-status DEPLOY_RECEIPT DESCRIPTOR VM_UUID > status.json
```

`DESCRIPTOR` is the VM media descriptor that deploy took with
`--vm-media`. Its `project.organisationId`, `project.projectId` and
`image` name the organisation, project and image. The receipt must show
both hosts with that image pinned and the enrolled placement roster
loaded. `VM_UUID` is a lower-case UUID you choose for the VM resource.

The helper talks only to `cvl-lab-c1`. Before it uses the operator
session there, the receiver re-runs itself with `sudo -n` and checks
that:

- the management address matches the receipt;
- `/opt/canaveral-lab-managed/owner` records this guest, address and
  build;
- the staged `phase1.json` has the receipt's build digest;
- the installed CLI and daemon match that manifest;
- the active daemon runs that executable from the managed unit;
- the installation and node identity match the receipt.

The session, the CLI's error text and operator paths stay on c1. A
refusal names only the API problem code, such as `forbidden` or
`outcome_unknown`. Only an API 404 counts as absent.

Workload then:

1. Checks that the live roster holds exactly the receipt's nodes and
   roles. Removed nodes are ignored.
2. With `--prepare-host`, sets that host's permanent budget to 1500
   millicores, 1 GiB memory, 1 GiB disk and no GPU memory. A fresh
   host's permanent budget is zero. Workload changes it only when it is
   zero, at the version it read, and keeps the ephemeral, headroom and
   reserve budgets. A host that already has exactly this budget is
   `kept`. Any other permanent budget is refused. Run workload again with
   the other host to add a survivor budget for failover.
3. Refuses before any write unless a healthy VM host (active, not
   draining, not fenced) has a permanent budget that fits the VM.
4. Creates the organisation `labvm` with `--self-owner` and the project
   `labvm`, or accepts existing ones with those names.
5. Creates the VM with spec name `lab-vm`, schema version 1, `aarch64`,
   1000 millicores, 384 MiB memory, 1 MiB disk, no GPU memory, the Linux
   image and no secrets or volumes. The spec file is written beside the
   session, where the daemon account can read it, and removed afterwards.
   An existing VM must have exactly this spec and scope.

The receipt has `status: "declared"`, the IDs, the `workloadId` and
`created` or `exists` for each resource. `workloadId` is the
replica-zero reservation ID from `phase1-workload-id.mjs`, which the
heartbeat and supervisor evidence use. Pass it, not `VM_UUID`, as the
`WORKLOAD_ID` of `lab proof4` and `lab soak`. Declaring the VM says
nothing about whether it was placed or runs.

Workload-status writes nothing. It reports `status: "observed"`, each
host's roles, health and permanent budget, and its configured, reserved
and free permanent usage. It also reports whether the organisation,
project and VM exist and match, the VM's generation, condition types
and reasons, and its replica observations. Condition messages and stop
evidence stay on c1. Read placement from `reserved` and the replica
`state`. A replica in `ready` is the cluster's report. It is not a
console or heartbeat observation.

## Prove host loss (proofs 1 and 2)

`tools/lab/host-loss.mjs` drives [phase 1 items 1 and 2](../../docs/architecture.md#what-phase-1-must-prove)
on a three-voter deployment (`--voters=3`) with ordinary renewal and protected
host failover. Enable `--lab-loss-timing` when forming the cluster. Start
the VM on the target host and let it renew. Apply a measured lab profile
that includes this execution and mesh drain bounds. Set `WORKLOAD_ID` to
the replica reservation UUID (`workloadId`) from the workload receipt. Then
run Node directly with the phase1 profile and home. Each run needs a new
evidence directory.

```bash
node tools/lab/host-loss.mjs --proof=1 --variant=power-off --target=cvl-lab-h1 \
  --witness=cvl-lab-c3 --receipt="$RECEIPT" --workload="$WORKLOAD_ID" \
  --timing-profile="$PROFILE" --within-s="$STATED_S" "$evidence/loss-1"
node tools/lab/host-loss.mjs --proof=2 --variant=cut --target=cvl-lab-h1 \
  --witness=cvl-lab-c3 --receipt="$RECEIPT" --workload="$WORKLOAD_ID" \
  --timing-profile="$PROFILE" "$evidence/loss-2-cut"
```

Repeat proof 2 with `--variant=pause` and `--variant=kill`. `--cut-s`
sets the cut from 120 to 300 seconds; the default is 300. Proof 1 takes the
stated replacement bound only from `--within-s`. The runner never assumes a
bound.

Before any fault, the runner refuses unless all of these hold: `lab list`
shows the five slots owned, ready and running; each guest's owner stamp, boot,
installation and node match the receipt; the three voters agree on a leader;
the target holds the current renewal grant, a live supervisor deadline and a
populated scope; and the profile file is valid for the deployment's timing
mode and covers that execution. All three voters must report the matching
applied version, provenance, digest and mesh drain coverage before the
fault and at each subsequent observation. A missing or changed profile
during the fault leaves a gap in the evidence. It injects faults only through `lab fault`
(`guest-power-off`, `daemon-pause` or `daemon-kill`) and
`lab fault-group TARGET VOTERS,SURVIVOR paths` inside the guests. It
never changes the Mac's network. Guest reads use the deploy and soak guest
verbs, including `host-loss-units`, which reports only validated systemd
identities.

`host-loss.json` keeps the run ID, each fault's run ID and log, both
calibrations of the voters and of a cut target, boot and unit identities
before and after, the original and replacement executions, every
observation round, receipts, supervisor records and loss conditions. The
original stops at Lima's confirmed power-off, or at the target supervisor's
empty-scope record mapped onto the Mac's timeline. The replacement cannot
start before the earliest receipt of its initial authority request. The run
passes only if the stop's latest bound is before that start's earliest bound.
For proof 1, the time from the last heartbeat receipt to the replacement
observed running must also be within the bound. During an intentional kill,
the guest status command can report only `activating`. In that round the
independent systemd probe must show an automatic restart, the deployed boot
and the same supervisor invocation. A conflicting boot always makes the
result inconclusive. A daemon restart outside the kill variant, a kill with
no new invocation, a pause never observed frozen, a stop after
the cut or pause ended, a refused loss or any missing record makes the run
`inconclusive` (exit 3). Overlap, a second replacement, a replacement on
another host or a loss of another node is `failed` (exit 1). A refusal writes
`refused` and exits 1. An unconfirmed fault cleanup also exits 1. Restart a
powered-off target with `lab start`.

## Planned drain move

Move the protected stateless VM (D116) from one managed host to the other
by draining the source. This needs four voters and both hosts, deployed with
ordinary renewal and protected host failover and without
`--lab-loss-timing`, and the operator CLI's `node drain` and `node undrain`
commands. Name the source host; the other host is the destination.

```sh
tools/lab/lab drain-move cvl-lab-h1 DEPLOY_RECEIPT DESCRIPTOR VM_UUID EVIDENCE_DIR
```

[`drain-move.mjs`](drain-move.mjs) derives the replica-zero reservation
(`workloadId`) from the descriptor and the VM resource UUID. Every guest call
checks the managed owner stamp, the active managed daemon and the receipt's
installation and node identity. The CLI runs only on c1 with the lab
operator session and the managed, digest-checked binary. Before it changes
anything the driver refuses unless:

- every guest has its receipt boot and an active daemon, and the voters agree
  on one leader and the receipt's bootstrap options;
- the cluster nodes are the receipt's six active members, the two VM hosts
  have their receipt incarnations, and neither has a drain or fence hold;
- the source runs exactly one live VM scope, the leader's renewal grant names
  that execution, and the source supervisor holds a live deadline for it;
- the source holds no reservation but the VM, and the destination holds none
  and has room for it;
- the VM is a stateless Linux VM without volumes, secrets or GPU memory.

A CLI without `node drain` ends the run as `unsupported` (exit 4) before
any change. The driver then drains the source once at its current node
version with a fresh operation ID, retrying an unknown outcome once under the
same ID, and keeps any typed CLI refusal in the evidence. A drain that
control answers with `unavailable`, because the committed VM dispatch gate is
not active yet, also ends the run as `unsupported` once the source is read
back undrained. It polls the VM resource and both hosts' scopes every
second, for at most 300 seconds, until the destination runs a new execution
under a newer permit, then for 20 more seconds. It calibrates both hosts
and all voters on both sides. It collects supervisor records, heartbeat
receipts, permit records and daemon conditions, and records every
observation on the Mac and the guest clock.

It undrains the source only when this run applied the drain to the same
host incarnation, the hold is still in place and no name, state, role, budget
or tenancy change happened since. An undrain refused with `version_conflict`
is decided again on a fresh read and retried once at the new version with a
new operation ID. It never removes a hold it did not apply.
A hold it applied but could not remove makes the command fail and names the
reason.

A refused drain, no move, a changed generation, loss, replacement,
revocation or a changed boot or incarnation fails the run. A poll that sees
both scopes populated maps each host's read interval onto the Mac clock.
If the destination read ends before the source read begins, the executions
overlapped and the run fails. Any other such round is inconclusive.

A pass needs the [planned move records](../../docs/vm-dispatch.md#planned-move-evidence)
for the exact permits and executions on the deployed boots.

- On the source, the spec read began after the drain request. The host
  withdrew renewal when control refused its report authority. The supervisor received a Stop request and confirmed the scope
  empty strictly before its last **applied** deadline. A grant lost in
  transit cannot extend that deadline. The API also returned
  `exit_confirmed` for the old permit.
- The destination has a `ready` report at the same generation. The source
  stop must precede the leader's permit proposal, the first authority
  request and the supervisor's launch dispatch, including clock uncertainty.
  The permit commit is bracketed by the proposal and its return. A return
  strictly before the stop fails the run. A bracket that overlaps the stop
  leaves the order unknown.

Missing or ambiguous evidence makes the run inconclusive (exit 3). If the
drain outcome is unknown and the host is still drained, the runner leaves
the hold in place, reports it and exits 1.

This is a single-Mac VM rehearsal. It does not drive a guest workload, a
network fault or native hardware.

## Prove a leader and membership change (proof 6)

`tools/lab/proof6.mjs` drives [phase 1 item 6](../../docs/architecture.md#what-phase-1-must-prove)
on the same three-voter deployment with ordinary renewal and protected host
failover. The membership change is an addition, never a removal: the spare
`cvl-lab-c4` becomes a fourth voter. Stage the runtime on `cvl-lab-c4` too, as
for the four-voter case, but deploy with `--voters=3` and
`--lab-loss-timing`. Start the protected VM and let it renew. Apply a
measured-lab profile that covers this execution and has mesh drain bounds.
Set `WORKLOAD_ID` to the replica reservation UUID (`workloadId`) from the
workload receipt. `--loss-evidence` optionally names a passed proof 1 or 2
on this installation and build; it is recorded as a reference only.

```bash
node tools/lab/proof6.mjs --receipt="$RECEIPT" --workload="$WORKLOAD_ID" \
  --timing-profile="$PROFILE" --witness=cvl-lab-c3 "$evidence/proof6"
```

`--pause-s` sets the leader pause from 10 to 45 seconds; the default is 20.
Before any change, the runner refuses unless `lab list` shows c1 to c4, h1
and h2 owned, ready and running; the five deployed guests match the receipt;
c4 holds the staged build, no mesh and no other installation; the three
voters agree that c1 leads; each voter's `status --local` reports ordinary
renewal, protected host failover and lab loss timing in `bootstrapOptions`,
and a `lossTiming` with the profile file's exact version, provenance,
digest and mesh drain flag; the live roster is exactly the three voters;
and the profile covers the running execution. A missing `lossTiming`,
`{"status":"absent"}` or any other profile refuses the run.

The runner honours the receipt's `lab_controls`, the booleans `raftCuts`
and `lossTimingProfile` that lab deploy records; a receipt without it means
neither setting. Before any change it reads c4's descriptor from
`inspect`: its `lab_settings` must be absent only before enrolment and
otherwise equal `lab_controls`, and `lab_guest` must be true when either
setting is on. Every voter's installed and running settings must match too.
An interrupted run is resumed only from c4's own pending `add_learner` or
`update_endpoints`; any other pending change, or c4 already a voter,
refuses. c4's guest calls carry `--ordinary-renewal` and, from
`lab_controls`, `--lab-raft-cuts` and `--lab-loss-profile`, so its
installer writes the same unit as the other control slots. A guest may hold
`192.168.104.1` on Lima's shared user-v2 network while the gateway takes
`.2`; no guest, c4 included, may then hold `.2`. Only c1 holds the lab operator
session, and only the leader accepts membership, so c1 must lead. After a
fresh deploy the seed usually does. Otherwise restart the leader's daemon unit
and record the election with `deploy --after` until c1 leads.

To stop after enrolment and catch-up, add `--stage-only` to the command
above and omit `--pause-s`. This still needs an applied profile covering
the running execution. The runner verifies the original three voters,
no pending membership change and a learner ready for promotion. It records
`staged` on success or `staging_failed` on a staging error. Neither result
is a proof verdict. No promotion or fault follows. Keep the receipt and
the restoration instructions. Resume with a new evidence directory and
without `--stage-only`. The usual preflight runs again. Staging alone
does not measure c4's timing or give it a vote.

To include c4, [measure the staged spare](../../docs/lab.md#cover-a-staged-spare-learner)
and apply the new profile. Resume with that profile, the original three-voter
receipt and one `--measurement=PATH` for every file in the composition's
`apply_receipts` list. Keep the receipt bytes with the run. The runner
accepts up to 64 receipts of 64 KiB each. This mode requires a profile for
the one live execution on its observed host. It checks every bound and the
measurement set against the profile before promotion and records c4's
identity, boot, build and settings before and after the trial. A separate
assessment needs the same profile and measurements. An omitted or changed
receipt, a failed final inspection or a different learner makes that
assessment inconclusive even when an original voter won.

The runner then enrols c4 as a learner through the existing guest verbs, as
deploy enrols c2 to c4, and waits for it to catch up. It then reads back
c4's running lab settings and waits for c4's own status to report
`controlJoinRole` `learner` with the same applied profile. A caught-up c4
learner from a staged or interrupted run resumes under the same identity.
Inside the window it commits the joint transition to four voters through
c1. It then polls all four
voters until each confirms that c1 still leads in the same term: a voter may
report no leader for a moment after the promotion. Every poll must start and
complete, and the pause must begin, within 15 seconds of the roster read that
showed four settled voters, and earlier at the end of the 90-second lease that
began with the transition request. A transition that used up the lease gets no
poll and no pause. Every poll is kept in `activation.polls`. A voter that
names another leader or term, an unreadable status or the end of the wait
makes the run `inconclusive` with no pause. The assessment takes the agreement
from the last raw poll, not from the `activation` summary. It requires the
polls in order between the settled roster and the pause, inside the same
limits, and a summary that matches the last poll. Otherwise the activation is
not shown and the run is at best `inconclusive`. After agreement the runner
freezes c1's daemon with
`lab fault cvl-lab-c1 WITNESS daemon-pause`, so c2, c3 and c4 elect a
successor. It observes for 120 seconds after the election: every guest's
status and units, the leader's receipts and the execution's scope.

`proof6.json` keeps three separate records. The activation runs from the
transition request to the first roster read showing four settled voters. The
election runs from the last read before agreement, at the earliest once the
pause is confirmed, to the read where c2, c3 and c4 agree on a higher term.
The loss path is `enabled`, with commitment `applied`, only when every
voter confirmed eligibility across the window: the bootstrap options and
the exact applied profile before it, c4 as a learner, all four in every poll
after the promotion, c2 to c4 at the election and every voter in each observation
round it answered. A frozen c1 is not asked, but it must answer once after
the pause. An unreadable status or a different profile at any of these
points makes it `unshown`. Without the bound measurement receipts, only the
three original voters count as measured. With them, c4 counts too if
the same measured node and boot remain in service. When c4 is unmeasured,
the loss path is `unshown` with coverage `unmeasured_leader` if c4 is
elected or any voter or host reports
it as leader after the promotion, in any confirmation or election poll or in
any observation round. A grant issued by c4 or a receipt sampling its role as
leader also shows that it led, even between polls. Every election poll is kept too, and reports and grants are
listed under `unmeasured_leadership`. A term seen after a heartbeat can
reveal a gap but cannot identify its leader. The first term without an
observed leader after promotion makes coverage `unobserved_term` and the
run inconclusive. It is `disabled` when a voter logs
that no qualified profile covers a host, whoever led. Raft refuses loss admission
(`loss_raft_admission_refused`) while the loss wait is still running;
that normal answer during suspicion is listed under `blocked` and does not
affect the verdict. Each clock calibration must stay on the guest's
receipt boot with one discipline, and the calibrated guests must be the
voters, c4 and the execution host.

The run passes only if the activation and the election fit in one 90-second
lease, observation reaches 105 seconds after the later of them, the
successor granted the execution a renewal after both, no daemon, supervisor
or guest restarted, c4 reported `controlJoinRole` `voter`, and the loss
path is `enabled` with only measured voters leading. A recorded loss of any node, a stopped execution,
another execution of the workload or an original voter missing from the
final control set is `failed` (exit 1). Anything missing, a disabled or unshown loss path, or an election
not distinct from the membership change is `inconclusive` (exit 3).

Afterwards c4 is a voter outside the three-voter topology and has no mesh,
so deploy refuses both topologies. Before the first call that may change c4
or the roster, the runner sets `restore` in the evidence and writes
`restore.json` beside it, so a staging step that fails, or a run that is
killed, still says how to restore; `staging.attempts` lists every such call
and `staging.steps` only those that completed. An enrolled c4 from an
interrupted run sets it too. `harness` records the local checkout's
`git rev-parse HEAD` and whether tracked files differed from it, or an
error when git could not be read. Run `tools/lab/lab reset --confirm`
(four voters) and deploy again with `--voters=3` before host loss or another
proof 6.

## Prove leader churn under a one-way split (proof 5)

`tools/lab/proof5.mjs` drives [phase 1 item 5](../../docs/architecture.md#what-phase-1-must-prove)
on the four-voter deployment with ordinary renewal and protected host
failover. It needs a phase1 build with the Raft fault hook, every voter's
daemon opted in to lab Raft cuts, and a protected VM running and renewing on
one host. Failover must be eligible: the deployment is bootstrapped with
`--lab-loss-timing`, and its receipt records `lab_controls.raftCuts` and
`lab_controls.lossTimingProfile` as `true`. A receipt without them is
refused. Pass the measured-lab timing profile the voters applied with
`--timing-profile`. It must have mesh drain bounds and bounds for the running
execution. Pass the workload's reservation UUID, which the heartbeat and
supervisor records use, not the VM resource UUID. Derive it with
`vmWorkloadId(ORG, PROJECT, VM_UUID)` from `tools/lab/phase1-workload-id.mjs`.
Run Node directly with the phase1 profile and home and a new evidence
directory:

```bash
node tools/lab/proof5.mjs --receipt="$RECEIPT" --workload="$WORKLOAD_ID" \
  --timing-profile="$PROFILE" "$evidence/proof5"
```

`--peer` selects the voter cut off from c1 (`cvl-lab-c2` by default).
`--cut-s` sets the split's guest deadline from 240 to 300 seconds; the
default is 300. Either .1 or .2 must be free for Lima's gateway.
The command takes no password, session or key. Each write creates
a marker organisation, `Phase 1 proof 5 write`, created with a fresh ID
through c1's own operator session, which stays on c1.

Before any fault, the runner refuses unless `lab list` shows the six slots
owned, ready and running. Each guest's owner stamp, boot, installation and
node must match the receipt. The four voters must agree on c1 as leader and
give a fresh status with an applied index. Each must show the planned profile
applied, with the same version, provenance, digest and mesh drain, and the
lab loss timing, ordinary renewal and protected host failover options. The
workload must hold a current renewal grant from one host, with a live
supervisor deadline and a populated scope there alone. `proof5.json` keeps
those four status reads and their Mac timestamps as `preflight`.

The runner reads each voter's `status --local --system` through
`proof5-guest.sh status`, which reads the guest's realtime first. A status
is fresh only if `daemonRunning` and `raftRunning` are true and
`observedAt` is less than 10 seconds before that sample. The daemon reports
`lastApplied` even from a stale report. It reads the index before stamping
`observedAt`, so the first report after a write or election may carry an
older index. The runner waits for a report stamped in a later second than
the guest sample taken after the action, then takes the index from a
second, strictly later report on the same boot.
Every fault is a `lab fault-group ... raft-requests-one-way` cut, ended by
its ID with `lab fault-heal`. Call c1 the actor, the peer the target, and the
other two voters the interim and quiet voters.

| Phase | Groups applied | Expected evidence |
| --- | --- | --- |
| Split | actor → target | A fresh write through c1. The interim and quiet voters reach c1's applied index after the write, while the target stays below it. c1 logs a dropped `Append` for the target with the split's ID. |
| Lose | quiet → actor and target, target → actor and quiet, then depose the actor | Only the interim voter can reach a majority. All four agree on it at a higher term. The target reaches its applied index. The interim voter grants a renewal. |
| Reverse | Replace the quiet and target groups with quiet → actor and interim, and actor → quiet. Keep the split and depose the interim voter. | The target leads at a higher term and grants a renewal. c1 applies its entries under the split. The target logs a suffix reply from c1, and c1 logs permitted `Append` replies. |
| Confirm | Heal the split and actor → quiet. | All four confirm the target in that same term, with two successive reports after healing. |
| Regain | Clear the remaining cuts. Quiet → target and interim, interim → target and quiet, then depose the target. | c1 regains the lead at a higher term and makes a second write. The target applies it. c1 logs a suffix reply from the target after healing and grants a renewal. |

An isolated leader can still suppress an election by sending heartbeats
to the intended successor. To depose it, block all its remaining outgoing
request paths until the successor reports its own quorum read in a higher
term. That report only triggers healing of the deposition group. A follower
can name the leader only when it can send a `Barrier` request to that
leader, so the runner collects the election evidence after this heal.

The original split cuts one extra path. The target can lose sight of c1 at first, and c1 cannot
send a barrier to the target when the leadership reverses. In either
case only that follower may report `quorum_unavailable`, with a fresh
status and applied index. The other three must agree. Each round in
`proof5.json` lists its witnesses. The runner requires all four voters
to confirm each new term before it steers another election.

Each election, the loss, the reverse exchange and the return, has one
60-second budget. It starts when the deposition group is confirmed ready, at
the group's `mac_confirmed_ns`, and covers the successor's own quorum read,
the heal of that group and the four-voter agreement. The agreeing poll must
finish inside it. A slow heal gets no extra time: if it uses up the budget,
the agreement is not polled. A poll that starts inside the budget and
finishes after it does not count.

The runner then heals every remaining group. Catch-up and the confirmation
wait up to 45 and 60 seconds. Each check polls every two seconds. Each
group must report ready within 60 seconds, and each heal within 90.
A group's guest deadline of at most 300 seconds also removes its markers.

The verdict does not take the runner's word for a transition. It rederives
the leaders, witnesses, catch-up and confirmation from each round's status
reads, and ignores the leaders, witnesses, barriers and applied indexes that
`proof5.json` summarizes. A phase the runner did not record still cannot
pass. It requires:

- The split's starting term from the `preflight` reads: all four voters fresh,
  on the receipt's boots and naming c1 at that term, received before the split
  was spawned. No voter may sit out. The first split poll, sent after the split
  was confirmed, must still show c1 at that term. A `proof5.json` without
  these reads is inconclusive.
- The successor's own quorum read, started after its deposition group was
  ready and received before that group's heal was requested.
- An agreeing poll that started after the deposition group was healed and had
  finished, on the successor at exactly the term of that read, and that
  finished within 60 seconds of the group's confirmation.
- For each election, the group's spawn, confirmation, heal request, heal and
  exit times and the Mac times of both polls and their reads. A missing,
  inconsistent or reversed time leaves the transition unshown.
- All four voters for c1's loss and return. Only c1 may report
  `quorum_unavailable` in the reverse phase, and only the target in the split
  phase, while the split holds.
- The four-voter confirmation of the reverse term received before any of the
  three regain groups started.

Before the next cut, the runner gives each new leader up to 45 seconds to
renew the workload. A wait inside the split also ends 30 seconds before the
split's guest deadline, so the split can still be healed by its ID. The
renewal must be a granted `renewal` receipt from the new leader's journal
on this boot. Its `raftRoleSampledAfterDecision` must be `leader` and its
`raftTermSampledAfterDecision` the leader's term. It must name the current
execution from that execution's host and boot, with a grant deadline. Once a
replacement is noted, only the replacement counts. A missed renewal is
recorded and the run goes on, but the result cannot pass.

The split must still hold when the target is seen leading and c1 is seen
applying its entries. The run then collects four sets of records: each
voter's heartbeat receipts for the workload, and the supervisor records
for every execution on both hosts. It also collects the Raft fault events
from each voter's journal for this boot and the unit identities of all six
guests. It calibrates the clocks of all six guests before the split and after
collection. Voter clocks date the Raft events and receipts. Host clocks date
the supervisor's empty-scope marks. Journal events count only when their mapped interval lies inside
a group's certain interval. That interval starts when the group was
confirmed ready. It ends at the earliest of the heal request, lab's exit and
the spawn time plus the group's deadline.

`proof5.json` keeps the plan, every group's command, ID, run log and Mac
timestamps, each observation round, the leaders in order, both writes, all
receipts, supervisor records and Raft events, and the verdict. A missing
precondition is `refused` (exit 1). The run is `inconclusive` (exit 3) in
these cases:

- A transition was not observed, or the leaders did not run c1, interim,
  target, c1.
- A voter's status in any round does not show the planned profile and the
  failover options. An execution that ran has no bounds in the profile.
- A new leader granted no live renewal at its term for the current
  execution.
- The workload stopped without a replacement.
- A replacement's order is unshown. The latest mapped time of the original's
  empty-scope mark must precede the earliest mapped time at which any voter
  received an authority request for the replacement. The replacement can
  launch only after that request. The run is inconclusive when either bound
  is missing or outside a calibration, when the intervals touch, or when there
  is no initial authority grant. It is also inconclusive when the original is
  not sampled empty on its host in every round after the replacement was
  noted, or the replacement was never seen running.
- A group was refused, for example a daemon without the Raft-cut opt-in.
- A write was not confirmed, or a Raft event is missing.
- A history is incomplete or truncated, or a calibration is missing.
- A daemon or supervisor restarted, or a guest rebooted.
- The run was interrupted.

These count as `failed` (exit 1): drops by the target toward c1 under the
split, a request logged as permitted, or a term that goes backwards. So do
two executions seen running together, an execution kept after its
replacement ran, or a replacement on another node. So does a grant to the
original received after the replacement's first authority request. An
unconfirmed group cleanup also exits 1.

No operator write is possible under the target. The operator session is on
c1, whose API refuses writes while it does not lead. Its forwarded `Propose`
would also be suppressed by the split. The reverse exchange therefore rests
on the new leader's own entries: c1's applied index and the target's suffix
reply event. A ping or TCP handshake alone is not enough. Unsteered leaders,
extra dropped request types such as `RenewalRound`, and a workload that kept
running with nothing replaced appear in `notes`.

## Rehearse a VM pause past expiry

`tools/lab/pause-expiry.mjs` rehearses the Linux VM side of
[phase 1 item 3](../../docs/architecture.md#what-phase-1-must-prove) on a
deployed phase1 lab with ordinary renewal and a protected VM running on the
target host. It is a workload VM pause rehearsal only. No operating system
sleeps: the target guest's kernel, daemon, supervisor and clocks keep running,
and a lab request stands in for the sleep notification. It is not macOS
evidence. Item 3 on a Mac still needs real machines (D106).

The pause comes from the host supervisor's own sleep path. A raw QMP pause
made the supervisor fence the VM at once as unexpected execution, so the
rehearsal never sends QMP and never signals, stops or starts a process. It
needs a daemon build with the Linux-only `lab-sleep-rehearsal` in the
supervisor; without it no `paused` record appears and the run is
inconclusive.

```bash
node tools/lab/pause-expiry.mjs --receipt="$RECEIPT" --workload="$WORKLOAD_ID" \
  --target=cvl-lab-h1 "$evidence/pause-expiry"
```

`--cut-s` is 180 to 300 seconds (default 240). The run goes in this order:

1. Preflight, with no fault yet.
2. `lab fault-group TARGET c1,…,cN paths` cuts the direct and WireGuard
   paths to every voter, so neither renewal nor mesh renewal gets through.
   The other host (`PEER`) keeps its paths. The cut's set elements expire in
   the guest kernel even if the runner dies.
3. With the cut confirmed, the runner waits 6 seconds and reads the
   supervisor's records twice, 3 seconds apart. Both reads must show the same
   last placement deadline and armed due, the same counts of each, the same
   launch permit, and no stop or other lab sleep record. It then reads the VM
   again and needs the same QEMU PID and start time, and at least 40 seconds
   left before the armed due. Otherwise it sends nothing.
4. The guest helper writes one sleep request (below). The supervisor
   applies `Event::PrepareSleep`, its watchdog halts the VM at the armed due,
   and it applies `Event::Wake` 10 seconds after it without resuming
   anything.
5. Every 3 seconds the runner reads the scope and its QEMU, the supervisor's
   records, the target's units, status and mesh report. It pings once the
   target's clock is past both deadlines, and again after the `woke` record,
   then watches three more rounds.
6. It heals the cut, then removes the request, also on SIGINT or SIGTERM,
   and reads the VM and the records once more.

Preflight refuses before any fault unless all of these hold:

- the slots are owned and live, and the voters agree on one leader;
- the leader holds a renewal grant for the target's execution;
- the execution's scope is populated on the target alone, and holds exactly
  one QEMU, `/usr/bin/qemu-system-aarch64`, alive in that scope;
- the target supervisor's journal has exactly one `launch` record for the
  execution on this boot, with a decimal permit, a `deadline` record and an
  `armed` record after it (below), and no `stop` or other lab sleep record
  for it; no sleep request exists for it;
- the mesh worker's report (`/run/canaveral-core/mesh-status.json`) shows an
  open gate with a kernel deadline ahead;
- mesh pings succeed in both directions between the hosts, and underlay pings
  succeed to the peer and every voter;
- the cut outlasts the mesh and grant deadlines, the wake and 60 seconds of
  checks.

### The sleep request

The supervisor reads `/run/canaveral-lab-sleep/<execution>.json` only on a
guest with `/etc/canaveral-lab-guest`, only for a protected VM it is running
with at least 30 seconds left. Root owns both paths. The supervisor's
primary group can traverse and read the directory and read the file.
Only root can change them. The file holds exactly these
keys, every value a string:

```json
{"execution":"UUID","permit":"DECIMAL","boot":"UUID","nonce":"V4-UUID","not_after_ns":"BOOTTIME_NS"}
```

`permit` is the execution's `launch.permit` from
`canaveral::vm_placement_evidence`, and `not_after_ns` the `deadline_ns` of
the last `armed` record in `canaveral::lab_sleep_evidence`: the due the
watchdog enforces, on CLOCK_BOOTTIME. The placement `deadline` record
carries the grant deadline, `sent + duration`, which is later (by the
supervisor's 250 ms loss charge, rounded to its 25 ms timer quantum), and the
supervisor refuses a request that names it. The `armed` record must follow
the last placement `deadline` record and lie less than one second before it,
so it belongs to that arm.

`pause-expiry-guest.sh sleep-request` writes it only after it checks, on the
target, all of these:

- the disposable-guest marker and the deployment owner for this build and
  slot;
- the current boot ID;
- the daemon and supervisor units active with the invocation IDs recorded in
  preflight, and the daemon's executable;
- the receipt's installation and node;
- the populated scope, and the recorded QEMU PID in it with the same
  executable, cgroup and start time;
- the supervisor's own records: this permit on the only launch, this
  deadline as the due of the last `armed` record, announced after the last
  placement deadline and less than one second before it, no stop and no
  other lab sleep record (any of them means the execution's one request is
  used up);
- at least 35 seconds left;
- a root-owned directory with group `canaveral-supervisor` and mode `0750`,
  renamed into place only after those permissions are set;
- no request for the execution yet.

It creates the body in `.<execution>.<nonce>.tmp` with `O_EXCL`, mode 0600,
sets the supervisor group and mode `0640`, then publishes it with
`mv -n -T`. This uses
`RENAME_NOREPLACE` and leaves the temporary name if any file has the request
name; the helper then removes the temporary name and refuses. It never
hard-links: while two names share the file it has two links, and a
supervisor that reads it then refuses it and uses up the execution's only
request. The helper checks root ownership, the supervisor group, mode `0640`,
one link and the exact bytes, and returns its path, body and that check; the
runner requires all of them. The supervisor never sees a partial file and
nothing is replaced. `sleep-clear EXECUTION NONCE` removes the
temporary file and the request only when it is a small root-owned regular
file with that execution and nonce, so it never removes another run's
request. It reports `removed`, `absent` or `foreign` and can run any number
of times. The runner calls it after every attempted request, also when the
request call itself failed or was cut off. If the runner was killed, remove
the request with the execution and nonce from `pause-expiry.json`:

```bash
node tools/lab/pause-expiry.mjs --receipt="$RECEIPT" --target=cvl-lab-h1 \
  --clear-request="$EXECUTION,$NONCE"
```

The supervisor records each step in its journal, target
`canaveral::lab_sleep_evidence`, with the string fields `event`,
`execution`, `permit`, `boot`, and when known `nonce`, `boot_ns`,
`deadline_ns` (the armed due) and `reason`, as
[docs/vm-dispatch.md](../../docs/vm-dispatch.md#lab-sleep-rehearsal)
describes. The helper keeps `armed` records apart from the others, and gives
every record its place in the journal as `seq`:

| `event` | Meaning |
| --- | --- |
| `armed` | Each armed due while the run waits for a request; no nonce. |
| `paused` | The pause through the sleep path was confirmed. |
| `empty` | The first probe that found the scope empty during the pause; the halt is no later. |
| `woke` | The wake, which resumed nothing. |
| `refused`, `failed` | Any uncertainty, with a `reason`. |

While the supervisor sleeps its run loop reads an unchanged report, so the
placement `stop` record comes just after the wake, not at the halt. It
carries the grant deadline as `deadline_ns`, and `cause=unrequested` when
nothing asked for a stop.

### Evidence and grading

`pause-expiry.json` records the following:

- clock calibrations of both hosts and the voters;
- exact boot and unit identities;
- the bound QEMU, the armed reads and the request with the helper's result;
- every VM read, the supervisor's records before, while armed, at each
  round and after the heal, and the clear's result;
- each mesh read-back, every ping and its stage;
- the cut's ID and logs, the rounds and the voters' receipts.

A pass needs every one of the following, compared on the target's boot clock
or through the calibration:

- the request written after the cut was confirmed, published at its path
  with one link, naming the launch permit and the armed due, and no later
  placement deadline or `armed` record (neither count moves), so no renewal
  or relaunch reached the supervisor;
- exactly `paused`, `empty`, `woke` for the request's nonce, each naming its
  execution, permit, boot and deadline, and no `refused` or `failed` record;
- `paused` after the request was written and before the deadline;
- `empty` within 2.2 s after the deadline and not before it;
- `woke` 10 to 15 seconds after the deadline and after `empty`;
- a single `stop` record with `cause=unrequested` and the request's grant
  deadline, no earlier than the deadline and `empty` and no later than 5
  seconds after `woke`;
- the same QEMU, by PID and start time, alone in the populated scope in every
  read while paused;
- the scope observed empty after the deadline and again after the wake, and
  no QEMU in it after the deadline, the wake or the heal;
- failed mesh pings in both directions after the mesh deadline and again
  after the wake, inside the cut;
- a working underlay path to the peer and failed underlay pings to every
  voter, also inside the cut;
- unchanged boots and units, a confirmed heal and the request removed.

Only a QEMU counts as the VM. A QEMU with another PID or start time in the
scope at any time, the observed QEMU still there more than 2.2 s after the
deadline, or a placed mesh ping that succeeds after expiry is `failed`
(exit 1), and so is a placement deadline or `armed` record between `paused`
and `woke`, since a sleeping supervisor must refuse renewal. A helper
process left in the scope alone is not a replacement: the
scope is then not shown empty and the run is `inconclusive` (exit 3), as is
every other missing, unplaced or uncertain record, including a `refused` or
`failed` record. A refusal exits 1.

Cleanup is confirmed when the cut's recovery is confirmed, the request was
removed or confirmed absent, and the supervisor's sleep ended in `woke`, was
`refused` outright, or no request ever existed. A failure after an accepted
request wakes the supervisor too, so it ends in `woke` and only the grade
records it. A wake that left the VM running (`failed` with `resumed`), a
pause or failure without a wake (for example after an interruption), a
request with no record at all, or a request left in place is unconfirmed and
exits 1; the runner then names what to check. Removing the request changes
nothing for the supervisor, which reads one request per execution and never
removes it. The runner never resumes or stops the VM itself:
a VM still paused needs the operator, who stops it through the deployment or
resets the disposable lab.

## Rehearse a two-voter split (proof 7)

`tools/lab/proof7-split.mjs` rehearses the first part of
[phase 1 item 7](../../docs/architecture.md#what-phase-1-must-prove): two
control nodes split from each other with no pending loss pin. The repeat with
a pin is [a separate run](#rehearse-the-two-voter-split-with-a-pin-proof-7); neither
covers the power-off, recovery or the rejoin.

A voter signs a reserved promise only under a committed loss timing profile
that qualifies and has bounds for the execution (D111), so the split
continues only on such a profile. Deploy the pair as for
[the pinned case](#rehearse-the-two-voter-split-with-a-pin-proof-7), with
`--voters=2 --ordinary-renewal --protected-host-failover --lab-loss-timing
--lab-loss-profile` and `--prepare-renewal-pins` on the first deploy, as
[renewal roster pins](#renewal-roster-pins) describes. Then place one VM on
each host and apply a qualified measured-lab profile with
`lab apply-pair-timing` (see [docs/lab.md](../../docs/lab.md#apply-a-profile-to-the-two-voter-pair)),
which needs a live protected VM on each of h1 and h2. The runner watches
both scopes for the whole split. Pass the `workloadId` of the VM to trace
and the exact profile file that was applied.

```bash
node tools/lab/proof7-split.mjs --receipt="$RECEIPT" --workload="$WORKLOAD_ID" \
  --timing-profile="$PROFILE" "$evidence/proof7-split"
```

Allow a quiet interval before starting or repeating a trial. The journal
read includes the previous 120 seconds on each guest. A suspicion in that
interval can make the no-pin premise doubtful. An earlier continuation
can also predate the clock samples and leave the result inconclusive.
Check that earlier records are outside the interval on their own guest
clocks. Keep the original receipts and use a new evidence directory for
each attempt. See the [measured split runs](cluster-results.md#two-voter-splits-on-20-december-2026).

`lossTiming` in `status --local` reports only the profile's version,
provenance, canonical digest and whether it has mesh drain bounds, not
which executions it covers. The runner therefore binds the file: it must be a
measured-lab profile with `meshDrain` bounds, and its canonical digest is
what both voters must report. Coverage comes from the file's execution
keys. The evidence records the file's own SHA-256, its path and the summary.

`--cut-s` is 150 to 300 seconds (default 240). The build must include the
`lossPins` and `lossTiming` status fields and the continuation records described in
[continuation evidence](../../docs/vm-dispatch.md#continuation-evidence).
The runner refuses before any guest call unless the receipt records
`labLossTiming` and `lab_controls.lossTimingProfile`. Preflight refuses
before any fault unless all of these hold: c1, c2, h1 and
h2 match the receipt; both voters agree on a leader; each voter's status
shows ordinary renewal, protected host failover, lab loss timing, the
receipt's renewal roster pin, no loss pin and exactly the bound profile
committed; one host holds the leader's grant for the workload and a
supervisor deadline, and only that host has the execution's scope populated;
the bound profile covers that execution; every populated scope on either
host is an execution the profile covers, so the second VM is allowed only
when the profile identifies it; and every ping succeeds. Just before
the cut each voter must give a fresh status with `lossPins` exactly
`{"status":"none"}` and the bound profile. A pin or another profile refuses at once; an absent, unknown or stale
value is read again up to four times, three seconds apart, and then
refuses. The runner then runs `lab fault-group cvl-lab-c1 cvl-lab-c2
paths`, which cuts the pair's user-v2 and WireGuard paths in both
directions. Both hosts keep their paths to both voters, and the Mac keeps
its management access. It observes every three seconds until 10 seconds
before the earliest possible guest timeout. Both split rehearsals count
evidence from confirmation on the Mac. They count the guest timer from
the start of the fault command, since the guest starts its timer before
the confirmation arrives. A heal request or earlier exit ends the evidence
window immediately. Once 105 seconds have passed it pings the pair
and every host-to-voter path. Finally it heals the cut by ID, waits up to
90 seconds for a renewed grant and reads each voter's status twice more,
three seconds apart. The heal and child drain bounds end their timers when
the wait ends. Guest reads use the read-only verbs of `phase1-deploy-guest`,
`drain-move-guest` and `pause-expiry-guest`, and of `proof7-split-guest`:
`status` brackets a voter's local status read with two samples of the guest clock,
`promises` reads this boot's `reserved_promise_signed` records on a voter
and `continuations` this boot's continuation records on the host, both for
the workload. Those two return only records whose every field validates and
count the rest.

A voter status is fresh when the daemon is running, its report is live and
`observedAt` is less than 10 seconds old when the read finishes. A report
written during the read counts. A guest clock that moves backwards during
the read invalidates the sample. The daemon
reads its pins at the start of a two-second loop and stamps `observedAt` at
the end, so, as in proof 5, a report counts as read inside a window only
when a distinct, earlier fresh report was observed in a later second than
the window's first sample.

A pass needs every one of the following:

- the pair cut both ways on both paths and every host reaching both voters
  directly, inside the cut;
- `result.premise` `shown`: for each voter, the last status before the cut
  fresh with no pin; inside the split, every round's status fresh with no
  pin, with a report read after the cut began and one read after the lease
  and loss margin; after the heal, a report read after the heal with no pin;
  every fresh report in each window exactly `{"status":"none"}`; and no
  suspect host, loss attempt or recorded loss in either voter's journal;
- `result.continuation` `shown`: at least one continuation record of the
  execution, installed inside the cut on the host's calibrated clock, whose
  installation, host, workload, placement, supervisor counter, challenge,
  send time, duration and deadline match a `reserved_promise_signed` record
  from each named issuer, each signed on that voter's calibrated clock
  inside the cut and before the installation; whose deadline is its send
  time plus its duration, later than the last grant and named by a
  supervisor deadline record; and whose due lies after its send time;
- the execution running on the host's own clock past that last grant deadline
  plus the 15 second loss margin, at a time a verified continuation
  installed before it still held a due beyond it;
- every continuation record not placed wholly outside the cut verifying as
  above;
- the bound profile, covering the execution, in the preflight and last
  pre-cut status of both voters, and in every later status that is fresh or
  reports `lossTiming`;
- a scope read from both hosts in every round and after the heal;
- both voters running with the deployed pin in every round;
- after the heal, an agreed leader granting the same execution a renewal;
- unchanged boots and units, and a confirmed heal.

The run is `failed` (exit 1) when any of these happens:

- the execution stops, or is not running after the heal;
- any other scope populated before the cut, such as the second VM, is not
  running in a round or after the heal;
- another execution of the workload is authorized, runs or receives a
  continuation, or any new execution runs on either host;
- the supervisor credits a promise issuer that is not a deployed voter;
- a voter records a loss or advances a replacement;
- a voter reports another renewal roster pin or a latched membership change;
- a voter grants the execution while the cut is shown to hold.

Missing evidence is `inconclusive` (exit 3). A missing, truncated or
other-boot record read, an absent `installed_ns` or `boot_ns`, a clock that
cannot be calibrated, an issuer without a matching promise record, a
stale or unknown `lossPins`, a voter status showing another profile, none or
no lab loss timing, or a bound profile that does not cover the execution or
a baseline scope never passes. `result.premise` is `pinned` when
any fresh report names a pin (the run was not the no-pin split),
`doubtful` when both voters showed no pin but one journalled loss activity,
and `unshown` otherwise; all three are inconclusive.
`result.continuation.verified` lists each verified continuation with its
issuers and where each promise and the installation fall on the Mac's
timeline, and a note counts those whose challenge also appears in an
ungranted heartbeat receipt at every issuer. `lossPins` is a two-second
sample: a pin stored and released between two samples is not seen,
although without a committing quorum a stored pin cannot be released.

## Rehearse the two-voter split with a pin (proof 7)

`tools/lab/proof7-pin.mjs` rehearses the repeat with a pin in
[phase 1 item 7](../../docs/architecture.md#what-phase-1-must-prove): with the
two voters split, only the host whose loss the leader has pinned has to stop.
It drives the production path that the two-voter fixture
`renewal_replication_tests/promise/loss_pin.rs` drives without a lab: no
deferral hook, database edit or synthetic pin. It does not cover the
power-off, recovery or the rejoin.

Deploy the pair with `--voters=2 --ordinary-renewal --protected-host-failover
--lab-loss-timing --lab-loss-profile` (add `--lab-raft-cuts` for the ordered
heal below) and `--prepare-renewal-pins` on the first deploy. Declare two VMs
with the existing helper, one per host. Each host's budget holds exactly one
lab VM, so the first VM can only be placed on h1 and the second on h2:

```bash
tools/lab/lab workload "$RECEIPT" "$DESCRIPTOR" "$VM_TARGET" --prepare-host=cvl-lab-h1 > target.json
# Wait until workload-status shows the first VM reserved on cvl-lab-h1.
tools/lab/lab workload "$RECEIPT" "$DESCRIPTOR" "$VM_BYSTANDER" --prepare-host=cvl-lab-h2 > bystander.json
```

With both running and renewing, apply a qualified measured-lab profile with
`lab apply-pair-timing` (see [docs/lab.md](../../docs/lab.md#apply-a-profile-to-the-two-voter-pair)).
Pass both `workloadId`s:

```bash
node tools/lab/proof7-pin.mjs --receipt="$RECEIPT" --workload="$TARGET_WORKLOAD_ID" \
  --bystander-workload="$BYSTANDER_WORKLOAD_ID" "$evidence/proof7-pin"
```

`--split-at-s` is 45 to 80 seconds (default 70) and `--final-s` 130 to 280
seconds (default 160). Preflight refuses before any fault unless: c1, c2, h1
and h2 match the receipt; both voters agree on a leader A and report ordinary
renewal, protected host failover, lab loss timing, the receipt's renewal
roster pin, the same committed `measured-lab` `lossTiming` and no loss pin;
A holds a grant for each workload from a different host; each supervisor has
a live deadline and each scope is populated on its own host only; neither
voter journalled a recorded loss or replacement; and every ping succeeds.
The other voter is B, the target workload's host the target and the other
host the bystander. Just before the first cut both voters must give a fresh
status with `lossPins` none under the same leader.

The run, all through `lab fault-group` and `lab fault-heal`:

1. **Silence.** Cut the target from A on both paths (`paths`, guest deadline
   300 s). Every two seconds read both voters' status and A's loss
   conditions until A journals a new `protected_host_suspect` for the target
   and `--split-at-s` has passed. No suspect by 80 s aborts.
2. **Voter cut.** Read the baseline of B's `reserved_promise_signed` records
   and the target's continuation records, then cut A from B (guest deadline
   45 s). With `--lab-raft-cuts` this is two `raft-requests-one-way` groups,
   A to B (45 s) and B to A (60 s, so that it outlasts the hold below),
   started together; otherwise one `paths` group, whose pair and target-to-B
   paths are pinged. Poll B's promises and the target's continuations
   every two seconds. Use the first target scope read in this cut as a
   lower bound on the heartbeat's send time, allowing for the guest clock's
   10 ms truncation. An older request can be answered now but expire before
   the pin. Wait for a new request with B's promise and its matching
   installation. Abort if these leave no time to start healing within
   100 s of silence. A's loss wait runs 105 s from the target's last grant.
3. **Heal.** With Raft cuts, heal A to B first and, once the lab confirms
   it, hold the B to A cut for 10 s more before healing it. A's requests
   reach B during the hold, but B cannot report A as leader: `status --local`
   confirms a leader through a read barrier, which needs B's own request to
   A. Every two seconds read both voters' status and loss conditions; a fresh
   report of another leader or term, a recorded loss, a pin on B or any other
   pin on A aborts, and so does a B to A cut that ends before the hold does.
   Without Raft cuts, heal the pair together. Both voters must then report A
   in the same term in two consecutive fresh reads within 20 s; another
   leader or term aborts, since A's loss installation survives only an
   uninterrupted term.
4. **Pin.** Poll both voters' status and loss conditions every two seconds
   until one round shows A fresh with exactly one pin for the target's node
   and incarnation, B fresh with `lossPins` none, and both `lastApplied`
   below the pinned index. A recorded loss, a pin on B, any other pin or
   another leader aborts, and so does reaching 150 s after the silence cut or
   65 s after the voter cut, before B's reservation could drain.
5. **Final split.** At once cut A, the target and the bystander from B
   (`paths`, guest deadline `--final-s` plus 15 s), confirm it, and only then
   heal the silence cut, restoring the target to A. Only A is reachable from
   either host. Ping the topology, observe status, scopes, units and
   conditions every two seconds until 10 s before the final deadline, and
   ping it again after the lease and loss margin.

The first ping set under each cut starts a second inside its window.
The runner also waits a second after observing the installation before
healing the voter cut. These margins let the grader place each observation
wholly within the cut using the calibrated clocks.

After a run, error or signal, the runner heals every remaining cut,
newest first, by ID and waits for the lab's confirmation. Unless
interrupted, it watches for agreement on the leader and for both mesh gates
to reopen for up to 45 seconds. It then pings all healed paths even on
timeout and collects identities, scopes, both workloads' receipts and
promise records on both voters, conditions, supervisor and continuation
records on both hosts, and closing clock calibrations. Guest reads use only
the read-only verbs of `phase1-deploy-guest`, `drain-move-guest`,
`pause-expiry-guest` and `proof7-split-guest`.

A pass needs every one of the following, on calibrated clocks:

- each cut confirmed and every expected ping inside its window: the target
  cut from A only during the silence; the pair cut both ways on both paths
  and the target reaching B during a `paths` voter cut; and in the final
  split the pair cut, both hosts cut from B both ways and both reaching A;
- A's suspect record after the silence cut and before the voter cut, which
  began less than 105 s after the target's last grant;
- a verified target continuation naming B whose B promise was signed inside
  the voter cut and which was installed inside it, cross-checked field by
  field as in the no-pin split;
- with Raft cuts, the lab's confirmation of A to B open at least 10 s before
  the heal request for a B to A cut that was still in place;
- A agreed as leader in its original term after the heal, and no fresh report
  of any other leader or term until the end of the final split;
- the pin round: A's exact pin, B none, neither applied, after the voter heal
  and before the final split; no other pin anywhere; in every final round
  both voters fresh, A with exactly that pin and B none; the same profile in
  every fresh report;
- the target supervisor's `stop` with cause `unrequested`, naming its last
  applied deadline, which must be that of B's reservation continuation. That
  deadline is the send time plus the duration; the timer fires earlier, at
  the continuation's installed `due_ns`. The stop must come no earlier than
  that due and at most 2.2 s after it, placed while only A was reachable; the
  scope then observed empty for at least 10 s past the deadline and halt
  bound and never populated again;
- the bystander running past its last ordinary grant plus the 15 s loss margin
  while only A was reachable, covered by a verified continuation installed
  then whose only issuer is A;
- unchanged boots and units, and every cut's recovery confirmed.

The run is `failed` (exit 1) when, before the final heal, a loss is committed
during B's reservation or the final split, a replacement is authorized or a
new execution runs; a voter grants the target or the bystander during the
final split; the target installs a continuation from the pinned A; the target
runs past its installed due and halt bound or again after stopping; the bystander
stops; or a voter reports another renewal roster pin or a latched membership
change. A loss committed after the final heal, once B's reservation drained,
is the deferred confirmation and only noted.

Missing evidence is `inconclusive` (exit 3): an abort at any step above, a
missing or unplaceable record or clock, a stale status, a changed term or
leader, a different pin, a ping that crossed a cut, or an unconfirmed heal.
A refusal and an unconfirmed heal also exit 1. Each host's budget leaves no
room for a replacement, so the run cannot show that the pin alone kept one
from starting; it shows the pin directly in A's status. `proof7-pin.json`
keeps every round, fault record, ping, record read and calibration, and the
claim with what it does not prove.

### Return a control-only voter on its first boot

Use fresh, dedicated phase1 guests. Keep both supervisors on separate
Linux hosts. Use two voters, ordinary renewal, protected host failover,
lab loss timing and a measured profile. Prepare the renewal pins. Get
one Ready stateless VM on each host. Check that the measured profile
applies and both executions renew after each voter restarts. Stop here
if either voter has a pending loss pin.

Use the Linux `canaverald` test executable built with
`native-host-fixture` on both controllers. Use the store library test
executable on c1. Pin both digests before the fault. The
[companion tests](../../src/apps/daemon/src/node_enrolment/control/lab_return.rs)
are `node_enrolment::control::lab_return::c1_return_trial` and
`node_enrolment::control::lab_return::c2_return_trial`. All three
processes run as the daemon user with the exact ignored test selected.
Set `CVL_RETURN_C1` and `CVL_RETURN_C2` to the two guest addresses and
`CVL_TEST_PHASE1_RETURN` to `disposable-c1-only` or
`disposable-c2-only` on the corresponding guest.

1. Before power-off, prepare a one-shot service on c2 for the next boot.
   Start it after the network is up, without retries. Disable automatic
   startup of the original daemon and lab mesh on c2. Verify that both
   are still running on this boot. Record the boot ID.
2. The service must first check the guest marker, changed boot ID,
   expected node and address, control-only configuration, test binary
   digest and absence of the original service and mesh. Inspect for host
   services, execution scopes, guest processes, ephemeral state, storage
   and mounts. This trial can report only an empty host. Refuse any
   unexpected state. On success write the current boot's inspection to
   `/run/cvl-return-trial/return-clean.json` as root, mode 0644, and
   run the c2 companion. A persistent attempt marker prevents a retry.
3. Begin continuous scope sampling on both VM hosts. Power off c2 with
   the guest fault command. Stop c1's original daemon cleanly. Follow
   the [private copy and approval procedure](../../docs/testing.md#recovery-by-approval)
   using `TMPDIR=/var/lib/canaveral-core/return-trial`. Require a clean
   copied frontier and both renewal confirmations. Keep the original
   database closed and compare it with the original input after the run.
4. Start the c1 companion and the store test ending in
   `guest::installed_voter_returns_to_a_private_held_publication` on
   c1. Use the offline opt-in and sums digest and leave the stage unset.
   Wait for `GUEST waiting-for-return` and empty scopes on both hosts.
   Start c2 once, without starting its original service or intervening
   in the return.
5. Require a zero exit and an exact passing test summary from all three
   processes, no service restart, `guest_return=verified` and unchanged
   inputs. Keep the scope traces through promotion, report gaps and
   check for any second execution. Remove the disposable guests.

The boot service exercises the test client on a controller without
workloads or volumes. The new incarnation joins the private store as
an active node without a vote. There is no workload dispatch from
that store.

## Race two recovery claims (proof 8)

Use two disposable, running default-profile ARM64 guests in a dedicated
lab home. Create them once with `tools/lab/lab create cvl-lab-a` and
`tools/lab/lab create cvl-lab-b`. Set `SOURCE` to this checkout and
`REF` to the commit to test. Run from the checkout with no other lab
operations in progress.

```sh
set -euo pipefail
lab=tools/lab/lab
"$lab" sync cvl-lab-b "$SOURCE" "$REF"
store_test=$("$lab" run cvl-lab-b -- bash -ec '
  set -o pipefail
  export CARGO_BUILD_JOBS=1 CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
  cargo test --locked -p canaveral-store --lib --no-run --message-format=json-render-diagnostics |
    jq -ser "[.[] | select(.reason == \"compiler-artifact\" and
      .target.name == \"canaveral_store\" and .profile.test and .executable != null)
      | .executable] | select(length == 1) | first"
')
tools/lab/recovery-peers.sh "$store_test"
```

The [runner](recovery-peers.sh) generates two fresh stores with a
four-voter roster in b. It transfers one private fixture to a, removes
that copy from b and checks the test binary digest on each side.
Both workers use unprivileged TCP port 21846 on the private lab network.
Each worker initiates a claim and answers one using mutual TLS. The
runner kills only a's worker after it reports a durable conversion and
a lost reply. A cold export of that store travels over the lab management
channel. Fresh workers replay the claim twice. The candidate on b
reads the committed receipt back and asks a to confirm it over a new
connection. Require `receipt-confirmed` on both guests. The runner
kills the worker on a a second time, only after it confirmed the exact
receipt and refused publication. Require `killed-after-confirmation`
on a and `lower-published-verified` on b. In the network-free `reopen`
phase require `reopened-surrendered` and `higher-cannot-help` on a and
`winner-restarted` on b.
The runner then starts a new pair of workers on the same stores. Require
`own-store-unchanged` and `returned` on a, `return-verified` on b and
a zero exit from the runner.
The higher candidate presents its enrolled identity again. Only the
new incarnation can report after promotion. The old store on a stays
surrendered. Use fresh fixtures for each repetition.
Compare the boot times only within each guest. The runner groups the
logs by guest within each phase and cleans up the private directories.

The keys, approvals and database contents are test fixtures. Keep this
trial separate from the [detached store checks](../../docs/testing.md#recovery-by-approval).
It exercises process death and recovery messages between Linux guests.
Live daemon recovery and a returning workload need their own evidence.

### Competing workers on stopped voter copies

Use the [private copy procedure](../../docs/testing.md#recovery-by-approval)
on a four-voter lab deployment with the measured profile already applied.
Read the current leader after the last profile restart. Choose a pair
of survivors where the lower voter is already in the other's admission
checkpoint. Prefer to lose the current leader second. A surviving
leader can append an intent after quorum is lost. See the
[unapplied entry trial](cluster-results.md#two-surviving-voters-with-an-unapplied-entry-on-21-december-2026).

Use `node tools/lab/recovery-pair.mjs < selection.json` twice, before
timing measurements and again before either power-off. Supply only
these fields in a private JSON file of at most 64 KiB.

- `voters` lists four objects in slot order with `slot` (`c1` through
  `c4`) and `nodeId` from the deployment receipt.
- `checkpoints` maps each of `c2`, `c3` and `c4` to its saved admission's
  `voter_sets` (an array of arrays of node IDs) and `peers` (only
  the node IDs from the peer map). Every voter and peer must be one
  of the four deployment IDs. A stale ID invalidates the entire input.
  Keep the original credentials and checkpoint files on their own guests.
- Omit `leader` to list eligible pairs. After rollout, confirm all
  voters agree on the leader and term. Supply the leader's slot as
  `leader` to select `winner`, `returner`, `firstLoss` and `secondLoss`.

Exit 2 means invalid input. Exit 3 means no pair qualifies. Exit 4
means every eligible pair includes the leader. On any failure, leave
the voters up. A choice only plans the trial. The workers and the
store still have to establish the result.

Power off the two other voters and keep them off. Cleanly stop both
survivors' normal services. Keep their original databases, credentials
and identities in place. Index the lower node ID first. Derive both
manifests from the same cut. If the selected log has an unapplied
entry, record the incomplete attempt and use fresh guests. Never edit
a log to make it eligible. Check both manifests before approval and
allow time for all worker phases and the independent comparison.

Run the following ignored entries in the store test binary, one exact
test per process, with `--nocapture`. Keep directories private (0700),
files at 0600 and each phase's full output private.

1. Give `peer_exchange_lab::lab_prepare_pair` an absolute
   `CANAVERAL_LAB_PAIR_INPUT` with only `lower.identity.json`,
   `higher.identity.json`, `lower.approval.json` and `higher.approval.json`.
   Set `CANAVERAL_LAB_PREPARE_DIR` to a new sibling path. This generates
   fresh trial TLS credentials. Move each role directory to its own
   guest and add a private copy of that voter's cold database as
   `store.db`. No deployment key goes into either worker directory.
2. Run `peer_exchange_lab::lab_pair_worker` on both guests together.
   Set `CANAVERAL_LAB_DIR` to the guest's role directory,
   `CANAVERAL_LAB_BIND` and `CANAVERAL_LAB_PEER` to the corresponding
   guest addresses with port 21846, and `CANAVERAL_LAB_PHASE` to the
   phase. Use the same binary on both sides. In `claim` require the
   higher worker's exact `LAB-MARKER higher-converted-durable` line
   before killing that worker. In `restart` require
   `LAB-MARKER higher-receipt-confirmed` before killing it again.
   Verify each child's signal exit and the lower worker's normal exit.
   In `reopen` require both workers to exit successfully and each to
   produce a new `export.db`. Neither worker publishes.
3. Use the [competing worker check](../../docs/testing.md#recovery-by-approval)
   on the winner. Put the original copies under
   `$TMPDIR/canaveral-offline-rehearsal/` and the cold exports under
   `$TMPDIR/workers/canaveral-offline-rehearsal/`. Use mode 0700 for
   these directories and their parents. Use the same selectors on the
   store and both companions.
   Set `CVL_RETURN_PAIR` to the ordered slots (for example `c1,c3`),
   `CVL_RETURN_WINNER` and `CVL_RETURN_OTHER` to the corresponding node
   IDs, and `CVL_RETURN_C1` and `CVL_RETURN_C2` to their corresponding
   addresses. Each role requires `CVL_TEST_PHASE1_RETURN` set to
   `disposable-cN-only` for its own slot. The four-voter proof comes from
   the frozen stores. The returner's checkpoint pins the destination.

This is a test of the store and the guest companions. The workers use
trial certificates. The return connection uses the installed enrolment.
The losing store is a private copy, and its original installation does
not switch epochs. Discard all trial materials and guests after grading.

## Rehearse a planned control outage (proof 10)

Use a fresh, disposable phase 1 installation on c1, h1 and h2. Keep
the lab exclusive to this trial. Both the installed software and the
test binary must come from trusted source. A test entry runs as root
to start the normal sandbox. This procedure leaves the installation
unsuitable for reuse. Discard these guests afterwards.

1. Deploy one voter with ordinary renewal, protected host failover,
   prepared renewal pins and the pinned VM media as for the unplanned
   outage below. Build the Linux test executable with
   `cargo test --locked -p canaverald --features native-host-fixture --bin canaverald --no-run`.
   Check the SHA-256 digest on c1 and h1. Use a root-owned executable
   where both service accounts can run it. Do not replace any installed
   executable. The installed supervisor binary is the QEMU watchdog.
2. Run each test as `EXE --ignored --exact TEST --nocapture --test-threads=1`.
   Set `CVL_TEST_PHASE1_PROOF10` to `disposable-h1-only` on h1 and
   `disposable-c1-only` on c1. For the unoptimised test harness set
   `RUST_MIN_STACK=16777216` on c1. Set these only on the test units.
   Use temporary systemd drop-ins in `/run/systemd/system`. Refuse
   existing drop-ins. Check the original unit command, reset only
   `ExecStart`, use the exact test invocation and set `Restart=no`.
   Keep the installed users, directory settings, notification mode
   and other unit restrictions. Reload systemd after each change.
3. Before placing a workload, verify both hosts have empty VM scopes.
   On h1 start `node_enrolment::supervisor::linux::lab_proof10::h1_supervisor_service`
   in the supervisor unit. Preserve the installed command's leading
   `+`. It launches `h1_supervisor_worker` as the supervisor user.
   Keep the host daemon and all h2 software unchanged.
4. Use the normal installed voter to [place the workload](#declare-the-lab-vm).
   Give only h1 a budget. Require one Ready replica, a populated scope
   on h1, no VM on h2 and ordinary grants for the same execution. Record
   the boot IDs, term, execution identity, deadline and QEMU process
   including its start time. Begin independent scope sampling on both hosts.
5. On c1 make a fresh `proof10` directory under the installed daemon state
   as `canaveral-core`, mode 0700. In the core unit run
   `config::compose::proof10_trial::c1_sole_voter_clears_a_planned_outage_for_a_running_h1_vm`
   as the installed daemon user. Confirm that it is serving and has
   renewed the same execution. Start `node_enrolment::lab_proof10::h1_companion`
   on h1 as `canaveral-core`. It connects to c1's lab enrolment address on
   TCP 18460 after the request appears.
6. In the private c1 directory publish `proof10.once` atomically, mode
   0600, as the daemon user. Use the deployed installation ID and the
   enrolled h1 node ID and incarnation. The shape for a new h1 is
   `{"installation":"<uuid>","host":{"nodeId":"<uuid>","incarnation":1}}`.
   Refuse stale files. Bound the wait and fail on any unit error.
   The [confirmation procedure](../../docs/lab.md#planned-outage-on-an-installed-pair)
   writes `proof10-cleared.json`. Check the test marker, positive margin
   and expected bounds. Without clearance do not start an outage.
7. Immediately stop the c1 core unit. Require `proof10-stopped.json`,
   both test summaries (c1 and companion), the same controller boot,
   a successful unit stop and the process gone within the ten-second
   stop tail. Only remove the exact test override. Reload and verify
   the original command. Leave the voter down for 104 seconds, longer
   than the ordinary lease. Start the installed service. Require
   the listener and renewal within the 120-second outage budget.
8. Compare the voter receipts, supervisor records and scope samples
   through the end of the extension. Reject a stop, replacement, second
   execution or missed deadline. Measure times on their own boot clocks.
   Report sample gaps and the assumed timing bounds with the results.
   Keep the test channel, credential files and raw receipts private.

### Crash the voter before acknowledgement

On a **fresh** set of disposable guests, repeat steps 1 to 5. Add
`CVL_TEST_PHASE1_PROOF10_CASE=pre-ack-negative-control` to the c1 and h1
test units and the h1 companion. Use the same one-shot request as in
step 6. This is a separate crash test. Never use a crash to start the
planned outage above.

The managed deploy script writes the mesh worker unit when it first
installs the topology. A guest with an existing mesh keeps its old unit.
On the fresh voter, verify that `canaveral-lab-mesh.service` has both
`BindsTo` and `After` for `canaveral-core.service`. Starting the worker
also starts the core, so install and configure the core first.

1. Require the companion to report preparation, withholding of the
   acknowledgement and successful completion. Match its confirmation ID
   to the one in c1's new, private `proof10-preack.json`. Check the
   schema `proof10-preack/1`, the case, the execution generation, the
   200-second offer and `no_activation=true`. No marker means no result.
   There must be no clearance or clean-stop marker.
2. Verify the c1 unit still has the exact test override, `Restart=no`
   and the test executable at its main PID. Send SIGKILL to that process
   only, with `systemctl kill --kill-whom=main --signal=KILL canaveral-core.service`.
   Require `Result=signal`, `ExecMainStatus=9`, no main PID and the original
   process gone. A graceful stop, a panic or the ten-minute test timeout
   fails the trial. There is no successful c1 libtest summary in this case.
3. Keep sampling both hosts. Ordinary renewals may advance the deadline
   until the crash. Check that the execution stops on its last ordinary
   deadline and both scopes empty before the proposed extension would
   end. Compare against the host request time on that same boot.
4. Remove only the test override after verifying its contents. Reload
   systemd and verify the original command. After 104 seconds down, start
   the original service on the same state. Require a higher term, a single
   Ready execution and fresh renewals for it. Record the scope sampling
   gaps. Discard these guests.

## Prove an unplanned control outage (proof 10)

`tools/lab/proof10-outage.mjs` rehearses the last sentence of
[phase 1 item 10](../../docs/architecture.md#what-phase-1-must-prove): the
only control node stops without warning for longer than the lease, its
protected workloads stop, and they start again on its return. The planned
maintenance arm and the crash before the maintenance lease is committed or
acknowledged are separate runs.

Deploy with `--voters=1 --ordinary-renewal --protected-host-failover` and
production timing: no `--lab-loss-timing`, `--lab-loss-profile` or
`--lab-raft-cuts`, and no submitted profile. One voter is eligible: failover
bootstrap requires only replicated ordinary renewal, the seed pins its
roster at bootstrap, the VM lane accepts any stable voter set, and the VM
dispatch gate needs the support of every voter, here one. Without a
qualified profile the voter refuses a loss with `no_qualified_timing_profile`,
so nothing fails over. A confirmed VM exit asks for a restart after the
back-off, and only a stable single voter advances the replicated clock that
ends it. This path is read from the code. No run has shown it yet. Declare
the VM with a budget on both hosts, start it on one host and let it renew.
Pass its `workloadId` and the host that runs it.

```bash
node tools/lab/proof10-outage.mjs --receipt="$RECEIPT" --workload="$WORKLOAD_ID" \
  --target=cvl-lab-h1 --witness=cvl-lab-h2 "$evidence/proof10-outage"
```

`--pause-s` is 120 to 300 seconds (default 180), beyond the 90-second lease.
`--resume-s` is 60 to 900 seconds (default 300). Preflight refuses before any
fault unless c1, h1 and h2 match the receipt, each installed configuration
names no lab Raft cuts and no lab loss profile, and c1 leads with the
deployed renewal pin, the bootstrap options above, `lossTiming` `absent` and
`lossPins` `none`. The named target must hold the only recent grant for the
workload, a live supervisor deadline and the only populated scope; another
execution or host makes the target ambiguous. Its supervisor must also have
announced an armed deadline for the execution in a lab sleep `armed` record,
with no sleep rehearsal acting on it; only the phase1 build, with
`lab-sleep-rehearsal`, writes one. The runner then calibrates all
three clocks and runs `lab fault cvl-lab-c1 WITNESS daemon-pause` with the
deployed unit and binary. While c1 is frozen it reads only systemd identities
and host scopes. After the fault thaws c1 on its own, it reads status,
receipts and scopes every three seconds until one new execution of the
workload runs and renews. It collects receipts, permits, supervisor records
and conditions, then closes the calibrations. It never thaws, heals or
restarts anything itself. Guest reads use the read-only verbs of
`phase1-deploy-guest`, `drain-move-guest` and `proof10-outage-guest`, which
returns the target supervisor's lab sleep records for the execution.

The halt is timed from the armed deadline, the one the watchdog enforces
([lab sleep rehearsal](../../docs/vm-dispatch.md#lab-sleep-rehearsal)). The
placement `deadline` and `stop` records name the grant deadline, sent plus
the lease, which is later by the host's 250 ms clock-loss allowance and
25 ms timer rounding. A halt on time is therefore confirmed before the grant
deadline: the lab saw it 155 to 200 ms before. The stop time is when the
supervisor confirmed the scope empty, so the halt came no later.

A pass needs every one of the following:

- c1 observed frozen, the same daemon invocation thawed after the requested
  time, and no decision on c1 while it was frozen;
- one `stop` record of the original on the target with cause `unrequested`,
  at or up to 2.2 seconds after the armed deadline, mapped after the freeze
  was observed and before the earliest thaw;
- that armed deadline from the last `armed` record before the stop, with the
  stop's permit, no later than the stop's grant deadline and later than the
  previous grant deadline, so it is the last arm; the grant deadline no later
  than the last ordinary grant's;
- the original's scope observed empty after the freeze was observed and
  before the thaw, in no read that ended before the armed deadline, and
  never populated after the armed deadline plus 2.2 seconds on the target's
  clock;
- one new execution on a deployment host with an initial authority grant, a
  renewal, a supervisor deadline and a populated scope, whose first request
  comes after the original's stop, and, where recorded, its permit commit
  and launch too;
- c1 unchanged after its return, no loss timing profile committed, and
  unchanged boots and host units.

The run is `failed` (exit 1) when the original runs past its halt bound or
runs again, anything starts while c1 is frozen, the two executions overlap,
more than one new execution or another host appears, or a loss is recorded.
Missing evidence is `inconclusive` (exit 3). A refusal and an unconfirmed
thaw also exit 1. `proof10-outage.json` keeps every round, record,
calibration and the claim, with what the run does not prove.

## Phase 1 proof 9 ingress expiry and catch-up

The [three-guest trial](cluster-results.md#a-missed-revocation-with-a-live-kvm-backend-on-20-december-2026)
used a live voter and a Service port connected to a protected VM. Use
the existing single-voter ingress issuer, an enrolled Linux ingress
node and separate client and backend paths.
Stage the phase 1 runtime above and use a control link that can be cut
independently of the ingress data path. Phase 1 acceptance requires the
stateless VM on the integrated workload network. The
[direct variant](cluster-results.md#direct-ingress-to-a-protected-vm-on-21-december-2026)
attaches the VM to a Service replica's allocated port in the lab. The opaque
relay is disconnected in production. Run its trial separately once it has
an integrated grant and packet path.

The recorded trial used the [two-worker Service setup](#container-names-across-hosts)
on fresh phase 1 slots c1, h1 and h2. Substitute h1 and h2 for c2 and
c3 throughout, including their enrolled names. Install the restrictive
transit rules **before** enabling forwarding on these guests. They start
with forwarding off. Use the staged supervised binaries, keep the same
mesh endpoints and give h1 both container and ingress roles. Enable
`ingress` in its executor configuration and allow 65,536 open files.
Declare a second port named `probe` at 8090 on the two-replica Service.
Keep the original health check on port 8080.

For the [recorded revocation](../../src/apps/daemon/src/config/compose/ingress_trial.rs),
the ignored voter test takes the place of c1's final serve command.
The [stream probe](ingress-vm/streams.mjs) runs as uid 65534 in each
replica's network namespace. The h1 process answers tags. The h2 process
copies bytes to port 8010 on a TAP connected only to the nested guest.
Build that guest's media in the disposable ARM64 build guest with
`bash tools/lab/ingress-vm/run.sh --media` and verify the included checksums
after transfer. Use a TAP named `cvl-probe` with `198.18.250.1/30`
inside the h2 task namespace. The guest uses `198.18.250.2`. Set
`CNV_QEMU_CMDLINE='console=ttyAMA0 rdinit=/init panic=-1 cvl_mac=02:ce:00:00:00:04 cvl_streams=1'`.
Keep the witness connection on the separate port 8011.
This tests the VM through a fixture network attachment. The public
Route still names the Service.

For the direct variant keep the h1 responder. On h2 **omit the byte
forwarder**. Use only a fresh disposable task namespace with a single
verified project veth. Match its peer and alias against the project
bridge in the mesh namespace. Refuse an unexpected address, another
port, a default route or a different task. Keep the namespace open
through the trial and check that its task still owns it.

| Assigned h2 address | Kernel option | Project gateway | Allowed h1 ingress source |
| --- | --- | --- | --- |
| `10.128.0.2/26` | `cvl_streams=first` | `10.128.0.1` | `10.128.0.67` |
| `10.128.0.66/26` | `cvl_streams=second` | `10.128.0.65` | `10.128.0.3` |

Pass the original veth MAC as `cvl_mac` to the guest with the matching
option in place of `cvl_streams=1`. Inside the task namespace, remove
the assigned IPv4 address, bring the veth down and change its MAC to
`02:ce:00:00:00:01`. Bridge that veth to `cvl-probe` on a new private
`cvl-wire` bridge. The existing project bridge still provides the
gateway and enforces the port rules. Give `cvl-wire` the witness address
`198.18.250.1/30`. Add a host route to the assigned project address via
`198.18.250.2` with that witness source so the executor's TCP check
on port 8080 reaches the VM. Leave port 8090 unbound in the outer task.
The guest accepts data only from the h1 ingress source. It counts
neither health checks nor witness requests as data. Verify readiness
again after boot. This attachment is a lab fixture. It does not add a
VM backend type to the Route API.

Restrict TCP 9000 on h1 to c1 and h1 in the guest firewall before
publishing. The publisher permission requires the project member ID.
Check for two Ready replicas and a serving listener before the cut.
On each client, lane 0 opens new connections. Lane 1 seeks a stream
to the retained responder and lane 2 seeks one to the VM. Each lane
logs every attempt. After losing a held stream the client records
whichever backend answers. Require repeated replies on the same
connection from each intended backend before proceeding.

Cut only TCP 18443
between h1 and c1 for 34 s, then begin the same cut on h2 about 7 s
later, leaving the mesh and the witness reachable. Check the actual
deadline ordering before interpreting the result. Request the revocation
only while both cuts are active. At this point the control view of the
listener can already be pending. Check the original claim generation
and both interruptions, then use the committed revocation and the
acknowledgement records to judge whether the test ran.
Compare each client's samples with
the deadline or acknowledgement on its own machine. Save the two
cut counters, mesh reports, ingress set observations, client tags,
guest counters and both voter records. Withdraw the listener before
stopping the responders, remove the TAP after the VM has stopped and
stop the voter gracefully. Use fresh guests for a new run.

1. Publish a TCP route with a backend to revoke and one to retain. From a
   separate client, keep streams active and attempt new connections. Tag
   traffic with sequence numbers and record delivery at both backends.
   Record the ingress node's boot ID, local mesh lease deadline and
   applied revision before cutting control contact. Capture the worker's
   private `mesh-status.json` report from its configured runtime directory
   for the deadline and mesh grant position.
2. Use [the fault harness](../../docs/lab.md#inject-faults-in-two-linux-guests)
   to run `lab fault INGRESS CONTROL partition EVIDENCE_DIR SECONDS`
   for longer than the last mesh lease. Keep the data and observation
   paths reachable. The fault harness cuts directly routed guest IPv4
   links. A routed namespace topology needs a compatible fault fixture.
   While the cut is active, commit the revocation and record its position
   on control. Verify that ingress still reports the earlier position.
3. Keep sending traffic through expiry. On the ingress node's boot clock,
   record the last forwarded packet and first refusal. Check both new
   admissions and established streams against the local lease deadline.
   Correlate ingress, backend and control logs with the fault run ID and
   timestamps from both sides.
4. Restore the link. Correlate mesh read-back of the revocation and
   installation of the ingress snapshot with the first forwarded packet.
   Only the retained backend may receive traffic. The revoked backend
   must stay silent. In a separate run, hold the catch-up snapshot while
   letting the mesh grant through and verify that the stale ingress
   snapshot cannot reopen forwarding. This last assertion needs a
   message-level fixture in addition to the pairwise cut.

Record the actual workload, revisions, deadlines, clock uncertainty,
captures, first and last delivery, and fault receipts in the
[results log](cluster-results.md). A transport outage alone is insufficient
evidence. The data path must remain available for the cut to test fencing.

### A protected VM behind the Linux ingress gate

This message-ordering trial uses one disposable ARM64 build guest
with nested KVM. Use the default lab profile in a dedicated lab home.
Set `SOURCE` to the checkout and `REF` to the commit to test. Create
`cvl-lab-a` there once with `tools/lab/lab create cvl-lab-a`. Run the
following from that checkout while the guest is running.

```sh
set -euo pipefail
lab=tools/lab/lab
worker=cvl-lab-a
"$lab" sync "$worker" "$SOURCE" "$REF"
"$lab" run "$worker" --root -- env DEBIAN_FRONTEND=noninteractive \
  apt-get install -y --no-install-recommends conntrack ipxe-qemu
test_bin=$("$lab" run "$worker" -- bash -ec '
  set -o pipefail
  export CARGO_BUILD_JOBS=1 CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
  cargo build --locked -p canaveral-vm --example qemu-helper
  cargo test --locked -p canaverald --features native-host-fixture --bin canaverald \
    --no-run --message-format=json-render-diagnostics |
    jq -ser "[.[] | select(.reason == \"compiler-artifact\" and
      .target.name == \"canaverald\" and .profile.test and .executable != null)
      | .executable] | select(length == 1) | first"
')
"$lab" run "$worker" --root -- bash tools/lab/ingress-vm/run.sh "$test_bin" \
  /opt/canaveral-lab/target/debug/examples/qemu-helper
```

Use a fresh guest whose build user and tools you trust. The fixture
runs the build user's test executable as root inside that guest.
The [guest runner](ingress-vm/run.sh) uses the build guest's kernel,
BusyBox and a static [probe](ingress-vm/echo.c). It records input hashes,
runs the isolated network fixture in a bounded systemd unit and checks
three test summaries. The protected VM runs under an unprivileged
supervisor. Its only interface is a TAP bridged to a project attachment.
The host leases, mesh plans and projections come from the respective
test harnesses. The [checks](../../docs/testing.md#ingress-revocation-catch-up-evidence)
cover a stale snapshot and the first current one. The trial leaves a
deployed cut and a committed revocation to the procedure above.

## Provision and build

Set `CANAVERAL_LAB_PROFILE=cluster` and set `CANAVERAL_LAB_HOME` to a
short, absolute, dedicated directory. Use the same values in each terminal.
The profile gives each guest 2 vCPUs, 4 GiB RAM and a 16 GiB sparse disk.
The total is 6 vCPUs, 12 GiB RAM and up to 48 GiB of disk. The guard
reserves four logical CPUs and 8 GiB for a host build worker, keeps
50 GiB free on the Lima volume, and requires one-minute load below 12.

Set `SOURCE` to the trusted source worktree and `REF` to the full daemon
commit SHA. Run the following in Bash with the lab profile and home
exported. Start c1 first, archive the ref into it, and build there.
For an enrolled executor rehearsal, run
`tools/lab/lab executor-native cvl-lab-c1 "$SOURCE" "$REF"` after starting
c1 and before rebuilding or replacing any live daemon. Continue only
after the isolated fixture passes.

Vacuum the journal on c1 before a build. A control that logs every Raft
heartbeat at INFO writes about ten lines a second; within one session that
filled c1's journal to 1 GB and, with the build output, left too little
space to link the fixtures. The block below keeps it to 300 MB.

```sh
set -euo pipefail
lab=tools/lab/lab
ensure_guest() {
  local guest=$1
  if [ -d "$CANAVERAL_LAB_HOME/$guest" ]; then
    "$lab" start "$guest"
  else
    "$lab" create "$guest"
  fi
}
ensure_guest cvl-lab-c1
"$lab" run cvl-lab-c1 --root -- journalctl --vacuum-size=300M
"$lab" sync cvl-lab-c1 "$SOURCE" "$REF"
"$lab" run cvl-lab-c1 -- cargo build --locked -p canaverald -p canaveral-cli
```

The daemon, `canaverald`, runs `join`, `serve`, `status` and the workers.
Operator commands such as `setup`, `login`, `join-token` and `node` come
from the `canaveral` CLI, which only c1 needs. Start c2 and c3 through the
same capacity checks. Stream the c1 daemon binary to each guest and verify
its SHA-256 before making it available there. Keep the printed digest with
the rehearsal evidence.

```sh
binary=/opt/canaveral-lab/bin/canaverald
cli=/opt/canaveral-lab/bin/canaveral
"$lab" run cvl-lab-c1 -- install -m 0755 /opt/canaveral-lab/target/debug/canaveral "$cli"
"$lab" run cvl-lab-c1 -- install -m 0755 /opt/canaveral-lab/target/debug/canaverald "$binary"
digest=$("$lab" run cvl-lab-c1 -- sha256sum "$binary" | awk 'NR == 1 {print $1}')
[[ $digest =~ ^[0-9a-f]{64}$ ]]
printf 'canaverald sha256 %s\n' "$digest"
for guest in cvl-lab-c2 cvl-lab-c3; do
  ensure_guest "$guest"
  "$lab" run cvl-lab-c1 -- cat "$binary" |
    "$lab" run "$guest" -- bash -ec '
      destination=/opt/canaveral-lab/bin/canaverald
      incoming=$(mktemp "$destination.XXXXXXXX")
      trap '\''rm -f -- "$incoming"'\'' EXIT
      cat >"$incoming"
      printf "%s  %s\n" "$1" "$incoming" | sha256sum --check
      chmod 0755 "$incoming"
      mv -T -- "$incoming" "$destination"
    ' bash "$digest"
done
```

For container workload rehearsals, sync a trusted ref with the ARM64
runtime pins into each fresh guest before running
`"$lab" container-runtime "$guest"`. The
installer checks the sizes and SHA-256 digests in the synced ARM64 pins and installs
containerd, ctr, containerd-shim-runc-v2 and runc under
`/opt/canaveral-container-runtime`. A prior run on its named ref verified
containerd **2.4.2** and runc **1.5.3**; that is unverified for this pull
request. For a retained guest, verify those binaries and their
versions against the synced pins before reusing them.

```sh
for guest in cvl-lab-c1 cvl-lab-c2 cvl-lab-c3; do
  "$lab" run "$guest" -- bash -ec '
    cd /opt/canaveral-container-runtime
    sha256sum --check binaries.sha256
    bin/containerd --version
    bin/runc --version
  '
done
```

## Verify guest and network prerequisites

Mesh uses kernel WireGuard and TCX. Project networks need
network namespaces, bridges, veth pairs, nftables bridge rules and
`nsenter` from `util-linux`. The daemon wiring must supply the trusted
artifact digests for `ip`, `nsenter` and `nft`.
Provisioning installs `wireguard-tools`, `kmod`, `iproute2`, `iputils-ping`,
`tcpdump`, `nftables`, `conntrack` and `iputils-arping`. Ext4 and loop
mount tooling comes from `e2fsprogs` and `util-linux`.

```sh
for guest in cvl-lab-c1 cvl-lab-c2 cvl-lab-c3; do
  "$lab" run "$guest" --root -- bash -s <<'GUEST'
set -eu
uname -r
modprobe wireguard
lsmod | grep '^wireguard '
for tool in wg nft conntrack arping ip ping tcpdump; do command -v "$tool"; done
nft list tables
conntrack -S
test "$(stat -fc %T /sys/fs/cgroup)" = cgroup2fs
cat /sys/fs/cgroup/cgroup.controllers
grep -w overlay /proc/filesystems
df -h /
free -h
ip -br -4 addr show
ss -H -ltnu
status=$(curl --proto '=https' --max-time 20 -sS -o /dev/null -w '%{http_code}' \
  https://registry-1.docker.io/v2/)
printf 'Registry HTTPS %s\n' "$status"
test "$status" = 401
GUEST
done
```

Check for cgroup v2 CPU, memory and PID controllers. From each guest,
ping both other guests' displayed Lima `user-v2` addresses and check TCP/22.
A prior preparation run on its named ref passed all six directed ICMP and
TCP/22 checks (not rerun since) and
exchanged UDP/41820 probes between all peers with temporary listeners.
The baseline sockets included UDP/5353 for mDNS and UDP/68 for DHCP,
with DNS on loopback. Provisioning leaves no daemon or HTTP listener.
The registry's HTTP 401 challenge confirms HTTPS with system trust
before a pull.

A `systemd-networkd` restart during unattended upgrades can remove
the mesh peer routes. The `cluster` profile deliberately leaves networkd
unchanged so you can rehearse that failure. Wait for any update to finish
before a trial. Check `ip -4 route show proto 99` and every direct path in
both directions. If routes are missing, dry-run
`tools/lab/mesh/provision-linux.sh prepare` with the host's original
arguments, review the plan and rerun prepare.

For the positive restart rehearsal on these disposable Ubuntu guests only,
first verify that the active `Network File` in `networkctl status eth0` is
`/run/systemd/network/10-netplan-eth0.network`. Start with these static
settings before preparing the mesh. Stop if a target is already occupied
by different configuration.

```ini
# /etc/systemd/networkd.conf.d/canaveral-mesh.conf
[Network]
ManageForeignRoutes=yes
ManageForeignRoutingPolicyRules=no
```

```ini
# /etc/systemd/network/<uplink .network file name>.network.d/keep-dhcp.conf
# (10-netplan-eth0.network.d in these guests)
[Network]
KeepConfiguration=dhcp
```

After preparation, match the ownership marker to the original arguments.
For each peer, check that its next hop is directly reachable on `eth0`.
Declare exactly the owned peer /32s in a boot-scoped drop-in. The example
shows one peer. Repeat the section for each peer with that peer's actual
endpoint and management address. Leave the host's own endpoint on its veth.

```ini
# /run/systemd/network/10-netplan-eth0.network.d/90-cvl-peer-routes.conf
[Route]
Destination=198.18.124.1/32
Gateway=192.168.104.1
Protocol=99
```

Check at least two restarts. The previous `ManageForeignRoutes=no`
recipe survived only the first one on a fresh Ubuntu guest. On teardown
remove only your exact file and reload networkd if it was loaded. The
[managed phase 1 recipe](../../docs/lab.md#phase-1-mesh-routes-and-networkd)
performs the ownership checks and handles the file automatically.

## Start the direct runtime and verify the image

Open a root guest shell with `lab run` and `--root -- bash` in each guest.
Run these commands in each shell. Leave containerd in the foreground and
save the printed paths for later guest commands. The private socket and
state live beside the ext4 engine mount, with the journal on the guest
filesystem outside the mount. No system service is installed.

```sh
set -eu
export PATH=/opt/canaveral-container-runtime/bin:$PATH
work=$(mktemp -d)
mkdir "$work/root" "$work/state" "$work/journal"
truncate -s 1G "$work/cache.ext4"
mkfs.ext4 -q "$work/cache.ext4"
mount -o loop,nodev,nosuid "$work/cache.ext4" "$work/root"
trap 'umount "$work/root"' EXIT
socket=$work/containerd.sock
cat >"$work/config.toml" <<CONFIG
version = 3
root = "$work/root"
state = "$work/state"
disabled_plugins = ["io.containerd.cri.v1.images", "io.containerd.cri.v1.runtime", "io.containerd.nri.v1.nri"]
[grpc]
  address = "$socket"
CONFIG
printf 'socket=%s\njournal=%s\n' "$socket" "$work/journal"
containerd --config "$work/config.toml"
```

From a second root shell in guest 1, set `socket` to the printed address
and check the version. Use the manifest digest from the verified ARM64
variant of `docker.io/nginxinc/nginx-unprivileged:stable-alpine`
(25,938,928 compressed layer bytes). Containerd pulls from Docker Hub
over HTTPS using system trust. The image serves HTTP on TCP/8080 with
its default configuration.

```sh
export PATH=/opt/canaveral-container-runtime/bin:$PATH
image=docker.io/nginxinc/nginx-unprivileged@sha256:4d831b13e3a78d153ba888f43a784a519944cb8f65a0fad07219a42e5db59456
ctr --address "$socket" version
ctr --address "$socket" --namespace hello-smoke images pull --platform linux/arm64 "$image"
```

The preparation pull ran this digest and got HTTP 200 on
`http://127.0.0.1:8080/` inside a guest network namespace with only
loopback and no default route. The smoke used a temporary runtime and
cleaned up its task and mounts. The eventual service uses the same
digest. An alternate image is `docker.io/library/httpd:2.4-alpine` on TCP/80.
Resolve and verify its ARM64 manifest before using it.

## Container names across hosts

This layout rehearses service and replica names answered across hosts: one
two-replica service with a replica on c2 and one on c3, resolved from a task
on either host. It differs from the VM enrolment under
[Form durable membership](#form-durable-membership) from the first command,
so choose it before forming the cluster. Start three new guests for it in a
new, dedicated `CANAVERAL_LAB_HOME`; do not convert retained ones. The
guests keep the `cvl-lab-c1` to `cvl-lab-c3` names.

| | VM enrolment recipe | Container names across hosts |
| --- | --- | --- |
| Guests | three | three disposable guests in a new, dedicated `CANAVERAL_LAB_HOME` |
| Daemons run as | the guest user | root |
| c1 | `{"control":true,"host":["vm"]}` | sole voter, `{"control":true,"host":[]}`, no executor |
| c2 and c3 | `{"control":false,"host":["vm"]}` | `{"control":false,"host":["container"]}`, each dedicated to the test organisation with its own permanent budget, executor and project range |
| Containers | only after [c2 is re-enrolled](#prepare-the-enrolled-executor) | one two-replica service, one replica on c2 and one on c3 |

Keep to these limits:

- Never add a learner or voter. Service names need exactly one control voter.
- Do not set `CANAVERAL_HOST_EXECUTOR_QUEUE` on c1 or start an executor
  there. Skip [Prepare the enrolled executor](#prepare-the-enrolled-executor),
  [Make c1 a container host](#make-c1-the-first-control-node-a-container-host)
  and [Check the first node as a host](#check-the-first-node-as-a-host).
- Enrol all members and settle their mesh endpoints before enabling ordinary
  renewal. A membership or endpoint change after that stops lease renewal.
- Set `routedNetwork` only on c2 and c3 while they have no project networks.
- Keep the guests on the Lima network. Add no port forwards or public
  listeners.

Run every block below on the Mac in Bash, in one terminal, with the lab
profile and home exported as in [Provision and build](#provision-and-build).
Keep shell tracing off. The operator password, the installation recovery
key, the session and the join strings stay inside the guests, in root-only
files or on a pipe; no block prints them.

Each guest keeps this rehearsal's state in `/var/lib/canaveral-names`,
owned by root with mode 0700. The tenant API listens only on c1's loopback,
`http://127.0.0.1:18080`, so every operator command runs as root inside c1.
There the formation block writes `/var/lib/canaveral-names/cvl`, which runs
the `canaveral` CLI with that API origin and the root-only session file
`/var/lib/canaveral-names/session.json`. Nothing on the Mac holds the API
address, the session or the CLI; the `cvl` function below only calls that
wrapper in c1. Set these in the terminal first:

```sh
set -euo pipefail
lab=tools/lab/lab
binary=/opt/canaveral-lab/bin/canaverald
cli=/opt/canaveral-lab/bin/canaveral
base=/var/lib/canaveral-names
cvl() { "$lab" run cvl-lab-c1 --root -- "$base/cvl" "$@"; }
```

### Prepare the guests

1. Run both blocks of [Provision and build](#provision-and-build). They
   build `canaverald` and the `canaveral` CLI on c1, install the CLI there
   and copy the verified daemon to c2 and c3.
2. Run the checks in
   [Verify guest and network prerequisites](#verify-guest-and-network-prerequisites)
   and install its two `systemd-networkd` drop-ins on each guest.
3. Sync the same ref into c2 and c3, which need the mesh provisioner and
   the runtime pins, and install the pinned container runtime on both. The
   executors use the tools under `/opt/canaveral-container-runtime/bin`
   and the version in `/opt/canaveral-container-runtime/version`, never
   anything under `/usr/local/bin`. The block stops unless each file the
   later blocks name exists and matches the pins:

```sh
for guest in cvl-lab-c1 cvl-lab-c2 cvl-lab-c3; do
  "$lab" run "$guest" -- test -x "$binary"
done
"$lab" run cvl-lab-c1 -- test -x "$cli"
for guest in cvl-lab-c2 cvl-lab-c3; do
  "$lab" sync "$guest" "$SOURCE" "$REF"
  "$lab" container-runtime "$guest"
  "$lab" run "$guest" -- bash -ec '
    test -f tools/lab/mesh/provision-linux.sh
    test -f tools/lab/mesh/linux-links.sh
    pins=src/core/compute/backends/container/runtime-pins.json
    containerd=$(jq -er ".aarch64[] | select(.name == \"containerd\") | .version" "$pins")
    runc=$(jq -er ".aarch64[] | select(.name == \"runc\") | .version" "$pins")
    cd /opt/canaveral-container-runtime
    for tool in containerd ctr containerd-shim-runc-v2 runc; do test -x "bin/$tool"; done
    sha256sum --check binaries.sha256
    test "$(cat version)" = "$containerd"
    bin/containerd --version | grep -F "$containerd"
    bin/runc --version | grep -F "$runc"
  '
done
```

c1 runs no executor, so it needs no container runtime. Its source, synced
during the build, provides its mesh provisioner.

### Form the cluster as root

These commands replace the VM formation block. Start c1 as the sole voter
with its host inventory reporter off, create the operator and write the
operator wrapper. Setup writes the
installation recovery key to `recovery-key.txt` in the private base
directory with `--recovery-key-file`; without it the CLI would write the
key to its working directory, the synced source tree. The key is offline
recovery material: keep it in the guest and destroy it with the guest.

```sh
"$lab" run cvl-lab-c1 --root -- bash -s -- "$binary" "$cli" "$base" <<'GUEST'
set -euo pipefail
umask 077
binary=$1 cli=$2 base=$3
mkdir -m 700 "$base"
mkdir -m 700 "$base/state" "$base/runtime"
address=$(ip -4 -o addr show dev eth0 scope global | awk 'NR == 1 {sub(/\/.*/, "", $4); print $4}')
test -n "$address"
printf '%s\n' "$address" >"$base/enrolment-address"
systemd-run --unit=canaveral-names-serve --setenv=HOME=/root \
  "$binary" --output json serve --control true --host false \
  --state-dir "$base/state" --runtime-dir "$base/runtime" \
  --node-name cvl-lab-c1 --bind 127.0.0.1:18080 --replication-bind 127.0.0.1:18444 \
  --enrolment-bind "$address:18443" --mesh-advertise "$address:51820"
deadline=$((SECONDS + 30))
until test -f "$base/state/operator-setup.token" &&
  journalctl -o cat -u canaveral-names-serve | grep -F '"message":"control role listening"' >/dev/null &&
  journalctl -o cat -u canaveral-names-serve | grep -F '"message":"node enrolment listening"' >/dev/null; do
  (( SECONDS < deadline ))
  sleep 1
done
cat >"$base/cvl" <<WRAPPER
#!/bin/sh
exec $cli --output json --api http://127.0.0.1:18080 --session-file $base/session.json "\$@"
WRAPPER
chmod 0700 "$base/cvl"
openssl rand -base64 36 >"$base/password"
"$base/cvl" setup --credential-file "$base/state/operator-setup.token" \
  --password-file "$base/password" --recovery-key-file "$base/recovery-key.txt" \
  --display-name "Container names operator" >"$base/account.json"
jq -e '.recoveryKey.file' "$base/account.json" >/dev/null
test -s "$base/recovery-key.txt"
"$base/cvl" login "$(jq -er .id "$base/account.json")" --password-file "$base/password" >/dev/null
printf '%s\n' '{"control":false,"host":["container"]}' >"$base/host-roles.json"
printf '%s\n' '{"control":true,"host":[]}' >"$base/control-roles.json"
GUEST
```

Enrol c2 and c3 as root container hosts. Each offer goes from c1 to the
member on a pipe. Each member's `serve` gets the executor queue from the
start.

```sh
for guest in cvl-lab-c2 cvl-lab-c3; do
  "$lab" run cvl-lab-c1 --root -- bash -ec '
    set -o pipefail
    "$1/cvl" join-token create --name "$2" --roles-file "$1/host-roles.json" | jq -er .joinString
  ' bash "$base" "$guest" |
    "$lab" run "$guest" --root -- bash -ec '
      umask 077
      mkdir -m 700 "$2"
      mkdir -m 700 "$2/state" "$2/runtime"
      "$1" --output json join --name "$3" --state-dir "$2/state" >"$2/join.json" 2>"$2/join.stderr"
      jq -e "has(\"nodeId\") and has(\"installationId\")" "$2/join.json" >/dev/null
    ' bash "$binary" "$base" "$guest"
  "$lab" run "$guest" --root -- bash -s -- "$binary" "$base" <<'GUEST'
set -euo pipefail
binary=$1 base=$2
address=$(ip -4 -o addr show dev eth0 scope global | awk 'NR == 1 {sub(/\/.*/, "", $4); print $4}')
test -n "$address"
install -d -m 0700 /var/lib/canaveral-host /var/lib/canaveral-host/queue
systemd-run --unit=canaveral-names-serve --setenv=HOME=/root \
  --setenv=CANAVERAL_HOST_EXECUTOR_QUEUE=/var/lib/canaveral-host/queue \
  "$binary" --output json serve --control false --host true \
  --state-dir "$base/state" --runtime-dir "$base/runtime" --mesh-advertise "$address:51820"
deadline=$((SECONDS + 30))
until "$binary" --output json status --local --state-dir "$base/state" --runtime-dir "$base/runtime" |
  jq -e .daemonRunning >/dev/null; do
  (( SECONDS < deadline ))
  sleep 1
done
GUEST
done
```

Give c1 its control-only roles and check the three members. Keep the
update helper in c1 for the hosts too. A new inventory report can change
the node version between the read and the update. Only a version conflict
allows another attempt. Each retry reads the current version first.

```sh
"$lab" run cvl-lab-c1 --root -- bash -s -- "$base" <<'GUEST'
set -euo pipefail
base=$1
cvl() { "$base/cvl" "$@"; }
node=$(cvl node list | jq -er '[.items[] | select(.cluster.roles.control)] |
  if length == 1 then .[0].id else error("expected one control node") end')
cat >"$base/configure-node" <<'CONFIGURE'
#!/bin/bash
set -euo pipefail
umask 077
base=$(dirname "$0")
node=$1
shift
problem=$(mktemp "$base/update.XXXXXXXX")
trap 'rm -f -- "$problem"' EXIT
for attempt in 1 2 3 4 5; do
  version=$("$base/cvl" node show "$node" | jq -er .version)
  if "$base/cvl" node update "$node" --version "$version" "$@" >/dev/null 2>"$problem"; then
    exit 0
  fi
  if [[ $attempt == 5 ]] || ! jq -se 'length == 1 and .[0].code == "version_conflict"' "$problem" >/dev/null; then
    cat "$problem" >&2
    exit 1
  fi
  sleep 0.2
done
CONFIGURE
chmod 0700 "$base/configure-node"
"$base/configure-node" "$node" --roles-file "$base/control-roles.json"
cvl node list | jq -e '.items |
  length == 3 and all(.[]; .cluster.state == "active") and
  ([.[] | select(.cluster.roles.control and .cluster.roles.host == [])] | length == 1) and
  ([.[] | select((.cluster.roles.control | not) and .cluster.roles.host == ["container"])] | length == 2)'
GUEST
```

### Route the mesh

Collect the installation and node UUIDs and each guest's Lima address, then
dry-run the route provisioner in all three guests. Its relative path
resolves in the synced source, the working directory of `lab run`.

```sh
installation=$("$lab" run cvl-lab-c2 --root -- jq -er .installationId "$base/join.json")
test "$("$lab" run cvl-lab-c3 --root -- jq -er .installationId "$base/join.json")" = "$installation"
node1=$(cvl node list | jq -er '[.items[] | select(.cluster.roles.control) | .id] |
  if length == 1 then .[0] else error("expected one control node") end')
node2=$("$lab" run cvl-lab-c2 --root -- jq -er .nodeId "$base/join.json")
node3=$("$lab" run cvl-lab-c3 --root -- jq -er .nodeId "$base/join.json")
nodes=(unused "$node1" "$node2" "$node3")
lan=(unused)
for i in 1 2 3; do
  lan[i]=$("$lab" run "cvl-lab-c$i" -- ip -4 -o addr show dev eth0 scope global |
    awk 'NR == 1 {sub(/\/.*/, "", $4); print $4}')
  test -n "${lan[i]}"
done
mesh_args() {
  local this=$1 peer
  args=(--namespace cvl-mesh --host-link cvl-mesh-host --installation "$installation"
    --node "${nodes[this]}" --endpoint "198.18.124.$this" --gateway 169.254.241.1)
  for peer in 1 2 3; do
    if [[ $peer != "$this" ]]; then args+=(--peer "198.18.124.$peer=${lan[peer]}"); fi
  done
}
for i in 1 2 3; do
  test "$("$lab" run "cvl-lab-c$i" --root -- sysctl -n net.ipv4.ip_forward)" = 1
  mesh_args "$i"
  "$lab" run "cvl-lab-c$i" --root -- bash tools/lab/mesh/provision-linux.sh prepare --dry-run "${args[@]}"
done
```

The `cluster` profile already enables IPv4 forwarding. Inspect the complete
policy in each disposable guest with `nft list ruleset` and, where
available, `iptables-legacy-save`. Compare the three dry runs with the
actual interfaces, endpoint addresses and peer routes. Keep forwarding
closed except for WireGuard UDP on port 51820 between this endpoint
and the other two, across `cvl-mesh-host` and `eth0`. A permissive
forward chain alone is insufficient.

On fresh guests dedicated to this recipe, install the following filter
once before preparing routes. It drops unrelated transit traffic in the
guest's initial network namespace. It leaves local input and output and
the project networks inside the mesh namespace alone. Stop if a guest
already has this table, another transit workload or a conflicting policy.

```sh
for i in 1 2 3; do
  peers=()
  for j in 1 2 3; do
    if [[ $i != "$j" ]]; then peers+=("198.18.124.$j"); fi
  done
  "$lab" run "cvl-lab-c$i" --root -- bash -s -- "198.18.124.$i" "${peers[@]}" <<'GUEST'
set -euo pipefail
nft -f - <<RULES
create table inet cvl_lab_names
add chain inet cvl_lab_names transit { type filter hook forward priority 0; policy drop; }
add rule inet cvl_lab_names transit iifname "cvl-mesh-host" oifname "eth0" ip saddr $1 ip daddr { $2, $3 } udp sport 51820 udp dport 51820 counter accept
add rule inet cvl_lab_names transit iifname "eth0" oifname "cvl-mesh-host" ip saddr { $2, $3 } ip daddr $1 udp sport 51820 udp dport 51820 counter accept
RULES
nft list ruleset
if command -v iptables-legacy-save >/dev/null; then iptables-legacy-save; fi
GUEST
done
```

Check the effective policy again before acknowledging forwarding. Record
the `eth0` address, link settings and default route before and after
prepare. Keep the filter until the disposable guest is destroyed.

```sh
for i in 1 2 3; do
  mesh_args "$i"
  "$lab" run "cvl-lab-c$i" --root -- bash tools/lab/mesh/provision-linux.sh prepare \
    --acknowledge-host-forwarding "${args[@]}"
done
```

Start each mesh worker as root. On c2 and c3 the executor writes the
project guard after verifying the network boundary. The mesh worker
checks that file through `--project-guard` before accepting project routes.
Without it, names answer local replicas only. c1 runs no executor and
needs no guard. The block also sets forwarding in the
mesh namespace of c2 and c3, which carries their routed project slices.

```sh
for i in 1 2 3; do
  "$lab" run "cvl-lab-c$i" --root -- bash -s -- "$binary" "$base" "$i" <<'GUEST'
set -euo pipefail
binary=$1 base=$2 this=$3
state=$base/state
runtime=$base/runtime
guard=()
if [ "$this" != 1 ]; then
  install -d -m 0700 "$runtime/mesh-project"
  guard=(--project-guard "$runtime/mesh-project/ready.json")
fi
install -d -m 0700 "$state/mesh-adapter" "$runtime/mesh-bpffs"
mountpoint -q "$runtime/mesh-bpffs" ||
  mount -t bpf -o mode=0700 bpf "$runtime/mesh-bpffs"
systemd-run --unit=canaveral-lab-mesh-worker \
  -p NetworkNamespacePath=/run/netns/cvl-mesh \
  -p 'AmbientCapabilities=CAP_NET_ADMIN CAP_BPF' \
  -p 'CapabilityBoundingSet=CAP_NET_ADMIN CAP_BPF' \
  "$binary" --output json mesh-worker --socket "$runtime/mesh.sock" \
  --bpffs "$runtime/mesh-bpffs" --adapter-runtime "$state/mesh-adapter" \
  "${guard[@]}" --inside g-in --outside g-out --underlay mesh-lan
deadline=$((SECONDS + 30))
until test -S "$runtime/mesh.sock"; do
  (( SECONDS < deadline ))
  sleep 1
done
if [ "$this" != 1 ]; then
  ip netns exec cvl-mesh sysctl -qw net.ipv4.ip_forward=1
  if ip netns exec cvl-mesh test -e /proc/sys/net/bridge/bridge-nf-call-iptables; then
    ip netns exec cvl-mesh sysctl -qw net.bridge.bridge-nf-call-iptables=0
  fi
fi
GUEST
done
```

If you need [diagnostic logging](#diagnostic-logging-for-service-names),
add `--setenv=CANAVERAL_CORE_DIAGNOSTIC_LOG=service-names` to every
`systemd-run` that starts `canaveral-names-serve` or
`canaveral-host-executor` from here on. Switching it on later means
restarting units with replicas running.

Restart each `serve` unit with its routed endpoint, `198.18.124.N:51820`,
and its other arguments unchanged: c1 keeps its control, API, replication
and enrolment arguments and `HOME`; c2 and c3 keep the queue variable.
c1's enrolment address must still be bound on `eth0`. Then wait in each
guest for an open gate and two verified direct paths.

```sh
for i in 1 2 3; do
  "$lab" run "cvl-lab-c$i" --root -- bash -s -- "$binary" "$base" "$i" <<'GUEST'
set -euo pipefail
binary=$1 base=$2 this=$3
systemctl stop canaveral-names-serve
systemctl reset-failed canaveral-names-serve 2>/dev/null || true
if [ "$this" = 1 ]; then
  address=$(cat "$base/enrolment-address")
  ip -4 -o addr show dev eth0 scope global | grep -F " $address/" >/dev/null
  systemd-run --unit=canaveral-names-serve --setenv=HOME=/root \
    "$binary" --output json serve --control true --host false \
    --state-dir "$base/state" --runtime-dir "$base/runtime" \
    --node-name cvl-lab-c1 --bind 127.0.0.1:18080 --replication-bind 127.0.0.1:18444 \
    --enrolment-bind "$address:18443" --mesh-advertise 198.18.124.1:51820
else
  systemd-run --unit=canaveral-names-serve --setenv=HOME=/root \
    --setenv=CANAVERAL_HOST_EXECUTOR_QUEUE=/var/lib/canaveral-host/queue \
    "$binary" --output json serve --control false --host true \
    --state-dir "$base/state" --runtime-dir "$base/runtime" \
    --mesh-advertise "198.18.124.$this:51820"
fi
GUEST
done
for i in 1 2 3; do
  "$lab" run "cvl-lab-c$i" --root -- bash -s -- "$binary" "$base" <<'GUEST'
set -euo pipefail
binary=$1 base=$2
mesh() {
  "$binary" --output json status --local --state-dir "$base/state" --runtime-dir "$base/runtime" |
    jq -e "$1"
}
deadline=$((SECONDS + 120))
until mesh '.mesh.gate == "open" and
  (.mesh.peers | length == 2 and all(.directPathVerified == true))' >/dev/null; do
  (( SECONDS < deadline ))
  sleep 2
done
mesh '.mesh'
GUEST
done
cvl node list | jq -e '.items | length == 3 and all(.[]; .cluster.state == "active")' >/dev/null
```

Each peer in the printed status has an `overlayAddress`. From each guest,
`ip netns exec cvl-mesh ping -6 -n -I cnvwg0 -c 3 -W 2 ADDRESS` must reach
both peers.

### Dedicate c2 and c3 to the organisation

In c1, create the organisation and project, allow registry images in the
project, and give c2 and c3 each the container role, dedicated tenancy and
a permanent budget, each at its own current node version. Budgets start at
zero. 1000 millicores, 1 GiB of memory and 512 MiB of disk fit the
profile's 2-vCPU, 4 GiB guests and cover one replica with room to spare;
check each host with `node usage` if you change them. The IDs go to
`names.json` in c1's base directory for the later blocks.

```sh
"$lab" run cvl-lab-c1 --root -- bash -s -- "$base" <<'GUEST'
set -euo pipefail
umask 077
base=$1
cvl() { "$base/cvl" "$@"; }
API=http://127.0.0.1:18080
SESSION=$base/session.json
auth() { jq -r '"header = \"Authorization: Bearer " + .token + "\""' "$SESSION"; }
request() { curl --fail-with-body --silent --show-error --config <(auth) "$@"; }
uuid() { cat /proc/sys/kernel/random/uuid; }
test ! -e "$base/names.json"
ORG=$(uuid)
PROJECT=$(uuid)
jq -n --arg org "$ORG" --arg project "$PROJECT" --arg service "$(uuid)" --arg image "$(uuid)" \
  '{org:$org,project:$project,service:$service,image:$image}' >"$base/names.json"
cvl org create names-lab --id "$ORG" --self-owner >/dev/null
cvl project --organisation "$ORG" create names --id "$PROJECT" >/dev/null
scope=$API/api/v1/organisations/$ORG/projects/$PROJECT
request "$scope/ephemeral-policy" | jq '.imageSources = ["registry"]' >"$base/registry-policy.json"
request -X PUT -H 'Content-Type: application/json' -H "Operation-Id: $(uuid)" \
  --data-binary @"$base/registry-policy.json" "$scope/ephemeral-policy" >/dev/null
jq -n --arg org "$ORG" '{kind:"dedicated",organisationId:$org}' >"$base/tenancy.json"
jq -n '
  {cpuMillicores:0,memoryBytes:0,diskBytes:0,gpuMemoryBytes:0} as $zero |
  {permanent:($zero + {cpuMillicores:1000,memoryBytes:1073741824,diskBytes:536870912}),
   ephemeral:$zero,headroom:$zero,failoverReserve:null}' >"$base/budgets.json"
hosts=$(cvl node list | jq -er '[.items[] | select(.cluster.roles.control | not) | .id] |
  if length == 2 then .[] else error("expected two host nodes") end')
for node in $hosts; do
  "$base/configure-node" "$node" --roles-file "$base/host-roles.json" \
    --tenancy-file "$base/tenancy.json" --budgets-file "$base/budgets.json"
  cvl node show "$node"
done
jq . "$base/names.json"
GUEST
ORG=$("$lab" run cvl-lab-c1 --root -- jq -er .org "$base/names.json")
```

The UUIDs in `names.json` are not secret. Inspect the two printed nodes
for the dedicated tenancy and the budget.

### Start the executors on c2 and c3

Each host gets its own containerd unit, bounded image cache, executor
cgroup, project range and executor unit; c2 uses `10.80.0.0/24` and c3
`10.81.0.0/24`. `/var/lib/canaveral-host` is the root the
[project probe](#check-project-dns-from-inside-the-project-network) and
the [service probe](service-probe.md) expect. The tools come from the
pinned runtime first on `PATH`, `containerdVersion` from its `version`
file, the organisation from `ORG`, and the state directory from the
member's own state. The routed settings name the mesh namespace, the
managed interface, the daemon's runtime directory and the worker's guard
file. Run the cache filesystem creation once, on a new guest.

```sh
for guest in cvl-lab-c2 cvl-lab-c3; do
  case $guest in
    cvl-lab-c2) range=10.80.0.0 ;;
    cvl-lab-c3) range=10.81.0.0 ;;
  esac
  "$lab" run "$guest" --root -- bash -s -- "$binary" "$base" "$ORG" "$range" <<'GUEST'
set -euo pipefail
binary=$1 base=$2 ORG=$3 range=$4
STATE=$base/state
RUNTIME=$base/runtime
root=/var/lib/canaveral-host
QUEUE=$root/queue
runtime_bin=/opt/canaveral-container-runtime/bin
PATH=$runtime_bin:/usr/sbin:/usr/bin:/sbin:/bin
export PATH
VERSION=$(cat /opt/canaveral-container-runtime/version)
[[ $VERSION =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
for tool in containerd ctr containerd-shim-runc-v2 runc; do test -x "$runtime_bin/$tool"; done
test -S "$RUNTIME/mesh.sock"
test -d "$QUEUE"
umask 077
install -d -m 0700 "$root"/{run,state,images}
(set -o noclobber; : >"$root/cache.ext4")
truncate -s 512M "$root/cache.ext4"
mkfs.ext4 -q "$root/cache.ext4"
mount -o loop,nodev,nosuid "$root/cache.ext4" "$root/images"
chmod 0700 "$root/images"
printf '%s\n' '+cpu +memory +pids' >/sys/fs/cgroup/cgroup.subtree_control
mkdir /sys/fs/cgroup/canaveral-executor
sysctl -qw net.ipv4.ip_forward=1 net.ipv4.conf.all.rp_filter=0 \
  net.ipv4.conf.default.rp_filter=0
if test -f /proc/sys/net/bridge/bridge-nf-call-iptables; then
  sysctl -qw net.bridge.bridge-nf-call-iptables=0
fi
cat >"$root/containerd.toml" <<EOF
version = 3
root = "$root/images"
state = "$root/state"
disabled_plugins = ["io.containerd.cri.v1.images", "io.containerd.cri.v1.runtime", "io.containerd.nri.v1.nri"]
[grpc]
  address = "$root/run/containerd.sock"
EOF
systemd-run --unit=canaveral-containerd --property=UMask=0022 \
  --setenv=PATH="$PATH" "$runtime_bin/containerd" --config "$root/containerd.toml"
socket=$root/run/containerd.sock
ready=false
for attempt in {1..30}; do
  if test -S "$socket" && ctr --address "$socket" --timeout 1s version >/dev/null; then
    ready=true
    break
  fi
  sleep 1
done
if [[ $ready != true ]]; then
  journalctl -u canaveral-containerd -n 40 --no-pager
  exit 1
fi
chmod 0600 "$socket"
tool() {
  local path
  path=$(readlink -f "$(command -v "$1")")
  jq -n --arg path "$path" --arg sha "$(sha256sum "$path" | cut -d ' ' -f1)" \
    '{path:$path,sha256:$sha}'
}
jq -n --arg org "$ORG" --arg root "$root" --arg version "$VERSION" \
  --arg range "$range" --arg runtime "$RUNTIME" \
  --argjson ctr "$(tool ctr)" --argjson shim "$(tool containerd-shim-runc-v2)" \
  --argjson runc "$(tool runc)" --argjson ip "$(tool ip)" \
  --argjson nft "$(tool nft)" --argjson nsenter "$(tool nsenter)" \
  --argjson conntrack "$(tool conntrack)" '
  {organisation:$org,runtimeRoot:($root+"/runtime"),networkRoot:($root+"/network"),
   registryStaging:($root+"/registry-staging"),imageRoot:($root+"/images"),
   containerdSocket:($root+"/run/containerd.sock"),containerdVersion:$version,
   cgroupParent:"/sys/fs/cgroup/canaveral-executor",cpuMillis:1000,
   memoryBytes:268435456,processLimit:64,imageCacheBytes:536870912,imageBytes:134217728,
   range:{base:$range,prefix:24,project_prefix:28},
   routedNetwork:{namespace:"/run/netns/cvl-mesh",interface:"cnvwg0",
     meshRuntime:$runtime,projectGuard:($runtime+"/mesh-project/ready.json")},
   ctr:$ctr,shim:$shim,runc:$runc,ip:$ip,nft:$nft,nsenter:$nsenter,conntrack:$conntrack}' \
  >"$root/executor.json"
jq -e '.ctr.path | startswith("/opt/canaveral-container-runtime/bin/")' "$root/executor.json" >/dev/null
systemd-run --unit=canaveral-host-executor --property=Restart=on-failure \
  --setenv=HOME=/root --setenv=PATH="$PATH" \
  "$binary" host-executor --state-dir "$STATE" --queue "$QUEUE" --config "$root/executor.json"
sleep 5
systemctl is-active --quiet canaveral-host-executor ||
  { journalctl -u canaveral-host-executor -n 40 --no-pager; exit 1; }
GUEST
done
```

### Enable renewal and the catalogue on c1

Write the project-bound catalogue in c1 as a root-owned, mode-0600 file in
the base directory, using the image UUID from `names.json` and the
digest-pinned reference from
[Submit the digest-pinned service](#submit-the-digest-pinned-service). Then
restart c1 once with all of its `serve` arguments, its routed mesh endpoint
and `HOME`, plus `--ordinary-renewal true` and `--registry-imports`. The
cluster's membership and endpoints are settled by now.

```sh
"$lab" run cvl-lab-c1 --root -- bash -s -- "$binary" "$base" <<'GUEST'
set -euo pipefail
umask 077
binary=$1 base=$2
reference=registry-1.docker.io/nginxinc/nginx-unprivileged@sha256:f5116ed4606f3eb015dd4a8e28cb9b351476dc0ad4bc6e9f93b19cec130cdf03
jq --arg ref "$reference" \
  '[{project:{organisationId:.org,projectId:.project},imageId:.image,reference:$ref}]' \
  "$base/names.json" >"$base/imports.json"
chown root:root "$base/imports.json"
chmod 0600 "$base/imports.json"
address=$(cat "$base/enrolment-address")
ip -4 -o addr show dev eth0 scope global | grep -F " $address/" >/dev/null
systemctl stop canaveral-names-serve
systemctl reset-failed canaveral-names-serve 2>/dev/null || true
systemd-run --unit=canaveral-names-serve --setenv=HOME=/root \
  "$binary" --output json serve --control true --host false \
  --state-dir "$base/state" --runtime-dir "$base/runtime" \
  --node-name cvl-lab-c1 --bind 127.0.0.1:18080 --replication-bind 127.0.0.1:18444 \
  --enrolment-bind "$address:18443" --mesh-advertise 198.18.124.1:51820 \
  --ordinary-renewal true --registry-imports "$base/imports.json"
deadline=$((SECONDS + 120))
until "$base/cvl" node list >/dev/null 2>&1 &&
  "$binary" --output json status --local --state-dir "$base/state" --runtime-dir "$base/runtime" |
  jq -e '.mesh.gate == "open" and
    (.mesh.peers | length == 2 and all(.directPathVerified == true))' >/dev/null; do
  (( SECONDS < deadline ))
  sleep 2
done
GUEST
```

### Submit the two-replica service

The spec is the runbook's ARM64 service spec with the nginx image, its
default entrypoint, the named TCP port `http` at 8080 and two replicas.
The block waits for both replicas to report Ready and prints each
replica's placement.

```sh
"$lab" run cvl-lab-c1 --root -- bash -s -- "$base" <<'GUEST'
set -euo pipefail
umask 077
base=$1
cvl() { "$base/cvl" "$@"; }
ORG=$(jq -er .org "$base/names.json")
PROJECT=$(jq -er .project "$base/names.json")
SERVICE=$(jq -er .service "$base/names.json")
IMAGE=$(jq -er .image "$base/names.json")
jq -n --arg image "$IMAGE" '
  {schemaVersion:1,name:"names",workload:{kind:"service",config:{
   architecture:"aarch64",replicas:2,containers:[{name:"nginx",image:{id:$image},
   resources:{cpuMillicores:250,memoryBytes:33554432,diskBytes:8388608,gpuMemoryBytes:0},
   ports:[{name:"http",port:8080}],healthCheck:{port:"http",intervalSeconds:5,
   timeoutSeconds:1,successThreshold:2,failureThreshold:1},
   restartPolicy:"never",volumes:[],secrets:[]}]}}}' >"$base/service.json"
service() { cvl permanent --organisation "$ORG" --project "$PROJECT" service "$@"; }
service create "$SERVICE" --spec "$base/service.json" >/dev/null
deadline=$((SECONDS + 180))
until service show "$SERVICE" |
  jq -e '[.observed[] | select(.state == "ready")] | length == 2' >/dev/null; do
  (( SECONDS < deadline ))
  sleep 3
done
service show "$SERVICE" | jq '{observed, placement: [.replicaSteps[].remotePlacement]}'
GUEST
```

Expect one placed replica on c2's node ID and one on c3's. Map each
replica's permit to its host by the `<permit>-intent.json` file in that
host's executor queue, then probe the service from a replica task on
either host with the [service probe](service-probe.md).

## Form durable membership

This is the VM enrolment. For container names across hosts, use
[the layout above](#container-names-across-hosts) instead. The blocks below
call `setup`, `login`, `join-token create` and `node list` through the
`canaveral` CLI that [Provision and build](#provision-and-build) installs
in c1, with its global `--output`, `--api` and `--session-file` flags. They
keep `join`, `serve` and `status` on `canaverald`.

Use the copied binary and a fresh private directory inside each guest.
Start the durable single-voter control daemon in c1. Its tenant API and
replication bind to loopback. The dedicated TLS enrolment listener and
advertised mesh endpoint use the guest's Lima address. Setup writes the
installation recovery key into the private directory with
`--recovery-key-file`; keep it there as offline recovery material.

```sh
base=/opt/canaveral-lab/formation
binary=/opt/canaveral-lab/bin/canaverald
cli=/opt/canaveral-lab/bin/canaveral
"$lab" run cvl-lab-c1 -- bash -s -- "$binary" "$cli" "$base" <<'GUEST'
set -euo pipefail
umask 077
binary=$1
cli=$2
base=$3
test -x "$cli"
mkdir -m 700 "$base"
mkdir -m 700 "$base/state" "$base/runtime"
address=$(ip -4 -o addr show dev eth0 scope global | awk 'NR == 1 {sub(/\/.*/, "", $4); print $4}')
test -n "$address"
nohup "$binary" --output json serve --state-dir "$base/state" --runtime-dir "$base/runtime" \
  --node-name cvl-lab-c1 --bind 127.0.0.1:18080 --replication-bind 127.0.0.1:18444 \
  --enrolment-bind "$address:18443" --mesh-advertise "$address:51820" \
  </dev/null >"$base/daemon.log" 2>&1 &
printf '%s\n' "$!" >"$base/daemon.pid"
deadline=$((SECONDS + 30))
until test -f "$base/state/operator-setup.token" &&
  grep -Fq '"message":"control role listening"' "$base/daemon.log" &&
  grep -Fq '"message":"node enrolment listening"' "$base/daemon.log"; do
  (( SECONDS < deadline ))
  sleep 1
done
cvl() {
  "$cli" --output json --api http://127.0.0.1:18080 --session-file "$base/session.json" "$@"
}
openssl rand -base64 36 >"$base/password"
cvl setup --credential-file "$base/state/operator-setup.token" --password-file "$base/password" \
  --recovery-key-file "$base/recovery-key.txt" \
  --display-name "Cluster rehearsal operator" >"$base/account.json"
jq -e '.recoveryKey.file' "$base/account.json" >/dev/null
cvl login "$(jq -er .id "$base/account.json")" --password-file "$base/password" >/dev/null
printf '%s\n' '{"control":false,"host":["vm"]}' >"$base/host-roles.json"
GUEST
```

Pipe each new offer to the intended member's standard input. Keep shell
tracing off. The host writes no copy of either offer.

```sh
for guest in cvl-lab-c2 cvl-lab-c3; do
  "$lab" run cvl-lab-c1 -- bash -ec '
    set -o pipefail
    "$1" --output json --api http://127.0.0.1:18080 --session-file "$2/session.json" \
      join-token create --name "$3" --roles-file "$2/host-roles.json" | jq -er .joinString
  ' bash "$cli" "$base" "$guest" |
    "$lab" run "$guest" -- bash -ec '
      umask 077
      mkdir -m 700 "$2"
      mkdir -m 700 "$2/state" "$2/runtime"
      "$1" --output json join --name "$3" --state-dir "$2/state" >"$2/join.json" 2>"$2/join.stderr"
      jq -e "has(\"nodeId\") and has(\"installationId\")" "$2/join.json" >/dev/null
    ' bash "$binary" "$base" "$guest"
  "$lab" run "$guest" -- bash -s -- "$binary" "$base" <<'GUEST'
set -euo pipefail
umask 077
address=$(ip -4 -o addr show dev eth0 scope global | awk 'NR == 1 {sub(/\/.*/, "", $4); print $4}')
test -n "$address"
nohup "$1" --output json serve --control false --state-dir "$2/state" --runtime-dir "$2/runtime" \
  --mesh-advertise "$address:51820" </dev/null >"$2/daemon.log" 2>&1 &
printf '%s\n' "$!" >"$2/daemon.pid"
deadline=$((SECONDS + 30))
until "$1" --output json status --local --state-dir "$2/state" --runtime-dir "$2/runtime" |
  jq -e .daemonRunning >/dev/null; do
  (( SECONDS < deadline ))
  sleep 1
done
GUEST
done

"$lab" run cvl-lab-c1 -- bash -ec '
  set -o pipefail
  "$1" --output json --api http://127.0.0.1:18080 --session-file "$2/session.json" node list |
    jq -e '"'"'.items | map({id,name,state:.cluster.state,incarnation:.cluster.incarnation,roles:.cluster.roles})
      | if length == 3 and (map(.id) | unique | length) == 3 and all(.[]; .state == "active") then . else error("expected three distinct active nodes") end'"'"'
' bash "$cli" "$base"
for guest in cvl-lab-c1 cvl-lab-c2 cvl-lab-c3; do
  "$lab" run "$guest" -- bash -ec '
    set -o pipefail
    "$1" --output json status --local --state-dir "$2/state" --runtime-dir "$2/runtime" |
      jq "{daemonRunning,mesh}"
    free -m
  ' bash "$binary" "$base"
done
```

## Qualify the managed mesh

Cluster provisioning persists `net.ipv4.ip_forward = 1` inside the guest
because the routed mesh forwards packets between the Lima interface and
the owned mesh veth. For retained cluster guests, apply the same setting
in each guest before preparing routes.

```sh
for guest in cvl-lab-c1 cvl-lab-c2 cvl-lab-c3; do
  "$lab" run "$guest" --root -- bash -ec '
    sysctl -n net.ipv4.ip_forward
    printf "net.ipv4.ip_forward = 1\n" >/etc/sysctl.d/90-canaveral-lab-mesh.conf
    chmod 0644 /etc/sysctl.d/90-canaveral-lab-mesh.conf
    sysctl -p /etc/sysctl.d/90-canaveral-lab-mesh.conf
  '
done
```

Inspect the guest's forward chains before and after the change. The
provisioner leaves the firewall as configured.

A `systemd-networkd` restart can remove peer routes that prepare installed
on `eth0`. The gate can stay open,
but the WireGuard peers stop receiving and no direct path verifies. Check
`ip -4 route show proto 99` in each guest before a run. The drop-ins in
[Verify guest and network prerequisites](#verify-guest-and-network-prerequisites)
reduce this risk. For missing routes rerun prepare as described there. A guest
without a forwarding filter can now forward any routable IPv4 transit traffic.

Sync the daemon's exact ref into each guest so the route provisioner and
its helper come from the same trusted source. Use the existing installation
and node UUIDs, recorded at enrolment. In each guest, set `THIS` to its
number (1, 2, or 3), `INSTALLATION` to the installation UUID, and `NODE`
to its node UUID. Replace the three example `LAN` entries with the guests'
management IPs. Run the dry-run on all three guests before running prepare.
Check the dry-run output and compare the `eth0` address, link settings,
and default route before and after prepare.
On refs that require `--acknowledge-host-forwarding`, review the complete
guest policy with `sudo nft list ruleset` and `sudo iptables-legacy-save`
where available before passing the acknowledgment.

```sh
LAN=(unused 192.0.2.11 192.0.2.12 192.0.2.13)
: "${THIS:?}" "${INSTALLATION:?}" "${NODE:?}"
endpoint="198.18.124.$THIS"
provision=(
  --namespace cvl-mesh --host-link cvl-mesh-host
  --installation "$INSTALLATION" --node "$NODE"
  --endpoint "$endpoint" --gateway 169.254.241.1
)
for peer in 1 2 3; do
  if [[ $peer != "$THIS" ]]; then
    provision+=(--peer "198.18.124.$peer=${LAN[$peer]}")
  fi
done
sudo bash tools/lab/mesh/provision-linux.sh prepare --dry-run "${provision[@]}"
# After all three dry-runs have been reviewed:
sudo bash tools/lab/mesh/provision-linux.sh prepare --acknowledge-host-forwarding "${provision[@]}"
```

Still inside each guest, set `base` to its existing formation directory
and `binary` to the copied daemon. The worker runs in a transient systemd
unit under the same UID as the daemon, with the documented mesh capabilities.

```sh
state=$base/state
runtime=$base/runtime
uid=$(stat -c %u "$state")
gid=$(stat -c %g "$state")
sudo install -d -m 0700 -o "$uid" -g "$gid" "$state/mesh-adapter" "$runtime/mesh-bpffs"
mountpoint -q "$runtime/mesh-bpffs" ||
  sudo mount -t bpf -o mode=0700 bpf "$runtime/mesh-bpffs"
sudo chown "$uid:$gid" "$runtime/mesh-bpffs"
sudo systemd-run --unit=canaveral-lab-mesh-worker --uid="$uid" --gid="$gid" \
  -p NetworkNamespacePath=/run/netns/cvl-mesh \
  -p 'AmbientCapabilities=CAP_NET_ADMIN CAP_BPF' \
  -p 'CapabilityBoundingSet=CAP_NET_ADMIN CAP_BPF' \
  "$binary" --output json mesh-worker --socket "$runtime/mesh.sock" \
  --bpffs "$runtime/mesh-bpffs" --adapter-runtime "$state/mesh-adapter" \
  --inside g-in --outside g-out --underlay mesh-lan
```

Wait for the worker unit to be active and for `$runtime/mesh.sock` to
exist. Restart each daemon with its existing serve arguments, changing
only `--mesh-advertise` to `"$endpoint:51820"`. Keep the same state and
runtime directories and authority listeners. Before sending a signal to
a saved PID, confirm that it still refers to this daemon.

Use the local status command above to record an open gate and two verified
direct paths per guest, including each peer's revision and handshake age.
Use the member inventory to map each peer's node ID to its overlay address.
In each guest, test both peer addresses over the managed interface.

```sh
sudo ip netns exec cvl-mesh ping -6 -n -I cnvwg0 -c 3 -W 2 -w 8 "$peer_overlay_address"
```

Restart c2's daemon with the same state, runtime, and routed endpoint.
Leave the worker running. Record c2's local status after the gate reopens
and both verified paths return. Confirm the three node IDs and incarnations
are still active in the control inventory.

## Prepare the enrolled executor

Read the pinned source's `src/core/compute/backends/container/guide.md` three-node runbook
and `src/core/networking/workloads/guide.md` before starting the supervisor.
Use c2 for direct container placement. Add c3 as a second container host
for the spread check, and from `e48b202e` make c1 a third, as described
below. Before `e48b202e` the c1 bootstrap node had no member enrolment
file: starting its supervisor at `ca7774b2` returned
`host_executor_enrolment_missing`, so c1 stayed control only.

Enrol c2 as guest root from the start with a token for the container role
(`{"control":false,"host":["container"]}`). Keep the state, runtime, and
executor queue root-owned with mode 0700. Use a private guest input file or
pipe for the token. Set `CANAVERAL_HOST_EXECUTOR_QUEUE` to the same absolute
path for `serve` and the separate `host-executor` unit.

For an existing service-account member, confirm both reservation buckets
are empty with `node usage`. Stop only that member and its mesh worker.
Use the mesh provisioning script from the pinned archive with
`tools/lab/mesh/linux-links.sh` present. Tear down the old topology using
its original arguments, then dry-run and prepare it as above for the same
node ID. Remove the node without forcing removal, issue a fresh token,
and join with `--node-id` and `--previous-incarnation` in a fresh root-owned
state directory. Keep the old state and let the join save the new identity
and verified checkpoint. Restart the root-owned mesh worker and wait for
its socket. Set `HOME=/root` in a transient root `serve` unit and wait for
the gate and both direct paths before proceeding.

Use the operator's current node version for the dedicated tenancy and
permanent budget. On refs with `node update --tenancy-file`, pass the
tenancy JSON with `--roles-file` and `--budgets-file`. At `ca7774b2`,
use `PATCH /api/v1/nodes/{nodeId}` with the operator bearer session,
`Operation-Id`, and `If-Match` for tenancy. Set a budget within reported
capacity and large enough for both workloads. The initial budget is zero.

Use the pinned tools, a private containerd socket, and a separate bounded
cache filesystem as above. For the enrolled executor, use a transient
containerd unit with `UMask=0022`, a 0700 socket directory, and socket mode
0600. Poll `ctr --address "$socket" version` until the server answers before
setting the socket mode and starting the executor.
Enable CPU, memory, and PID in the cgroup v2 subtree and use an empty child
cgroup outside the daemon, supervisor, and containerd. Follow the runbook
for forwarding, reverse-path filtering, and the optional bridge netfilter
sysctl in the executor's network namespace. Reserve a project range that
doesn't overlap guest prefixes or existing non-default routes.

### Add c3 as a second container host

c3 joined as a root member with the container role, so it needs no new
enrolment. Repeat c2's host setup in c3: the private containerd unit, the
bounded image cache filesystem, the executor cgroup and the forwarding
sysctls. Copy c2's executor configuration and give c3 its own project
range, for example `10.82.0.0/24`; the pinned tool digests must match.
Stop c3's member unit and start it again with the same arguments and
`CANAVERAL_HOST_EXECUTOR_QUEUE` set, wait for the gate and both direct
paths, then start the host executor unit. Last, give c3 the dedicated
tenancy and permanent budget with `node update` from the operator session.

### Make c1, the first control node, a container host

From `e48b202e`, follow the pinned source's "Use the first control node as
the container host" steps in `src/core/compute/backends/container/guide.md`. In this cluster
they map to these actions:

1. Keep c1's root-owned state directory and its API, TLS and replication
   arguments. Check that the `--enrolment-bind` address is bound on c1's
   `eth0`. In these guests it is a DHCP address, so it must not change
   while c1 is the control node.
2. The mesh worker for c1's node ID is already running from the mesh
   qualification; leave it running. Create the private queue directory
   with mode 0700. Stop the control unit, then start `serve` again with the
   same arguments plus `--control true --host true`, keeping
   `--ordinary-renewal true`, and with `CANAVERAL_HOST_EXECUTOR_QUEUE` set
   to the queue. Wait for `node-enrolment.json` in the state directory, then
   for an open gate with both direct paths in `status --local`.
3. From the operator session, run `node update` on c1 with roles
   `{"control":true,"host":["container"]}`, the dedicated tenancy and the
   permanent budget. c1 was formed with `{"control":true,"host":["vm"]}`
   and shared tenancy. Repeat c3's host setup in c1: containerd, the
   bounded cache, the executor cgroup and the sysctls. Give c1 its own
   project range, for example `10.83.0.0/24`. Pin c1's own tool digests: its
   `nft` package was a different build from c2's, so a copied configuration
   names the wrong digest. Start the host executor unit with the same
   state directory and queue.

Check c1's own mesh admission from the mesh worker's status file, as root:
`runtime/mesh-status.json` field `kernelDeadline` holds the boot ID and the
CLOCK_BOOTTIME deadline. Control admits c1's own poll only when the
remaining time is between 10 and 20 seconds. The daemon logs at INFO, and
poll failures are DEBUG, so a refused self-poll doesn't show in the
journal.

## Submit the digest-pinned service

In the c1 guest, create the organisation with `org create --self-owner`
and the project with `project --organisation ID create`. Keep the output
of `key --organisation ID --project ID create` private in the guest.
Check the project's `ephemeral-policy` for the registry source. The operator
session can change that policy. Verify that every host needed for the pull
receives the Docker Hub `/v2/` authentication challenge over HTTPS with
system trust.

Create a mode-0600 catalogue owned by the control user. Use a fresh image
UUID in both the project-bound catalogue and the service spec. The
verified Docker Hub index selects the ARM64 manifest listed above.

```sh
reference=registry-1.docker.io/nginxinc/nginx-unprivileged@sha256:f5116ed4606f3eb015dd4a8e28cb9b351476dc0ad4bc6e9f93b19cec130cdf03
jq -n --arg org "$ORG" --arg project "$PROJECT" --arg image "$SERVER_IMAGE" \
  --arg ref "$reference" \
  '[{project:{organisationId:$org,projectId:$project},imageId:$image,reference:$ref}]' \
  >hello-imports.json
```

Keep the existing control state and listeners when starting control with
`--registry-imports PATH`. Use `--ordinary-renewal true` only with a
supporting ref and the sole replicated control voter. At `ca7774b2`
ordinary renewal is disabled in production.

Follow the pinned runbook for the ARM64, one-replica service spec. For
nginx, use its default entrypoint and the named TCP port `http` at 8080.
Submit it with `permanent --organisation ID --project ID service create`
and inspect it with `service show` under the same prefix. The corresponding
API creates the resource with PUT and updates it with PATCH using the
current version. HTTP 201 establishes desired state. Record placement,
the serving host's pull and task, and the committed Ready observation
before checking the service address.

History, not an expectation: on `723d67db`, c1 reopened the existing store
with ordinary renewal, and c2 accepted the service placement and verified
the registry pull. That build's supervisor then logged
`host_executor_image_process_unsupported` because the pinned nginx
configuration sets `ArgsEscaped: true`, and the control API reported
`remote_executor_refused`. Current builds ignore `ArgsEscaped`, which has
no Linux effect (see
[registry resolution and pull](../../src/core/compute/backends/container/guide.md#registry-resolution-and-pull)),
and later runs in the [results log](cluster-results.md) record Ready nginx
replicas. Do not expect this digest to reproduce that refusal.

Require the HTTP client to run as a separate Canaveral workload in the
same project on c2 with no workload egress. Use the pinned runbook's
project DNS name and require exactly 200 from the client. A serving-host
fetch is diagnostic evidence. The runbook's sample client checks the
sample server's exact response and needs its own published image, with
the service DNS name in its entrypoint.

## Check project DNS from inside the project network

Before creating the client, probe the server from its own task network
namespace. The containerd namespace is `org-` followed by the
organisation UUID without hyphens. The probe asks the task's project
resolver for `svc-<server UUID>.cnv` on a fixed schedule and then
fetches the task address directly. It prints the answered count and the
longest unanswered run. It exits 0 only when every query returns the
task address and HTTP returns 200. A query from the guest's root
namespace times out by design.

```sh
tools/lab/project-probe.sh cvl-lab-c2 "org-${ORG//-/}" "$SERVER" 100 1
```

Both this probe and the [service probe](service-probe.md) talk to
`/var/lib/canaveral-host/run/containerd.sock` with
`/opt/canaveral-container-runtime/bin/ctr` by default. The private containerd
from [Start the direct runtime](#start-the-direct-runtime-and-verify-the-image)
has a different socket and does not hold the executor's tasks. If your
executor's `containerdSocket` differs, set
`CANAVERAL_LAB_CONTAINERD_SOCKET` (and `CANAVERAL_LAB_CTR`) for this probe,
or pass `--socket` (and `--ctr`) to the service probe.

This probe expects one address, that of a task on the same guest. With
replicas on two hosts, use the service probe instead.

Run at least 90 one-second queries. One answer is not enough. INTERVAL
takes fractions down to 0.1 seconds, and several probes may run at once,
one per service name; each accepts only the address of a task listening
on 8080. If the probe fails, keep its per-query lines. Also sample the service's
observed sequence and the c2 queue files `<permit>-probe-acks.json` and
`<permit>-probes.json` every half second. On an enrolled host, a valid
service or replica name with no ready endpoint answers `SERVFAIL`, whether
no replica is Ready or the supervisor's evidence has expired. `NXDOMAIN` is
for a name that can never exist, such as `svc-<ID>-01.cnv`; see
[client resolution](../../src/core/networking/workloads/guide.md#client-resolution).
Older entries in the [results log](cluster-results.md) record `NXDOMAIN` for
a `not_ready` service. That is what those builds did, not what to expect now.

## Create the client under capture

Start the capture first, then create the client in a second terminal.
The capture covers UDP/53 within the project subnet and TCP to the
server's project address on port 8080. It listens on every interface:
frames between two workloads pass from port to port and never reach the
bridge device, so a capture on the bridge alone sees DNS but no TCP. It
stops after the given number of seconds or 64 packets. It never
overwrites earlier evidence.

```sh
tools/lab/capture-http.sh cvl-lab-c2 "$EVIDENCE/client" "$SERVER_ADDRESS" 150
```

Create the client with `service create` from the operator session on c1.
Record `service show` every two seconds. Keep `state`, `observed[].exits`,
`observed[].restarts` and the conditions. On c1, find
`committed remote container exit` in the control journal; it gives the
client's exit status. Control prunes the host's queue files for the
permit after the terminal report. Read the c2 executor journal for the
permit's warnings while they last.

If the client exits nonzero, repeat its command in a labelled containerd
namespace `diag` on c2. Use the same image digest and UID 65534. Share
the server task's network namespace with `--with-ns network:/proc/PID/ns/net`.
Bind a copy of the task's `/etc/resolv.conf`; runc refuses a
`/proc/PID/root` source. Capture stdout and stderr. Then remove the
images, content, snapshots and namespace. A function cannot run through
`xargs`, so call `ctr` by its path in cleanup loops.

## Restart, delete and recreate

Restart c2's daemon unit alone and then the supervisor unit alone. Probe
after each restart. The daemon restart reopens the mesh gate. The direct
paths verify again, and the task keeps running. The supervisor restart
contains the running replica. Control records it as stopped with
`absence_confirmed` and places a new permit.

Before deleting, record on c2 the tasks, `ip netns`, the queue's `netns`
files, the project bridge and veths, `nft list tables` and the UDP/53
listener. Delete the client and then the server with `service delete` and
the current version. Poll until the service returns 404. Record the same
inventory again, then recreate the server and probe it.

## Check replica spreading

With c2 and c3 both container hosts, create a copy of the server spec
under another name with two replicas. Map each replica's permit to its
host by the `<permit>-intent.json` file in that host's executor queue.
Expect one replica per host. Scale to three replicas (two plus one), then
to two, then to one, then back to two. The new replica must land on the
host left without one. After each step, resolve the service name from a
task on each host and fetch every answer. With current evidence and the
project routes installed, each host should see its local replicas first,
followed by eligible remote replicas. Delete the service after probing.

Before deletion, probe a two-replica service from a task on
either host with the read-only [service probe](service-probe.md). It
checks both names, both replica names and both zones, the local-first
order, TTL 0, the NXDOMAIN, SERVFAIL and empty AAAA cases and HTTP to both
replicas, once or through an interruption.

## Check placement status

From 1b42a89b, `service show` reports each replica's placement under
`replicaSteps[].remotePlacement`: `state` is `pending`, `placed` or
`blocked`, `nodeId` names the host of a placed replica, and `reason`
explains a blocked one. Compare `nodeId` with the host whose executor
queue holds the permit's `<permit>-intent.json`.

Create a copy of the server spec whose container asks for more CPU than
any host's permanent budget, for example 2000 millicores against 1000.
Expect `state: blocked` and a `placement_blocked` condition with reason
`insufficient_budget`. Edit the service back to 100 millicores; the
condition must clear and the replica must become Ready. Delete the
service.

Draining or fencing a host needs a membership change, which this recipe
avoids, so only the budget case is checked.

Then create a two-replica service, one replica per host, and restart
c3's supervisor unit alone. The c3 replica must stop, and a new permit
must reach Ready on c3. Control must commit no exit for the old permit.
`observed` must show `exits: 0` for both replicas, and the private
containerd on c3 must list only the new task.

## Check the first node as a host

With c1 a container host, create a three-replica copy of the server spec.
Expect one replica per host and `replicaSteps` naming c1, c2 and c3, and a
task on each host that resolves its own replica and answers HTTP 200.

Run three checks while it runs, recording each host's queue, containerd
tasks with PIDs and the workload cgroups with process count and `frozen`.

- Restart c1's control unit (`serve` with control and host). c1's task must
  keep its PID and permit and stay Ready.
- Restart c1's supervisor unit alone. Its cgroup must be frozen and empty
  and a new permit must reach Ready on c1, with no exit committed.
- Stop c1's control unit and leave it stopped. Each queued
  `<permit>-execution.json` holds `armed_deadline.due` in CLOCK_BOOTTIME
  nanoseconds. Convert it to wall time and sample each host's cgroups every
  250 ms in a transient guest unit. Every workload must be frozen and empty
  at its last armed deadline, about 88 seconds after the last renewal.
  Start the control unit again with the same arguments and environment.
  The gate must reopen and every replica must come back.

## Diagnostic logging for service names

The daemon logs at INFO, so a held placement report or withdrawn endpoint
evidence leaves no line. For a service-names outage rehearsal, switch on
the daemon's [diagnostic log](../../src/apps/daemon/README.md#diagnostic-logging)
on a disposable guest only. It adds DEBUG lines from the placement,
endpoint, probe and worker modules and nothing else; Raft stays at WARN.
It needs the daemon at or after the commit that added
`CANAVERAL_CORE_DIAGNOSTIC_LOG`; an older daemon ignores the variable.

The switch is an environment variable each process reads at start. The host
executor is a separate process from the daemon, and the endpoint, probe and
worker lines come from it, so set the variable on both units. Do it before
you submit workloads: restarting the executor later replaces running
replicas, and restarting the daemon reopens the mesh gate and verifies the
direct paths again (see
[restart, delete and recreate](#restart-delete-and-recreate)). Wait for the
gate and both names, and only then cut. Turn it on for the host whose names
you are cutting, for example c3; add c2 when you also need the remote side.

For an installer-owned unit, put the setting in a runtime drop-in. It
lives under `/run`, so a reboot removes it, and nothing in the state
directory, configuration file or installer stamp changes. Run the blocks in
this section once with each unit on the host:
`canaveral-core.service`, then `canaveral-host-executor.service`.

```bash
SLOT=cvl-lab-c3
UNIT=canaveral-core.service
tools/lab/lab run "$SLOT" --root -- bash -c '
  set -eu
  dir=/run/systemd/system/$1.d
  mkdir -p "$dir"
  printf "[Service]\nEnvironment=CANAVERAL_CORE_DIAGNOSTIC_LOG=service-names\n" \
    > "$dir/90-diagnostic-log.conf"
  systemctl daemon-reload
  systemctl restart "$1"' bash "$UNIT"
```

For a transient unit started with `systemd-run`, such as
`canaveral-names-serve.service` and `canaveral-host-executor.service` in
[container names across hosts](#container-names-across-hosts), add
`--setenv=CANAVERAL_CORE_DIAGNOSTIC_LOG=service-names` to the command that
starts each one, keeping its other arguments and environment. Set `UNIT` to
that unit in the checks below.

Check that it took effect. The first command must show the variable. The
second reads only the current run of the unit; expect one
`daemon_diagnostic_log_enabled` line and, once a service is placed, DEBUG
lines whose targets all start with `canaverald::node_enrolment::placement`
(the daemon) or
`canaverald::node_enrolment::executor::{endpoints,probes,worker}` (the
executor):

```bash
tools/lab/lab run "$SLOT" --root -- systemctl show -p Environment "$UNIT"
tools/lab/lab run "$SLOT" --root -- bash -c '
  run=$(systemctl show -p InvocationID --value "$1")
  journalctl -o cat "_SYSTEMD_INVOCATION_ID=$run" > "/root/diagnostic-log.$1.json"
  grep -c daemon_diagnostic_log_enabled "/root/diagnostic-log.$1.json"
  grep "\"level\":\"DEBUG\"" "/root/diagnostic-log.$1.json" |
    grep -o "\"target\":\"[^\"]*\"" | sort | uniq -c
  grep -c "\"target\":\"openraft" "/root/diagnostic-log.$1.json" || true' bash "$UNIT"
```

The last count only includes Raft warnings and errors. A
`daemon_diagnostic_log_unrecognised` warning means the value was not
`service-names` and the process kept the production filter. DEBUG lines add
journal volume; check `journalctl --disk-usage` during a long session (see
[guest journal size](cluster-results.md#guest-journal-size)).

Copy the DEBUG lines you need out of `/root/diagnostic-log.*.json` before
restoring; the restore check below removes them. They carry permit,
container and sequence numbers, clocks, deadlines and error codes, and no
request header or body, token, key or container output, but treat them as
private lab evidence all the same.

Restore normal logging after the rehearsal, and before any `lab deploy` or
`lab reset`. For an installer-owned unit, remove the drop-in and restart:

```bash
tools/lab/lab run "$SLOT" --root -- bash -c '
  set -eu
  rm -f "/run/systemd/system/$1.d/90-diagnostic-log.conf"
  if [ -d "/run/systemd/system/$1.d" ]; then
    rmdir --ignore-fail-on-non-empty "/run/systemd/system/$1.d"
  fi
  systemctl daemon-reload
  systemctl restart "$1"' bash "$UNIT"
```

For a transient unit, stop it and start it again with the same arguments and
environment, without the `--setenv` for the diagnostic log.

Then verify each unit. `Environment` must no longer name the variable, and
the current run must have no enabled line and no DEBUG line. `grep -c` exits
1 when it counts zero, so the check captures each count before testing it:

```bash
tools/lab/lab run "$SLOT" --root -- bash -c '
  set -eu
  systemctl is-active --quiet "$1"
  environment=$(systemctl show -p Environment --value "$1")
  case $environment in *CANAVERAL_CORE_DIAGNOSTIC_LOG*) exit 1 ;; esac
  run=$(systemctl show -p InvocationID --value "$1")
  test -n "$run"
  log=/root/normal-log.$1.json
  journalctl -o cat "_SYSTEMD_INVOCATION_ID=$run" > "$log"
  test -s "$log"
  enabled=$(grep -c daemon_diagnostic_log_enabled "$log" || true)
  debug=$(grep -c "\"level\":\"DEBUG\"" "$log" || true)
  printf "enabled %s debug %s\n" "$enabled" "$debug"
  test "$enabled" = 0
  test "$debug" = 0
  rm -f "/root/diagnostic-log.$1.json" "$log"' bash "$UNIT"
```

It prints `enabled 0 debug 0` and exits 0. Any other result leaves the logs
in place.

## Recorded results

Earlier runs of this recipe, with the ref each ran on, are in the
[results log](cluster-results.md).
