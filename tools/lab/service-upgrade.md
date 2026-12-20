# Rehearse a container service upgrade from 0.10.0-rc.1

This opt-in recipe upgrades one real single-voter Linux ARM64 container host
from `v0.10.0-rc.1` (`620fd775c`) to a newer `canaverald`, in a disposable
lab guest used for nothing else. It keeps one busybox service and its project DNS running and
records evidence at three points:

| Phase | serve | host executor | Task | Expected DNS from the task | Journal |
| --- | --- | --- | --- | --- | --- |
| `rc1-ready` | 0.10.0-rc.1 | 0.10.0-rc.1 | `cnv-` task, `search cnv` | `.cnv` answers the task | `CNVREPL4` |
| `daemon-upgraded` | new | the same 0.10.0-rc.1 process | the same task process: ID, PID, start time, cgroup and address | `.cnv` answers the task | `CNVREPL4` |
| `executor-restarted` | the same new process | new | a new `cvl-` task, `search cvl`; no `cnv-` object remains | `.cvl` and `.cnv` both answer the new task | `CNVREPL5` |

The daemon-only upgrade must not touch the task, the host executor, the
private containerd or the mesh worker: each keeps its PID and start time
throughout. Restarting the host executor contains the replica on
purpose. Control records the old permit as stopped with
`absence_confirmed`, without an exit, and places a new permit that reaches
Ready with `cvl-` objects. No PID continuity is claimed across the executor
restart.

