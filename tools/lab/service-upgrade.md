# Rehearse a container service upgrade from 0.10.0-rc.1

This opt-in recipe upgrades one real single-voter Linux ARM64 container host
from `v0.10.0-rc.1` (`620fd775c`) to a newer `canaverald`, in a disposable
lab guest. It keeps one busybox service and its project DNS running and
records evidence at three points:

| Phase | serve | host executor | Task | Expected DNS from the task | Journal |
| --- | --- | --- | --- | --- | --- |
| `rc1-ready` | 0.10.0-rc.1 | 0.10.0-rc.1 | `cnv-` task, `search cnv` | `.cnv` answers the task | `CNVREPL4` |
| `daemon-upgraded` | new | the same 0.10.0-rc.1 process | the same task process: ID, PID, start time, cgroup and address | `.cnv` answers the task | `CNVREPL4` |
| `executor-restarted` | the same new process | new | a new `cvl-` task, `search cvl`; no `cnv-` object remains | `.cvl` and `.cnv` both answer the new task | `CNVREPL5` |

The daemon-only upgrade must not touch the task: its PID and start time stay
the same throughout. Restarting the host executor contains the replica on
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
`lima-GUEST` for exactly the named `cnv-lab-*` guest and the synced lab
source. After `stage`, every step also requires the helper's claim for the
same guest and boot.

It owns, and `cleanup` removes, only:

- `/var/lib/canaveral-upgrade-lab`: the claim, both binaries, the node state,
  the operator session, the image cache filesystem, containerd state and the
  executor queue;
- the transient units `canaveral-upgrade-lab-containerd`, `-mesh`, `-serve`
  and `-executor`;
- the cgroup `/sys/fs/cgroup/canaveral-upgrade-lab`;
- the mesh namespace `cnvupg` with host link `cnvupg-host`, through the
  provisioner's own teardown with the arguments it was prepared with;
- the four IPv4 sysctls it records before changing them.

`preflight` and `stage` refuse a guest with an installed `canaveral-core`, any
`canaveral*` unit or unit file, a running `canaverald`, `containerd`, shim or
`runc`, an existing helper root, cgroup, namespace or link, an address or
route in `198.18.124.0/24` or `10.84.0.0/24`, a Canaveral nftables table, or
a listener on ports 18080, 18443, 18444 or 51820. `cleanup` stops only the
helper's units, kills only the helper's cgroup, unmounts only beneath the
helper's root, and lists any other `cnv`/`cvl` link, namespace or nftables
table it sees as `not_owned_leftovers` without touching it. Destroy the
guest when anything remains.

Evidence is JSON on standard output. It holds unit identities, PIDs, start
times, executable digests, the service's observed replicas, containerd
inventory names, cgroup paths, resolver lines and DNS answers. The operator
password and session stay in the guest under the helper root; no step prints
them, and the grader fails evidence that contains credential-like text.

## Prerequisites

The lead provides these. The helper checks what it can and refuses otherwise.

