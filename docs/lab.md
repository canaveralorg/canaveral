# Linux rehearsal lab

Use the lab to run privileged Linux tests on an Apple silicon Mac. Each
result is a **single-machine rehearsal**, except that phase 1 items 1, 2
and 4 to 10 may be shown here with Linux guests (D106, see
[what phase 1 must prove](architecture.md#what-phase-1-must-prove)). Clean
VMs also qualify for the phase 0 [Linux x86-64 and arm64](#phase-0-linux-installer-trial)
and [macOS](#phase-0-macos-installer-trial) installer trials (D108 and D107).
The remaining phase 1 items and Mac-host workload runs still require real machines. Phase 2
requires leasing each environment kind on real hardware.

For the separate [Jellyfin and volume trials](../tools/lab/storage.md),
use a private Linux container guest or three dedicated storage guests.
The storage trials use throwaway disks and a private link on one Mac.
They leave physical failure testing and production dispatch open.

## Harness invariants

`tools/lab/lab` holds these invariants. The `core/lab-linux` and
`core/lab-macos` jobs test each one with a stubbed `limactl` that records
its arguments and reports a configurable effective configuration. They
prove the harness's checks and the commands it sends, not Lima's or a
guest's behaviour.

1. **Host isolation.** A guest never gets a writable host mount. It gets
   only what [`ubuntu.yaml`](../tools/lab/ubuntu.yaml) defines: no
   mounts, one port forward rule that ignores every guest port, and the
   Lima `user-v2` network. See [what is enforced](#what-is-enforced).
2. **Ownership.** The harness stops, deletes or changes only instances it
   created. `create` runs under the lab's lifecycle lock and writes a random
   token into the new instance's own `lima.yaml` (its `message` field).
   The harness stamps the instance as its own only after its
   `limactl create` succeeded and the new `lima.yaml` carries that token.
   Every command that touches an instance checks that the stamp and
   `lima.yaml` carry the same token.
3. **Capacity and recovery.** Booting requires free memory and disk
   headroom, as described below, and a failed or interrupted boot stops the
   guest the harness started and records a [recovery state](#recovery-states).
4. **Prerequisites fail before side effects.** `networks-native`,
   `mesh-native` and `executor-native` resolve the ref and check that it
   contains every file their suite needs before syncing anything into the
   guest. The error names each missing file. `container-runtime` checks for
   the synced runtime pins in the guest before downloading anything.
5. **Coverage evidence.** Each platform job maps its own test names, so a
   test that runs only on macOS cannot be satisfied by the Linux job. The
   native-suite coverage IDs name the stubbed dispatch they test.

### What is enforced

The harness uses only a lab-owned Lima home. It creates the home with
mode 0700 and a `.canaveral-lab-home` marker. Phase 1 can also initialise
an empty 0700 directory that you own. The harness refuses a home that:

- has no marker after initialisation;
- is a symlink, is owned by another user or is writable by group or others;
- lies below a directory, from `/` down to its parent, that is not a real
  directory owned by root or you, or that is writable by group or others
  without the sticky bit;
- has a `_config` directory that is not private, or that holds anything
  other than Lima's generated `user` and `user.pub` and the harness's
  pinned `networks.yaml`;
- has a pending journal (`.canaveral-lab-pending`) that is not a private
  directory;
- holds a guest, an operation lock or a pending create named with the
  previous `cnv-lab-` prefix (D125). The harness also refuses a
  `cnv-lab-` name and a receipt or topology with a `cnv-lab-` name in any
  value, such as `UUID=cnv-lab-h1` or `lima-cnv-lab-c1`. It never adopts,
  renames, lists or skips them and changes nothing; finish and clean them
  up with the older checkout that created them, and use a separate empty
  home for `cvl-lab-` guests. The lifecycle lock (`.canaveral-lab-lock`),
  the probe reservation (`.canaveral-lab-active-probe`), the partition
  guard (`.canaveral-lab-partitions`) and group cut reservations, whose
  pair list drops the guest prefix, name no guest and have the same names
  in older checkouts. They still exclude each other's operations but do
  not show which checkout took them. This checkout labels its cuts `cvl`,
  and `fault-heal` signals no cut without that label.

The harness resolves the home's parent once, following symlinks such as
macOS's `/tmp` and `/var`, checks every directory on the physical path
and passes only that path to Lima. The default `~/.lima-cvl` and
homes below `/tmp` or `$TMPDIR` pass these checks.
They use POSIX ownership and mode bits; access control lists are not read.

The trust boundary is your account. The checks stop another local account
from replacing the home or an ancestor before Lima reads it when filesystem
ACLs grant no additional access. The harness checks POSIX ownership and
permissions. Processes running as your account are trusted.

Lima chooses what backs an instance's `lima: user-v2` network from
`_config/networks.yaml`. In Lima v2.3.0 (`pkg/networks`) a network whose mode
is `user-v2` runs gvisor-tap-vsock as you, without sudo; any other mode
starts the privileged `socket_vmnet` helper and can attach the guest to a
host network. Before Lima runs, the harness writes
[`networks.yaml`](../tools/lab/networks.yaml), which defines only
`user-v2` in that mode on 192.168.104.0/24, and refuses a home whose copy
differs by any byte or is not a private, caller-owned regular file with a
single link. To adopt a home with Lima's generated copy, remove
`_config/networks.yaml` and let the harness write its own.

Lima 2.3 merges `_config/default.yaml` and `_config/override.yaml` into
every instance whenever it loads one, and embeds `_config/base.yaml` into a
new instance, so any of them refuses the home. The harness also removes
every `LIMA_*` and `LIMACTL_*` variable except `LIMA_HOME` before running
`limactl`.

Before every boot, after `create` and on each `start`, the harness reads the
effective configuration with `limactl list --json` and refuses to boot when
any of these differs from the allowed set:

| Setting | Allowed value |
| --- | --- |
| `mounts`, `copyToHost`, `additionalDisks`, `blockDevices`, `provision`, `caCerts.files`, `caCerts.certs` | Empty |
| `base` | Absent |
| `portForwards` | Exactly one rule: guest IP `0.0.0.0` with `guestIPMustBeZero: false`, guest ports 1 to 65535, protocol `any`, `ignore: true`, and no reverse, static or socket forwarding |
| `networks` | Exactly one, `lima: user-v2`, with no socket and no `vzNAT` |
| `ssh.forwardAgent`, `ssh.forwardX11`, `ssh.forwardX11Trusted`, `ssh.loadDotSSHPubKeys` | `false` |
| `rosetta.enabled`, `vmOpts.vz.rosetta.enabled`, `audio.microphone` | Not enabled |
| `video.display` and `audio.device` | `none`, and empty or `none` |
| `propagateProxyEnv` | `false` |
| `vmType` | `vz` |
| `images` | Only the pinned Ubuntu image and digest |
| CPUs, memory, disk and `nestedVirtualization` | The values of the profile and `--no-nested` choice used at creation |

A refused instance stays unbooted in the `config-refused` state. The check
does not cover settings that grant no access to the host, such as `env`,
`dns`, `timezone` and the host resolver. Lima's own SSH forward listens
only on Mac loopback. A guest booted outside the harness is not checked.

## Start a guest

Use Lima 2.3 or later, Git and `jq`. Nested KVM requires an M3 or later with macOS 15
or later. On a Mac without nested virtualisation, pass `--no-nested` to
`create` for installer and mesh rehearsals. Verify that the guest can
open `/dev/kvm` before running a KVM test.

| Command | Effect |
| --- | --- |
| `tools/lab/lab create cvl-lab-a` | Create, boot and provision a new guest. |
| `tools/lab/lab sync cvl-lab-a /path/to/worktree` | Copy tracked files and unignored edits from the worktree. |
| `tools/lab/lab sync cvl-lab-a /path/to/worktree COMMIT` | Copy the committed tree at a ref or SHA. |
| `tools/lab/lab run cvl-lab-a -- cargo test --locked -p canaverald` | Run in the guest source directory as the Lima user. |
| `tools/lab/lab run cvl-lab-a --root -- sh -ec 'test -c /dev/kvm; exec 3<>/dev/kvm'` | Verify root can open nested KVM inside the guest. |
| `tools/lab/lab stop cvl-lab-a` | Shut down the guest and retain its disk. |
| `tools/lab/lab start cvl-lab-a` | Boot the retained guest and retry provisioning if it did not finish. |
| `tools/lab/lab destroy cvl-lab-a` | Delete a stopped guest and its disk. |
| `tools/lab/lab list` | Show lab guests, their recovery states and unfinished creates. |
| `tools/lab/lab clean cvl-lab-a` | Remove an unfinished create, or a stopped guest that never became ready. |
| `tools/lab/lab --help` | Show syntax and valid names. |

The template pins Ubuntu 24.04 Server ARM64 release `20261017` at
`sha256:50e24e1fb79e89116e939d90aa7738f7af48c442fa1bc2510131e0b39c50348e`.
Lima verifies the image before boot. Node 24.11.0 matches CI and is
verified against the distribution checksums. Cargo uses the copied tree's
`rust-toolchain.toml`, including its component list. Provisioning installs
the Linux mesh CI tools (`iproute2`, `tcpdump`, `wireguard-tools` and
`xxd`) and their runtime prerequisites, `nftables` for scripted partitions,
build tools, QEMU for ARM64 and tools for preparing a small native boot
fixture. APT resolves package updates
through Ubuntu's signed repositories, so record the actual package and
kernel versions with each trial.

The lab uses its own Lima home at `~/.lima-cvl`. Override it with
an absolute `CANAVERAL_LAB_HOME` naming a directory that does not exist
yet in an existing parent; the harness creates it. Keep that path short
for macOS's Unix socket limit. Instance names begin with `cvl-lab-`. Guests
from before D125 used `cnv-lab-` and the default home `~/.lima-canaveral`,
which this checkout leaves alone; keep them in their own home and manage
them with the checkout that created them.
Lima caches the downloaded image in its usual download cache. Each guest
has 4 vCPUs, 6 GiB of RAM and a 30 GiB sparse disk.

### Capacity

`create` and `start` refuse to boot unless all of these hold:

- Free memory, from `memory_pressure` and `hw.memsize`, is at least 8 GiB
  for the host plus the memory of each guest about to boot: this guest in
  the default profile, the remaining slots in the cluster and phase1 profiles.
- The one-minute load average is below 12.
- Free space on the Lima volume covers the maximum disk size of every
  instance in the lab home, as Lima reports it, plus the requested disk,
  less the space those disks already occupy, plus a 50 GiB margin. A first
  default guest needs 80 GiB free. An instance whose disk size cannot be
  read refuses the boot.
- At most two guests are active in the default profile. The cluster
  profile allows three, all created with that profile in a dedicated home,
  and leaves four logical CPUs for the host after every active VM.

### Phase 1 nested KVM profile

Opt in with `CANAVERAL_LAB_PROFILE=phase1` and a short, absolute
`CANAVERAL_LAB_HOME`. The harness creates a private home dedicated to
this profile or initialises an empty directory you own with mode 0700.
Use the same values for
`start`, `stop`, `list`, `clean` and `destroy`. The phase1 home
cannot be used with the default or cluster profile, and phase1 cannot
use their homes. Every slot requires nested virtualisation.

| Slots | Intended role | vCPUs each | RAM each | Sparse disk each |
| --- | --- | --- | --- | --- |
| `cvl-lab-c1` through `cvl-lab-c4` | Control voter | 1 | 2 GiB | 16 GiB |
| `cvl-lab-h1`, `cvl-lab-h2` | Host only | 2 | 4 GiB | 16 GiB |

The [six-guest rehearsal](../tools/lab/cluster-results.md#fault-and-placement-rehearsal-at-18541b1b)
used these shapes. Sustained capacity remains unmeasured. Provisioning
installs QEMU, the distribution's Node package and network tools. Use
prebuilt Linux ARM64 binaries and keep
builds outside these guests. Role metadata identifies each slot for the
harness. Runtime setup must enrol each guest in its intended role.

Before creating or starting a guest, the harness budgets for all six
slots even when the rehearsal uses five. On an otherwise idle Mac with a
fresh Lima home, the minimum is 12 logical CPUs, 24 GiB of free memory,
146 GiB free on the Lima volume and one-minute load below 12. The CPU
check counts active Lima guests across homes and leaves four logical CPUs
free. The memory check adds stopped and uncreated slots to the 8 GiB
host reserve. The disk check credits allocated blocks of existing slot
disks against their maxima and leaves a 50 GiB margin. Missing,
inconsistent or unreadable inventory refuses the boot. These are checks
at create or start time, so avoid starting other VMs during setup.

See the [phase 1 setup](../tools/lab/cluster.md#phase-1-capacity-preflight)
for commands and the limits of the rehearsal evidence. Use
[`lab stage`](../tools/lab/cluster.md#stage-the-phase-1-runtime) to deliver
the same pinned Linux ARM64 runtime to every slot without a native build
in a guest. It verifies the daemon, CLI, QEMU helper and native boot
test. [`lab deploy`](../tools/lab/cluster.md#deploy-the-six-guest-cluster)
rechecks the staged files, forms the managed four-voter cluster with
two VM hosts, and records the live quorum, mesh and five overlay pings
per guest. To verify a leader restart, save the deploy receipt, restart
the leader's `canaveral-core.service`, then rerun `lab deploy` with
`--after RECEIPT`. The new receipt records the higher term and whether
the leader changed.

For protected VM placement, add `--vm-media=DESCRIPTOR.json` to deploy a
supervised build. The descriptor contains `project` with `organisationId`
and `projectId`, an `image` UUID, a raw ARM64 `kernel` path and static ARM64
`busybox` path, and their `kernel_sha256` and `busybox_sha256` digests.
Deploy verifies the inputs, creates the boot initramfs and provisions the
same image on both VM hosts. Each host reports its own supervisor placement
status in the deployment receipt. Then
[`lab workload`](../tools/lab/cluster.md#declare-the-lab-vm) declares the
protected Linux VM in that project and image through the operator session
on c1, and `lab workload-status` reads it back.

### Phase 1 mesh worker lifetime

The managed guest's core unit owns the directory containing
`/run/canaveral-core/mesh.sock`. A core crash removes that directory.
The mesh worker must exit too, even if it still has a listening socket
open. New deployments bind the worker to the core unit with `BindsTo`
and order it after the core. `PartOf` propagates explicit restarts.
When the core starts again it brings up a new worker that creates a
reachable socket. Check the socket and the verified peer paths after a
crash. An active worker alone does not establish connectivity.

Existing managed guests get the updated unit on reset and redeployment.

### Phase 1 mesh routes and networkd

A `systemd-networkd` restart, for example by unattended upgrades, can drop the
DHCP address of `eth0` and with it the mesh peer /32 routes. Provisioning a
new phase 1 guest adds two static settings, and upgrades stay enabled. The
earlier `ManageForeignRoutes=no` setting did not protect the routes: restarts
after the first one removed the address and every peer route. The settings are:

- `/etc/systemd/networkd.conf.d/canaveral-mesh.conf`:
  `ManageForeignRoutes=yes` (the default) and
  `ManageForeignRoutingPolicyRules=no`
- `/etc/systemd/network/10-netplan-eth0.network.d/keep-dhcp.conf`:
  `KeepConfiguration=dhcp`

It refuses when `eth0` does not use
`/run/systemd/network/10-netplan-eth0.network`, or when either path holds
anything else, including the earlier `ManageForeignRoutes=no` file. Reset and
recreate such a guest.

On a guest with both settings, the mesh worker writes one route per mesh peer,
after it has prepared the mesh, to
`/run/systemd/network/10-netplan-eth0.network.d/90-cvl-peer-routes.conf`.
It checks the mesh ownership marker against the deployed topology, verifies
that the same netplan file still manages `eth0` and checks that every next
hop is directly reachable on it. It never replaces a file that differs.
A boot clears the file and
the next mesh worker start writes it again. Other guests, and deployments made
before this change, get no such file until they are reset and deployed again.

Neither provisioning nor deployment reloads or restarts networking, so the
files apply when `networkd` next starts. A `networkd` that was already
running when the static settings were written keeps its old ones for that
first restart. To apply them while nothing runs in the guest, run `lab stop`
and then `lab start` on each new guest before its first deployment. Do not
reboot a deployed guest for this: a new boot no longer matches the deployment
receipt. Check every mesh path after package updates, before starting a trial.

`lab reset` refuses a route file it did not write. Teardown accepts a
missing route when the ownership marker and links still match. It checks
every remaining route before removing any. After teardown, reset removes
the owned file and runs `networkctl reload` if `networkd` still has it
loaded. Reset can repeat that check after an interrupted reload.

#### Restore routes on a deployed guest

Guests provisioned without these settings still lack them after a
restart. If a guest rebooted, rebuild the deployment before running a new
trial. When a deployed guest on its original boot has lost its peer routes,
restore them with the provisioner that the deployment installed. Start from
the pinned receipt of the current deployment and use its
`CANAVERAL_LAB_HOME` and `CANAVERAL_LAB_PROFILE=phase1`. The commands stop
unless the guest's boot, build pin and
`/opt/canaveral-lab-managed/mesh.json` match that receipt and the mesh
ownership marker still exists. `prepare` then adds only the owned routes whose
exact /32 is absent. Do not add or replace routes by hand.

```sh
receipt=deploy.json
guest=cvl-lab-c1
pin=$(jq -er 'select(.status=="deployed") | .build_sha256' "$receipt")
boot=$(jq -er --arg guest "$guest" '.guests[] | select(.guest==$guest) | .boot_id' "$receipt")
expected=$(jq -ecS --arg guest "$guest" '
  . as $deploy | .guests[] | select(.guest == $guest) as $own |
  {installation: $deploy.installation_id, node: $own.node_id, endpoint: $own.mesh.endpoint,
   peers: ([$deploy.guests[] | select(.guest != $guest) |
     "\(.mesh.endpoint)=\(.management_ipv4)"] | sort)}' "$receipt")
restore() {
  tools/lab/lab run "$guest" --root -- bash -euc '
    base=/opt/canaveral-lab-managed
    test "$(cat /proc/sys/kernel/random/boot_id)" = "$4"
    test "$(jq -er .build_sha256 "$base/owner")" = "$2"
    test "$(jq -ecS ".peers |= sort" "$base/mesh.json")" = "$1"
    test -f /run/canaveral-mesh/cvl-mesh
    args=(--namespace cvl-mesh --host-link cvl-mesh-host --gateway 169.254.241.1)
    for field in installation node endpoint; do
      value=$(jq -er ".$field" "$base/mesh.json")
      args+=("--$field" "$value")
    done
    peers=$(jq -er ".peers[]" "$base/mesh.json")
    while IFS= read -r peer; do args+=(--peer "$peer"); done <<<"$peers"
    bash "$base/provision-linux.sh" prepare "$3" "${args[@]}"
  ' bash "$expected" "$pin" "$1" "$boot"
}
restore --dry-run
```

The dry run prints the routes it would add. Review them and the guest's
forwarding policy, then apply them and check the result:

```sh
restore --acknowledge-host-forwarding
tools/lab/lab run "$guest" --root -- ip -4 route show proto 99
```

Repeat for each guest in the receipt. On a guest without the settings above,
the routes can disappear again at the next `networkd` restart.

### Proof 4

Deploy with ordinary renewal and protected host failover enabled. Restart
the current leader and verify the new term with `lab deploy --after RECEIPT`.
Start the protected stateless VM using the pinned project and image. Once it
has renewed, use the replica-zero reservation UUID (`workloadId`) from the
heartbeat receipt. Verify the sender and execution against the source
supervisor. The VM's resource UUID (`vmId`) identifies the API object and
cannot select these receipts. The [lab helper](../tools/lab/phase1-workload-id.mjs)
derives the reservation from the organisation, project and VM resource UUIDs.

```sh
tools/lab/lab proof4 cvl-lab-h1 DEPLOY_RECEIPT WORKLOAD_ID EVIDENCE_DIR
```

By design the selected host's control and renewal traffic is constrained
to the current leader before the Raft cut. The runner then isolates that
leader from the other three voters on Raft TCP. The host can still send
heartbeats to the old leader while the remaining voters elect a successor.
The mesh and management links stay up during the test.

The `linux-arm64-vm` evidence includes guest boot IDs, clock calibration
brackets, UTC fault timestamps, the successor observation interval and the
old leader's heartbeat receipts. For manual journal inspection, extract
the daemon receipt with `jq '.fields.receipt | fromjson'`. A pass requires
receipts strictly after the successor observation, definite refusals during
the cut, and a physically empty execution scope on the same host boot no
later than the deadline of the last valid grant. Overlapping intervals are
inconclusive. The runner records failure before returning and removes its
fault tables. A guest timer also expires each fault if management is lost.

Use [`lab reset --confirm`](../tools/lab/cluster.md#reset-the-managed-deployment)
to purge the managed cluster on all six running slots under the lifecycle
lock. Save its JSON receipt. The guests, OS disks and staged builds stay
in place.

With separate operator approval,
[`lab boot-probe`](../tools/lab/cluster.md#probe-the-stateless-vm-on-both-hosts)
boots the same stateless VM on each workload host and checks the serial
marker, pause, resume and stop. The probe leaves the control slots alone.

On a revision that also includes the separate-process supervisor test,
build with `--supervised` and stage the resulting five-file runtime.
With approval for the native rehearsal, run
[`lab renewal-probe`](../tools/lab/cluster.md#check-renewal-and-watchdog-expiry-on-both-hosts)
on each host. Each run uses its own single-voter fixture.

With the supervised move test in the same build,
[`lab move-probe`](../tools/lab/cluster.md#move-the-stateless-vm-between-workers)
coordinates a planned restart from h1 to h2. One control guest runs all
four SQLite voters. The probe maps the source stop and destination startup
evidence onto the Mac's monotonic timeline and requires a positive gap
after clock uncertainty. The [move recipe](../tools/lab/cluster.md#move-the-stateless-vm-between-workers)
describes the clock bounds and inconclusive runs. Independent voter guests
and host-loss failover still require separate runs.

### Lab maintenance probe

On a supervised build that contains the selected ignored test,
`lab maintenance-probe` runs it on an owned host slot in the same way
as `lab renewal-probe`.

```sh
CANAVERAL_LAB_PROFILE=phase1 tools/lab/lab maintenance-probe cvl-lab-h1 \
  BUILD_SHA256 IMAGE IMAGE_SHA256 BUSYBOX BUSYBOX_SHA256 PHASE1_JSON CASE
```

| `CASE` | Fixed test | Unit limit |
| --- | --- | --- |
| `pre-ack` | [Crash before the last acknowledgement](#crash-before-the-last-maintenance-acknowledgement) | 420 s |
| `extension` | Installed extension that outlives the ordinary deadline | 480 s |
| `session` | [Live session and the planned shutdown gate](#live-session-and-the-planned-shutdown-gate) | 420 s |

The caller supplies no other test name, filter or option. The probe takes
the same build pin, media digests, probe lock and private, unprivileged
transient unit as the renewal probe.

For the first two cases the guest requires three libtest start lines, from
Control, the supervisor and the relay. Exactly two runs must pass, the
supervisor child and then Control; the relay is killed before it can
finish. The Mac then matches the four raw observations of the case. They
must name one run generation. The renewal must fall inside the first
lease, and the stop must come at the deadline that the case arms and by
its 2.2-second completion bound. For `pre-ack` that is the renewed
deadline, with the prepared deadline later and never armed. For
`extension` it is the installed deadline: the run reports `Running` past
the ordinary completion bound first. They use direct binding calls and
the extension uses a fixture solicitation.

The `session` case runs in one test process with the supervisor worker
and its Unix socket. It requires a passing test summary, one confirmation
counted by the store and a shutdown refusal of `no_qualified_timing`.
The Mac recomputes both deadlines from the boot-clock request times.
It checks the 25 ms rounding, the 8.5005 s completion allowance,
the running observation, the durable upper bound on execution and the
stop observation within one further six-second driver call. The test
checks the generation internally. This receipt omits the generation.

The receipt has `kind: "lab-maintenance-probe"`, the case and its times
under `maintenance_boot_clock_ns`. The loss stop measurement and other
renewal-probe readers refuse it. All three fixtures use a test clock
bound. None proves planned shutdown, qualified maintenance timing or
permission to run with maintenance open.

### Lab loss stop measurement

The loss stop measurement turns repeated renewal probe expiries on one
deployed host into `stopHostNs` and `initiationRealNs` measurement
receipts for a `measured-lab` loss timing profile. Deploy a supervised
build, then run it with that build's pin and the renewal probe inputs:

```sh
CANAVERAL_LAB_HOME=~/.lima-cvl node tools/lab/loss-stop.mjs run \
  DEPLOY_RECEIPT HOST RUNS OUT_DIR PIN IMAGE IMAGE_SHA256 BUSYBOX BUSYBOX_SHA256 PHASE1_JSON
node tools/lab/loss-stop.mjs assess DEPLOY_RECEIPT HOST OUT_DIR \
  [SLOW_HOST_PPM_RECEIPT LOST_HOST_NS_RECEIPT]
```

`run` takes 1 to 50 runs in sequence through `lab renewal-probe`. It reads
the host's managed daemon status before and after each probe and requires
the deployed boot, installation and node every time. It writes each run to
`OUT_DIR/run-NNN.json` and stops at the first failure. `assess` reads those
records again offline.

Every time is on the host's `CLOCK_BOOTTIME`, the domain of the watchdog
timer and the daemon's deadlines. The watchdog cannot start a stop before
the renewed deadline. It writes its halt record only after QEMU has exited
and its process group is empty. Each run's upper bound is the first halt
record poll minus the deadline. The 50 ms poll can only overstate it. The
probe logs no stop initiation, so the same bound also covers initiation.
The `stopHostNs` receipt holds the largest bound over all the runs. It
gives no tail bound beyond those runs.

`initiationRealNs` is real time. It is written only with this host's
`slowHostPpm` and `lostHostNs` receipts for the same deployment and boot,
as `ceil((bound + lostHostNs) * 10^6 / slowHostPpm)`. Without them,
`assess` exits 3 with status `partial`. Any failed run refuses every
receipt with exit 1. The probe aborts a stop that takes longer than 2.2
seconds, so dropping a failed run could hide the slowest stop. Receipts
are written to `OUT_DIR/<bound>-<host>.json` and never replaced with
different contents.

### Cooperative drain

The [drain move](../tools/lab/cluster.md#planned-drain-move) uses the same
six managed guests. It takes the VM resource UUID and derives its
reservation from the media descriptor. If the installed CLI lacks the
drain operations, the command exits with status 4 before making a change.
The same status applies when VM dispatch is unavailable and the source is
confirmed undrained. The runner compares the source stop with the destination
permit proposal, first authority request and launch on calibrated clocks.

```sh
tools/lab/lab drain-move cvl-lab-h1 DEPLOY_RECEIPT DESCRIPTOR VM_UUID EVIDENCE_DIR
```

### Netem soak

The soak checks that a jittery, lossy network on its own does not make the
managed cluster record a loss, replace or stop a live protected VM under the
default timings. It is a VM rehearsal on one Mac. The guests share its CPU,
clocks, uplink and power, so the soak does not show
[phase 1 item 11](architecture.md#what-phase-1-must-prove), which needs real
machines on an ordinary home network.

Deploy with ordinary renewal and protected host failover. Choose the loss
timing mode below. Start the protected stateless VM on a host and wait
until it has renewed. Then run the soak with the [reservation UUID](#proof-4), the
current deployment receipt, a new evidence directory and, optionally, a
duration from 300 to 3600 seconds. The default is 1800 seconds, twenty
lease periods.

```sh
tools/lab/lab soak cvl-lab-h1 DEPLOY_RECEIPT WORKLOAD_ID EVIDENCE_DIR [SECONDS [LOSS_PROFILE]]
```

The soak holds the lifecycle lock, so no fault, probe or lifecycle command
runs at the same time. It refuses to start, before changing anything, unless
all of these hold:

- The receipt describes the six-guest deployment with renewal and failover
  enabled. Without a profile, use a deployment with lab loss timing off.
  This measures continuity, but cannot prove the absence of false failover.
  For a run that can pass, use the same default lease duration and heartbeat
  intervals with `--lab-loss-timing` and provide an applied, measured lab
  profile. Its bounds must include this execution and mesh drain. The
  preflight checks the version, provenance and digest on all four voters
  before applying any impairment. Every round checks them again.
- Every slot is owned, ready, running and has its template configuration.
  Each guest still has the receipt's boot ID and an active daemon, and the
  four voters agree on one leader.
- Each guest's managed owner record names that slot, its management address
  and the receipt's build. That address is on exactly one interface, the
  guest observes one of the two link layouts below, the link's root qdisc
  is a kernel default (handle `0:`), no earlier soak is recorded and
  `sch_netem` is available.
- The leader holds a renewal grant for the VM from the selected host, the
  host's supervisor has a live deadline and the VM's scope is populated.

Each guest reports which layout it observes, and the soak never impairs
that layout's gateway:

| Layout | Observed in the guest | Gateway |
| --- | --- | --- |
| Dedicated | The SSH client and server are outside 192.168.104.0/24 and the route to the client avoids the user-v2 link. Guests use .2 to .254. | `192.168.104.1` |
| Shared (Lima 2.3.1) | SSH runs over the sole user-v2 link, `eth0`. The SSH client is `192.168.104.2`, the server is the guest's management address on port 22, and the guest's only default route uses `eth0` through that client with the server as its source. Guests use .1 and .3 to .254. | `192.168.104.2` |

The guest refuses any other layout, a management address equal to the
gateway, and a peer that is the gateway or the SSH client, before changing
anything. The runner accepts a receipt whose addresses hold .1 or .2 but
not both, and accepts a guest's layout only if no guest's address or soak
target is its gateway. Peers are bare addresses without leading zeros, at
most ten, with no duplicates or masks.

On each of the six guests the soak changes only egress on the user-v2 link.
It adds a root `prio` qdisc with handle `c5a1:`, a `netem` child with handle
`c5a2:` and one `u32` filter for each of the other five guests' management
addresses and WireGuard endpoints. Only packets to those addresses pass
through the fixed profile `home-jitter-v1`:

```text
delay 30ms 20ms distribution normal loss 2% limit 10000
```

Each direction of a cluster path is impaired once, by its sender. The
filters match destinations only, and SSH replies leave for the SSH client,
so on the shared link SSH stays in the default bands with all other
traffic. No priority maps to the netem band. Ingress, other interfaces and
the Mac's own network are left alone.

After applying the change the guest reads it back. It requires the `prio`
root with four bands and no priority mapped to band 4, a single `netem` in
band 4, nothing else outside bands 1 to 3, and exactly one u32 filter per
peer that matches the whole destination address and sends it to band 4. A
filter that matches the gateway or SSH client, a mask, another offset or
another class fails the check. A failed `tc` batch or check is rolled back
at once; the timer is stopped only if the rollback is confirmed. Netem draws delay and loss at random, so repeated runs share the
distribution, not the packet sequence. Jitter can reorder packets.

Before its first `tc` change, each guest registers a transient systemd timer,
`canaveral-lab-soak-ID.timer`, that removes the soak qdiscs 90 seconds after
the requested duration even if SSH or the Mac goes away. The command removes
them from every guest it sent a start to when the soak ends, when a step
fails and on SIGINT or SIGTERM. Removal deletes only a `prio` root with handle
`c5a1:` recorded for that soak ID, then checks that the kernel restored a
default root. Every removal, by heal, the timer or a rollback, records in
`/run/canaveral-lab-soak/recovery` who removed it and whether the qdiscs
match those saved before the start. The next heal with that soak ID
reports the record and clears it; until then no new soak starts on that
guest. Heal stops the timer only after it has confirmed removal. A guest
reboot also clears the impairment, and heal then reports the new boot ID.
If the command cannot confirm removal, it exits 1 and names the timer
deadline. To remove it sooner, check `tc qdisc show dev IFACE` in the guest
for `prio c5a1:`, delete that root and remove `/run/canaveral-lab-soak`.

Every 15 seconds the soak reads daemon status on all six guests and the VM's
scope on the host. After removing the impairment it reads the final scope,
the host's supervisor records, heartbeat receipts on all four voters, daemon
loss, replacement and suspicion conditions on every guest, supervisor
records on both hosts, and clock calibrations of the host and voters taken
before and after.

`soak.json` in the evidence directory records the receipt identity, the
profile, each guest's preflight qdiscs and netem counters, and every
observation round. Each start and removal carries the guest's boot ID, boot
clock and UTC time, with Mac monotonic timestamps on both sides of the call.
The calibrations map each impaired interval onto the Mac's timeline.

| Result | Meaning | Exit |
| --- | --- | --- |
| `passed` | All voters confirmed the measured profile throughout. Every observation is present. No loss was recorded, nothing replaced the VM, it never stopped, and every guest kept its boot and daemon. | 0 |
| `failed` | A loss was recorded, a heartbeat for the VM came from another host or execution, a replacement condition was logged, the VM's scope was empty or its supervisor recorded a stop, or a guest's boot or daemon changed. | 1 |
| `inconclusive` | Evidence is missing: the soak was interrupted, an observation failed, an impairment was not confirmed from start to end, a start receipt differed from the preflight link, targets or qdiscs, netem saw no packets, removal did not restore the original qdiscs, no renewal grant or deadline covered the soak, or a clock calibration failed. | 3 |

A refusal records `refused` and exits 1. Suspicion alone is listed separately.
Blocked loss attempts appear under `blocked_loss`. Raft can refuse a loss
as soon as the node becomes suspect, while the required wait is still
running. That refusal alone does not affect the verdict. Missing, incomplete
or ineligible timing evidence makes the run inconclusive unless a definite
failure was observed.
In the [first run](../tools/lab/cluster-results.md#first-five-minute-impairment)
and the [repeat after the heartbeat fix](../tools/lab/cluster-results.md#second-five-minute-impairment)
the VM stopped without a recorded loss. Neither run had a qualified profile.
The [third trial](../tools/lab/cluster-results.md#third-five-minute-impairment-with-measured-loss-timing)
had a measured profile and still stopped the VM. The [fourth
trial](../tools/lab/cluster-results.md#five-minutes-of-jitter-and-loss-with-the-original-vm-on-20-december-2026)
kept the same VM running through 300 seconds of impairment with 83 grants
and no recorded loss or replacement. This is single-Mac Linux VM evidence.

### Lab loss timing profile

The loss timing plan checks whether a `measured-lab`
[loss timing profile](../src/apps/daemon/README.md) qualifies for the
running managed deployment. It is read-only and does not apply the profile;
[apply a qualified profile](#apply-a-lab-loss-timing-profile) separately.
The plan checks committed versions but does not confirm that this profile
is committed, so it always records the commitment as unverified.

Deploy with `--lab-loss-timing` and start the protected executions. Then
run the plan with the deploy receipt, the profile, its version and one
receipt for each measurement:

```sh
CANAVERAL_LAB_HOME=~/.lima-cvl node tools/lab/loss-timing.mjs plan \
  DEPLOY_RECEIPT PROFILE_JSON VERSION [MEASUREMENT_RECEIPT...]
```

The plan refuses the profile, exits 1 and changes nothing when any of these
is true:

- The receipt is not the managed topology with lab loss timing and ordinary
  renewal.
- A guest's boot or identity differs from the receipt, or its daemon is not
  the managed unit.
- The voters do not agree on one leader that reports lab mode.
- The profile does not have every bound as an exact integer, or has
  `measured-native`, `unqualified` or any other provenance.
- The version differs from VERSION, or is not newer than one a voter holds
  or has logged since its daemon last started.
- A voter's status does not report `lossTiming`, reports it in an unknown
  shape, or two voters name different profiles with one version.
- An execution key was not granted a renewal for an owned host on its
  deployed boot and recorded by that host's supervisor.
- A measurement is fixture data, comes from another build or names a guest
  outside the deployment.
- A profile value is tighter than a measurement.
- The profile `evidence` does not contain the reported `measurement_set`.

It exits 3 with a `missing` list when a bound has no measurement for a
subject, or when a live execution is uncovered or lacks a granted renewal.
It exits 0 with status `qualified` when nothing is missing. Its stdout also
records the safe rolling order for a later application: followers first,
the leader last. The order keeps a majority only with three or more voters.
The two-voter pair has its own
[apply command](#apply-a-profile-to-the-two-voter-pair).

#### Evidence after a reset

A reset and a fresh deployment can keep the guests' boots, and each boot's
journal still holds the earlier installation's lines. They do not count:

- The committed version comes from the `lossTiming` of each voter's
  `status --local`, which reads the current installation's store. A new
  installation reports `absent`, so its versions start again at 1. A voter
  may lag at an older version. The plan reports what each voter holds as
  `committed_profiles`.
- Renewal receipts and supervisor records are read only from the time the
  current state directory, `/var/lib/canaveral-core`, was created. A reset
  removes that directory. A daemon restart keeps it, so earlier records of
  the same installation still count.
- Loss timing log conditions are read only from the running daemon
  invocation. `logged_profile_version` comes from these.

A guest that cannot tell when its installation began, or has no invocation
ID, reports nothing and the command refuses. The time boundary uses the
guest's wall clock. If that clock was set back between a reset and the new
deployment, old records can count again. They can only make a command refuse
or report missing evidence; reboot the guests and deploy again.

A measurement receipt is JSON with
`kind` `canaveral-lab-loss-timing-measurement`, `schema` 1, `provenance`
`measured-lab`, the deployment's `installation_id`, `build_sha256` and
`commit`, one `bound`, a `subject` with the guest's `node_id` and `boot_id`,
a decimal `conservative_value`, a positive `samples` count and a short
`method`. The conservative value is the worst observed value widened by the
measurement's own uncertainty. Each bound needs these receipts:

| Bound | Measured on | What to measure | Profile value |
| --- | --- | --- | --- |
| `slowHostPpm` | The host of each execution | Slowest rate of its suspend-counting clock against the Mac's monotonic clock, from calibration brackets over long idle, loaded and paused intervals | At most the measurement |
| `stopHostNs` | The host of each execution | Host time from a lease deadline to a physically empty VM scope, over repeated watchdog expiries | At least the measurement |
| `lostHostNs` | The host of each execution | Largest cumulative host clock time missing over one lease hold, such as guest pauses and steal | At least the measurement |
| `initiationRealNs` | The host of each execution | Real time from a deadline to the supervisor starting the stop | At least the measurement |
| `fastControllerPpm` | Every voter | Fastest rate of its suspend-counting clock against the Mac's monotonic clock | At least the measurement |
| `controllerErrorNs` | Every voter | Largest wake error and timer quantization of the loss detector's interval | At least the measurement |
| `meshDrain` survivor bounds | Every guest | `slowSurvivorPpm`, slowest clock rate; `survivorClockLossNs`, largest missing clock time | As above |
| `meshDrain` observer bounds | Every voter | `fastObserverPpm`, fastest clock rate; `observerErrorNs`, largest observation error | As above |

A guest reboot invalidates its measurements. Never take a value from an
example or a test.

To write a profile from the receipts alone, name each execution's host:

```sh
node tools/lab/loss-timing.mjs profile DEPLOY_RECEIPT VERSION EVIDENCE \
  [--mesh-drain] EXECUTION=cvl-lab-hN... -- MEASUREMENT_RECEIPT... > PROFILE_JSON
```

It reads only local files. Each bound is exactly the conservative value of
its receipts: the slowest for `slowHostPpm` and `slowSurvivorPpm`, the
largest for every other bound. It exits 1 and writes nothing when a
receipt is missing, when a receipt is not used by any bound, or when a
value is outside the daemon's range, such as a host clock faster than
nominal for `slowHostPpm`. It never clamps or rounds. It appends the
`measurement_set` reference to EVIDENCE. The plan still checks that each
execution is actual on the named host.

### Compose a profile from the running executions

The composer writes a profile for what runs now, so you do not name
executions or pick receipts. It only reads guests and applies nothing.

```sh
CANAVERAL_LAB_HOME=~/.lima-cvl node tools/lab/loss-profile-compose.mjs \
  DEPLOY_RECEIPT VERSION NEW_PROFILE_JSON MEASUREMENT...
```

Each MEASUREMENT is a receipt, or a directory whose every `.json` file is a
receipt, such as the clock measurement's `receipts` directory. Give the two
stop receipts as files unless you collected them into such a directory.

It reads the current installation's [renewals and supervisor
records](#evidence-after-a-reset) from every guest twice, 15 seconds
apart. It covers each running execution, and each needs a voter's grant count
to grow in between. The profile always has `meshDrain`. Its bounds are those
of the `profile` command above. Its evidence names only the receipts that a
bound uses.

The file holds the compact bytes in the daemon's field order, so its SHA-256
is the digest the daemon reports for the applied profile. It is written only
when the loss timing plan qualifies it, once, with mode 0600. It never
replaces a file.

It prints one JSON line. `apply_receipts` lists exactly the receipts that the
profile uses. `unused_measurements` lists the others, such as the stop
receipts of a host that runs nothing. Give the apply command the first list
and none of the second, or its plan refuses the profile's evidence:

```sh
tools/lab/lab apply-timing DEPLOY_RECEIPT NEW_PROFILE_JSON VERSION APPLY_RECEIPT...
```

It exits 3 with a `missing` list when a receipt or a recent grant is missing.
It exits 1 when no execution is running, a guest differs from the deployment
receipt, a grant arrives for an unknown host or boot, or the plan refuses the
profile.

### Apply a lab loss timing profile

The apply command places a qualified `measured-lab` profile where each
voter's daemon reads it at startup, restarts the voters one at a time and
confirms that every voter reports the profile as committed. Deploy a build
that reports `lossTiming` in `status --local`, with at least three
voters (the two-voter pair has
[its own command](#apply-a-profile-to-the-two-voter-pair)), ordinary renewal, protected host failover, `--lab-loss-timing`
and `--lab-loss-profile`. The receipt then records
`lab_controls.lossTimingProfile` as `true`, and each voter is installed
with [`lab_loss_timing_profile`](../src/apps/daemon/install/INTEGRATION.md#install-a-member-into-an-existing-cluster).
Start the protected executions the profile covers, then run:

```sh
tools/lab/lab apply-timing DEPLOY_RECEIPT PROFILE_JSON VERSION MEASUREMENT_RECEIPT...
```

It holds the lifecycle lock. It runs the [plan](#lab-loss-timing-profile)
first and exits 3 with the plan's `missing` list, changing nothing, unless
the profile qualifies. It also refuses, exits 1 and changes nothing when
any of these is true:

- The receipt lacks the control, has fewer than three voters or no
  failover, or the profile has no `meshDrain` bounds.
- No execution the profile covers is live, or a voter granted renewal to a
  node that is not one of the receipt's hosts.
- A voter has a profile from its configuration or environment.
- A guest is not ready, or the voters do not hold one leader for three
  polls in a row.
- A voter's status does not report `lossTiming`, or reports a newer
  version or a different profile with the same version. Only the current
  installation's [evidence](#evidence-after-a-reset) counts.
- A voter's guest is not the receipt's slot, boot and replica, its active
  managed installation is not opted in, or `/run/canaveral-lab` or
  `loss-timing.json` is foreign. The directory must be root's own, mode
  0755 and not a link. An existing file must be root's own, mode 0644, a
  single link and an envelope for this installation with an older version,
  or one for another installation, which the daemon ignores. Anything else
  is never replaced.

The guest writes the canonical envelope,
`{"installationId":…,"profile":…}` in the daemon's field order, to a
temporary file in the same directory and renames it over
`/run/canaveral-lab/loss-timing.json`, root-owned with mode 0644. It
creates the directory when it is absent. The followers go first and the
leader last. Each restart applies only to the daemon instance the Mac
inspected, and waits until the new instance logs
`lab_loss_timing_profile_loaded` with this version and digest. Between
restarts every guest must be ready again, with an active daemon, a running
Raft store, its renewal pin, an open mesh gate and verified paths. The
voters must hold the same leader and term for three polls. After the
leader restarts, a new term must hold the same way. The leader commits the
profile it loaded, so the command then waits until every voter reports the
profile's exact `lossTiming` summary: `status` `applied`, the decimal
`version`, `provenance` `measured-lab`, the `sha256` of the canonical
profile and `meshDrain` `true`. It prints that summary from each voter
and exits 0.

A reboot, a changed renewal pin, a leader change between follower
restarts, a failed restart or a guest that is not ready within 180 seconds
stops the command. It exits 2 with status `aborted`, the steps it
completed and the error. It exits 2 with status `unconfirmed` when the
voters do not report the committed profile within 120 seconds. Placed
files and restarted voters stay as they are, and `/run` is cleared at the
next reboot. Rerun the same command to continue. It skips a voter whose
file is in place and whose daemon already loaded the profile, and exits 0
without any change when every voter already reports it. The output holds
versions and digests only, never the profile's evidence.

If a restarted voter's daemon does not stay active or never reports the
profile, a rerun refuses because the unit is not active. Leave the other
voters running, and do not reboot the guest: a new boot no longer matches
the deployment receipt. With the deployment's `CANAVERAL_LAB_HOME` and
`CANAVERAL_LAB_PROFILE=phase1`, read why it stopped, then remove the lab
file and start the installer-managed unit without it:

```sh
tools/lab/lab run cvl-lab-cN --root -- journalctl -b -u canaveral-core.service -o cat -n 50
tools/lab/lab run cvl-lab-cN --root -- rm -f /run/canaveral-lab/loss-timing.json
tools/lab/lab run cvl-lab-cN --root -- systemctl reset-failed canaveral-core.service
tools/lab/lab run cvl-lab-cN --root -- systemctl restart canaveral-core.service
tools/lab/lab run cvl-lab-cN --root -- systemctl is-active canaveral-core.service
```

When the unit stays active, fix what the journal named and rerun the same
apply, which places the file and restarts that voter again. When it still
cannot start, the lab file is not the cause. Save the journal, then
[reset the managed deployment](../tools/lab/cluster.md#reset-the-managed-deployment)
and deploy and measure again. A daemon that stays active but logs
`lab_loss_timing_profile_stale` ignored the file because it names another
installation. Check that the receipt is the current deployment's.

### Cover a staged spare learner

Proof 6 promotes the spare `cvl-lab-c4` to a fourth voter, which may then
lead. A profile composed on the three-voter deployment bounds controller and
observer error on c1 to c3 only, so a run in which c4 leads is
inconclusive. With an explicit opt-in, the loss tools also measure and
cover c4 while it is a staged, caught-up learner of the same deployment.
The voters, hosts, deployment receipt, boots, lab controls, quorum and
rolling order stay as they are, and so does every production policy.

Stage c4 with [proof 6](../tools/lab/cluster.md#prove-a-leader-and-membership-change-proof-6)
using `--stage-only`. Then give
`--spare=cvl-lab-c4` to each step, with the same three-voter receipt:

```sh
node tools/lab/loss-clock-measure.mjs measure --spare=cvl-lab-c4 DEPLOY_RECEIPT OUTPUT_DIR [SECONDS ...]
node tools/lab/loss-profile-compose.mjs --spare=cvl-lab-c4 DEPLOY_RECEIPT VERSION NEW_PROFILE_JSON MEASUREMENT...
tools/lab/lab apply-timing --spare=cvl-lab-c4 DEPLOY_RECEIPT NEW_PROFILE_JSON VERSION APPLY_RECEIPT...
```

Use the deployment's `CANAVERAL_LAB_HOME` and `CANAVERAL_LAB_PROFILE=phase1`.
The apply command locks the lab and checks ownership of the five deployed
guests and c4 before contacting the learner. Each step reads c4 with
the read-only `inspect` operation and refuses unless it holds the receipt's
staged build, this installation's replicated control store under a node ID
of its own, an active service with the receipt's lab control settings, no
mesh, nothing pending and a spare address. The recorded node and boot are
the candidate. The measurement samples c4 after the other guests and writes
receipts for the four voter bounds only (`fastControllerPpm`,
`controllerErrorNs`, `fastObserverPpm`, `observerErrorNs`). c4 has no mesh,
so the survivor bounds still come from the five mesh guests. With the
opt-in, every voter bound needs c4's receipt as well, and a profile value
below c4's measurement is refused.

The plan, composition and apply also need c4's `status --local` to show
the same boot, node and installation, a running replicated store,
`controlJoinRole` `learner`, lab loss timing and no newer or conflicting
profile. The three voters must agree on one leader and term. Only voters
can establish a quorum read, so c4 must report `raftLeader` unknown with
reason `quorum_unavailable`. Its learner role requires a matching applied
membership and leader contact within five seconds. The plan reads c4
after the voters and checks that it has applied at least the position
sampled on the leader. Apply repeats that check when confirming the profile.
Apply places no file on c4 and never restarts it. It reads c4 again before
any change and refuses a different build, boot, node or address. It then
waits until c4 reports the committed summary too. A c4 that reboots,
changes identity or reports `voter` while apply confirms stops it with
status `aborted`. The plan and apply report `measured_voters` as null
when evidence is missing. To resume proof 6, pass the new profile and
one `--measurement=PATH` per file in `apply_receipts`. Keep those files
for reassessment.

Without `--spare`, a receipt measured on c4 is outside the deployment and
refused, as before. The pure functions take the same opt-in as a
`{ candidate }` option: `proof6Candidate(receipt, inspection)` in
`loss-timing.mjs` returns it, and `profileCoverage` checks offline which
voters a profile's voter bounds cover.

### Apply a profile to the two-voter pair

`apply-timing` refuses two voters and always will, because restarting
either voter leaves the other without a majority. The pin repeat of
[proof 7](../tools/lab/cluster.md#rehearse-a-two-voter-split-proof-7) needs
the disposable two-voter pair to hold a committed profile, so a separate,
explicit verb applies one there and nowhere else:

```sh
tools/lab/lab apply-pair-timing DEPLOY_RECEIPT PROFILE_JSON VERSION MEASUREMENT_RECEIPT...
```

Deploy the pair with `--voters=2 --ordinary-renewal
--protected-host-failover --lab-loss-timing --lab-loss-profile` and
`--prepare-renewal-pins`. Start a protected execution on each host, measure
both hosts and both voters, and compose the profile from the running
executions. The wrapper refuses any receipt that does not record two
voters, and `apply-timing` still refuses one that does.

While one voter restarts, the other cannot commit, so ordinary grants pause
and each host runs on the lease it already holds. The command therefore
restarts a voter only when nothing can be lost in that gap. It changes
nothing and exits 1 unless all of these hold, and exits 3 with the plan's
`missing` list when the evidence is incomplete:

- The receipt is the pair: exactly `cvl-lab-c1` and `cvl-lab-c2` in one
  voter set, both settled renewal roster pins, ordinary renewal, protected
  host failover, lab loss timing and `lab_controls.lossTimingProfile`.
- Every guest runs the receipt's build: `phase1-deploy-guest inspect`
  reports the same build with no build change in progress, the receipt's
  boot, slot, installation and node, and the receipt's lab control settings.
  That script also checks the installed daemon's digest against the build.
- The [plan](#lab-loss-timing-profile) qualifies the profile from
  `measured-lab` receipts of this build, and both hosts run at least one live
  protected execution that the profile covers.
- Both voters are ready under the plan's leader for three polls, report
  the receipt's renewal roster pin, and report `lossPins` as
  `{"status":"none"}`. A voter that does not report `lossPins` is never
  restarted.
- Each host's `drain-move-guest host` shows exactly its live executions
  populated and its VM supervisor active, and its supervisor records show
  no stop of them.

It then takes the follower first and the leader last, as `apply-timing`
does, and uses the same guest script to place the same envelope and restart
the same daemon instance it inspected. Immediately before each placement and
restart it checks again that both voters are ready under the same leader and
term with no pin, that every guest still runs the receipt's build, and that
the hosts run the same executions under the same supervisors. It reads each
execution's latest lease deadline from the host's supervisor records and
compares it with the host's boot clock. No voter may have granted renewal to
an execution that held none before. Every lease must outlast 60 seconds of
recovery plus the 15-second loss margin.

A shorter lease does not allow the restart. The command waits for ordinary
grants to refresh it, for up to 60 seconds from the first short read. It
takes a new sample every few seconds, and each one repeats every check
above with fresh reads, ending with the leases. It also requires the same
inspection receipt for the voter it is about to restart, and no newer,
conflicting or unreadable committed profile. Any changed state stops the
command at once, and so does a lease that has run out. A round that starts
inside the 60 seconds may finish after them. If the lease is still short, the
command stops and asks you to wait for ordinary grants. Each restarted step
records the time spent as `lease_waited_ms`, zero when the first sample was
long enough. This bound is a harness limit, not a measurement.

The 60 seconds of recovery start before the placement, after any wait. In
that time the restarted daemon must load the profile, both voters must be
ready under one leader for three polls, and every live execution must receive
a new ordinary grant, read as growth in the voters' granted heartbeat
receipts. Only a leader with a
committing quorum grants, so the growth shows that the pair is back. A
restarted leader comes back as a follower, so the leader's step needs a
higher term. A follower's restart may also raise the term, because the
restarted voter can start an election before the leader reaches it. The
command accepts that higher term only within that voter's own recovery and
records it in the step as `term_change` with its `justification`. A lower
term, another leader in the same term, or any term change outside a
restart's recovery stops the command. After the grants it checks once more
that the leader and term hold, that neither voter has a pin and that the
hosts run the same executions.

Finally it waits up to 60 seconds for both voters to report the profile's
exact `lossTiming` summary with no pin under the same leader, checks the
builds and executions again and requires that no voter granted renewal to
an execution that held none before. It prints each voter's `lossTiming` and
`lossPins` and exits 0.

A recovery that misses its bound, a lease that stays short, a pin, a
stopped, missing or new execution, a restarted supervisor, a changed renewal
roster pin or an unjustified leader change stops the command. It exits 2 with
status `aborted`, the steps it completed and the error, or with `unconfirmed` when
the profile is not committed in time. Placed files and restarted voters stay
as they are. Check that both protected executions still run and that no
voter holds a pin, then rerun the same command: it skips a voter that
already loaded the profile. The [recovery steps](#apply-a-lab-loss-timing-profile)
for a voter whose daemon does not stay active apply unchanged.

The command does not inject faults, write to any store or ask a voter to
lead. Three things it cannot show or do:

- Ordinary renewal cannot continue while one of two voters restarts. Only
  the held lease, read from the hosts, covers the gap.
- The term cannot be held across a two-voter restart, so a recorded
  higher term is expected, not a fault.
- `lossPins` is a two-second sample. A pin stored and released between
  two samples is not seen, although without a committing quorum a stored
  pin cannot be released.

### Recovery states

The harness records each lab guest's state in the instance directory.
`lab list` prints it with Lima's status. A failed or interrupted (INT or
TERM) boot or provisioning stops the guest the harness started before the
command exits.

| State | Meaning | Recovery |
| --- | --- | --- |
| `pending` (`creating`, `create-failed`, `interrupted`) | `limactl create` did not finish under this harness. The record holds the create's token; no ownership stamp exists. | `lab clean NAME` deletes the instance only if its `lima.yaml` carries that token, removes an empty directory, and otherwise leaves the instance untouched. It refuses a record that is a symlink, has another hard link, is readable or writable by group or others, or lacks a well-formed token; `lab list` shows such a record as `refused`. |
| `created` | Created and stamped, not yet booted. | `lab start NAME` or `lab clean NAME`. |
| `config-refused` | The effective configuration differs from the allowed set. Never booted by the harness. | Fix the Lima home, then `lab start NAME`, or `lab clean NAME`. |
| `booting`, `provisioning` | The harness was killed without a chance to recover. The guest may be running. | `lab stop NAME`, then `lab start NAME` or `lab clean NAME`. |
| `boot-failed`, `provision-failed`, `interrupted` | The step failed or was interrupted and the guest was stopped. | `lab start NAME` retries boot and provisioning; `lab clean NAME` removes it. |
| `ready` | Booted and provisioned. | `lab stop NAME` and `lab destroy NAME`. |

`clean` refuses a ready guest and one that is not stopped. A stale
`.canaveral-lab-lock` left by a killed harness must be removed by hand
after checking that no lab command is running.

Use the [three-guest cluster recipe](../tools/lab/cluster.md) for the
smaller, opt-in cluster profile and direct containerd setup. Earlier runs
are in its [results log](../tools/lab/cluster-results.md).
Its project checks use `tools/lab/project-probe.sh` for DNS and HTTP
from inside a task's network namespace. They use
`tools/lab/capture-http.sh` for a DNS and HTTP capture on the project
bridge. Both accept `--help`. The read-only
[service probe](../tools/lab/service-probe.md) checks a two-replica service
across hosts from a client task, streamed through `run`. Its offline
[analyser](../tools/lab/service-probe.md#analyse-an-interruption) reports one
probe file around a recorded 10 s or 40 s cut.

Guests share Lima's unprivileged `user-v2` network. Use
`ip -br -4 addr show` in each guest to confirm its address before a
multi-node trial. Lima automatically forwards only its loopback SSH
listener. Use `run` to reach guest-loopback endpoints or `forward` for one
explicit Mac-loopback tunnel.
Run namespace, routing, service and account operations inside the guest.
The guest has only the effective settings listed in
[what is enforced](#what-is-enforced).
[Lima user-mode networking](https://lima-vm.io/docs/config/network/user-v2/).

Use only trusted source trees. For worktree snapshots, review unignored files
before syncing. Ignored build output, Git metadata and submodule contents
are omitted. Each sync replaces the guest source directory and preserves
`/opt/canaveral-lab/target`; finish commands using the current source
before syncing another tree. Build as the Lima user and elevate the
privileged test or helper, so the build cache stays writable by the user.

`run` passes the command and its arguments through, streams stdout and
stderr and returns the guest exit status. Use an explicit `bash -c` for
a guest pipeline or shell expression. To record a trial, redirect both
streams to a private file outside the repository. Include the commit SHA,
UTC start and end times, command line, guest OS, kernel and tool versions,
and exit status. Keep setup credentials, passwords, session files and key
material inside the guest and out of logs. Stop all guests when finished and
retain them if another author will reuse them. Local host tests exercise
the harness against a stubbed `limactl` with
`node --test tools/lab/lab.test.mjs`, which the required `core/lab-linux`
and `core/lab-macos` jobs also run.

### Lab loss clock measurement

The clock measurement records the guest clock bounds of a `measured-lab`
loss timing profile on the managed deployment. It changes no guest. Each
guest runs a read-only sampler as `nobody`, and the Mac stamps every request
just before sending it and when its reply arrives. These are VM values on one
Mac. The guests share its counter, CPU and power. They never certify native
hardware, and production profiles still need `measured-native` trials.

Deploy with `--lab-loss-timing`. Then give the deployment receipt, a new
output directory and, optionally, a duration from 300 to 14400 seconds
(default 1800), a sample interval from 250 to 10000 ms (default 1000) and a
short condition label such as `idle` or `loaded`. The tool neither loads nor
pauses a guest. It only records the label.

```sh
CANAVERAL_LAB_HOME=~/.lima-cvl node tools/lab/loss-clock-measure.mjs measure \
  DEPLOY_RECEIPT OUTPUT_DIR [SECONDS [INTERVAL_MS [CONDITION]]]
```

It writes three things to `OUTPUT_DIR`:

- `evidence.json` holds every raw sample and the derivation for each guest,
  with the stated assumptions.
- `receipts/GUEST.BOUND.json` holds one measurement receipt for each bound
  and guest whose window passed every check. Each receipt's `method` names
  the evidence digest.
- `index.json` lists every digest and a `missing` entry for each bound
  without a receipt. The same index is printed to stdout.

Hosts get `slowHostPpm`, `lostHostNs`, `slowSurvivorPpm` and
`survivorClockLossNs`. Voters get `fastControllerPpm`, `controllerErrorNs`,
`fastObserverPpm`, `observerErrorNs` and both survivor bounds.
`stopHostNs` and `initiationRealNs` are not clock bounds, so this tool
leaves them to the stop latency observation. Pass the receipts to the loss
timing plan as they are.

The slow rate is the whole window's lower bound, capped at 1000000 ppm.
The missing time is the largest shortfall against that rate over any pair
of samples, with both brackets counted. The fast rate is the upper bound,
at least 1000000 ppm. The observer error is the largest gain over that rate,
plus any boot offset growth the centisecond `/proc/uptime` readings cannot
rule out. The controller error adds the largest deviation of a five-second
userspace timer. That timer stands in for the daemon's own timers, which
the tool does not instrument. Each rate and its allowance are a pair. A
profile may use a looser rate with the same allowance.

A window gets no receipts if any of these happens: the guest boot changes,
its boot clock moves against its monotonic clock, the Mac sleeps or steps
its clock, brackets overlap, a reply is late or out of sequence, or the
window is shorter than 270 seconds. A dropped timer event withholds only
`controllerErrorNs`. The tool exits 0 when every receipt was written, 3
with a partial set, and 1 when it refuses or is interrupted. An interrupted
run writes evidence and no receipts.

## Inject faults in two Linux guests

Run `tools/lab/lab fault NAME PEER MODE EVIDENCE_DIR [SECONDS]` for two
distinct disposable guests that the lab owns, has provisioned, and reports
as ready and running. `NAME` receives the fault and `PEER` records observer
timestamps. Use a new evidence directory, with an existing parent outside
the source tree. Partitions and pauses require a duration of 1–300 seconds.
The host uses Node.js for millisecond timestamps. Both guests need the
`/etc/canaveral-lab-guest` marker that the current provisioner installs.
This command drops packets from `cvl-lab-a` to `cvl-lab-b` for 45 seconds.

```sh
tools/lab/lab fault cvl-lab-a cvl-lab-b partition-one-way "$TMPDIR/fault-a-to-b" 45
```

| Mode | Effect |
| --- | --- |
| `partition` | Drop IPv4 packets in both directions between the two guests' directly routed `user-v2` addresses. |
| `partition-one-way` | Drop IPv4 packets from `NAME` to `PEER`. TCP loses acknowledgments and WireGuard can lose both directions when its handshake needs a reply. |
| `daemon-pause` | Freeze the configured daemon's systemd cgroup, then thaw it. Keep the supervisor in a separate unit. |
| `daemon-kill` | Send `SIGKILL` to the configured unit's main daemon. The unit's restart policy still applies. |
| `guest-power-off` | Schedule `systemctl poweroff --force --force --no-wall` inside `NAME` after a short delay to record the request. This skips process termination and filesystem unmounts. The command succeeds when Lima reports `Stopped`. Use `lab start NAME` to boot it again. |
| `vm-pause` | Pause and resume a dedicated nested KVM/QEMU fixture through its private QMP monitor. |

Partitions require `nftables` in `NAME`. The command discovers both addresses
and checks direct routes. If management SSH shares the user-v2 link, the
guest must confirm that the SSH client is its sole default gateway
(`192.168.104.2`) and that the server address belongs to `eth0`. The
gateway cannot be a fault target. The command refuses other shared-link
layouts and peers that route additional endpoints. This excludes the
routed mesh topology in the three-guest recipe. Its own nftables table
matches only the selected interfaces and IPv4 address pair. A timed set
element expires in the guest kernel if table cleanup is interrupted.
Other addresses, interfaces and traffic in independently routed namespaces
need their own fixture. Inspect the guest logs for the scoped counters.
Use the [phase 1 group command](#cut-deployed-phase-1-groups) for a
message-level one-way cut or for the routed mesh.

Daemon faults require an active systemd service with `canaverald` as its
main process. The defaults are `canaveral-core.service` and
`/usr/lib/canaveral-core/canaverald`. Staging a phase1 runtime only copies
the binaries. Start its daemon as a guest systemd service before injecting
a daemon fault, and pass the actual service name and executable path on
the Mac. Use `CANAVERAL_LAB_PROFILE=phase1` with the dedicated
`CANAVERAL_LAB_HOME` for existing phase1 control and host slots.

```sh
CANAVERAL_LAB_FAULT_DAEMON_UNIT=phase1-control.service \
CANAVERAL_LAB_FAULT_DAEMON_BINARY="/opt/canaveral-lab/runtimes/$PIN/canaverald" \
  tools/lab/lab fault cvl-lab-c1 cvl-lab-h1 daemon-pause "$TMPDIR/pause-c1" 45
```

Run cuts on different ordered pairs in parallel, even when they share an actor.
Cuts A→B and B→A can run concurrently. Each uses its own nftables table,
so either cut can expire or clean up without removing the other's rules.
Run daemon faults, guest power-offs or fixture pauses concurrently on
different actors. Give every command its own evidence directory and choose
a running witness that will stay up. A fault can run while a probe is active
on the same guests. Lifecycle commands are exclusive with faults and probes.

The guest's transient systemd service enforces the worker deadline and
performs cleanup after an SSH disconnect.
If cleanup fails, the actor log reports the retained state directory. After
checking the fixture identity, retry cleanup inside that guest with
`sudo bash "$state/worker" restore`, using that directory as `state`.

For `vm-pause`, the provisioner supplies `/opt/canaveral-lab/bin/node` in
the actor guest. Phase 1 links that path to Ubuntu's `/usr/bin/node`.
Check that link before using an older phase 1 guest. An already provisioned
guest skips this step on restart. Recreate an empty disposable guest with
the current provisioner if the helper is missing.
Start a standalone
disposable QEMU fixture with KVM and add
the following arguments to its launch command inside `NAME`. Create
`/run/canaveral-lab-qemu` as a root-owned directory with mode `0700`, and
launch QEMU as root so it owns the socket. Keep the fixture under the
rehearsal operator's exclusive control until cleanup finishes.

```text
-name canaveral-lab-fault -qmp unix:/run/canaveral-lab-qemu/qmp.sock,server=on,wait=off
```

The command checks the fixture name, KVM and run state, and resumes only
through the same socket. The fixture runs independently of the Canaveral
supervisor's workload VM. Proofs of supervisor fencing, Linux node suspend
and macOS sleep need their own workload and timing evidence. Do not pause
the supervisor's workload VM through QMP: the supervisor fences a VM it did
not pause as unexpected execution. The
[VM pause past expiry rehearsal](../tools/lab/cluster.md#rehearse-a-vm-pause-past-expiry)
pauses it through the supervisor's own sleep path instead.

The directory holds `run.log` with the run ID, host timestamps and final
status, `actor.log` with the affected guest's events, and `peer.log` with
the witness guest's before and after markers. Guest events include UTC
and uptime. The host timestamps both sides of each guest call. The two
readiness samples bound the clock offset within the call duration. Allow
for that uncertainty when comparing events. For power-off, the actor marker
records the scheduled method and the host records when it observed Lima's
stopped status. A preflight refusal or interruption
can leave partial evidence. The fault logs record injection and cleanup.
Capture workload, packet delivery and control-plane outcomes separately
for any D106 run.

## Cut deployed phase 1 groups

Use the phase1 profile and the dedicated lab home. Pass two disjoint,
comma-separated lists of full slot names and a [deployment topology
record](../tools/lab/cluster.md#record-the-fault-topology). The lab reserves
the union of affected ordered pairs before it contacts any guest. A
conflict refuses the entire cut. Individual guest rules apply in separate
transactions. Use the UTC events in each guest log to find the interval
when all sides of the cut were active.

```bash
tools/lab/lab fault-group cvl-lab-c1,cvl-lab-c2 cvl-lab-c3,cvl-lab-c4,cvl-lab-h1 \
  paths "$RUN/fault-topology.json" "$RUN/split" 60
```

| Mode | Effect |
| --- | --- |
| `paths` | Block both directions on the selected user-v2 address pairs and on the recorded WireGuard UDP paths. Raft listener traffic has dedicated counters. Other pairs keep their paths. |
| `paths-one-way` | Block packets from the first group to the second on the same paths. Losing TCP acknowledgments or WireGuard handshakes can still break application delivery in both directions. |
| `raft-requests-one-way` | Control slots only. Suppress every application request from the first group (A) to the second (B) before transmission while the cut is active. B can still request work from A and receive replies over the shared session. |

| Frame | Direction and effect |
| --- | --- |
| Requests `Append`, `Vote`, `Progress`, `ActiveLeafPin`, `Barrier`, `Propose`, `MeshReadBack`, `Voters`, `SnapshotBegin`, `SnapshotChunk`, `SnapshotFinish` | Suppressed A→B and passed B→A. This includes AppendEntries heartbeats and snapshot bytes. Suppressed calls hit their normal timeout. |
| Replies `Vote`, `Append`, `Boundary`, `Progress`, `ActiveLeafPin`, `Outcome`, `Voters`, `Snapshot`, `Unit`, `Refused`, `Deferred`, `MissingHistory`, `Failed` | Pass in both directions. A→B replies complete requests that B initiated. |
| `Keepalive` | Passes in both directions to keep the shared session open. |

The actor daemon journals each A→B frame it passes while the cut is
active, with the cut ID, peer, frame class, type and UTC timestamp.
Suppressed requests also produce per-frame journal entries. TLS, TCP and
WireGuard carry the permitted traffic under their usual rules.

Use a phase1 build that includes `lab-raft-faults` for the message cut.
Set `CANAVERAL_LAB_RAFT_CUTS=1` in the control daemon units before starting
them. For a managed unit, install the seed and each control join with
`"lab_raft_cuts": true` in the network settings, as described in
[the lab-only settings](../src/apps/daemon/install/INTEGRATION.md#install-a-member-into-an-existing-cluster).
The installer then writes that line into the unit it owns. The guest
checks the running executable and the opt-in. The marker for each target
expires against guest uptime, including when a worker cannot remove it.
For packet cuts the kernel expires the set entries. The transient units
remove only their own rules or markers.

Use the cut ID printed by the command to request early recovery from a
second terminal with the same lab profile and home. The command waits for
the original controller to confirm cleanup. SIGINT and SIGTERM to the
controller also attempt to stop its submitted workers and release its
reservations. The controller bounds the wait for each batch of guest
calls, terminates timed-out local SSH jobs and records the timeout.

```bash
tools/lab/lab fault-heal "$CUT_ID"
```

Save `run.log`, `topology.json`, all slot logs, and the daemon journals for
message cuts with the proof. The harness logs and topology
contain the exact selection and semantics, host timestamps for SSH calls,
guest UTC and uptime markers, and the available rule counters. The
controller releases reservations after cleanup has been attempted. If a
guest becomes unreachable, record the failure and the independent expiry
deadline. Confirm recovery before using the same pair again.

## Reproduce the Linux suites

These suites use `tools/ci/host-executor-fixture.sh`, the
`canaveral-network` crate and the daemon `mesh_linux_wire` test. Each
command resolves REF and checks the files its suite needs before syncing,
and names any that are missing. The coverage IDs for these commands record
only the stubbed dispatch; the suites themselves run in their own hosted
jobs.

Run the hosted `Linux mesh wire` steps from a trusted source ref. The command
archives that ref into a running guest and runs the portable checks, wire
fixture, enrolled daemon fixture and coverage check there. Guest provisioning
already installs the job's `iproute2`, `tcpdump`, `wireguard-tools`, and `xxd`
packages. The fixtures need Linux 6.6 or later with WireGuard, TCX and BPF
including `BPF_PROG_RUN`. They obtain `CAP_NET_ADMIN` and `CAP_BPF` inside
the guest, mount private bpffs and use private lock directories.

```sh
tools/lab/lab mesh-native cvl-lab-c1 /path/to/mesh-worktree REF
```

For the hosted **Project network packets (Ubuntu)** fixture, use a running
cluster-profile guest with `iproute2`, `nftables`, `conntrack`,
`iputils-ping`, `iputils-arping` and `tcpdump`. Run one fixture at a time
per guest and select a trusted ref. The command replaces the guest source
with a Git archive, reuses the guest-only Cargo cache and lets the fixture
enter its privileged namespaces inside the guest.

```sh
tools/lab/lab networks-native cvl-lab-c1 /path/to/networks-worktree REF
```

For the hosted **Enrolled Linux container executor (Ubuntu)** fixture,
use a running cluster-profile guest with `iproute2`, `nftables`,
`conntrack`, Go and OpenSSL. The fixture uses a private containerd socket,
test daemons, and a disposable network namespace. The harness archives the
trusted ref and supplies guest scratch space for the fixture.

```sh
tools/lab/lab executor-native cvl-lab-c1 /path/to/executor-worktree REF
```

The harness does not check refs for the QEMU and installer trials. For
QEMU, follow the verification section in `src/core/compute/backends/vm/README.md`
on the driver ref. Build the helper and native test as the Lima user. Run
the native test with a KVM-capable identity, a checksummed raw base, an
ARM64 kernel and initramfs with a serial readiness marker. A delegated cgroup v2 subtree adds a check on
the placement of QEMU and its watchdog. The installer uses a fresh
systemd guest and the commands in `src/apps/daemon/install/TRIAL.md`
on the installer ref.

## Phase 0 Linux installer trial

Use a clean Linux x86-64 or arm64 guest with systemd as PID 1, glibc 2.36 or later
and a disk that persists across reboot (D108). For x86-64 on Apple silicon use
full x86-64 system emulation. An arm64 guest running a translated CLI cannot
exercise the x86-64 system service lifecycle.

1. Check host CPU, memory, load and free disk space including existing VMs.
   The [x86-64](rc1-linux-installer.md) and [arm64](rc1-linux-arm64-installer.md)
   RC1 trials each used 2 vCPUs, 4 GiB RAM and a 12 GiB virtual disk.
   Use a private working disk, no host shares and
   loopback-only management access. Verify the image checksum, guest
   architecture, service manager and an unused port 8080.
2. Inside the guest, [verify the published download](releasing.md#verify-a-download)
   with cosign for the exact tag. Compare the installer with the tagged
   script and retain both verified executables outside the install directory.
   For RC1 run `sh install.sh --version 0.10.0-rc.1` with signature checks on.
3. Follow [Install and inspect](../src/apps/daemon/install/TRIAL.md#install-and-inspect).
   Confirm the same PID on reinstall. Record `btime` from `/proc/stat` and
   compare `/proc/sys/kernel/random/boot_id` across a full guest reboot.
   Require a later boot time, changed boot ID, automatic service startup
   and the original setup file before redeeming it once. Check CLI login
   and status, then [remove](../src/apps/daemon/install/TRIAL.md#remove)
   with the external daemon, verify the same installation ID after reinstall
   and confirm purge. Power off and discard the trial guest.
4. Record the platform, emulation, resources, UTC observations, tag,
   revision, archive digest, signature verification and lifecycle results.
   Omit credentials and private identifiers. Link the record and revision
   in the [matrix](evidence.md#matrix) with `linux-x86_64-vm` or `linux-arm64-vm`
   and both boot times in the [required format](evidence.md#how-it-is-checked).

## Phase 0 macOS installer trial

Use one disposable macOS 15 or later VM on Apple silicon for the 0.10.0
single-node installer proof (D107). The guest has its own system accounts,
launchd and persistent disk. Run every installation, reboot and removal
step inside that guest. Keep the host and other guests untouched.

On the host, check the budget immediately before provisioning the VM.
Supply a trusted read-only restore image on an external disk.

```sh
tools/lab/apple-host installer-plan "$IPSW"
```

The default plans for 4 vCPUs and 8 GiB. If the restore image and runner
both support 2 vCPUs and 4 GiB, configure that exact size and run
`tools/lab/apple-host installer-plan "$IPSW" --compact` instead. Both plans
are read-only. Require a passing check for the size you will actually boot.
Keep the same host and disk reserves for either size.

For a new working copy of a clean, stopped VM that has already been
restored, check its read-only external 40 GiB raw disk before copying it.
For example, for the smaller allocation run

```sh
tools/lab/apple-host installer-plan --from-disk "$BASE/disk.raw" --compact
```

This checks capacity only. Verify the base's provenance and that it has
never run the trial. Copy the disk and matching VM metadata into a fresh
private directory under `/private/tmp`, compare them with the stopped
base and boot only the working copy. Never run two copies of the same
VM identity together. If the run stages an IPSW, use the restore plan.

| Resource | Required headroom |
| --- | --- |
| CPU | Count active Lima vCPUs, add the selected guest vCPUs and leave 4 logical CPUs for the host. Resolve unknown VMs first. |
| Memory and load | Normal memory pressure, at least 40% projected free after allocating the selected guest memory, and one-minute load below 12. |
| Internal disk | Allow 40 GiB for the guest disk, 1 GiB for work space under `/private/tmp` and 25 GiB free. A restore also needs room for a full IPSW copy. |
| External disk | Leave 100 GiB free after allowing 40 GiB for a stopped disk and 1 GiB of work space. |

1. Use a private console or, on macOS 27 or later with a compatible runner,
   Apple Virtualization first-boot provisioning with guest SSH. Verify
   access after reboot. Check restore compatibility, use a fresh disk,
   guest-only administrator credentials and outbound NAT without host
   mounts. The `tools/lab/apple` lifecycle rehearsal lacks the interactive
   guest access this trial requires.
2. In the guest, install cosign and [verify the published download](releasing.md#verify-a-download)
   using the exact RC tag, for example `v0.10.0-rc.1`. Check the archive
   digest and compare `install.sh` with the script at the tagged revision.
   Keep both verified executables from the macOS arm64 archive outside
   the installation directory.
3. Follow [Install and inspect](../src/apps/daemon/install/TRIAL.md#install-and-inspect).
   For the first install use `sh install.sh --version 0.10.0-rc.1` for RC1
   with signature verification enabled. Compare the installed daemon with
   the verified copy. Check account ownership, API and service status and
   the unchanged PID on reinstall. Record `sysctl -n kern.boottime` before
   and after rebooting **the guest**. Require a changed boot time, automatic
   service startup and the original setup file before redeeming it once.
   Verify CLI sign-in and status. A service restart alone cannot prove this.
4. Follow [Remove](../src/apps/daemon/install/TRIAL.md#remove) with the
   external `./canaverald` for the tested version. Verify reinstall retains
   the installation ID, then purge and confirm removal. Shut down the guest.
5. Write a Markdown trial record under `docs/`. Include the runner, host
   and guest OS versions, allocation, redacted `installer-plan` output,
   UTC times, release tag, revision, archive digest and cosign result.
   Record both guest `kern.boottime` readings, the PID before and after the
   first reinstall, the installation ID comparison after removal and
   reinstall, and the result of every lifecycle check. Omit credentials and
   private host identifiers. After success, link the record and revision
   from the `installer` / `macos-arm64` [matrix cell](evidence.md#matrix)
   as a `trial record`. Include `macos-vm` and both `sec` values in the
   [required format](evidence.md#how-it-is-checked).
   Run `node tools/ci/check-evidence.mjs --release 0.10.0`
   to check the remaining independent requirements.

## Rehearse Apple virtualisation

The rehearsal builds against the `SupervisorToken` type in `canaveral-vm`.
The macOS examples also build against main's `MacOs*` restore and
installation types. The command still checks REF for these types before
building, signing or writing evidence, and stops on a ref that lacks them.

Run `tools/lab/apple /path/to/worktree REF /path/to/private-evidence [MODE]`
as a non-root user in an operator-approved macOS login session. Supply
the development identity through `CNV_APPLE_SIGN_IDENTITY` in that session.
Use `CNV_APPLE_SIGN_KEYCHAIN` if a specific keychain is required. The command
requires an Apple silicon Mac, Xcode, the ref's Rust toolchain, `jq`, and
`qemu-img` (or its path in `CNV_APPLE_QEMU_IMG`). It prints
memory pressure, load, and free disk and needs normal pressure and at least
40 GiB free. Use an empty private evidence directory outside Git worktrees.

The command builds the driver and helper from an archive of the selected
ref. It verifies the Ubuntu ARM64 disk, kernel and initrd from the same
release pinned above, and verifies the helper's development signature and
virtualisation entitlement. The guest has no network interface. A serial
root mount followed by systemd or an explicit guest readiness marker
establishes guest boot. A throwaway guest echo server tests the helper's
local vsock relay. A missing reply fails that proof, while the command
continues through the deadline and cleanup checks.

The default `exchange` mode sends and receives bytes, then closes the relay.
`half-close` keeps the host read half and guest write half open until fencing.
`late-close` closes the relay about 600 ms before the deadline and then kills
the launcher. `control` boots without a socket device. `all` runs the four
cases sequentially with one build and stops the sequence if runtime cleanup
is unproven. Each case records continuous-clock timings and keeps the stop
proof it accepted with the helper's process record. A case passes only when
that proof names the run's generation and the helper PID recorded for it, the
rule the driver applies. Any fence events the helper writes to Unified Log
are captured with UTC timestamps as supporting evidence; the helper on main
does not log them, so their absence is noted in the cleanup log and does not
fail the case.

Except in `late-close`, the launcher is killed two seconds before the armed deadline. A
framework stop proof for the run's generation and recorded helper, observed
after the deadline and within five seconds of the launcher kill, establishes
independent fencing in this trial. A fresh
driver checks durable stop evidence before removal and checks for empty
inventory. If framework stop cannot be proven, the command retains the runtime
directory and reports its path. This rehearses post-deadline recovery, with the original
launcher gone. Successful live reattachment, EFI, host sleep,
bridged networking, timing guarantees under load and independent-machine
acceptance require other trials.

### Protected renewal on an Apple host

The [separate supervisor test](../src/apps/daemon/src/node_enrolment/vm_placement_tests/process/apple_tests.rs)
uses an Apple silicon Mac, a development-signed helper and the same
isolated Linux guest as the echo rehearsal. It needs no host sleep
or guest network. The four launcher-loss modes do not include renewal.

The test checks the base disk, kernel and rehearsal initrd against
their SHA-256 pins before launch. The operator must keep the staged
files private and unchanged for the whole run. The test controller
delivers a fresh grant over mutual TLS. The supervisor must observe the
same generation running and a second guest echo after the original
deadline and before the renewed deadline. It then withholds ticks and
requires the matching framework proof and a stopped observation within
the renewed completion bound. The proof names the helper and generation.
It carries no boot timestamp. The 25 ms polling interval and scheduling
delay limit what the first observation can establish about stop time.

On an approved host, run the following command with the same signing
identity and guest prerequisites as the launcher-loss rehearsal.

```sh
tools/lab/apple WORKTREE REF EVIDENCE_DIRECTORY renewal
```

The `renewal` mode runs separately from `all`. It checks the exact test
entry and grades the child and parent results together with one timing
record. Keep the test listing and full test log with the receipt.
The runner rechecks all three media digests after a successful test.
It allows up to five seconds for two consecutive process listings
without a private helper or test runner. An interrupted or uncertain
cleanup retains the private working directories for inspection.

To run the ignored test directly with previously staged inputs on an
approved host, pass `CNV_APPLE_DRIVER_RENEWAL=1`,
an absolute `CNV_APPLE_HELPER` path and a private `CNV_APPLE_ARTIFACTS`
directory containing `base.raw`, `raw.sha256`, `kernel` and
`rehearsal-initrd`. Set `CNV_APPLE_BASE_SHA256`, `CNV_APPLE_KERNEL_SHA256`
and `CNV_APPLE_INITRD_SHA256` to the corresponding digests.

```sh
cargo test --locked -p canaverald --features native-host-fixture --bin canaverald -- \
  --ignored --exact --nocapture --test-threads=1 \
  node_enrolment::control::renewal_tests::vm_placement_tests::process::separate_supervisor_echoes_past_the_first_lease_after_renewal_then_confirms_apple_framework_stop
```

Keep the final test result with the `APPLE_RENEWAL` boot-clock line.
The line precedes supervisor confirmation and cleanup. This exercise
does not qualify an installed Mac host, multi-machine timings or a
controller handover between machines.

### Maintenance and elections on an awake Apple host

The [single-Mac results](../tools/lab/cluster-results.md#supervised-apple-host-on-21-december-2026)
use the physical Mac as the VM host. Keep it awake with the approved
Linux lab guests running alongside it. Use the same media and signing
prerequisites as for [renewal](#protected-renewal-on-an-apple-host).
Run one trial at a time. Use a new private evidence directory outside
the checkout for each invocation.

```sh
tools/lab/apple WORKTREE REF EVIDENCE_DIRECTORY maintenance
```

This mode reuses one test build, signed helper and Linux image across
three separate guests. Each case gets fresh supervisor and controller
directories. The four modes selected by `all` remain unchanged.

| Case directory | What must happen |
| --- | --- |
| `maintenance-pre_ack` | Control ends the relay before it receives the last acknowledgement. The guest answers past the first lease and stops on the renewed ordinary deadline, before the proposed extension. |
| `maintenance-extension` | The supervisor installs the activation. With no further grant, the same guest answers after ordinary completion and stops on the extension. |
| `maintenance-restart` | The test voter closes its store and listener. The guest answers after ordinary completion. The voter reopens the store, wins a higher term and renews the same execution. The guest answers past maintenance completion, then stops at the renewed deadline. |

Keep the exact test listing, `libtest.log`, `maintenance.txt` and
`cleanup.log` for each case. The [grader](../tools/lab/apple-maintenance.mjs)
checks the child and parent results, which relay can exit normally and
the order of the deadline, echo and stop observations. An uncertain
cleanup blocks the next case. Check the command's exit status as well as
the timing records. The test relay and assumed clock limits cannot clear
a production shutdown.

For the four-voter election case, use the direct renewal inputs above
and a private `CNV_APPLE_DRIVER_SCRATCH` with a short absolute path.

```sh
cargo test --locked -p canaverald --features native-host-fixture --bin canaverald -- \
  --ignored --exact --nocapture --test-threads=1 \
  node_enrolment::control::renewal_tests::vm_placement_tests::process::election::separate_supervisor_echoes_past_the_first_lease_after_an_elected_leader_renews_then_confirms_apple_framework_stop
```

Keep the two successful libtest summaries, the `APPLE_ELECTION` events
and the `APPLE_RENEWAL` record. Four SQLite voters share a process and
an in-memory Raft network. The original leader must refuse the guest's
request after the cut. The elected voter must renew that exact request
in a higher term. After the host installs that renewal, cut the new
leader off in both directions. It must refuse the supervisor's second
challenge. Every voter must retain the first renewal as its cutoff,
and the supervisor must keep its deadline. Check the guest echo,
framework stop, report and permit release under the next leader.
Control records the stop report's arrival time when it reads the report
and prints that event after the supervisor process exits. This keeps
the child's test summary intact. The test pins the voter set. Use the
Linux rehearsal for a membership change with active host-loss detection.

For a move between Apple and nested KVM, follow the
[mixed-owner procedure](../tools/lab/cluster.md#move-between-an-apple-host-and-nested-kvm).

### macOS restore guests

Fetch the IPSW to an empty private evidence directory. The fetch command
uses the host framework’s `VZMacOSRestoreImage.latestSupported` HTTPS URL
on Apple’s servers. It checks the advertised byte count against the disk
budget before downloading. It then verifies the downloaded size and reads
the image with the framework to check its build, version and hardware
requirements. It records the SHA-256 and retains a read-only IPSW. Use
a separate empty evidence directory for the install rehearsal.
Set `CNV_APPLE_MACOS_WORK_ROOT` on fetch to retain the IPSW on an external
volume while keeping verification evidence internal. The fetch checks both
volumes and publishes the image after size, framework metadata and digest
verification.

```sh
tools/lab/apple macos-plan FREE_KIB IPSW_BYTES
tools/lab/apple macos-split-plan INTERNAL_FREE_KIB EXTERNAL_FREE_KIB IPSW_BYTES
tools/lab/apple macos-copy-plan INTERNAL_FREE_KIB EXTERNAL_FREE_KIB DISK_BYTES
tools/lab/apple macos-fetch /path/to/private-fetch-evidence
tools/lab/apple /path/to/worktree REF /path/to/private-run-evidence macos RESTORE_IPSW SHA256
```

The download plan reserves a 40 GiB sparse guest disk at its full size,
1 GiB for working files, the IPSW and a 25 GiB free-space floor. The
launch plan accounts for the IPSW already on disk. Keep the IPSW, builds,
runtime and retained disk on the same APFS volume. The harness requires
a successful same-volume `clonefile` for the staging copy. The harness
probes the signed helper with `--restore-staging-policy clone-only` and
sets `staging_policy: "clone-only"` in the restore spec.
Clone refusal stops the rehearsal. Run one rehearsal at a time with no
other macOS guest running. Preflight records the name, CPU count and
memory allocation of active Lima Linux guests without changing them.
It refuses a VM it cannot identify as a Lima Linux guest. Reserve 8 GiB
per planned guest, up to two, and require at least 40% projected free
memory and a one-minute load below 12. On a memory or load miss, sample
again each minute for up to 15 minutes.

The macOS runner uses an optimized build because the driver verifies the
full IPSW for each admission.

Set `CNV_APPLE_MACOS_WORK_ROOT` to an external scratch directory containing
the public IPSW, and optionally `CNV_APPLE_MACOS_BUILD_ROOT` to a separate
build directory on that volume. The split budget reserves 100 GiB free
externally plus working files and room for one retained disk. The driver
keeps its active disk, restore staging and private control files in the
same instance directory, so those stay on the internal volume with the
journal and evidence. The internal budget reserves 25 GiB free, the disk,
working files and one full restore copy. The split path uses
`copy-fallback` because both helper staging destinations are internal.
Set `CNV_APPLE_STAGE_RESTORE_INTERNAL=1` to make the budgeted full copy
once before running the driver. The harness guards the copy on both
volumes, verifies its digest and probes an APFS clone on the internal
volume. The driver receives that internal image with `clone-only`.
The external volume holds the
public inputs and unsigned build output. Copy the helper and runner back
to private scratch before signing and running them.

Before provisioning, you can check the shape of the slot files of the
account you are logged in as.

```sh
tools/lab/apple-host slot-preflight
```

The check is opt-in and read-only. It looks under `$HOME` for the journal
`.canaveral-macos-slots/slots.json` and, in
`.canaveral-macos-slots.ownership`, the anchor `owners.json` and the
`lock` file. It prints no record contents. It reports entries that are
missing, unreadable, symlinked, of the wrong type, owned by another account
or open to other accounts, and records that are invalid, lack `journalID`
or `boot`, disagree or hold reservations. Matching legacy records with no
reservations still fail, because the helper refuses them.

Exit status 0 means only that the files are eligible for helper
verification, 1 that they are not and 2 that the check could not run. The
check takes no lock, so a helper writing at the same time can make it fail.
It reads no kernel watermark, host or boot identity or process list, and it
does not repeat the helper's open-time protection against replaced files.
An empty file or reservation list grants nothing. The helper finds the home
directory from the account record, so run the check with `HOME` unchanged.
The check repairs nothing. See
[macOS install and slot recovery](../src/core/compute/backends/vm/providers/apple/macos-guests.md).

To provision slots, set `CNV_APPLE_INIT_MACOS_SLOTS=1` after accounting for
all local guests and disk writers. Set `CNV_APPLE_MACOS_ROOTS_FILE` to a
private JSON file with `{"roots": [...]}` containing the absolute paths of
all existing Apple driver pools for the account. The harness adds its new
root. An existing journal requires separate operator reconciliation before
provisioning. Successful
provisioning with the current helper verifies access to its boot-bound
POSIX shared-memory watermark.

The download and installer record free disk space about every 20 seconds.
Below 15 GiB, the fetch stops the transfer and removes the partial file.
During installation the harness stops the guest through the driver and
keeps the evidence. With split storage it checks both volumes, with a
15 GiB internal stop threshold and a 100 GiB external stop threshold.
It also stops the guest if the install exceeds 90
minutes. If the framework refuses the 40 GiB disk, report the requested
minimum if available and leave the disk size unchanged.

The install milestone is the driver's generation-matched `Installed`
outcome from `observe_macos_install`. The harness records `InstallFailed`
with its typed reason and `InstallCancelled` as terminal outcomes. The
driver checks live helper evidence before reporting an in-progress receipt.
The harness records `mac_os_install_outcome_unavailable` and retains
the media for inspection when installation lacks an `Installed` receipt,
even if a separate stop is proved. After
`Installed`, the harness starts the guest, observes `Running` for
60 seconds, pauses it and resumes it. It kills the launcher before expiry,
checks that the stop proof names the generation and its recorded helper PID, and restarts the same instance
with a fresh generation while checking continuity of the disk, auxiliary
storage and machine identifier. Admission uses that instance and a second,
configured but uninstalled guest in a separate root. The third request
must return the typed limit refusal. With proved stops, the harness retains
one installed disk at `macos/installed.raw` in the evidence directory.
With split storage it exports that disk after stop proof and cleanup,
verifies its digest, and records the external path in the cleanup log.
The retained disk is an artifact of that instance.

The private evidence includes per-PID install NDJSON from Unified Log, any
fence events the helper logs, driver stop replies and the timestamps of
stop proofs that match both generation and helper PID. A build read from inside the guest needs an existing guest
access path. The default isolated, headless rehearsal has neither network
access nor an agent connection.

This rehearsal exercises framework lifecycle observations on one Mac.
Guest-side readiness, vsock listener provisioning and unattended
first-boot setup are out of scope.

## Check a planned VM move locally

With the Rust dependencies cached, run the placement tests from the
repository root. They need loopback sockets and start no lab guests.

```sh
cargo test --locked --offline -p canaverald --bin canaverald \
  node_enrolment::control::renewal_tests::vm_placement_tests -- --test-threads=1
```

The single-voter move test enrols two host identities. It starts
and renews a VM on the first host, commits a drain and lets the lease
expire. Control refuses to release the reservation until it receives the
matching stop report. The test then starts the same workload with a fresh
permit and run UUID on the second host and retries the first report.

The four-voter tests use four SQLite stores and two host identities.
Each voter pins the same stable membership before launch. In the planned
move, the test waits for the source to halt, opens an mTLS connection to
the leader, then splits the Raft transport two against two. The leader fails
a quorum read and must answer the stop request with `Unavailable`. Every
replica retains the log position at which it confirmed the source admission.
The other three voters elect a successor while the old leader remains
isolated. The successor still requires the source stop before reassignment.
After the destination renews, the old leader reconnects and the test checks
both admissions on every replica.

Three more tests partition the original leader while the source VM is still
running. Add `--nocapture` after `--test-threads=1` to see voter indices,
terms and simulated nanoseconds from each run's last granted heartbeat.
The host clocks are independent. Compare the send and halt for the same
run UUID.

| Raft traffic cut | Expected observation |
| --- | --- |
| Both directions between the leader and all three peers | The old voter still considers itself leader. The other three elect a new leader in a higher term. |
| Only traffic from the leader to its peers | The three peers elect a successor and the old voter steps down before the next heartbeat. |
| Isolate two leaders in turn, restoring all links in between | The intermediate leader renews the same VM before losing its own majority. The VM runs past the first grant's deadline and stops at the second. |

For each cut the host keeps an mTLS connection open to the old leader.
The test allows four seconds for election and role checks so the heartbeat
exchange fits in the six-second session. The supervisor then records a
new challenge. The old leader
must reply with a renewal refusal. The listener can refuse while loading
its snapshot, so the test also sends the same challenge directly through
the renewal handler with the pinned checkpoint. It checks that a quorum
read fails, the signer stays idle and the grant cutoff is unchanged.

For successive elections the host submits the first refused challenge
to the new leader over mTLS. The test checks the signed grant against
that voter's own committed record, including the term and pinned roster.
All four stores must apply the renewal before the second cut. The host
then sends a fresh challenge with the higher term as its floor. Both
majorities must refuse to release the running VM's reservation.

The test delivers the last successful grant one simulated second after
the host sent its request. The supervisor still answers one nanosecond
before the 90-second deadline measured from that send. It confirms the
exact generation stopped at the deadline. The majority requires the stop
report before releasing the reservation to move the VM.

The tests select the elected endpoint for each host. Enrolment traffic
uses loopback mTLS. Raft uses an in-memory transport, and the VM driver
and its clock are simulated. The source remains available to report its
halt. Real guest placement, host loss, nested KVM and failover timing
still require separate rehearsals under D106.

## Check VM expiry in a separate process

The local placement suite above also starts a child process with the
in-memory driver. The parent runs one SQLite Control voter and contacts it
over loopback mTLS as a separately enrolled host. The child owns the VM,
verifies both signed grants and checks the renewed deadline. The parent
then closes its end of the socket for writing. It stays alive to forward
the child's stop report. Control must keep the reservation until it commits
that report.

The Linux variant is ignored by default. Run it only on an approved
disposable KVM worker as an unprivileged user with read and write access
to `/dev/kvm`. It needs a private writable `/tmp` and starts one VM with
one vCPU, 1 GiB of RAM and no network. Use trusted, immutable inputs,
verify their digests before the run and record them with the source
revision. Build the helper at that revision with
`cargo build --locked -p canaveral-vm --example qemu-helper`.

| Environment variables | Required values |
| --- | --- |
| `CNV_QEMU_SYSTEM`, `CNV_QEMU_IMG`, `CNV_QEMU_HELPER` | Absolute paths to native QEMU for the host architecture, qemu-img and the watchdog helper |
| `CNV_QEMU_BASE`, `CNV_QEMU_BASE_SHA256` | Absolute path to a nonempty raw base with all write bits cleared and its SHA-256 in hexadecimal. The driver checks this digest. |
| `CNV_QEMU_KERNEL`, `CNV_QEMU_INITRD` | Absolute paths to a matching direct-boot kernel and stateless initramfs |
| `CNV_QEMU_CMDLINE` | Kernel arguments for the guest serial console, for example `console=ttyAMA0 rdinit=/init panic=-1` on ARM64 |
| `CNV_QEMU_SERIAL_MARKER` | The complete line printed by the guest's init program, `CANAVERAL_PHASE1_BOOT_` followed by the media's 64 hexadecimal digest characters. Keep the guest alive afterwards. |

With the inputs exported, run this single test and retain its output.

```sh
cargo test --locked -p canaverald --features native-host-fixture --bin canaverald \
  node_enrolment::control::renewal_tests::vm_placement_tests::process::separate_supervisor_confirms_real_kvm_watchdog_halt \
  -- --ignored --exact --nocapture --test-threads=1
```

Require the boot marker within 30 seconds of the first request. The
child renews at least 12 seconds after that request. Each lease lasts 90
seconds from send. With supervisor ticks withheld, the child checks QEMU
status for that generation after the first deadline. It then leaves the
driver lock free and checks for the watchdog's matching halt record by
the renewed deadline plus 2.2 seconds. It must observe `Stopped` before
the next tick. The timestamps measure observations on the worker's boot
clock. They do not measure the last guest instruction.

If cleanup cannot verify disposal, retain the printed private directory
for recovery and check the disposable worker before reuse. This test
does not exercise a daemon crash, network partition, replacement host or
platform timing qualification. The phase 1 trials still need timestamps
from both sides.

### Crash before the last maintenance acknowledgement

A second ignored Linux test reuses this harness for the
[D118](architecture.md#decision-log) boundary. Run it on the same kind of
worker, with the same inputs and build, as a separate run.

```sh
cargo test --locked -p canaverald --features native-host-fixture --bin canaverald \
  node_enrolment::control::renewal_tests::vm_placement_tests::process::pre_ack::real_kvm_keeps_the_ordinary_lease_when_the_relay_dies_before_the_last_acknowledgement \
  -- --ignored --exact --nocapture --test-threads=1
```

The test starts two child processes: the supervisor, and a relay that
carries every frame between it and Control. After the renewal, the
supervisor durably prepares the deadline of an offer that Control commits
in its replicated store. The offer names this host and a second enrolled
host. With that host's acknowledgement missing, the store client declines
to propose activation. Control then kills the relay with `SIGKILL`. The
supervisor must see its channel close, keep the renewed deadline in its
durable record and its arm, and let the QEMU watchdog halt the run within
the same window as the renewal test, long before the prepared deadline. It
confirms the expiry and an empty scope. Control keeps the reservation
until it commits that report and sees no activation.

The native output includes the QEMU observations and the prepared and
armed deadlines. A portable test runs the same relay crash with the
in-memory driver. In both tests the supervisor and control processes
outlive the relay. Each uses a synthetic bound and calls the supervisor binding's
maintenance operations directly, without the session worker, its socket
or its gate. No supervisor runs for the second host. The relay only
copies bytes. The supervisor writes its stop report to a private file,
which Control reads after the supervisor exits. Nothing here opens
maintenance in a shipping build.

### Installed extension without control

A third ignored Linux test reuses the same three processes for the other
side of phase 1 item 10: a committed maintenance extension keeps the same
guest running with Control unreachable for longer than the ordinary lease.
Run it on the same kind of worker, with the same inputs and build, as a
separate run.

```sh
cargo test --locked -p canaverald --features native-host-fixture --bin canaverald \
  node_enrolment::control::renewal_tests::vm_placement_tests::process::extension::real_kvm_outlives_the_ordinary_deadline_on_an_installed_extension_without_control \
  -- --ignored --exact --nocapture --test-threads=1
```

Control enrols one host and commits an offer naming only that host's
maintenance request, for 120 seconds. After the renewal the supervisor
durably prepares the offer and returns its acknowledgement. That one
acknowledgement completes the offer, so the store commits the activation.
Control relays it with a fresh solicitation ID, and the supervisor
installs it. The supervisor's confirmation must name the committed offer
and activation, the request and the prepared deadline. Its authority,
confirmed arm and durable record must all carry that deadline before
Control kills the relay with `SIGKILL`.

Here, unavailable control means the relay is gone. It was the
supervisor's only channel to Control, so no renewal, offer, activation or
solicitation can arrive, and Control sends nothing more. Control's store
keeps running only to hold the reservation and to take the stop report
after the supervisor exits.

Both deadlines are on the supervisor's continuous clock. The ordinary
lease lasts 90 seconds from the renewal's send. The extension runs 120
seconds from the maintenance request, less the synthetic one-second bound
for lost time. Its due time therefore falls about 27 seconds past the
ordinary completion bound, which is the ordinary deadline plus 2.2
seconds. Supervisor ticks are withheld. Once the ordinary completion bound
has passed, the child must see QEMU report `Running` for the same
generation. It then waits for the watchdog's halt record for that
generation. The record must appear no earlier than the extended due time
and no later than the extended due time plus 2.2 seconds. The child must
then observe `Stopped` before the next tick. The supervisor confirms the
expiry and an empty scope. Control keeps the reservation until it commits
that report, and it still sees the one activation. A run lasts about three
minutes on the worker. The timestamps record observations on the worker's
boot clock, not the last guest instruction.

The extension is kept short so that the run can wait it out. The stop at
the new cutoff comes from the watchdog. It is not a normal stop requested
during the extension. A portable test runs the same sequence with the
in-memory driver:

```sh
cargo test --locked -p canaverald --bin canaverald \
  node_enrolment::control::renewal_tests::vm_placement_tests::process::extension::separate_supervisor_outlives_the_ordinary_deadline_on_an_installed_extension_without_control \
  -- --exact --nocapture --test-threads=1
```

The stand-ins from the previous test apply here too. The supervisor
rebuilds the verified offer and activation from the relayed fields itself,
without the session worker, its socket, its gate or the host coordinator.
The solicitation ID is a fresh UUID, not one issued by the store's planned
shutdown gate, and nothing counts the confirmation at that gate. These
tests do not show a planned shutdown, qualified maintenance timing or
permission to run with maintenance open. They do not cover a daemon crash
or the return of Control.

### Live session and the planned shutdown gate

A fourth ignored Linux test exercises the live session's run loop, worker
thread and private Unix socket with the native QEMU driver. Run it
separately on the same kind of worker, with the same inputs and build.

```sh
cargo test --locked -p canaverald --features native-host-fixture --bin canaverald \
  node_enrolment::supervisor::sessions::live::tests::maintenance::socket::kvm::a_native_session_installs_a_store_activation_and_outlives_its_ordinary_lease_without_control \
  -- --ignored --exact --nocapture --test-threads=1
```

The test runs in one process. The session's placement manifest pins the
same base, kernel and initramfs. The base keeps its exported digest. The
kernel and initramfs are pinned to the bytes read at the start. The
session opens the driver on the worker's boot clock, as the separate
supervisor tests do, and launches the exact execution the replicated store
admitted, under the signed initial grant. Over the socket, the session
then returns a maintenance request and prepares the store's committed
120-second offer. The store commits the activation and issues a planned
shutdown solicitation. The session installs the deadline through its
confirmed arm and answers. The store's gate counts that answer. It still
refuses to clear because no qualified shutdown timing exists.

Control then sends nothing more. Past the ordinary completion bound, the
session and QEMU status through the token-scoped driver must both report
`Running` for the same generation. Every subsequent sample before the
installed due time must still report `Running`. A `Stopped` observation
for that execution must arrive between the due time and six seconds
after the installed completion bound. The extra six seconds allow for
the driver's response. The durable upper bound on last execution must
fall inside the original stop window. Neither the samples nor the upper
bound establish the exact instant QEMU stopped. The session's own ticks
continue, so either the supervisor or the QEMU watchdog may end the run.
The test prints a count and boot-clock times. It ends the socket worker
and waits for the run to release its slot before disposing of any instance
through that slot's supervisor token. If that fails, it keeps the private
directory and reports its location.

The fixture signs the initial grant, constructs the launch admission and
supplies mesh read-back. It also supplies the maintenance clock bound,
controller clock samples and the relay between the session and the store.
It does not authenticate that relay. The VM has no serial log, so no boot
marker is read. With `CNV_QEMU_CGROUP` exported, the scope check reads the
launch's own cgroup. Without it, the unscoped fixture has no scope, and
the check accepts the driver's `Stopped` report for that generation. This
does not enable maintenance in a shipping build. It shows no planned
shutdown, qualified timing, daemon crash or return of Control.

### Ordinary renewal after an installed extension

Run the portable test with loopback available. The second command needs
the same unprivileged Linux KVM worker and `CNV_QEMU_*` media as the
live session test above.

```sh
socket=node_enrolment::supervisor::sessions::live::tests::maintenance::socket
cargo test --locked -p canaverald --bin canaverald \
  "${socket}::ordinary_grants_resume_on_the_same_generation_after_an_installed_maintenance_extension" \
  -- --exact --test-threads=1
cargo test --locked -p canaverald --features native-host-fixture --bin canaverald \
  "${socket}::kvm::a_native_session_resumes_ordinary_grants_after_an_installed_maintenance_extension" \
  -- --ignored --exact --nocapture --test-threads=1
```

The host coordinator collects a request, prepares the offer and answers
the store's solicitation over the session socket. A shorter ordinary grant
leaves the installed deadline intact. After the first ordinary completion
bound, a fresh ordinary grant extends the live arm and the durable record
beyond the maintenance window. Replaying a signed message can return
`Delivered`. The tests check the actual deadlines and the running
generation after replay and past the old maintenance completion bound.
They then request a controlled stop. The sibling expiry test withholds
that fresh grant and checks that the VM stops.

The signer, clock bound, controller samples and relay are fixtures. The
control process never shuts down. The live session and QEMU observations
establish the generation's state at those samples. They do not measure
progress inside the guest. The store still refuses shutdown without
qualified timing.

### A voter restart during an installed extension

The [restart test](../src/apps/daemon/src/node_enrolment/vm_placement_tests/process/restart_tests.rs)
closes the renewal listener and the sole voter's store. The supervisor
runs in a separate process and withholds ticks. Once it observes the same
generation running beyond the ordinary completion bound, the controller
reopens its database and starts a listener on the original port. The test
requires a higher term, unchanged admission and activation, and a fresh
renewal over mutual TLS. The supervisor checks the arm and durable record,
observes the run beyond the maintenance completion bound and waits for
the watchdog to halt it at the renewed deadline.

Run the portable test first. The native test needs the same unprivileged
Linux KVM worker and pinned media as the preceding trials.

```sh
restart=node_enrolment::control::renewal_tests::vm_placement_tests::process::restart
cargo test --locked -p canaverald --bin canaverald \
  "${restart}::separate_supervisor_renews_over_mtls_after_control_restarts_past_the_ordinary_deadline" \
  -- --exact --test-threads=1
cargo test --locked -p canaverald --features native-host-fixture --bin canaverald \
  "${restart}::real_kvm_renews_over_mtls_after_control_restarts_past_the_ordinary_deadline" \
  -- --ignored --exact --nocapture --test-threads=1
```

Before stopping the voter, the test sends the maintenance exchange over
a dedicated mutual TLS connection. The relay uses the enrolled host's
certificate and checks the exact voter against the checkpoint. A test
listener uses the cluster's client verifier and adds a certificate
requirement for this exchange. It passes the authenticated identity to
the test's acknowledgement collector and shutdown gate. A second enrolled
host cannot submit the first host's acknowledgement or answer its
solicitation. Only the intended host's confirmation counts, once. This
leaves the shipping maintenance protocol and delivery path untested.

The test uses a 160 s offer. The shutdown gate refuses missing timing and
a 200 s outage. To exercise the positive path, the test supplies clock
rate bounds of 10% in each direction and a 10 s stop allowance. It checks
that the gate clears 110 s, measures both the stop and outage against
those limits, and requires the new term to refuse the old clearance.
The portable run advances a simulated supervisor clock. Only the native
run waits out the lease in real time and checks that the listener returns
before the installed deadline. Both processes there share a boot clock.
The rate bounds exercise the gate's arithmetic without inducing clock skew.

The controller process and test channel stay alive. The voter store and
ordinary renewal listener close and reopen. The relay carries the
supervisor's frames directly, bypassing the host session worker. The
timing bounds are fixture values. This run cannot qualify a clock or
authorize a deployed shutdown.

### Planned outage on an installed pair

Use the [disposable three-guest procedure](../tools/lab/cluster.md#rehearse-a-planned-control-outage-proof-10).
The [control entry](../src/apps/daemon/src/config/compose/proof10_trial.rs)
runs in place of the installed voter as the daemon user. It opens the
installed configuration and state, serves the installation, then waits for
a single operator request. On h1 a test worker uses the supervisor journal,
the installed QEMU watchdog and the private session socket. The host daemon
continues to relay ordinary renewals. A [companion](../src/apps/daemon/src/node_enrolment/lab_proof10.rs)
relays the maintenance request, preparation, activation and confirmation
over a separate mutual TLS connection. These entries require an explicit
test selection and the lab guest marker.

The companion takes the host's session list as its inventory. The voter
requires that exact single protected execution in its applied state and no
in-flight placement. It identifies the sender from the enrolled certificate
and checks the requested installation and host incarnation. The store
must count the reply to its own solicitation. It must refuse missing timing
and an excessive outage before clearing a shorter one under the supplied
test bounds.

The first stop measurement ends when serving returns. Verify the unit
has stopped and the process has exited within the same bound. The
subsequent startup uses the installed executable. Check for a fresh
ordinary grant on the original execution, then follow that execution
past the installed maintenance deadline. A clearance file alone cannot
establish any of these results.

The [crash case](../tools/lab/cluster.md#crash-the-voter-before-acknowledgement)
uses `CVL_TEST_PHASE1_PROOF10_CASE=pre-ack-negative-control` on both
guests. The host prepares the offer and withholds its acknowledgement.
After three seconds with no further reply, c1 verifies the committed
offer, absence of an activation and unchanged protected execution before
writing `proof10-preack.json`. The operator checks both ends of the
exchange before killing the test voter with SIGKILL. A clean stop cannot
pass. The host must enforce its ordinary deadline.

This test assumes clock bounds and uses a separate relay. The production
worker still refuses maintenance. This procedure grants no authority to
take down another installation.

## Move between separate VM supervisors

Run the portable test on a development machine with loopback available.

```sh
cargo test --locked -p canaverald --bin canaverald \
  node_enrolment::control::renewal_tests::vm_placement_tests::process::handoff::separate_supervisors_move_only_after_a_committed_halt \
  -- --exact --nocapture --test-threads=1
```

The coordinator runs four SQLite voters in one process with in-memory
Raft links. It represents two separately enrolled hosts over loopback
mTLS. Each host has a separate supervisor process, simulated VM and
private relay. The destination connects at the start but receives no
work until the source supervisor returns a confirmed stop, Control
commits it, all four voters apply the retirement and Control issues a
new permit. Both supervisors verify their grants and wait for an
independent halt as in the expiry test. The coordinator retries the
source stop and checks the destination admission on every voter.

The ignored Linux case needs an operator-approved launcher, two
disposable KVM workers and trusted management relays. Build the same
daemon test binary with `native-host-fixture` at one pinned revision for
all three processes. On each, select just this test.

```sh
"$test_binary" --ignored --exact --nocapture --test-threads=1 \
  node_enrolment::control::renewal_tests::vm_placement_tests::process::handoff::real_kvm_move_between_supervisors
```

| Input | Value |
| --- | --- |
| `CNV_TEST_MOVE_RUN` | One fresh nonzero UUID shared by the three processes |
| `CNV_TEST_MOVE_DIRECTORY` | A fresh short absolute directory on each system, owned by that worker, mode 0700, retained after exit |
| `CNV_TEST_MOVE_ROLE` | `control` on the coordinator, `source` on h1 and `destination` on h2 |
| `CNV_TEST_MOVE_MEDIA_SHA256` | Expected media identity on the coordinator, 64 hexadecimal digits |

Supply the expiry test's QEMU inputs on both hosts. Mount the base,
kernel and initramfs read-only for the entire run. Use canonical paths
with write bits cleared and keep the backing files immutable on the
launcher. Compute the identity with SHA-256
over the ASCII string `canaveral-vm-move-v1`, one zero byte and six
raw SHA-256 digests in order. Hash the raw base, kernel, initramfs,
Rust architecture name (such as `aarch64`), command line and boot marker.
Use UTF-8 without an added newline for text. Both owners hash their
inputs before placement. The coordinator also rejects a destination
claim with the source boot identity. Record the worker mapping separately.
Two boot identities alone cannot establish physical separation.

Start Control first. It binds `source.sock` and `destination.sock` and
allows 45 seconds for both connections. Relay each socket to the matching
name in the owner's directory before starting that owner. Keep the local
relay and test under the same UID. Verify half-close in both directions
before the run. The owner must see EOF within eight seconds of receiving
its renewal and still be able to return the halt report after expiry.
Allow 300 seconds per placement and 645 seconds overall for Control,
plus time for external setup and cleanup.

Require three successful exits and retain `control.json`, `source.json`
and `destination.json` with the build and worker records. Match the run,
slot, media digest bytes, workload, host, boot identity, execution and
permit. Each owner saves its boot marker time, deadlines and halt
observations before cleanup. Compare times only within that boot.
Use the coordinator's grant positions and subsequent read barriers to
order retirement, reissue and release. A barrier bounds when an operation
had applied. Only the grants give exact renewal positions.

This is a planned stateless restart with a cooperative source. Unexpected
host loss, independent voter machines, workload networking, storage
exclusion and live migration remain outside this check.

## Rehearsal map

In the two-guest topology, one guest can run several daemons on separate
addresses with separate state directories. Use distinct Linux namespaces
for links that need independent faults. Test a clean boot with `stop`
then `start`. Use [scripted faults](#inject-faults-in-two-linux-guests)
for abrupt guest power-off, pairwise partitions and installed daemon
loss while the supervisor remains runnable. A nested QEMU pause can
exercise overdue admission. Host suspend, kernel clock behaviour and
pre-sleep callbacks require their own trials.

The [phase 1 acceptance list](architecture.md#what-phase-1-must-prove)
defines the workload and timing requirements. **Yes** records the
outcome in the named lab setup. **Partly** means the lab can run a
smaller proof or reproduce only part of the specified fault.
**Private store** means that recovery used copies of the stopped
voters' databases. The installed daemons stayed in their original
epoch. A lab pass grants no production recovery or shutdown authority.

| Proof | Lab | Components | Topology and remaining gap | Evidence row |
| --- | --- | --- | --- | --- |
| 0. Single-node install | Partly | `canaveral-install` | A fresh Linux guest runs both roles under systemd. The guest CLI creates an organisation, project and key and checks them after a cold boot. For release evidence use the [Linux x86-64 and arm64](#phase-0-linux-installer-trial) or [macOS](#phase-0-macos-installer-trial) installer trial. | [`installer`](evidence.md#matrix), [`daemon`](evidence.md#matrix) |
| 1.1 Three voters, host power loss | Yes | `canaveral-store`, `canaveral-domain` scheduler, `canaverald` heartbeats, `canaveral-vm` | The [abrupt power-off trial](../tools/lab/cluster-results.md#host-power-loss-on-20-december-2026) showed the replacement running within 115.581 s of the last heartbeat, inside the stated 120 s bound. The guests share a physical failure domain. | [`cluster`](evidence.md#matrix), [`vm-qemu`](evidence.md#matrix) |
| 1.2 Live partition, then paused and killed daemon | Yes | `canaveral-mesh`, `canaverald` heartbeats, `canaveral-vm` | [Three voters and two hosts](../tools/lab/cluster-results.md#measured-host-loss-at-e1a55cac6) showed the supervisor stopped the original VM before replacement authority in all three cases. The kill case used a corrected assessment of the same receipt. | [`lease`](evidence.md#matrix), [`mesh`](evidence.md#matrix) |
| 1.3 Sleep past deadline and wake | Partly | `canaveral-supervisor`, `canaveral-vm`, `canaveral-mesh` | The [native Apple helper](../tools/lab/cluster-results.md#apple-helper-on-20-december-2026) fenced after launcher death with the Mac awake. The [Linux VM pause](../tools/lab/cluster-results.md#linux-vm-pause-past-expiry-on-20-december-2026) ended with an empty scope at expiry and no mesh access at wake. Physical sleep and clock behavior across suspend need separate observations. | [`lease`](evidence.md#matrix) |
| 1.4 Deposed leader still receives heartbeats | Yes | `canaveral-store`, `canaverald` heartbeats, `canaveral-supervisor` | The [four-voter run](../tools/lab/cluster-results.md#proof-4-at-a76fe94e) recorded 22 refusals strictly after the election and confirmed the VM stopped 154.129 ms before expiry. | [`cluster`](evidence.md#matrix), [`lease`](evidence.md#matrix) |
| 1.5 Sequential leader losses and one-way split | Yes | `canaverald`, `canaveral-store`, `src/core/cluster/models/lease`, `canaveral-mesh` | The [new single-Mac Linux VM run](../tools/lab/cluster-results.md#four-raw-preflight-reads-and-three-elections-on-20-december-2026) recorded all four preflight reads. Three elections completed within 6.2 seconds each. The same execution renewed under each successor and no replacement ran. The saved polls passed a separate assessment. | [`cluster`](evidence.md#matrix) |
| 1.6 Leader and membership change within one lease | Yes | `canaveral-store` replication and membership, `canaverald` heartbeats | The [measured fourth voter](../tools/lab/cluster-results.md#the-measured-fourth-voter-wins-on-20-december-2026) won the election after promotion. Both changes took at most 10.122 s. The same execution renewed 39 times under c4 after both changes. Two loss admissions were refused and no loss was recorded. The single-Mac Linux VM evidence passed reassessment. | [`cluster`](evidence.md#matrix) |
| 1.7 Two-node recovery with approval | Yes (private store) | `src/core/cluster/models/lease`, `canaveral-store`, `canaveral-supervisor` | The [measured split](../tools/lab/cluster-results.md#split-with-no-pending-loss-pin) kept both VMs running. In the [pinned split](../tools/lab/cluster-results.md#split-with-a-pending-loss-pin) only the target stopped. The other VM stayed up on 29 verified continuations. [One survivor](../tools/lab/cluster-results.md#detached-recovery-on-20-december-2026) published a verified copy under the test gate. The [isolated voter started twice](../tools/lab/cluster-results.md#isolated-first-start-on-20-december-2026) with its original roster pin. A [lost voter returned on an approved copy](../tools/lab/cluster-results.md#a-returning-voter-with-a-held-execution-on-20-december-2026). Five checks found the same protected execution, permit and confirmation. The Linux hosts in the original installation restarted the workload in its original epoch. After a [checkpoint refusal](../tools/lab/cluster-results.md#return-from-a-second-boot-on-21-december-2026), a [fresh trial](../tools/lab/cluster-results.md#return-on-the-first-boot-on-21-december-2026) completed cleanup automatically on the first boot. Both VM scopes emptied before the return. The 1,901 samples per host showed no duplicate, with at most 210 ms between sample starts. The private store kept both execution records. The shipping daemon cannot yet run the recovered epoch or demonstrate a duplicate-free workload restart in it. | [`cluster`](evidence.md#matrix) |
| 1.8 Two of four voters lost; concurrent recovery | Yes (private store) | `src/core/cluster/models/lease`, `canaveral-store` replication and membership, `canaverald` test companions | In the [four-voter trial](../tools/lab/cluster-results.md#competing-survivors-on-a-deployed-four-voter-cut-on-21-december-2026), two workers on different Linux guests started recovery from private copies of their stopped voters. Only c1 published. c3 remained surrendered after crashes before and after receipt delivery. It [rejoined on its next boot](../tools/lab/cluster-results.md#return-of-the-surrendered-survivor) through quarantine and cleanup. The two lost voters stayed off. The old epoch and commands for its old incarnation were refused. The store kept both protected executions and their original permits and confirmations. The installed daemons did not switch epochs. Live recovery and workload restart in the new epoch remain open. | [`cluster`](evidence.md#matrix) |
| 1.9 Ingress or relay misses a revocation | Yes (ingress) | `canaveral-mesh`, `canaverald` mesh control, `canaverald` heartbeats | The [native gate](../tools/lab/cluster-results.md#local-ingress-readiness-and-cleanup-on-20-december-2026) enforced a shorter local admission deadline and reopened only retained backends. The [deployed TCP Route](../tools/lab/cluster-results.md#tcp-ingress-across-linux-guests-on-20-december-2026) missed two withdrawals and closed during the cuts. Only the remote backend appeared in that run. The [repeat with both backends](../tools/lab/cluster-results.md#two-ingress-backends-and-selective-withdrawal-on-20-december-2026) alternated 88 requests and reopened only the retained listener. The [single-listener trial](../tools/lab/cluster-results.md#a-returning-tcp-listener-with-one-eligible-backend-20-december-2026) sent traffic only to the healthy replica after reconnection. These trials served a container Service. A [protected guest](../tools/lab/cluster-results.md#ingress-into-a-protected-kvm-guest-on-20-december-2026) behind the native gate received no more traffic after expiry or catch-up with supplied plans. In a [live partition](../tools/lab/cluster-results.md#a-missed-revocation-with-a-live-kvm-backend-on-20-december-2026), a Service port forwarded to a protected VM. After expiry only the retained backend returned, following acknowledgement of the committed revocation. In the [direct trial](../tools/lab/cluster-results.md#direct-ingress-to-a-protected-vm-on-21-december-2026), a nested guest served the project address itself. The guest received no more requests after expiry. All 3,184 replies after reopening came from the retained backend. Item 9 allows either ingress or relay. This result uses Linux ingress with a test attachment and store-level revocation. The daemon stayed up. The [wire suite](../tools/lab/cluster-results.md#linux-mesh-wire-checks-on-20-december-2026) checks the relay boundary. Neither run shows forwarding through a live relay or enforcement during a daemon stall. | [`mesh`](evidence.md#matrix) |
| 1.10 Planned and unplanned single-control maintenance | Yes | `src/core/cluster/models/lease`, `canaverald` heartbeats, `canaveral-supervisor` | The [three-minute outage](../tools/lab/cluster-results.md#ordinary-expiry-with-one-voter-on-20-december-2026) stopped the VM at ordinary expiry. A new execution launched after control returned. [Two KVM tests](../tools/lab/cluster-results.md#relay-loss-on-either-side-of-maintenance-activation-on-20-december-2026) showed the ordinary and extended deadlines after relay loss. [Two live KVM sessions](../tools/lab/cluster-results.md#native-kvm-session-and-the-shutdown-gate-on-20-december-2026) each installed a store activation through the supervisor socket. The store counted the confirmation and refused shutdown without qualified timing. A [further pair of runs](../tools/lab/cluster-results.md#ordinary-renewal-after-maintenance-on-20-december-2026) compared a fresh ordinary grant against expiry on the native supervisor socket. The first [voter restart](../tools/lab/cluster-results.md#a-voter-restart-during-maintenance-on-20-december-2026) was a fault. In the second, the voter was down for 92.575 seconds under a test clearance. The same VM renewed in a higher term. In an [installed-pair trial](../tools/lab/cluster-results.md#a-planned-outage-with-the-installed-supervisor-on-20-december-2026), the operator left c1 down for 104 seconds. Its listener returned 104.135 seconds after serving ended. The same QEMU process stayed up past the maintenance window. In a [crash before acknowledgement](../tools/lab/cluster-results.md#voter-crash-before-acknowledgement-on-21-december-2026), h1 stopped on its ordinary lease. A new execution reached Ready after the voter returned. **Yes** covers the three outcomes in the Linux VM lab. The maintenance exchange used a test voter, worker, companion and assumed timing. Production timing qualification and the shipping maintenance channel remain open. | [`lease`](evidence.md#matrix) |
| 1.11 Default timing home-network soak | No | The integrated core | Two guests can soak traffic and leases over user-mode networking. Shared CPU, clocks, uplink and power cannot exercise an ordinary home network across independent machines. | [`cluster`](evidence.md#matrix), [`mesh`](evidence.md#matrix) |
| 2. Linux sandboxes | Partly | `canaveral-domain` ephemeral apply, `canaveral-capability`, `canaveral-vm` Firecracker driver | Linux guest can host a nested KVM microVM if the device and Firecracker kernel work. Agent lease, isolated guest access and cleanup need the Firecracker driver and end-to-end queue integration. | [`firecracker`](evidence.md#matrix) |
| 2. Mobile devices | No | `canaveral-domain` ephemeral apply, `canaveral-capability`, `canaveral-mobile` | iOS needs Xcode and a bootable macOS guest with compatible Simulator. Android needs a compatible emulator and acceleration. Neither is provisioned or integrated by this Linux lab. | [`mobile`](evidence.md#matrix) |
| 2. Full desktops | Partly | `canaveral-vm` QEMU and macOS guests, `canaveral-capability` | Nested QEMU and the signed Apple helper can boot Linux. The macOS restore rehearsal targets framework installation, lifecycle and admission. Desktop setup, display and guest-agent wiring still need integration. | [`vm-qemu`](evidence.md#matrix), [`apple`](evidence.md#matrix) |
| 2. Browser sessions | Partly | `canaveral-domain` ephemeral apply, `canaveral-capability`; browser driver pending | A Linux guest can run an isolated browser process. The browser driver, leased target and capability integration are needed to rehearse the agent-facing proof. | [`capability`](evidence.md#matrix) |

The [supervised Apple runs](../tools/lab/cluster-results.md#supervised-apple-host-on-21-december-2026)
booted Linux via Virtualization.framework on the awake physical Mac.
The host ran a separate test supervisor with ordinary and maintenance
deadlines and moved a stateless workload to and from nested Linux KVM.
This is the single-host subset of Phase 1. The Linux proof rows above
retain their own scope. Mac power loss, sleep and wake, installed Mac
daemon integration and an independent physical network remain unverified.

The [macOS restore preflight](../tools/lab/cluster-results.md#apple-restore-preflight-on-20-december-2026)
verified the image and the resource plan, then refused the legacy slot
records. The [installer and lifecycle](#macos-restore-guests) still need
a verified slot journal. Running the installer, mesh tunnel and route operations
inside that guest, or hosting Simulator there, needs a provisioned OS.

### Recorded rehearsals

The [evidence matrix](evidence.md#matrix) lists which capabilities each
record informs. The Linux guest clusters and native Apple helper all ran on
one Mac. They count as lab evidence under D104. They cannot establish
independent-machine behavior. **Cited** marks a record the matrix uses.

| Record | Revision | Evidence rows |
| --- | --- | --- |
| [Jellyfin and storage](../tools/lab/cluster-results.md#jellyfin-and-storage-on-21-december-2026), **cited** | `da9d88c63`, `920971249`, `046af31de`, `cb10a4974`, `d260cfb15` | `container`, `volume` |
| [Native Apple helper, four modes](../tools/lab/cluster-results.md#apple-helper-on-20-december-2026) | `18541b1b4` | `apple` |
| [Supervised Apple host on one Mac](../tools/lab/cluster-results.md#supervised-apple-host-on-21-december-2026) | `b79c9a344`, `6af2fa187`, `743c7854d`, `bac811582`, `e65e14ae2`, `ad0c84c5c`, `a9e6bc0b7` | `apple`, `lease`, `cluster` |
| [Voter promotion, inconclusive](../tools/lab/cluster-results.md#adding-the-fourth-voter-on-20-december-2026) | `e1a55cac6` | `cluster`, `lease` |
| [One-way cut and leader changes](../tools/lab/cluster-results.md#one-way-raft-cut-through-three-leader-changes-on-20-december-2026) | `e1a55cac6` | `cluster`, `lease` |
| [Measured host loss](../tools/lab/cluster-results.md#measured-host-loss-at-e1a55cac6) | `e1a55cac6` | `cluster`, `lease`, `mesh` |
| [Result at 021928ad](../tools/lab/cluster-results.md#result-at-021928ad-single-machine-rehearsal) | `021928ad` | `cluster`, `container`, `project-network` |
| [Result at e9c6a447](../tools/lab/cluster-results.md#result-at-e9c6a447-single-machine-rehearsal), **cited** | `e9c6a447` | `cluster`, `container`, `project-network` |
| [Result at f66dacc4](../tools/lab/cluster-results.md#result-at-f66dacc4-single-machine-rehearsal) | `f66dacc4` | `cluster`, `container`, `project-network` |
| [Result at f38e30e4](../tools/lab/cluster-results.md#result-at-f38e30e4-single-machine-rehearsal) | `f38e30e4` | `mesh`, `container` |
| [Result at 1b42a89b](../tools/lab/cluster-results.md#result-at-1b42a89b-single-machine-rehearsal) | `1b42a89b` | `container`, `project-network`, `mesh` |
| [Result at e48b202e](../tools/lab/cluster-results.md#result-at-e48b202e-single-machine-rehearsal), **cited** | `e48b202e` | `container`, `mesh`, `linux-mesh` |
| [Result at 8d4053b0](../tools/lab/cluster-results.md#result-at-8d4053b0-single-machine-rehearsal), **cited** | `8d4053b0` | `daemon`, `cluster`, `project-network` |
| [Mesh and container rehearsal at 28c086b9](../tools/lab/cluster-results.md#historical-mesh-and-container-rehearsal-at-28c086b9), **cited** | `28c086b9` | `mesh`, `linux-mesh`, `project-network` |
| [Mesh and executor follow-up](../tools/lab/cluster-results.md#historical-mesh-and-executor-follow-up) | `9e87f027`, with checks at the heads they name | `container` |
| [Local names at 7fed6382](../tools/lab/cluster-results.md#local-names-at-7fed6382-single-machine-rehearsal), **cited** | `7fed6382` | `project-network`, `mesh` |
| [Ingress native fixture at e646bcf2](../tools/lab/cluster-results.md#ingress-native-fixture-at-e646bcf2-single-machine-rehearsal) | `e646bcf2` | `ingress` |
| [Ingress native fixture at 4d90c57c](../tools/lab/cluster-results.md#ingress-native-fixture-at-4d90c57c-single-machine-rehearsal) | `4d90c57c` | `ingress` |
| [Ingress native case at f4c48ed0](../tools/lab/cluster-results.md#ingress-native-case-at-f4c48ed0-single-machine-rehearsal) | `f4c48ed0` | `ingress` |
| [Ingress native case at 993d5a48](../tools/lab/cluster-results.md#ingress-native-case-at-993d5a48-single-machine-rehearsal), **cited** | `993d5a48` | `ingress` |
| [Control cut at ce1c50a2](../tools/lab/cluster-results.md#control-cut-and-journal-volume-at-ce1c50a2-single-machine-rehearsal), **cited** | `ce1c50a2` | `lease`, `project-network` |
| [Control cut, executor stop and a crash at 5cef7ae0](../tools/lab/cluster-results.md#control-cut-executor-stop-and-a-crash-at-5cef7ae0-single-machine-rehearsal) | `5cef7ae0` | `lease`, `container` |
| [Control cuts at 27215d3d](../tools/lab/cluster-results.md#control-cuts-at-27215d3d-and-regressions-at-2a53105c-and-6f726bf9-single-machine-rehearsal) | `27215d3d` | `lease`, `project-network`, `ingress`, `container` |
