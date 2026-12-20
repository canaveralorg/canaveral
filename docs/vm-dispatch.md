# Protected VM dispatch

[D116](architecture.md#decision-log) allows cluster placement of stateless Linux
VMs on enrolled host-only nodes with the VM role. Phase 1 excludes attached
volumes, secret references and GPU memory. The first adapter uses scoped QEMU/KVM,
pinned media and no guest network. Control owns reservations and permits. The
isolated supervisor owns VM handles, start challenges, execution records and
deadlines.

## Control state

A cluster VM has `PermanentProtection::FailoverProtected` from its committed
create. An absent marker means local placement. Control checks the committed VM
role, host-only status, architecture, tenancy, permanent budget and recent
contact before proposing work. Initial placement uses the existing permanent
placement scan and local-leader proposal path. It reads a reservation before
issuing its permit. If no host matches, the VM detail shows
`placement_blocked` / `no_eligible_host`. Initial and qualified replacement placement require a
contact for the exact incarnation no more than 45 wall-clock seconds old,
three enrolment report intervals. A future contact does not qualify.
The enrolled daemon pages its committed offers over placement mTLS. Each offer
reads the spec, permit, generation and any replacement execution UUID together.
Initial placement, moves and replacements share dispatch.

Before emitting a cluster VM create, an unadmitted-permit withdrawal, a
loss-only release or a replacement with a recent-host check, the leader must wait for the committed VM dispatch gate. Activation
requires a stable membership, failover enabled at creation and support from
every voter. The leader checks support on fresh authenticated Raft TLS
connections that negotiate `canaveral-store/32-vm-dispatch` and commits the exact
voter identities under its current leadership and membership revision. Older
peers can negotiate the legacy protocol before activation. Feature entries
require the new protocol even while activation is pending. After activation,
the new protocol is also required to transfer snapshots.
Support is per epoch. A recovery epoch keeps the capability it inherits
exactly as written but never counts it, because it names identities of the
old epoch; its leader negotiates support afresh and commits a capability of
the recovery epoch before that epoch's first membership entry.

A later voter is certified while it is a learner, before promotion can enter
the Raft log. A membership change or leader transition cannot authorize older
voters through a daemon flag. Certification and subsequent membership are
persisted through log replay, leader changes and snapshots. The gate itself
changes no file format; the store formats are now schema 56, Raft format 47
and snapshot format `CNVSNP44` (the old-reader gate). Keep serving eligible
VM creates locally until activation, and require a compatible binary for every
Raft peer accessing an activated store.

Control withdraws an exact permit only while no admission has ever existed for
it. Withdrawal fences the permit and releases its reservation in one transaction.
Subsequent admission fails even if the request was in flight. Once an admission
exists, release requires exact pre-dispatch abandonment, confirmed stop or the
qualified loss path. For a deleting or superseded VM, the same committed loss and
mesh exclusion proof used for replacement releases the source without placing
its old generation.

A fenced placement hold blocks new work and releases legacy assignments as
before. A protected admitted permit and any offered cluster VM permit stay
charged. The committed result `ProtectedReservationsHeld` reports the number
still held. Withdraw an unadmitted VM by exact permit. For admitted work,
wait for confirmed stop, exact pre-dispatch abandonment or qualified loss.
Control refuses a bare retirement request or a `FencePermanentExecution`
assertion for a protected permit that still requires exact release.

A planned move starts with an operator drain: `PUT /nodes/{nodeId}/placement`
with `{"draining": true}`, the node's version as `If-Match` and an
Operation-Id, or `canaveral node drain NODE_ID --version VERSION`. The
`SetNodeDraining` command sets only the draining flag of the committed
placement hold, keeps the fence and records the drain watermark exactly as
an internal `SetPlacementHold` drain does, so the placement reconciler moves
the node's cluster VMs without a separate path. Phase 1 drains only an
active, unfenced host whose single role is the VM role. Like the other
post-rc.1 VM commands, it waits for the committed VM dispatch gate on a
replicated installation and is refused with `unavailable` before it.

Node removal without force requires an empty reservation and volume ledger.
Forced removal changes standing and keeps the reservations. Draining and
mesh revocation close authority and preserve capacity charges until exact
release. There is no separate Disabled node state. Role changes refuse to
drop a role with reservations or to add control to a host holding cluster VM
reservations. Re-enrolment requires a removed node, a new mesh key and an empty
reservation, volume and host-network ledger.

## Trust boundary and start authority

[D117](architecture.md#decision-log) trusts the authenticated host daemon to
relay committed state and fresh mesh read-back. The daemon can crash, restart,
lose or repeat messages, and read old state. A compromised daemon or another
process with its UID is outside Phase 1. Signed spec digests, attested mesh
enforcement and signed terminal receipts are later hardening work.

Only a roster-signed grant for an outstanding challenge can start or extend an
execution. The supervisor verifies it against its pinned roster and matches the
installation, epoch, host incarnation, VM generation, execution UUID and
challenge, including its supervisor and boot origin. It checks daemon-relayed
placement and admission against the reserved work. Those messages supply context
and cannot authorize start or extend the supervisor's deadline.

The daemon reads the spec, permit and generation from the same committed view
over enrolment mTLS. It sends them together in Prepare. The supervisor journals
and returns the existing `vm_launch_digest`. A replay of the same key with a
different digest is refused. The enrolled daemon re-reads the exact work over mTLS before it requests
admission and again before handing a grant to Start. Both reads must match
the digest returned by Prepare. Control also checks the digest and exact
permit before admitting or signing. The
supervisor resolves the image ID using its pinned manifest and verifies the
media and architecture before returning a heartbeat for admission.

Use `DriverBinding::start_reserved` with the verified envelope and checked
placement and admission. `Machine::reserved_authority` builds
`PlacementAuthority` inside the supervisor after checking the exact challenge,
generation, roster and signed revocation requirement. Keep
`PlacementAuthority` free of a deserialization path.

### Revocation watermark

On the replicated path, a revocation's revision is its Raft apply index in
`MeshFences.revocations`. The control snapshot reads that map and its last
applied index together. The mesh controller uses that index as the plan revision
and filters the snapshot's nodes through those revocations before projecting the
plan. A plan for index R therefore accounts for revocations through R in the
same installation and epoch. The worker opens the kernel gate after enforcing
the plan. It can renew an unchanged projection at a higher plan index only when
its existing stamp is still enforced and the new plan has identical peers and
prefixes. In that case the live gate's `grant_revision` covers the new plan
index. A plan cursor, pending apply or cached status file does not prove that
revocations are enforced.

The mesh worker `Status` RPC on `$RUNTIME/mesh.sock` reads back the live kernel
gate. The worker socket is mode 0600, checks the daemon UID, and serves Status on
the daemon's existing connection. Keep those permissions. For each Start the
daemon requests a fresh read-back after receiving the outstanding challenge and
relays it with that challenge. Bind the read-back to the installation, epoch,
host incarnation and boot origin. Include a same-boot sample time and the
worker's gate expiry and applied plan revision. Require the worker's replicated
provenance flag. Local control uses the store cursor and has no committed mesh
revocations. The two revision domains can reach the same number even if the
worker stays up across a control restart. Enrolled daemons request a tagged
mesh plan over mTLS and fall back to legacy plans for ordinary mesh operation.
The worker marks a revision as replicated only after applying that plan. A
legacy plan cannot satisfy protected VM Start. A sample before the challenge
was sent is stale. Refuse missing evidence, a closed or expired gate, a
mismatched identity or origin, and a revision below the signed
`required_revocation`. Enforced native revisions advance within an incarnation.
A worker restart closes the gate and clears its in-memory grant revision. An
earlier revision below the signed requirement can only cause refusal. Control
commits a read barrier position as the admission minimum. The barrier follows
the committed permit read, so for a replacement it covers the revocation that
preceded the reservation. The existing grant signs the value from admission.
After activation the create route classifies eligible stateless Linux specs as
protected. Hosts page offers and reconcile the supervisor's journal over its
private socket. An enrolled daemon can restart its scan from List. It forwards
only the exact signed initial grant, renewal bytes and the committed terminal
or revocation receipt. The supervisor still owns all scope checks and the
deadline.

## Session protocol

Use the installed owner-checked Unix socket
`/run/canaveral-supervisor/renewal.sock`. The client checks the exact supervisor
peer UID and the server checks the exact daemon peer UID. Use one JSON request and
one JSON response per connection, each with a four-byte big-endian size followed
by 1 to 262,144 bytes of payload. Bound each exchange to three seconds, including
the worker's receive and reply. Poll `Observe` if an operation needs more time.

Negotiate with `Hello`, carrying supported protocol versions and returning the
selected version. The first lifecycle version is 2. Require it before offering
any lifecycle work and include the selected version on subsequent requests and
responses. An older endpoint or ambiguous handshake prevents dispatch.

The prepare key is the installation, epoch and exact `PermanentWork`, including
its host incarnation and permit. Subsequent execution operations include the
`ProtectedExecution` identity returned by preparation. Bind each response to the
request and exact key. No request supplies executable or media paths, driver
handles, process IDs as authority, or deadlines.

| Request | Response and behavior |
| --- | --- |
| `Prepare` | `Prepared` returns the execution identity, spec digest and original heartbeat. Resolve the image ID in the supervisor's pinned project manifest and verify architecture and digest before admission. Replaying a key with identical inputs returns the same execution and current result until retirement, with at most one non-retired execution per permit. Refuse changed inputs for that key. Return a terminal replay with no heartbeat. |
| `Start` | Takes the admission context, fresh mesh read-back and signed initial grant. Journal dispatch before starting paused inside the generation scope. Arm the watchdog before letting the VM run. Duplicate requests return the known outcome. |
| `List` | `Sessions` returns up to 64 non-retired sessions in key order and a continuation cursor when more entries remain. Each item includes the work key, execution identity and state. A restarted daemon lists and matches them to committed state before retrying lifecycle effects. |
| `Record`, `Deliver`, `Activate` | Record returns the exact outstanding heartbeat for the execution and retry challenge. Deliver forwards the signed reply. Activate takes the verified roster handoff from the supervisor's pin. Omit `exact` to update the roster for future preparations, or provide it to update that running execution too. A delivery receipt indicates receipt. Observe reports the applied deadline. |
| `Continue` | Delivers voter-signed roster attestations and reservation replies for the exact running execution and outstanding heartbeat. The supervisor verifies them against its pinned roster and re-arms from the heartbeat’s original send time after persisting the deadline. |
| `Observe`, `Stop` | Both name the exact execution. Observe distinguishes prepared, running, uncertain, never started and confirmed stopped. Stop requests a halt and returns the terminal result only after proof and journaling. An in-progress reply directs the daemon to Observe. |
| `Retire` | Requests retirement of the exact execution with the relayed committed terminal receipt, withdrawal or revocation described below. Duplicate retirement requests acknowledge the same disposition. |

Only a matching `Refused` response can establish a definite refusal. Its codes
are `UnsupportedVersion`, `InvalidRequest`, `Conflict`, `InvalidGrant`,
`ImageMissing` and `ImageMismatch`. Return one only when the supervisor knows
the request produced no dispatch. It gives no evidence about another execution
or an earlier request. An unknown operation fails frame decoding and closes the exchange without a\nreply. A connection loss, timeout, malformed reply or unconfirmed
driver effect is always uncertain. Reconcile through List or Observe. Do not
withdraw a permit or submit another start on the strength of a transport error.

The Linux worker reads its initial checkpoint, enrolled host identity and pinned
Linux media manifest from its own mode-0600 `placement.json` in the supervisor
state directory. Run `canaverald --output json vm-placement --system` under the
enrolled daemon account to export its host identity and verified checkpoint with
an empty image list. Provision the image list before starting the supervisor.
After an epoch change, repeat the export with the updated checkpoint, restore
the image pins, and restart the supervisor so it can accept work for the new epoch.
At startup the worker writes mode-0600 `placement-status.json` with the loaded
host, image pin count and whether it loaded a renewal roster. If the write fails,
startup fails before readiness so a caller cannot accept a stale status file.
Entries bind project, image ID and native architecture to
verified disk, kernel and optional initrd files. The directory and pins must be
provisioned before offering work. Expose inventory when the pin is absent and
refuse to reserve a new execution. Only a `Prepared` reply with a heartbeat
allows the daemon to request admission. A replacement passes the execution UUID
from its committed reservation to Prepare.

Renewal grants carry the original accepted minimum. For an initial protected VM
grant, control records a nonzero committed read barrier position in admission
and signs that minimum. The supervisor requires a live replicated mesh read-back
at or above it before Start. The watchdog remains armed if the daemon loses the
socket.

The enrolled daemon renews separately from inventory. Each round lists the
supervisor's sessions. For every running local execution, the daemon records
the outstanding heartbeat and sends it to control on the ordinary renewal path.
Renewal needs only a verified renewal roster, the heartbeat path and the
supervisor. It does not wait for a placement read, an offer page, a running
report, a mesh plan or a mesh probe. A failure in any of these does not hold
back a heartbeat. A separate inventory sweep reads each session's committed
spec, reports running and terminal results, pages offers and starts work. If
an authenticated control answers that read with `PermanentReportAuthority` or
`NotFound`, the sweep withdraws the exact execution from renewal and then
requests Stop. An unavailable or unreachable placement read withdraws nothing.

A withdrawal names one exact execution, not its permit slot. Another
execution in the same slot keeps renewing. Each sweep also keeps its
per-session state, such as a pending challenge, a continuation block or a
running report, only for the exact execution it was learned for. A slot that
lists a different execution starts afresh. A withdrawal lasts while the
supervisor lists that execution. Only a complete listing that no longer holds
it ends the withdrawal. A listing that fails part way changes nothing.

Renewal checks withdrawal before `Record`, `Deliver` and `Continue`. Withdrawal
waits for each active call to return or reach its three-second timeout.
While a withdrawal waits, renewal starts none of these exchanges. A frame
already written at timeout may reach the supervisor after Stop on a
different connection. A late delivery cannot clear the supervisor's
stopping flag. Renewal discards any grant or promise set that arrives
after withdrawal. Inventory requests Stop again on every round in which
the session is still running.

Both sweeps visit at most eight sessions at once. A sweep reads the next
List page as soon as capacity opens, so a session that waits on its reply
does not hold back later pages. Each sweep starts a round at most every two
seconds. A round ends when its slowest session does, and an overrunning round
is followed by the next at once, so a slow session delays the next renewal of
every session.

Withdrawals and per-session state live only in the daemon's memory. A
restarted daemon renews every running execution the supervisor lists again
until its inventory sweep reads that execution's spec. A refusal then
withdraws it and requests Stop once more. A restarted daemon reconnects with
no attestations and no pending challenges. The restart itself grants no time.

Each heartbeat attempt starts with the control that last answered. It then
tries the other enrolment endpoints within the heartbeat contact budget, which
ends the whole round at one deadline. Discovery at each endpoint is bounded by
an equal share of the time left. A leader that has answered `RenewalReady`
may use the rest of the round for its submission, except one equal share kept
for the other endpoints. A successor that then answers `RenewalReady` in a
higher term may use that kept share even if the earlier leader's second
TLS connection stalled before submission. A timeout on that connection
or on submission removes the leader from the preferred position. A
reachable deposed leader can still receive probes and record refusals. The supervisor keeps the deadline
set by the last grant, because an unsigned refusal never reaches it.

While connected to a stable pair of voters, the host daemon gathers signed
activation attestations. A running session can request durable promises after
a transport failure, an unavailable control reply or a renewal reply of
`NotLeader`. This includes a minority voter that cannot serve a fresh
placement read. A definitive placement refusal stops the session. A renewal
refused for admission or membership reasons must wait for an ordinary grant
or expire at its current deadline. The daemon keeps attestations in memory
and backs off failed refreshes. A daemon restarted while isolated has to
obtain them again before it can continue a session.
Promises cannot start a VM, change its roster or revocation watermark, or
revive an expired lease.

### Version 2 payloads

Requests have `version`, `request` and an `operation` tagged by `type`. A
Start's `mesh` object has `installation`, `epoch`, `host`, `challenge`,
`boot`, `sampled`, `open_until`, `gate_open`, `replicated` and `revision`.
The two times are in nanoseconds on the same local boot clock. `host`
identifies the node and its incarnation. `challenge` is the complete
supervisor request, including its origin and send time.

A Retire's `evidence` has a `type` and a committed `position`. The `terminal`
variant also has `execution` and `permit`. `withdrawal` has `key`. `revocation`
has `installation`, `epoch` and `host`.

The response envelope has `version`, `request` and `reply`. A reply is tagged
by `type` with its payload under `body`.

| Reply type | Body |
| --- | --- |
| `live` | `session` and the optional supervisor-owned `deadline` |
| `heartbeat` | The outstanding heartbeat |
| `delivered` | Omitted. Observe the applied deadline separately. |
| `activated` | Omitted. The requested roster activation completed. |
| `retired` | The exact key and execution |

Session states are `prepared`, `uncertain`, `running`, `never_started`,
`stopped` and `retired`. List excludes retired sessions. Observe can still
return the exact retired identity from its replay record.

The supervisor copies and verifies kernel and initrd in its private permit
directory before offering the heartbeat. Changing a media pin requires a
supervisor restart, which fences all running protected VMs on the host. A
missing or malformed manifest leaves inventory available and disables new
prepares. Prepare uses the latest verified roster, persisted on activation.

## Maintenance bridge

[D118](architecture.md#decision-log) activates a maintenance offer only after
every named host has durably prepared the new deadline and acknowledged it. The
session worker carries the host side for one exact live execution through three
internal operations. The supervisor's binding samples its own origin and
continuous clock and observes the run before each one.

| Operation | What it does |
| --- | --- |
| Request | Journals a fresh supervisor challenge for the live execution and returns it. It carries no authority. While a durable preparation can still extend authority, no new challenge replaces it. |
| Prepare | Takes an offer that the caller has authenticated at its committed position, with this host's entry, incarnation and sorted challenge list. Durably prepares the deadline charged with the qualified bound and returns the acknowledgement evidence. The ordinary deadline and the armed watchdog stay as they were. |
| Install | Takes a committed activation that follows its offer and carries every named host's acknowledgement. It must name the exact prepared offer, challenge list and deadline under the same bound. The record and its activation are written in one write before the arm moves. It also carries the controller's solicitation ID, never nil. The confirmation is read back from the durable record and the confirmed arm, with the supervisor's sample time taken after the call arrived, and is bound to that solicitation, so the controller cannot take a cached confirmation as the reply to a later solicitation. |

Each operation needs a run that this worker holds for the exact execution,
which both the journal and the run loop see as running. It also needs a request
that names the execution's host, incarnation, generations and supervisor
origin. Stop, an uncertain or terminal state, another execution in the slot,
another incarnation or a worker restart refuses. So do a missing preparation,
an activation at or before its offer, an offer with another challenge list and
a missing or different bound. None of these refusals changes the deadline or
the arm. An ordinary grant renews as usual between preparation and
activation, and cannot shorten an installed maintenance deadline. Install is
idempotent: a lost reply is uncertain, and a retry of the same activation
for a new solicitation confirms again, bound to it, without moving the arm or
the installed deadline. A confirmation bound to another solicitation than the
call's is refused.

The private session socket carries the three operations as
`maintenance_request`, `prepare_maintenance` and `install_maintenance`, each
for one `exact` execution; the existing operations keep their encoding. The
socket accepts only the host daemon's UID, and under
[D117](architecture.md#decision-log) the supervisor trusts that daemon to relay
committed state: the call carries the offer's position, this host's node ID and
incarnation, its whole challenge list (at most 1024, sorted, never nil or
repeated, naming the request), the request and a duration up to the maintenance
maximum; install adds the activation's position, which must follow the offer,
and the fields of the controller's solicitation that the supervisor checks:
its ID, host incarnation, request, offer and activation positions. The
session refuses another execution, origin or incarnation, a malformed offer,
an activation at or before its offer and a solicitation that names anything
else than the call, before the run loop sees it, and passes the solicitation's
ID untouched to the supervisor. It replies `maintenance_declined` with a reason
when nothing moved, `uncertain` when a preparation or installation may have
happened, and otherwise the request, the preparation, or the solicitation it
carried with the supervisor's confirmation. The host daemon's `Client` runs
the same checks before sending, builds the calls from its replica's committed
offer and activation, and converts the confirmation for the store's planned
shutdown gate, returning the store's solicitation unchanged. A lost reply is
retried as above.

The host daemon's coordinator (`sessions::coordinator`) builds the host's
one acknowledgement from these calls for a pinned inventory: the host
incarnation and every protected execution it runs, which the caller reads
from one applied state of its replica.

| Step | Contract |
| --- | --- |
| `Pinned::derive(client, host, installation, epoch, applied)` | Matches every live admission on this host in one applied snapshot to a running supervisor session. The execution, host incarnation and permit ID must agree and the binding must be a VM. Pending placements, extra live sessions and incomplete matches block the round. |
| `Pinned::new(host, executions)` | Refuses an empty or oversized pin, another host or incarnation, and a repeated slot or generation. |
| `Round::collect(client, pinned)` | Checks the session list against the pin, takes one request from each execution, and checks the list again. `requests()` is this host's entry for the controller's offer. |
| `Round::prepare(client, offer, bound)` | Refuses before sending without a bound, for an offer whose entry is not exactly this incarnation and the collected challenges, or for a duration the bound does not cover. Checks the list, prepares every execution, checks each preparation's position, request, challenge digest, sample, duration and charge against the bound, checks the list again, and only then returns `MaintenanceAcknowledgement`. A repeat for the acknowledged offer sends nothing and returns the same acknowledgement. |
| `Round::answer(client, offer, activation, solicitation)` | Only for the acknowledged offer. Installs on the execution whose request the solicitation names, and returns the solicitation unchanged with the confirmation. |

The list must name each pinned execution once and running, and no other
prepared, running or uncertain session. Every failure returns no
acknowledgement and leaves the round usable. Durable preparations stay, and
a retry with the same committed offer re-confirms them unchanged. Until a
preparation lapses, the supervisor issues no new request for that execution,
so a new round's `collect` is declined. Collected requests live only in the
round, so a host daemon restart during a round leaves it waiting for those
preparations to lapse. Run one round per host at a time: a second round's
requests replace the first's, so the first round prepares nothing.

Nothing in a shipping build calls these operations or the coordinator, and
the gate stays closed in every build, so each answers `closed`. The host
daemon has no channel yet that relays an offer's host entry, an
acknowledgement, a controller's solicitation or a reply between host and
controller. No production caller supplies an applied snapshot, including
on a host without a replica. Canaveral ships no qualified maintenance
clock bound. Until those exist, the gate refuses before
anything is journaled. Once open, an installed deadline reaches the native watchdog
through the ordinary arm. A supervisor restart still fences every running
execution, so a crash before the activation leaves the ordinary lease in
force. An ignored KVM test, described in
[the lab guide](lab.md#crash-before-the-last-maintenance-acknowledgement),
prepares a committed offer on a real supervisor, kills the relay before the
offer's last acknowledgement and checks that the native watchdog halts the
run at the ordinary deadline. It uses a test-only bound.

## Stop, restart and retirement

Confirmed stopped means the supervisor proved **this execution's own scope**
empty and durably journaled the exact terminal result before replying.
A QEMU exit, acknowledged quit or missing PID is uncertain by itself. This rule
covers planned stop, deadline expiry and restart. The terminal report maps to
`StopEvidence::ExitConfirmed`. If scope identity or emptiness cannot be proved,
keep the session uncertain.

A daemon restart reconnects and grants no extra time. On supervisor restart the
service fences the execution slice, then ties the result to each journaled
generation and verifies its scope is empty before reporting a stop. A prepared
execution from an earlier supervisor run or boot becomes durably
`never_started`. It can never start. Prepare again with a new execution after
committing the terminal result and retiring the old permit. `Machine::recover`
increments the supervisor origin and invalidates the prior challenge.

An uncertain Prepare write is reconciled from its own file. A later Prepare for
another permit can continue. Retired entries keep the permit slot and the
digest of the exact execution as their replay record. The records use fewer
than 256 bytes each and remain for the lifetime of the journal. Compaction
requires a committed floor that forbids reuse of every permit it covers.

The daemon requests Stop on generation change or withdrawal. It relays the
terminal result or exact pre-dispatch abandonment to control, then relays the
committed terminal receipt, withdrawal, or revocation to the supervisor. For a
revoked incarnation, the daemon can relay the committed revocation even when
control refuses a terminal report. Scope proof is still required. Control
releases lost assignments through the committed loss and mesh proof, and a
returning host still passes re-enrolment cleanup.

Retire only after the supervisor journal records a confirmed stop or a proven
never-started result for the exact execution. Both require its scope to be
empty. Check that the relayed evidence names the exact execution or permit, or
that a revocation names its exact host incarnation. A stale or wrong receipt
can cost bookkeeping but cannot release a live scope or permit replay. Before
deleting session details or releasing private artifacts and media pins, persist
a retirement record that blocks replay of that permit and Start for its exact
execution, with reuse of the execution UUID under a new permit allowed at
Prepare and refused at control admission. Release only
artifacts or pins owned by the retired execution.

Linux starts protected QEMU in the generation scope through the installed broker
with its scope and PID checks. Firecracker bypasses that broker and is refused.
The broker changes no store format.

## Local heartbeat receipts

The control daemon emits a structured `canaveral::heartbeat_receipt` event
for VM start authority and ordinary heartbeat requests. On a managed Linux
control node, read the latest matching events in the local service journal:

```sh
journalctl -u canaveral-core.service --grep='protected VM heartbeat receipt' -n 500 -o cat |
  jq -r '.fields.receipt | fromjson'
```

Journal retention and rate limits apply. Export the relevant interval as part
of the lab run. Each event records receipt and decision timestamps in Unix
and boot-clock nanoseconds, the TLS sender, the claimed VM identity and
challenge, and the decision. The listener samples Raft role and term after
the decision in `raftRoleSampledAfterDecision` and
`raftTermSampledAfterDecision`. The store can change role or term between
authority checks and the response, especially during an election. A grant deadline
is the original host send time plus the signed duration, expressed in the
host's boot clock. Correlate it with the host's boot ID and supervisor counter.
Use the supervisor's installed deadline for the physical stop check because
it accounts for clock loss, quantization and stop latency. Compare clock-calibrated intervals across
nodes. A partitioned former leader can retain its local leader role and term
while refusing renewal. Record the successor's term independently. A control
receipt records the selected response, before transmission. The host's own
supervisor records establish which grant it installed and when the VM stopped.

TLS admission at active replicated controls uses locally applied, committed
trust. Every request except promise issuance checks fresh authority behind a
read barrier. Promise issuance still requires an eligible promise roster.

Refusals include a JSON `reason` and a local-only `cause`. The cause
distinguishes request budget expiry (`budget_expired`), failure to refresh
trust (`trust_unavailable`), failure to obtain the control snapshot
(`snapshot_unavailable`), and quorum barrier failure
(`quorum_unavailable`). When no more specific cause is available it uses
the serialized refusal reason. Credential and request rate-limit
refusals share a daemon-wide budget of one receipt per second. Grants
and refusals from authority checks bypass this budget.

A missing client certificate, an undecodable leaf certificate, or a
request-frame read failure produces no receipt. EOF or unexpected input
after a heartbeat frame cancels the waiter and records the cancellation.

## Planned move evidence

Four structured records let a lab run order a cooperative planned move. Each is
one JSON line in its service journal. Every identifier and nanosecond value is
a decimal string, and every nanosecond value is CLOCK_BOOTTIME on the record's
`boot`. A record is written only when the daemon saw the event itself. A
missing record means unknown, not absent.

**Permit commit** (`canaveral::vm_permit_evidence`, control service, event
`permit_committed`). The leader's placement reconciler writes it when its own
`PermitPermanentReport` proposal returns `Applied::PermanentPermit` for a
failover-protected replica zero. The fields are `workload` (the replica-zero
reservation UUID), `permit`, `node`, `incarnation`, `generation`, `boot`,
`boot_ns`, `committed_by_ns` and `index` (the entry's log index). `boot_ns` is
sampled just before the proposal. The entry that made the permit was appended
after that, so the commit is no earlier: `boot_ns` is the earliest-safe bound.
`committed_by_ns` is sampled after the outcome arrives, so the commit is no
later. To show a stop came before the new permit, require the stop's latest
time to precede `boot_ns`. A later bound alone is not proof. A timed-out,
retried or rejected proposal writes nothing. So does a permit that another
leader's proposal made, or a permit that a follower only applies. No other
path that creates a permit writes it.

**Launch** (`canaveral::vm_placement_evidence`, supervisor, event `launch`).
Written once per execution when its reserved start is dispatched. Fields:
`execution`, `boot`, `permit`, `dispatched_ns`, `returned_ns` and `state`. The
guest cannot start before `dispatched_ns`. `state` is the driver inventory at
`returned_ns` (for example `running` or `launch_unknown`).

**Stop** (same target, event `stop`, message `protected VM scope confirmed
empty`). Fields: `execution`, `boot`, `permit`, `stopped_ns`, `cause`, and
when known `requested_ns` and `deadline_ns`. `cause` names what the supervisor
was asked before it confirmed the stop. It does not say why the guest exited.
`requested` means an exact `Stop` operation arrived at `requested_ns`.
`released` means the session dropped the run at `requested_ns`.
`unrequested` means neither happened: the VM stopped by itself or under the
supervisor's own deadline. `deadline_ns` is the last deadline the supervisor
applied. A cooperative stop needs `cause=requested` and
`requested_ns < stopped_ns < deadline_ns`. The `deadline` record (event
`deadline`) is unchanged apart from `event`.

**Host withdrawal** (`canaveral::vm_withdrawal_evidence`, daemon service on
the VM host, event `withdrawal`). Written the first time the host daemon
withdraws an exact execution. Control refused the permit's specification read
with `refusal` (`permanent_report_authority` or `not_found`). A drain causes
this, and so do other withdrawals. The host withdrew renewal, then asked the
supervisor to stop. Fields: `node`, `incarnation`, `execution`, `permit`,
`boot`, `asked_ns` (before the read), `boot_ns` (just before `Stop`) and
`state` (`running`, `prepared` or `uncertain`). The refusal reflects control
state between `asked_ns` and `boot_ns`. A daemon restart can write it again
for the same execution.

## Continuation evidence

Two structured records let a lab run show minority continuation directly
instead of inferring it from absent grants. Each is one JSON line in its
service journal, written only when the daemon saw the event itself, so a
missing record means unknown. Every identifier, counter and nanosecond value
is a decimal string. Neither record carries a key, a signature or other
secret material.

**Reserved promise signed** (`canaveral::vm_promise_evidence`, control
service, event `reserved_promise_signed`, message `reserved continuation
promise signed`). A voter writes it after the store committed a reserved
promise and the voter signed it. A refused request writes nothing, and so
does a roster attestation. A retry of the same reservation signs again and
writes the same identifiers again. Fields:

| Field | Meaning |
| --- | --- |
| `issuer` | The signing voter's node ID. |
| `installation`, `host`, `workload`, `execution` | The heartbeat's target and execution generation. |
| `epoch`, `incarnation`, `generation` | The heartbeat's placement. |
| `host_boot`, `supervisor`, `challenge` | The host's clock origin, supervisor counter and challenge. |
| `sent_ns`, `duration_ns`, `deadline_ns` | The host's send time, the signed duration and their sum, on `host_boot`. |
| `list` (a JSON number), `activation_index`, `activation_term`, `activation_leader` | The roster list and its activation that the promise names. |
| `boot`, `boot_ns` | The voter's CLOCK_BOOTTIME just after signing. Absent when the clock cannot be read. |

**Continuation** (`canaveral::vm_placement_evidence`, supervisor, event
`continuation`, message `protected VM continuation installed`). The
supervisor writes it once it has verified the roster attestations and the
reserved promises for the execution's outstanding heartbeat, the state
machine accepted the deadline and the timer holds it for that request. A
refused continuation writes nothing. A replay of an installed continuation
writes nothing. Fields: `execution`, `boot` and `permit` as in the other
placement records; `installation`, `host`, `workload`, `epoch`,
`incarnation`, `generation`, `supervisor`, `challenge`, `sent_ns`,
`duration_ns` and `deadline_ns` as in the voter record; `due_ns`, the
installed due after the loss and quantum charges; `issuers`, the
comma-separated sorted node IDs whose verified promises for this heartbeat
count in some roster list; and `installed_ns`, sampled on `boot` after the
timer confirmed the arm and absent when that clock cannot be read. The
supervisor's next `deadline` record names the same `deadline_ns`.

An ordinary grant has a `canaveral::heartbeat_receipt` with
`outcome=granted` and no continuation record. A continuation has a
continuation record whose `execution`, `challenge` and `sent_ns` match one
`reserved_promise_signed` record from each issuer. Use clock-calibrated
intervals to place either record on the run's timeline. The proof 7 split
rehearsal applies this cross-check; see
[the lab guide](../tools/lab/cluster.md#rehearse-a-two-voter-split-proof-7).


## Lab sleep rehearsal

A Linux lab guest cannot sleep the way a Mac does, and pausing QEMU from
outside the supervisor is an unexpected execution that the supervisor fences.
The rehearsal instead sends the supervisor its own `PrepareSleep` and `Wake`
events, through the binding on the run loop that owns the execution, as a
host about to sleep would. It rehearses phase 1 item 3 on a disposable guest.
It does not replace the real Mac sleep that item still needs (D106).

Only a Linux daemon built with the nondefault `lab-sleep-rehearsal` feature
contains the rehearsal, and only `tools/lab/build-phase1.sh` turns the feature
on. Every other build, test builds included, never reads a request. The
supervisor's policy and defaults are unchanged, and the rehearsal can grant,
renew, launch or resume nothing.

**Request.** One file per execution:
`/run/canaveral-lab-sleep/<execution>.json`, where `<execution>` is the
execution generation UUID. The run loop looks for the file every 500 ms once
its run is launched. Whatever it then finds, the execution has used its only
request, so a refused or later file is never read. The checks:

- `/etc/canaveral-lab-guest` is a regular file owned by root, not a link.
- Root owns the directory and file. Their group is the supervisor worker's
  primary group (`canaveral-supervisor`). The directory has mode `0750` and
  the file has mode `0640`. The unprivileged worker can read the request.
  Only root can write or replace it.
- Neither path may be a symbolic link. The file is regular, has one hard
  link and holds at most 1,024 bytes. Write it under a private temporary name
  in the same directory, set the group and mode, then rename it into place.
- It is exactly `{"execution","permit","boot","nonce","not_after_ns"}`, every
  value a string. UUIDs are lowercase and hyphenated; `nonce` is a version 4
  UUID. `permit` and `not_after_ns` are canonical nonzero decimals.
- `execution` is the file's name and the run's execution, `permit` its
  permit, and `boot` the supervisor's boot origin (the kernel boot ID) and
  the boot of the clock sample.
- The run is running and not stopping, its VM runs that generation with no
  condition, and its arm is confirmed with no other arm pending.
- `not_after_ns` equals the armed deadline exactly, and at least 30 s of it
  remain. Cut the host's renewals first, so the deadline cannot move.

The armed deadline is the one the watchdog enforces: the `armed` record below
carries it. The placement `deadline` record carries the grant deadline,
`sent + duration`, which is later. Do not use it here.

**Sleep.** An accepted request sends `PrepareSleep`. The pause is confirmed
when the dispatch returns no outcome and no condition, the inventory shows
that generation paused, and the arm is unchanged. The supervisor must then
refuse to record a renewal request. Both hold, or the rehearsal fails and
wakes the supervisor at once.

While the sleep is verified the run loop sends the supervisor no tick, so
only the independent watchdog acts at the deadline. The paused run reports
`uncertain`, so renewals, grants, roster activations and maintenance are
refused, and it cannot launch again. A `Stop` is served as usual, after which
the supervisor wakes at once; so does a dropped session. The run loop probes
the execution's scope every 50 ms. When the boot clock reaches the deadline
plus 10 s, the rehearsal sends `Wake`, even if the scope is already empty.
After the deadline a wake fences; before it a paused VM stays paused. Nothing
resumes it.

The boot clock is bounded while paused. A missing sample or one from another
boot, a clock that stands still for 5 s, or more monotonic time since the
pause than the clock needs to reach the planned wake plus 5 s each fail the
rehearsal and wake the supervisor at once.

**Evidence** (`canaveral::lab_sleep_evidence`, supervisor journal). One JSON
record per event. The fields are `event`, `execution`, `permit`, `boot`, and
when known `nonce`, `boot_ns`, `deadline_ns` and `reason`. Every value is a
string, and nanoseconds are CLOCK_BOOTTIME on `boot`. The identifiers name
the run, not the request. `deadline_ns` is the armed deadline.

| `event` | Written | `boot_ns` |
| --- | --- | --- |
| `armed` | Once for each armed deadline while the run waits for a request | When announced |
| `refused` | The request was not accepted; nothing changed. `deadline_ns` is the current arm | When refused |
| `paused` | Only for a confirmed pause with renewals refused | After both checks |
| `empty` | The first probe that found the scope empty during the pause | That probe; the halt is no later |
| `woke` | The supervisor woke and its inventory does not show the VM running | Just before `Wake` |
| `failed` | Something was uncertain; see `reason` | When decided |

Refusal reasons are `directory`, `file`, `not_lab_guest`, `schema`,
`nonce`, `execution`, `permit`, `boot`, `clock`, `not_running`, `not_armed`,
`deadline` and `too_late`. Failure reasons are `pause_unconfirmed`,
`renewal_not_refused`, `clock_missing`, `clock_boot`, `clock_stalled`,
`clock_bound`, `stop_requested` and `released` (each followed by an
immediate wake), `empty_before_due` (the halt came before the deadline),
`watchdog_not_observed` and `scope_unreadable` (no empty scope by the wake),
and `resumed` (the wake left the VM running, in place of `woke`). The
placement `stop` record still reports the stop that follows. A sleeping run
loop reads an unchanged report, so that record usually comes just after the
wake rather than at the halt, and its `deadline_ns` is the grant deadline;
`empty` bounds the halt.
