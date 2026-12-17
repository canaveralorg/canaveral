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
contact before proposing work. It offers only committed work, with the exact
reservation and permit. Initial placement, moves and replacements share dispatch.

**PR B must gate the first emission of the new commands on a committed version
gate.** Older voters cannot decode them. The gate must establish support among
voters before they can receive a new command, including across membership and
leader changes. Local feature flags and supervisor protocol negotiation alone
cannot establish that support.

Control withdraws an exact permit only while no admission has ever existed for
it. Withdrawal fences the permit and releases its reservation in one transaction.
Subsequent admission fails even if the request was in flight. Once an admission
exists, release requires exact pre-dispatch abandonment, confirmed stop or the
qualified loss path. For a deleting or superseded VM, the same committed loss and
mesh exclusion proof used for replacement releases the source without placing
its old generation.

## Start authority

Only the roster-signed initial grant can authorize a start. The supervisor
verifies the signature against its own pinned roster and matches the exact
installation, epoch, host incarnation, VM generation, execution UUID and
outstanding challenge, including its supervisor and boot origin. An admission
and other unsigned state relayed by the daemon supply context. Independently
check the applied placement and admission against the reserved work. A stale
daemon view cannot authorize a start or replace that verification.

The VM grant binds the execution and challenge but carries no proof of the
committed VM spec. Before starting, obtain the spec for the exact generation
through an independently verified committed projection. Cross-check the Prepare
inputs against it. Otherwise a compromised daemon could substitute image or
resource inputs even for an execution whose grant is valid. The selected image's
bytes and architecture still come from the supervisor's pinned manifest.

Use `DriverBinding::start_reserved` with the verified envelope and independently
verified placement and admission. `Machine::reserved_authority` then constructs
`PlacementAuthority` inside the supervisor after checking the exact challenge,
generation, roster and signed revocation requirement. Keep
`PlacementAuthority` free of a deserialization path.

The initial grant signs `required_revocation`, the minimum committed watermark.
The worker endpoint is `mesh-worker`'s `Status` RPC on `$RUNTIME/mesh.sock`
(the daemon's configured `mesh_socket`). Its current response is diagnostic.
The worker and daemon share a UID, and the worker accepts unsigned `Apply`
requests from that UID. Neither peer UID nor a worker response can establish
that a revision is committed and enforced. Do not use the reported
`grant_revision`, the status file or any value forwarded by the daemon as
start evidence.

The protected read-back must come from an enforcement path whose identity and
inputs the daemon cannot replace. Authenticate the worker through a
root-controlled endpoint or broker and require that it verifies a control
attestation for the exact applied plan before reporting the live kernel gate.
Bind the revision and read-back to the installation, epoch, host incarnation
and boot origin. A read-back before the start challenge was sent is stale.
Refuse if the signed requirement or authenticated read-back is absent, the
revision is too low, the gate is closed or expired, or the host was revoked.
A compromised daemon can withhold work and cause unavailability. It cannot
establish a required revision, fabricate applied enforcement, or start a VM
with a stale grant or read-back. The existing worker cannot provide this
proof yet. Production start stays refused until B signs the required value
and the enforcement path provides authenticated read-back.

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
| `Prepare` | `Prepared` returns the execution identity and original heartbeat. Resolve the image ID in the supervisor's pinned project manifest and verify architecture and digest before admission. Replaying a key with identical inputs returns the same execution and current result until retirement, with at most one non-retired execution per permit. Refuse changed inputs for that key. Return a terminal replay with no heartbeat. |
| `Start` | Takes the admission context and signed initial grant. Journal dispatch before starting paused inside the generation scope. Arm the watchdog before letting the VM run. Duplicate requests return the known outcome. |
| `List` | `Sessions` returns up to 64 non-retired sessions in key order and a continuation cursor when more entries remain. Each item includes the work key, execution identity and state. A restarted daemon lists and matches them to committed state before retrying lifecycle effects. |
| `Record`, `Deliver`, `Activate` | Record returns the exact outstanding heartbeat for the execution and retry challenge. Deliver forwards the signed reply. Activate uses the verified roster handoff from the supervisor's pin. A delivery receipt indicates receipt. Observe reports the applied deadline. |
| `Observe`, `Stop` | Both name the exact execution. Observe distinguishes prepared, running, uncertain, never started and confirmed stopped. Stop requests a halt and returns the terminal result only after proof and journaling. An in-progress reply directs the daemon to Observe. |
| `Retire` | Requests retirement of the exact execution with the committed terminal receipt or verified fence evidence described below. Duplicate retirement requests acknowledge the same disposition. |

Only a matching `Refused` response can establish a definite refusal. Its codes
are `UnsupportedVersion`, `InvalidRequest`, `Conflict`, `InvalidGrant`,
`ImageMissing` and `ImageMismatch`. Return one only when the supervisor knows
the request produced no dispatch. It gives no evidence about another execution
or an earlier request. A connection loss, timeout, malformed reply or unconfirmed
driver effect is always uncertain. Reconcile through List or Observe. Do not
withdraw a permit or submit another start on the strength of a transport error.

The session inventory can negotiate version 2 and return recovered state before
the QEMU adapter is wired. That endpoint cannot reserve a new execution or
begin dispatch. Callers must get an actual `Prepared` reply with its heartbeat
before asking control for admission.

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
execution from an earlier supervisor run or boot is void and can never start.
`Machine::recover` increments the supervisor origin, discards the outstanding
start challenge and retains only same-boot run observations. Startup persists the
new counter and clears the saved challenge. `reserved_request` requires the
current origin. That enforces rejection of the old grant across both restart and
boot-origin change. It does not void or retire the outer session journal.

C must persist that void disposition and test recovery of a journaled Prepare
before Start, both after a same-boot supervisor restart and after changing the
boot origin. Replay the delayed old grant and assert that it cannot launch.
After the truthful pre-dispatch abandonment or withdrawal and retirement, a
fresh Prepare must get a new execution. Obtain a fresh permit if the old
admission or a replacement reservation already fixes the execution UUID.

The daemon normally requests Stop on generation change or withdrawal, relays the
terminal result or exact pre-dispatch abandonment to control, and asks the
supervisor to retire after it verifies the committed receipt. A withdrawn permit
can have no admission. The supervisor still proves the execution never started
and its scope is empty, then verifies committed withdrawal before retiring it.

Control may refuse reports from a revoked incarnation. The alternative route
requires supervisor-verifiable evidence of committed revocation and execution
closure for the exact incarnation, plus an empty scope and a durable terminal
result. Control releases lost assignments through the committed loss and mesh
proof, and a returning host still passes re-enrolment cleanup. A generation
change by itself supplies no proof of stop.

The store has committed withdrawal, loss closure and revocation transitions.
It does not export a signed receipt or an independently verifiable applied
proof for this socket. The supervisor must refuse retirement when the only
receipt is a daemon assertion or a revision number. A future receipt must bind
the exact installation, epoch, incarnation and permit or execution to the
committed transition. A transport-authenticated daemon reply does not supply
that proof. The same verification requirement applies to a normal committed
terminal receipt. Until a verifier has the right artifact, keep the exact
terminal journal and allow it to be observed again.

Delete the session journal only after the scope proof is durable and a
committed terminal receipt, withdrawal or revocation is independently
verified. Release private artifacts and media pins only for the exact retired
execution. Keep durable retirement information sufficient to reject replay of
its permit and execution.

Linux starts protected QEMU in the generation scope through the installed broker
with its scope and PID checks. Firecracker bypasses that broker and is refused.
Store formats remain SQLite 50, Raft 47 and snapshot `CNVSNP42`.