The installed 0.10.0-rc.1 service unit runs unprivileged and cannot host a
container, so this recipe starts `serve` by hand as root, following
[Use the first control node as the container host](../../src/core/compute/backends/container/guide.md#use-the-first-control-node-as-the-container-host)
and the [enrolled host runbook](../../src/core/compute/backends/container/guide.md#run-a-server-and-client-on-an-enrolled-three-node-cluster)
on both refs. The installer upgrade itself is proved separately.

## What the helper owns

[`service-upgrade-guest.sh`](service-upgrade-guest.sh) runs inside the guest
as root, streamed through `tools/lab/lab run GUEST --root`. It never runs on
the Mac and never changes the Mac's network. Each step first proves the guest
is disposable: Linux ARM64 in a VM, the root-owned `0600`
`/etc/canaveral-lab-guest` marker that lab provisioning writes, the hostname
`lima-GUEST` for exactly the named `cvl-lab-*` guest and the synced lab
source. After `stage`, every step also requires the helper's claim for the
same guest and boot.

Each release is two binaries. `canaverald` runs `serve`, `status --local`,
`mesh-worker` and `host-executor`. The separate operator CLI `canaveral` of
the release that `serve` runs at the time does `setup`, `login`, `org`,
`project`, `node` and `permanent`. Neither 0.10.0-rc.1 nor the current
`canaverald` has those operator commands, and the helper never sends one to
it.

It owns, and `cleanup` removes, only:

- `/var/lib/canaveral-upgrade-lab`: the claim, the recorded sysctls, all four
  binaries, the node state, the operator session, the image cache filesystem,
  containerd state and the executor queue;
- the transient units `canaveral-upgrade-lab-containerd`, `-mesh`, `-serve`
  and `-executor`;
- the cgroup `/sys/fs/cgroup/canaveral-upgrade-lab`;
- the mesh namespace `cnvupg` with host link `cnvupg-host`, through the
  provisioner's own teardown with the arguments it was prepared with;
- the root cgroup controllers among `cpu`, `memory` and `pids` that were not
  enabled yet; when all three are, it leaves `cgroup.subtree_control` alone;
- of `net.ipv4.ip_forward`, `net.ipv4.conf.all.rp_filter`,
  `net.ipv4.conf.default.rp_filter` and `net.bridge.bridge-nf-call-iptables`,
  only those whose value differs from the plan (`1`, `0`, `0`, `0`). `stage`
  records all four before any step changes one; a key absent at stage is never
  set. `cleanup` restores exactly the keys it changed.

These settings and controllers apply to the whole guest, which is why the
guest must be exclusive to this rehearsal: no other lab step, test or mesh
runs in it at the same time.

`preflight` and `stage` refuse a guest with an installed `canaveral-core`, any
`canaveral*` unit or unit file, a running `canaverald`, `canaveral`,
`containerd`, shim (matched by its 15-character process name) or `runc`, an
existing helper root, cgroup, namespace or link, a `cnv-mesh` or `cvl-mesh`
namespace, a `cnv-mesh-host` or `cvl-mesh-host` link, any namespace the mesh
provisioner already holds in
`/run/canaveral-mesh`, an unreadable forwarding sysctl, an address or
route in `198.18.124.0/24` or `10.84.0.0/24`, a Canaveral nftables table, or
a listener on ports 18080, 18443, 18444 or 51820. `cleanup` stops only the
helper's units, sending `SIGKILL` only to a helper unit that does not stop,
kills only the helper's cgroup, unmounts only beneath the helper's root, and
lists any other `cnv`/`cvl` link, namespace or nftables table it sees as
`not_owned_leftovers` without touching it. Preflight and cleanup also
recognise project bridges and bridge or inet tables named `cb` plus 12 hex
digits, and host veths named `cv` plus 12 hex digits. A matching name gives
the helper no authority to remove the object. `ok` reports cleanup of the
helper's own resources. Check the leftover list and destroy the guest
when anything remains.

Every command that could block runs under a timeout: unit starts and stops
(each unit also has `TimeoutStopSec=30`), CLI and API calls, local status,
`ctr`, the mesh provisioner, DNS and HTTP probes and unmounts. Every wait is a
bounded number of attempts.

Evidence is JSON on standard output. It holds unit identities, PIDs, start
times, executable digests, the service's observed replicas, containerd
inventory names, cgroup paths, resolver lines and DNS answers. A `ctr` listing
the helper could not read is recorded as `null`, never as an empty list, and
the grader treats it as missing evidence. The operator password and session stay in the guest under the helper root; no step prints
them, and the grader fails evidence that contains credential-like text.

## Prerequisites

The lead provides these. The helper checks what it can and refuses otherwise.

1. A fresh guest created for this rehearsal alone with the cluster profile,
   so it has `e2fsprogs`, `conntrack`, `util-linux`, `nftables`, `jq`, `curl` and
   `busybox-static`. Set `CANAVERAL_LAB_HOME` and `CANAVERAL_LAB_PROFILE=cluster`
   as in [Provision and build](cluster.md#provision-and-build).
2. The new ref synced into the guest, which provides
   `tools/lab/mesh/provision-linux.sh` and the ARM64 runtime pins, and the
   lab runtime installed from them.
3. Both releases' Linux ARM64 `canaverald` and `canaveral` binaries, four
   files, copied into the guest at absolute paths, with their SHA-256 digests
   checked against the signed checksum receipts before the rehearsal. The
   helper verifies each digest again and that the four differ. The old pair
   must report `canaverald 0.10.0-rc.1` and `canaveral 0.10.0-rc.1`; the new
   `canaverald` another version, and the new `canaveral` the same version as
   the new `canaverald`. It reads each binary's offline `--help` and refuses
   a build whose `serve`, `status`, `mesh-worker` or `host-executor` lacks a
   flag the helper passes, whose `canaverald` accepts `setup`, or whose
   `canaveral` lacks the global, `setup`, `login`, `org create`,
   `project create`, `node update` or `permanent` flags it uses, or a new
   `canaveral` without `permanent service watch --cursor`. It does not
   verify signatures.
4. No port of the guest forwarded to the Mac. The serve API listens on the
   guest's loopback, which Lima would otherwise forward to the Mac's. The
   harness refuses to boot a guest whose effective Lima configuration holds
   anything but its one ignore-all `portForwards` rule, and the helper cannot
   see Lima's host side, so check it before `stage`, on the Mac, as below.
5. HTTPS and DNS from the guest to `registry-1.docker.io` for the pinned
   public image
   `registry-1.docker.io/library/busybox@sha256:f6a95d611e0a8780fabdb2aec43e31275b2720dfefa3e41b16835bfc42454478`.
   The service runs its `/bin/httpd` applet as `httpd -f -p 8080 -h /etc`.

```sh
set -euo pipefail
lab=tools/lab/lab
GUEST=cvl-lab-upgrade
"$lab" create "$GUEST"
"$lab" sync "$GUEST" "$SOURCE" "$NEW_REF"
"$lab" container-runtime "$GUEST"
# Copy the four binaries into the guest, for example under /opt/canaveral-lab/inputs.
# No port forwarding: exactly Lima's one ignore-all rule, and no lab forward tunnel.
LIMA_HOME="$CANAVERAL_LAB_HOME" limactl list --json "$GUEST" | jq -e '.config.portForwards |
  length == 1 and (.[0] | .ignore == true and .guestIP == "0.0.0.0" and (.reverse // false) == false)'
if pgrep -f "HostKeyAlias=lima-$GUEST" >/dev/null; then echo 'close the lab forward tunnel first' >&2; exit 1; fi
g() { "$lab" run "$GUEST" --root -- bash -s -- "$@" < tools/lab/service-upgrade-guest.sh; }
EVIDENCE=$(mktemp -d "$PWD/service-upgrade-evidence.XXXXXX")
set -o noclobber
```

## Form the 0.10.0-rc.1 host

Run each step and read its output before the next. Every step refuses to run
twice or out of order.

```sh
g preflight "$GUEST"
g stage "$GUEST" "$OLD_DAEMON" "$OLD_DAEMON_SHA256" "$OLD_CLI" "$OLD_CLI_SHA256" 620fd775c \
  "$NEW_DAEMON" "$NEW_DAEMON_SHA256" "$NEW_CLI" "$NEW_CLI_SHA256" "$NEW_BUILD"
g start-control "$GUEST"
g mesh-up "$GUEST" --dry-run
```

`stage` records the four sysctls, then the guest's `eth0` address and default
gateway; later steps refuse when the address changes. It also records whether
the guest's BusyBox `nslookup` accepts `-type=`. `start-control` writes an
empty `serve-config.json` and starts the old `serve` as the sole replicated
voter, control only:

```text
serve --system --config ROOT/serve-config.json --state-dir STATE
  --runtime-dir RUNTIME --node-name GUEST
  --bind 127.0.0.1:18080 --replication-bind 127.0.0.1:18444
  --enrolment-bind ETH0:18443 --mesh-advertise 198.18.124.1:51820
```

`--system` keeps `HOME` and XDG paths out of `serve`, as the container guide
advises for a service-managed `serve`, and the explicit configuration file and
directories keep it out of the installer's `/etc`, `/var/lib` and `/run`
paths; `status --local` gets the same three. It then sets up the operator and
logs in with the old `canaveral`, keeping both files in the guest.

`mesh-up --dry-run` prints the provisioner's dry run, with the guest's
forwarding setting and forward policies, and then each sysctl the helper
would change, from what to what. Review both. With forwarding off the dry run
still prints the plan and names it as an unmet prerequisite. The provisioner
refuses to prepare until IPv4 forwarding is on, so the acknowledged `mesh-up`
sets the planned sysctls first and then prepares. It refuses without a dry run, when
the provisioner, its arguments or the recorded sysctls changed since that dry
run, or when a sysctl moved since `stage`. The provisioner needs one peer, so
the helper names the unused `198.18.124.2` through the guest's default
gateway; the mesh endpoint is `198.18.124.1` and the gateway
`169.254.241.1`.

```sh
g mesh-up "$GUEST" --acknowledge-host-forwarding
g tenant "$GUEST"
g host-prepare "$GUEST"
g start-host "$GUEST"
g create-service "$GUEST"
```

- `mesh-up --acknowledge-host-forwarding` sets the planned sysctls, prepares
  the namespace and starts the old `mesh-worker` in it as root, with only `CAP_NET_ADMIN` and `CAP_BPF`. It stays on the old binary
  for the whole rehearsal.
- `tenant` creates the organisation and project, allows registry images,
  makes the node `{"control":true,"host":["container"]}` with dedicated
  tenancy and a 1000-millicore permanent budget, and writes the image
  catalogue and the one-replica service spec.
- `host-prepare` checks that the sysctls still hold their planned values,
  enables only the missing root cgroup controllers, creates the cgroup and the
  512 MiB image cache filesystem, starts the private containerd from
  `/opt/canaveral-container-runtime` with `UMask=0022`, and writes the
  executor configuration with the project range `10.84.0.0/24` and the
  installed tool digests.
- `start-host` stops `serve` and starts it again with the same arguments plus
  `--control true --host true --ordinary-renewal true --registry-imports
  IMPORTS` and `CANAVERAL_HOST_EXECUTOR_QUEUE`. After `node-enrolment.json`
  and an open mesh gate, it starts the old `host-executor --state-dir STATE
  --queue QUEUE --config CONFIG` as a separate unit.
- `create-service` creates the service and waits up to three minutes for a
  Ready replica.

## Record the three phases

```sh
g snapshot "$GUEST" rc1-ready > "$EVIDENCE/rc1-ready.json"
g upgrade-daemon "$GUEST" > "$EVIDENCE/daemon-transition.json"
g snapshot "$GUEST" daemon-upgraded > "$EVIDENCE/daemon-upgraded.json"
g restart-executor "$GUEST" > "$EVIDENCE/executor-transition.json"
g snapshot "$GUEST" executor-restarted > "$EVIDENCE/executor-restarted.json"
node tools/lab/service-upgrade.mjs grade "$EVIDENCE"
```

A snapshot only reads. It asks the task's own resolver, from the task's
network namespace, for `svc-SERVICE.cnv` and `svc-SERVICE.cvl` with the
guest's BusyBox, with `-type=a` where it supports that, and fetches `http://TASK:8080/passwd` the same way. A query
from the guest's root namespace would time out by design.

`upgrade-daemon` stops `serve` and starts the new binary in the same unit
with the same arguments and environment. It samples the task, the host
executor, containerd and the mesh worker, each by PID and start time, once
while `serve` is down, every second until the mesh gate reopens, and once
more after the service reports Ready. It never touches the executor,
containerd or the mesh worker, and the grader fails a sample where one of
them changed or stopped.

`restart-executor` stops the old host executor and starts the new one with
the same arguments. It samples the service and the tasks every two seconds,
for up to three minutes, until a new permit is Ready with a `cvl-` task.

The replacement can clear the old permit between two polls. So before it stops
the old executor, `restart-executor` takes a checkpoint with the new
`canaveral permanent --organisation ORG --project PROJECT service watch`; if
that fails, the executor is left running. After the replacement is Ready it
reads `service watch --cursor`, one committed change per call and at most 64,
until the watch is caught up. The transition's optional `watch` field records
`source: "watch"`, how the read ended (`checkpoint`, `limit` or
`read_failed`) and, for the old permit of this service only, the organisation,
project, service, both generations, permit, replica, state, exits and stop
evidence. No message, spec or cursor leaves the guest. These are historical
commits, kept apart from the polled `samples`.

The grader exits 0 for pass, 1 for fail and 3 for inconclusive. It fails on
evidence that contradicts the table above, and is inconclusive when evidence
is missing, including when neither a sample nor the watch showed the old permit
stopped with `absence_confirmed`, or when the guest could not read
containerd's task list. A contradiction in another sample still fails. If
the guest started a watch, it must reach its checkpoint even when a poll
caught the stop. A trailing change of another resource kind can make the
filtered CLI time out. That leaves the stop inconclusive. A watch
observation of the old permit that names another organisation, project,
service, generation or replica fails, as does an exit or `exit_confirmed` in
either source. Polls must match the old replica and generation too. Both
sources must show an unchanged exit count for every old permit observation.
Receipts without `watch` are graded on their samples alone. As with the polls,
this check relies on the original guest output. It cannot authenticate an
edited receipt. The cursor stays in the disposable guest and is visible in
the CLI arguments there while a read runs.
HTTP is graded only once the first phase showed an answer. Keep the five files
and the grade together.

## Clean up

```sh
g cleanup "$GUEST"
```

`cleanup` also runs after a guest reboot, which every other step refuses; a
reboot has already reset the sysctls and controllers, so only the boot that
changed them restores them. It exits nonzero and keeps the helper root when
a unit, mount, workload cgroup, controller or sysctl could not be removed or
restored. Destroy the guest afterwards with `tools/lab/lab destroy "$GUEST"`.

See the [live Linux result](cluster-results.md#live-container-service-upgrade-on-20-december-2026)
for the two attempts, their grades and the project tables left at cleanup.

## Limits

- One host and one voter. Learners, membership changes, a second host and
  cross-host DNS are out of scope; ordinary renewal requires the sole voter.
- The mesh worker is not upgraded.
- An installed `canaveral-core` unit and the installer upgrade are not used.
- Only the RC1 and new binaries the lead supplies are exercised; the helper
  checks their digests, versions and help but not the receipts' signatures.
- The helper cannot see Lima's host side; the port forwarding check above is
  the lead's.
- [`service-upgrade.test.mjs`](service-upgrade.test.mjs) runs every step
  against [a fake guest](service-upgrade-fake.mjs), on a `PATH` of the fake's
  stubs and an allowlist of platform tools by absolute path, whose file
  writers refuse paths outside the fake guest. It proves the helper's guards,
  commands and evidence and the grader, not a real guest, containerd, the
  registry, either release or either CLI.