1. A fresh guest created for this rehearsal with the cluster profile, so it
   has `e2fsprogs`, `conntrack`, `util-linux`, `nftables`, `jq`, `curl` and
   `busybox-static`. Set `CANAVERAL_LAB_HOME` and `CANAVERAL_LAB_PROFILE=cluster`
   as in [Provision and build](cluster.md#provision-and-build).
2. The new ref synced into the guest, which provides
   `tools/lab/mesh/provision-linux.sh` and the ARM64 runtime pins, and the
   lab runtime installed from them.
3. Both Linux ARM64 `canaverald` binaries copied into the guest at absolute
   paths, with their SHA-256 digests checked against the signed checksum
   receipts before the rehearsal. The helper verifies each digest again, that
   the old one reports `canaverald 0.10.0-rc.1` and that the new one reports
   another version. It does not verify signatures.
4. HTTPS and DNS from the guest to `registry-1.docker.io` for the pinned
   public image
   `registry-1.docker.io/library/busybox@sha256:f6a95d611e0a8780fabdb2aec43e31275b2720dfefa3e41b16835bfc42454478`.
   The service runs its `/bin/httpd` applet as `httpd -f -p 8080 -h /etc`.

```sh
set -euo pipefail
lab=tools/lab/lab
GUEST=cnv-lab-upgrade
"$lab" create "$GUEST"
"$lab" sync "$GUEST" "$SOURCE" "$NEW_REF"
"$lab" container-runtime "$GUEST"
# Copy OLD_BIN and NEW_BIN into the guest, for example under /opt/canaveral-lab/inputs.
g() { "$lab" run "$GUEST" --root -- bash -s -- "$@" < tools/lab/service-upgrade-guest.sh; }
EVIDENCE=$(mktemp -d "$PWD/service-upgrade-evidence.XXXXXX")
set -o noclobber
```

## Form the 0.10.0-rc.1 host

Run each step and read its output before the next. Every step refuses to run
twice or out of order.

```sh
g preflight "$GUEST"
g stage "$GUEST" "$OLD_BIN" "$OLD_SHA256" 620fd775c "$NEW_BIN" "$NEW_SHA256" "$NEW_BUILD"
g start-control "$GUEST"
g mesh-up "$GUEST" --dry-run
```

`stage` records the guest's `eth0` address and default gateway; later steps
refuse when the address changes. `start-control` starts the old `serve` as
the sole replicated voter, control only:

```text
serve --state-dir STATE --runtime-dir RUNTIME --node-name GUEST
  --bind 127.0.0.1:18080 --replication-bind 127.0.0.1:18444
  --enrolment-bind ETH0:18443 --mesh-advertise 198.18.124.1:51820
```

It then sets up the operator and logs in, keeping both files in the guest.

Review the `mesh-up --dry-run` output, in particular the forwarding policy,
before preparing the mesh. The provisioner needs one peer, so the helper
names the unused `198.18.124.2` through the guest's default gateway; the
mesh endpoint is `198.18.124.1` and the gateway `169.254.241.1`.

```sh
g mesh-up "$GUEST"
g tenant "$GUEST"
g host-prepare "$GUEST"
g start-host "$GUEST"
g create-service "$GUEST"
```

- `mesh-up` prepares the namespace and starts the old `mesh-worker` in it as
  root, with only `CAP_NET_ADMIN` and `CAP_BPF`. It stays on the old binary
  for the whole rehearsal.
- `tenant` creates the organisation and project, allows registry images,
  makes the node `{"control":true,"host":["container"]}` with dedicated
  tenancy and a 1000-millicore permanent budget, and writes the image
  catalogue and the one-replica service spec.
- `host-prepare` sets the forwarding sysctls, the cgroup and the 512 MiB
  image cache filesystem, starts the private containerd from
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
guest's BusyBox, and fetches `http://TASK:8080/passwd` the same way. A query
from the guest's root namespace would time out by design.

`upgrade-daemon` stops `serve` and starts the new binary in the same unit
with the same arguments and environment. It samples the task and the host
executor once while `serve` is down, every second until the mesh gate
reopens, and once more after the service reports Ready. It never touches
the executor, containerd or the mesh worker.

`restart-executor` stops the old host executor and starts the new one with
the same arguments. It samples the service and the tasks every two seconds,
for up to three minutes, until a new permit is Ready with a `cvl-` task.

The grader exits 0 for pass, 1 for fail and 3 for inconclusive. It fails on
evidence that contradicts the table above, and is inconclusive when evidence
is missing, including when no sample showed the old permit stopped with
`absence_confirmed`. HTTP is graded only once the first phase showed an
answer. Keep the five files and the grade together.

## Clean up

```sh
g cleanup "$GUEST"
```

`cleanup` also runs after a guest reboot, which every other step refuses. It
exits nonzero and keeps the helper root when a unit, mount or workload cgroup
remains. Destroy the guest afterwards with `tools/lab/lab destroy "$GUEST"`.

## Limits

- One host and one voter. Learners, membership changes, a second host and
  cross-host DNS are out of scope; ordinary renewal requires the sole voter.
- The mesh worker is not upgraded.
- An installed `canaveral-core` unit and the installer upgrade are not used.
- Only the RC1 and new binaries the lead supplies are exercised; the helper
  checks their digests and versions but not the receipts' signatures.
- [`service-upgrade.test.mjs`](service-upgrade.test.mjs) runs every step
  against [a fake guest](service-upgrade-fake.mjs). It proves the helper's
  guards, commands and evidence and the grader, not a real guest, containerd,
  the registry or either release.
