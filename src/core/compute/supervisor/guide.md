# Host self-stop supervisor

Phase 1 includes a [host supervisor](README.md)
for protected VMs in a multi-node installation. It binds an
authenticated ordinary grant to a recorded request and its original
suspend-inclusive send time. It commits placement, revocation and admission
state before enabling or extending execution. Protected guests start paused
and resume only behind an armed driver deadline. A stop with missing physical
proof leaves the workload ineligible. First placement provisions a supervisor
token with the record, and the driver refuses protected mutations from any
handle without it. Recovery uses the token of a refused record only to stop a
surviving run; without a token, or with one the instance does not match,
recovery cannot stop it.

Version 7 reads version 6 records and upgrades them on save. Before downgrading
to a version 6 supervisor, confirm that protected runs have halted and follow
the placement recovery procedure. A version 6 reader refuses version 7,
including the token needed for containment.

Linux host-join installations add `canaveral-supervisor.service` under a
dedicated account. Protected QEMU watchdogs and their guests run in one
transient scope per execution under `canaveral-vm.slice`, outside the daemon
and supervisor service cgroups. A watchdog checks its scope membership before
launch and refuses when the broker is missing or systemd cannot attach it.
The UID-checked private Unix socket is ready for package 8 to attach an
active binding and switch the daemon's VM renewal transport.

On restart, the supervisor keeps its renewal socket closed until surviving
scopes are empty. It sends `cgroup.kill` to the dedicated slice and checks the
recursive population flag. A failed or unconfirmed fence prevents startup.
The prior execution's journal remains available to the binding. Recovery
requires fresh authority and a new start after halt proof.

If only the daemon or supervisor stops making progress, the QEMU watchdog
enforces its installed deadline on `CLOCK_BOOTTIME`. A freeze that also takes
the watchdog cgroup out of execution is an open policy decision. macOS
protected-service admission stays closed. The [Apple host trial](../../../../tools/lab/cluster-results.md#supervised-apple-host-on-21-december-2026)
used a test supervisor on an awake Mac. Installed service containment
and physical sleep remain unverified.

Hosted Linux and macOS run the deterministic driver and recovery tests through
`core/host-supervisor` and the separate-process fixtures through
`core/foundation`. VM dispatch and native timing qualification remain
integration work. The supervisor handles only the host's self-stop layer of
[cluster fencing](../../../../docs/architecture.md#fencing).

Ordinary renewal binds authenticated requests and signed replies to one live execution and
one pinned roster. The supervisor persists outstanding requests before sending
and retains the greatest valid send-time deadline. The report carries a durable
`ProtectedLeaseExpired` occurrence per expired execution. The daemon owns
transport, control signing, and API and dashboard projection.
If control cannot supply a valid grant, including when a former leader
still answers connections, the supervisor stops the workload by the existing
deadline and records expiry for that execution.
