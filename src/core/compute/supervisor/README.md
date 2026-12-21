# Host supervisor

The supervisor owns self-stop for a failover-protected VM when an
installation has at least one other node. A single-machine installation and
an unprotected workload follow their ordinary lifecycle through the host.
They acquire no self-stop timer. This is the host side of the
[architecture's fencing rules](../../../../docs/architecture.md#fencing) and the
supervisor contract in `src/core/cluster/models/lease/refinement.md`.

## Authority and execution

`DriverBinding::record_placement_request` stamps an initial placement challenge with the suspend-inclusive
host clock, then durably writes it before returning it to the sender. A slow
write can only make the send stamp earlier than network transmission. The
origin combines the boot clock with a counter incremented and durably saved
before the binding calls the driver or accepts events. Each new challenge
supersedes the one outstanding for that workload. A reply must echo the entire challenge.
After a restart the supervisor starts with no outstanding challenge or usable
authority. An exact replay of the most recent usable envelope returns its
original deadline without persisting an extension, arming again, or starting
the VM. An older response cannot consume a newer challenge.

`PlacementAuthority::from_verified` is a separate placement trust boundary. The control client
must authenticate the issuing authority and bind its reply to the installation,
host, workload, epoch, incarnation, placement generation, exact request and
duration. It must separately establish that the current committed placement
has been applied and that the host is currently admitted for that placement.
The revocation evidence must identify the required position and confirm local
application through the reported applied position in that epoch. A signed
grant by itself supplies neither fact. The constructor accepts these three
verified inputs and the machine checks their scope agrees with the local
target. The type has no wire decoder.

Epoch, node incarnation and placement generation each carry a high-water mark.
Revocation watermarks advance within an epoch. A newer placement fences any
older run and requires another fresh challenge before a new start. A stored
admission denial for the same placement requires fresh proof at a later applied
revocation position before readmission. These are conservative rules for the
independent package. An authenticated message whose purpose is to update only
admission and revocation positions uses
`PlacementAuthority::from_verified_watermarks`. Its candidate window bounds
freshness. Successful updates preserve the arm and its originating request
and confer no start or resume authority. A shorter deadline in a
`PlacementAuthority::from_verified` execution grant is a reduction, and the
supervisor forces stop. Admission denial and incomplete catch-up still fence
running workloads. An equal deadline can reuse a
still-valid arm for the same run and epoch. Once an expiry or stop is observed
or initiated, late replies cannot reopen the run. A subsequent start requires
stop proof, a fresh grant, and a new explicit start request.

```mermaid
stateDiagram-v2
    [*] --> Unknown: recover and observe inventory
    Unknown --> Stopped: prove halt
    Stopped --> LaunchUnknown: persist current authority and the uncertain start, then start paused
    LaunchUnknown --> Paused: the reply names the new run
    LaunchUnknown --> Unknown: an observation names the run, force stop
    Paused --> Running: confirm deadline arm, persist the uncertain resume, then resume
    Running --> Running: persist placement watermarks or arm a verified renewal
    Running --> Paused: prove pause before planned sleep
    Paused --> Paused: wake and invalidate prior authority
    Running --> Unknown: expire or lose trustworthy state, force stop
    Paused --> Unknown: expire or lose trustworthy state, force stop
    Unknown --> Unknown: retry unconfirmed stop or escalate
    Unknown --> Stopped: stale refusal, keep the old run apart, observe the current one
```

A planned sleep must wait for pause or stop proof. Pause invalidates the usable
grant and its challenges. Wake requires a new challenge, current placement and
admission, revocation catch-up, and time remaining before resume. An unannounced
wake forces stop. The native platform has to inhibit vCPU execution before
userspace wakes, including for unexpected sleep. `L` bounds wake detection
and independent stop initiation, and bounds pause confirmation from the
supervisor's request in the fixture. A native unannounced-suspend pause bound is
still unmeasured. Being able to stop within `L` after wake cannot establish
that no instruction executed in the intervening interval.

## Ordinary renewal

The shared `canaveral_supervisor::renewal` module defines canonical compact
UTF-8 JSON with the field order in the version 1 goldens. Decoding re-encodes
the message and requires byte equality. `Message::signing_bytes` prepends
`canaveral/renewal/v1\0` to those bytes. Replies use ECDSA P-256 with SHA-256
and ASN.1 signatures. High-S signatures are accepted. Deduplication uses
request identity and contents. The scripted signer lives in tests.

The authenticated bootstrap roster may have membership position
`(term 0, index 0)`. The supervisor accepts that position when it matches
the independently applied configuration and the durable first-placement pin.
The position identifies the voter roster used to record the request.
A renewal grant still requires the pinned voter's signature, a nonzero
committing term at or above the local term floor, and a commit index above
the pinned roster's index. The supervisor also checks the exact outstanding
request, execution and origin before persisting and arming any later cutoff.

The request binds the workload and host, authoritative placement generation,
driver execution UUID, epoch, incarnation, roster log ID, fixed duration,
and the node's boot/process origin, challenge and original send stamp. Grants
echo it and add the issuer, committed renewal log ID and required applied
revocation position. Refusals echo it with the issuer, term and named reason.
Log positions and term floors are ordinal. Stamps are nanoseconds on the
node's boot-local continuous clock. `LeaseDuration` is a host duration in
nanoseconds. The wire carries no controller time or receipt time.

The authenticated configuration owner obtains the digest in
`ConfigurationInput` from independently verified applied control evidence.
The internal verifier checks the installation, epoch, roster log ID, fixed
duration and exact voter map against that digest before creating
`AppliedRenewalTrust`. The placement owner installs it through
`FirstPlacement::with_renewal_configuration` during durable provisioning. A record
without that pin cannot acquire its first one from configuration delivery.
The supervisor owner holds the binding and supplies current applied trust
through `DriverBinding::apply_renewal_configuration`. Renewal transport receives only
`RenewalClient`, with request and deliver methods. The durable policy includes the
applied roster's log ID and a SHA-256 digest of all voter identities and keys.
The map is hashed in UUID order with the prefix
`canaveral/renewal/voter-keys/v1\0` and each voter's UUID bytes, big-endian
64-bit key length and SEC1 key bytes. The echoed policy is signed with the
reply. Verification retains the trust revision it actually used. The binding
compares that revision with applied trust at delivery. An observed mismatch in
the pinned policy durably disables renewals for the epoch while leaving the
installed deadline in force. Restore applied trust on restart independently
of reply verification.

For a committed roster handoff, the owner verifies the signed checkpoint chain
and calls `DriverBinding::activate_renewal_configuration` for each step from
the durable pin. Each step advances the log position in the same epoch.
A stable roster can change voters only through a joint checkpoint naming both
lists. The joint policy digest binds the ordered lists and their voter keys.
Only a voter in every list is accepted as a renewal issuer. Activation persists
the new pin and term floor, discards pending renewal challenges from the old
policy, and keeps the existing arm and revocation watermarks. Replayed and
unproven changes leave the pin in place.

Use `RenewalClient::record_request` at the five-second heartbeat cadence.
It requires a live armed execution and syncs each new request before sending.
A retry supplies the original challenge and returns the original request.
The journal admits up to 32 simultaneous requests and never evicts a still
eligible request to make room. It expires entries against the continuous
clock. Restart preserves the on-disk journal until recovery fences it.
Restart, reboot, sleep fencing and execution changes invalidate it.

`Event::Renewal` accepts a verified reply for the current execution and
matching persisted request. The local admission proof already applies to the
exact placement. The signed position is the combined admission/revocation
barrier required by contract (c). A grant below the highest accepted term
is refused, and a refusal leaves the installed deadline alone. Following
`OrdinaryRenewal.Receive`, the supervisor keeps the maximum of the installed
deadline and the new send-time deadline. `Timing::deadline` charges lost
elapsed time and timer quantization before arming. Renewal only issues an
arm. A valid same-placement update advances admission and revocation
watermarks without extending a running deadline. Wake admission can resume
a paused execution only within its existing deadline. Phase 3 reconciliation
must call `DriverBinding::allow_reconciler_start` before ordinary driver start.
This is advisory until wired into production.

Expiry initiates stop before writing evidence. An occurrence becomes visible
in `Report::protected_lease_expired` after its own durable write. Until then
the authority record carries the unpublished evidence, and recovery retries
it. The binding refuses a new start while
evidence is pending. `DriverBinding::expiry_evidence` returns up to 32
unacknowledged occurrences, oldest first, including previous boots. API and
dashboard consumers key by execution UUID and acknowledge a processed prefix
through `acknowledge_expiries`. The file store syncs an acknowledgement cursor
before removing consumed sidecars. Retry acknowledgement to finish interrupted
compaction. Production watchdogs must supply generation-bound expiry evidence
through a durable channel independent of the binding. The native drivers
currently lack that channel. Recovering a different boot alone supplies no
proof of its cause.

The control signer must meet these obligations:

1. Recover the epoch, pinned configuration, term, disablement and applied
   authority. Authenticate each request. Verify every echoed field against
   the request and committed state before proposing, including placement,
   admission, the pinned roster and keys, duration equal to `D` and the
   request's term floor. Treat the node's stamp as opaque.
2. Deduplicate identical requests within a term and refuse an ID reused
   with different contents. A retry in a new term requires a new committed
   renewal with the original ID and stamp.
3. Before signing, durably store the exact renewal on the pinned majority
   and locally apply a same-term leadership barrier and renewal. Sign the
   original stamp and committed identifiers. Set `required_revocation` to
   the applied admission/revocation position at commit. Immediately before
   signing, recheck leadership and term and exact equality of effective and
   applied configurations, including learners and snapshot configuration.
4. Persist signing disablement on a configuration mismatch before any
   further reply. Keep it through overwrite and restart and use
   `RenewalMembershipChanged` for the refusal. Serialize loss against renewal
   in the future loss package.
5. Persist each replica's own suspend-counting clock cutoff atomically with
   its applied authority and index. Future loss waits from that cutoff,
   never from the node's stamp. Wait the full `W` after re-anchoring an
   uncertain origin. Keep loss disabled until that anchor is durable.
6. Use the signing key only in the renewal domain. Roll out decoder support
   to nodes before emitting a new version. Unknown versions fail closed
   with `UnsupportedVersion`.

The [protected VM dispatch contract](../../../../docs/vm-dispatch.md#revocation-watermark)
uses the Raft apply index for both committed revocations and replicated mesh
plan revisions. Check the worker's live gate and deadline in the same local
boot clock. Mesh owns packet enforcement.

## Timing and durable ordering

All host instants are integer nanoseconds since the same boot's continuous
clock origin. No wall clock is used. Authority starts at local send time.
The machine subtracts the certified maximum lost host time, then rounds the
absolute due instant down to the timer quantum. Authority whose duration
exceeds the configured maximum, whose window is empty or expired, or whose
arithmetic overflows is refused. A backwards or unreadable clock fences the
workload. An installation without a trustworthy continuous clock or bounded
lost time cannot supervise a protected workload.

| Trial parameter | Units and role |
| --- | --- |
| `a, b` | Lower and upper clock rates relative to real time. The host configuration uses `b` as integer parts per million at or above 1,000,000. |
| `E` | Cumulative forward error over a hold, in controller-clock nanoseconds. |
| `L` | Maximum real nanoseconds from due instant to independent stop initiation, including wake and timer dispatch. The host reports the initiation bound using `ceil(b * L)` with `b` expressed as a ratio. |
| `S` | Maximum host-clock nanoseconds from initiation to physical power-off. The binding requires the driver's declared stop bound to fit this budget. |

The completion bound adds `S` to the initiation bound. Bounds on evidence
round up. Timer admission rounds toward earlier stop. This rounding assumes
timer dispatch latency is included in `L`. Charge the native timer and clock
resolution and any bounded elapsed time lost across sleep.
The architecture's 90-second ordinary lease plus 15-second margin gives the
default controller hold. Those figures and the fixture timings are
illustrative until native trials establish the bounds. Deployments must
calculate an admissible maximum duration with those measured bounds. The
controller reservation and proposal formulas are inputs to that calibration
and remain on the controller side.

Before an arm or extension, the binding must successfully commit the record.
The authority record has a bounded JSON payload and a SHA-256 checksum in a versioned
header. The local store writes a private temporary file, syncs it, atomically
renames it over the record, and syncs the containing directory. The directory
must be trusted, owner-only, and have one writer. The record carries placement
and admission watermarks, the process counter, outstanding challenge, original
send time and accepted grant, candidate deadline, and last report. Decoding
checks generation identity and timestamp ordering before accepting evidence. A record
from version 5 or earlier takes the load failure path below and fences the
workload. Version 6 introduced transition receipts and retains the VM supervisor
token issued at provisioning. Version 7 keeps that layout and allows a pending
start to name its generation. Readers accept versions 6 and 7. The next
successful save of a version 6 record publishes version 7 with its transition
receipt. A successful
write followed by a crash may leave only the older timer armed. `DriverBinding::recover`
uses the record as a floor and collects inventory before taking any new
authority. All load failures, including a missing record, fence the workload.

First placement issues a VM supervisor token, durably provisions the record
with it, and only then prepares the VM through `Driver::for_supervisor` with
the same token. The driver stores only a SHA-256 verifier of the token with the
instance. Retry preparation with the same token, and keep the supervisor record
outside the VM instance directory. Start, arm and resume always use the token
of a record that passed every check of `load`.

For an exact-generation VM start, `DriverBinding::reserve_start` creates a
one-use reservation and saves the placement challenge before returning
the heartbeat. The trusted control client supplies the independently
verified placement, admission and signed grant to `start_reserved`. The
grant must match the outstanding request and reserved UUID. The supervisor
retains the grant term as a renewal floor and computes the deadline from
the original send time.

The start intent records the reserved UUID in the existing inventory
generation field before driver dispatch. An ordinary paused start still
has an unnamed intent. A named intent provides an identity for containment
after a lost reply or crash. It proves neither successful launch nor halt.
A refused reserved start discards its authority, even when a pending expiry
receipt later succeeds. Recovery never reconstructs a launch reservation.
If the driver still reports an earlier stopped UUID, the supervisor keeps
the reserved UUID as an unresolved superseded run. A new start requires
matching halt proof or a new boot. A supervisor that only reads version 6
refuses all version 7 records, including containment reads.

Recovery has an authorized stop for a surviving run. When `load` refuses the
record, the binding still reads the target and token of a checksummed
supported record through `Store::containment`. It uses that token only
to observe, pause and stop the run, never to start, arm, resume or admit. Pause
and stop always use the token-scoped handle: without a token the binding
refuses them with `SupervisorTokenRequired` before reaching the driver, and a
token the instance does not match is refused, never retried as an ordinary
stop. The binding therefore cannot stop a protected run whose token is lost
with every copy of the record: a missing, torn or older-version record, or a
copy for another target. The armed watchdog
and the service-level interlock own fencing in that case, as they do for a
stalled supervisor.
Only the placement path can initialize a record through `FileStore::provision`
with a `FirstPlacement` marker asserting verified first placement. Provisioning
durably claims a separate one-shot receipt before creating the authority file.
Each update first syncs a transition receipt containing the predecessor and next
digests and monotonic authority floors, then the record, then the final receipt.
An interrupted publication recovers those floors while clearing the arm, request
and usable deadline. A restored older record or missing receipt causes fencing.
An interruption outside a verified transition between
those writes fences the workload and requires operator reconciliation. Keep
the receipt current when restoring data. Restoring both files from the same
old snapshot would remove the local rollback protection.
Within an epoch, a save also refuses a lower renewal term, a cleared renewal
disablement or a changed renewal pin.

Removing both files is a deliberate operator reset. Before doing so, prove the
previous placement is stopped, quiesce or contain every supervisor and driver
worker, and reconcile the placement with the control plane. Archive the
expiry sidecars and acknowledgement cursor with the retired placement's
history before reprovisioning.
Reprovision only with a fresh verified placement at a current epoch and
incarnation.

Reports carry the current inventory, the set of displaced generations whose
halt is unproven, and a boot-scoped clock floor. Each inventory carries the
state and evidence for one generation. A pause acknowledgement dates that
pause. Only irreversible halt proof yields a last-execution bound, because
a guest can resume after the pause. A halt proven by the escalation worker
carries no timestamp. A sample older than the saved same-boot floor disables
admission and uses that escalation path.

Before start, arm or resume, the binding persists uncertainty and the
dispatch floor. A start can create a guest before the driver returns its
identity. A resume, pause or stop makes the named generation uncertain.
An arm persists the requested deadline before the driver acknowledges it.
Each arm also names the supervisor process that set it and the request whose
send stamp anchors its deadline.
The binding dispatches start, arm and resume only after the write succeeds.
Pauses and stops can proceed without a preceding write because saved evidence
already admits execution and writes would delay containment. A saved report
can therefore trail live inventory. Recovery observes before taking authority.

The driver contract refuses a stale generation before changing the current
run ([driver contract](../backends/vm/README.md)). The binding maps that
refusal of a stop, pause, resume or arm to `StaleRun`, because retrying it can
never succeed, and maps every other driver error to `Failed`, so another
refusal and an unknown outcome take the same path. A worker timeout disables
the binding and starts the escalation worker.

| Operation | Inventory before dispatch | On success | On driver error | On worker timeout | Evidence kept |
| --- | --- | --- | --- | --- | --- |
| Observe | Unchanged. | A named stop is halt proof. A different named generation displaces an unproved current run. An unnamed result cannot clear a named run. | Keep positive stop proof, force-stop a named uncertain run, or wait for the next tick if the run is unnamed. | Uncertain, then escalation. | Same-generation evidence only. |
| `StartPaused` | `LaunchUnknown` without a generation, persisted. | `Paused` for the returned generation. | Observe immediately and contain what the driver finds. | `LaunchUnknown`, then escalation using the late generation if available. | The start's dispatch time follows the returned identity. |
| `Arm` | Persist the unconfirmed deadline. | Confirm the arm. | Fence and force-stop. | Uncertain, then escalation. | Confirmed and unconfirmed deadlines for this generation. Only a confirmed arm drives expiry. |
| `Resume` | `Unknown`, persisted. | `Running`. | Fence and force-stop. | Uncertain, then escalation. | Dispatch history and arms. |
| `Pause` | `Unknown`. | `Paused` with the acknowledgement time. | Fence and force-stop. A failure at expiry is a late pause. | Uncertain, then escalation. | Dispatch history and arms. |
| `ForceStop` | `Unknown`. Record the first stop initiation. | `Stopped` with a completion time that also bounds last execution. | Uncertain. `ExitedUnverified` also leaves halt unproved. | Uncertain, then escalation. | Stop initiation and dispatch history. Clear the arms on halt proof. |
| Emergency stop | Independent worker. | The report names the generation the worker proved halted. The proof carries no sample or completion time. | Keep an unnamed result from displacing a named run. A different named run displaces the prior unproved run. | Uncertain. | Known generation identities and their own dispatch history. |
| Stale refusal | Any named run mutation above. | — | Move the refused run to `superseded` and observe once. A second stale refusal in the same tick records the run and yields to the next tick. | — | Dispatch and arm history of each refused run. |
| Clock loss | — | Disable admission and escalate without a sample time. | — | — | The last usable floor and generation identities. |
| Recovery | — | Restore same-boot uncertain runs and observe first. A reboot resolves the previous boot's displaced runs. | An invalid record fences admission. | — | The durable clock floor, dispatch history and arms of unresolved same-boot runs. |

A superseded run is an unproved generation displaced by a different named
observation, a stale refusal or an escalation that names another generation.
Every such run has its own entry in `superseded`, and any entry prevents a
challenge or start. An unnamed observation, including `Unknown(None)` or
`NotOwned(None)`, provides no halt proof. The binding never dispatches
another mutation to an entry in the set. Only matching halt proof, a reboot,
or a deliberate operator reset can clear it.

| Time stamped on `Inventory` | Source | Why it holds |
| --- | --- | --- |
| Dispatch time | The boot clock sample when the machine issues a mutation. | A floor for later samples about the same generation. It follows a start only when the reply identifies that run. |
| Sample time | The boot clock at an acknowledgement or observation, or at an uncertain transition. | Stale values retain an earlier valid sample when available. Clock loss and untimed escalation supply no fresh sample. |
| Stop initiation | The first force-stop dispatch for this generation. | Dates the request for containment. |
| Pause time | The boot clock at the pause acknowledgement. | Dates that pause. |
| Stop completion and execution bound | The boot clock at a matching stop or stopped observation. | The generation halted at or before this sample. |
| Escalated halt | The escalation worker's generation-matched proof. | The worker supplies no timestamp. |

| Driver error | Mapped to | Why it holds |
| --- | --- | --- |
| Clock read fails, or its worker times out | Clock loss, or driver timeout. | Without a reading no deadline can be checked, so the binding disables itself and escalates. |
| Observe fails | `Failed`, then fence. | The current run is unknown. A named run is stopped; no named run waits for the next tick. |
| Start fails | `Failed`, still `LaunchUnknown`. | Even a refusal is resolved by the immediate observation, which names any run that exists. |
| Stale refusal of a run mutation | `StaleRun`. | The contract guarantees no change was made and that a retry is refused again. |
| Any other run mutation error | `Failed`, then fence, or `Unknown` without proof for a stop. | Another refusal made no change, but execution cannot continue under an unconfirmed mutation; an unknown outcome needs a stop. |
| Arm or resume found too late | `Failed` without a call. | The deadline has passed, so it must not execute. |
| Escalation stop or observe fails | Recorded escalation error, `Unknown`. | A stop without a confirmed generation cannot be halt proof. |

A sampled completion beyond the bound leaves the physical timing unproven.
`ExitedUnverified` is mapped to possible execution. If stop or observation is
unconfirmed, the binding leaves the workload ineligible and retries with a
fresh observation on the next tick. Clock failure and driver timeouts record the
separate escalation result, including unverified exit or an unanswered attempt.
When clock evidence is unavailable, the report carries proof without a
completion timestamp. An unresolved report requires the service
manager or operator to escalate outside this library.

## Maintenance preparation and activation

The supervisor side of [D118](../../../../docs/architecture.md#decision-log)
has three durable steps on one live execution and one clock origin. None of
them is wired into the daemon, and no production clock bound exists, so
maintenance stays disabled.

1. **Request.** `FileStore::begin_maintenance` stages a random challenge for
   the running execution in the `.maintenance` sidecar.
2. **Preparation.** `VerifiedMaintenanceOffer::from_verified` takes the
   authenticated offer's position and this host's entry: node ID,
   incarnation and the exact challenge list. The list must be sorted, free
   of nil and repeated IDs, and name this request; its digest is bound into
   the preparation. `prepare_maintenance` refuses another host, incarnation,
   placement or driver generation, and persists the prospective deadline
   separately from ordinary authority. The watchdog does not move.
3. **Activation.** `DriverBinding::install_maintenance` takes a
   `VerifiedMaintenanceActivation` that names the offer and follows it in the
   log. It refuses unless the durable preparation matches the offer's
   position, request, challenge digest and deadline exactly, and the
   execution is still live under its ordinary authority. The installed
   deadline and its activation are written in one authority record before
   the driver arm moves, through the same persist-then-arm path as a
   renewal. The method then reads the record back and returns a
   `MaintenanceConfirmation` only if the saved report shows the confirmed arm
   at that deadline. That is the second confirmation, sampled on the host
   clock after the call arrived. The call carries the controller's
   `SolicitationId`, random and never nil, and the confirmation binds it, so
   the controller counts it only as the reply to that solicitation and a
   cached confirmation cannot answer a later one.

Both preparation and activation take `Option<MaintenanceClockBound>`.
`TimingLimits::lost_host_ns` is qualified only over the ordinary lease
hold, and the maintenance deadline never charges it. A missing bound,
one whose interval is shorter than the offer, or one below the ordinary
bound refuses. A bound that differs from the one used at preparation would
produce a different deadline from the acknowledged one, so activation
refuses it as `WrongOffer`.

A rejected offer leaves the record and arm unchanged. A retry of an installed
activation returns a fresh confirmation, bound to the retry's solicitation,
without moving the arm or the installed deadline, even after a later request
has replaced the sidecar. The supervisor keeps no record of solicitation IDs:
the controller counts one reply per ID, and the binding is not persisted. If the supervisor crashes after
the record write and before confirming the arm, the watchdog keeps the
ordinary deadline unless the new arm already took effect. In that case
the watchdog enforces the maintenance deadline. Neither outcome supplies a
confirmation. A restarted supervisor has a new origin and no authority.
An ordinary renewal stays open under a maintenance arm. A shorter grant leaves
it in force, and a later one replaces it and retires the installation.

Integration still owes the following:

- The host daemon authenticates the committed offer and activation, checks
  that the challenge list names exactly the requests of the host's protected
  executions, collects every execution's preparation into one host
  acknowledgement, calls `install_maintenance` with each controller
  solicitation's ID after it arrives, and returns that confirmation
  unchanged with the solicitation. The daemon's private session socket
  carries these calls for one exact execution and passes the ID untouched
  ([VM dispatch](../../../../docs/vm-dispatch.md#maintenance-bridge)). Its
  coordinator checks a pinned inventory's list and collects the preparations
  into one acknowledgement; nothing calls it yet, nothing supplies the pinned
  inventory from the replica, and no channel relays an offer entry, an
  acknowledgement or a solicitation between host and controller.
- Control counts each confirmation only as the reply to the solicitation it
  is bound to, checks it against the exact installation, charges its age
  from the solicitation and clock uncertainty, and blocks the planned
  shutdown without a usable confirmation from every named host. The store's
  planned shutdown gate does this; nothing calls it yet.
- A host can pass a `MaintenanceClockBound` only after a qualification of
  its clock over the maintenance interval. Until then both steps refuse.
- A placement grant for a running execution that ends before an installed
  maintenance arm is refused as `NonForwardDeadline` and fences the run, as
  any shorter placement deadline does.

## Process and native admission

Run the binding in a small supervised process separate from the daemon. The
daemon may hand it verified input and request a protected start. Only the
supervisor may hold mutation handles for a protected instance. It owns the
durable record, samples the boot clock, handles sleep and wake, and schedules
ticks at the earliest armed deadline. Use `DriverBinding::spawn` to give
each instance a separate runner thread and keep its stop independent of
another binding's call. A lock inside a shared driver can still time out
multiple instances, so the platform watchdog remains necessary. Each
synchronous driver call has a bounded wait. Expiry of that wait disables further admission on the binding
and starts a separate escalation attempt. Rust cannot cancel a blocked driver
call. Each binding can retain one timed-out driver worker and one escalation worker.
During a save with an armed generation, a scoped worker polls the
suspend-counting clock at a configured interval of at most a quarter of `L`.
It initiates stop only once the installed arm is due, and retries an
uncertain result while the save remains blocked. The runner joins the worker
before it can arm again. The binding retains the total attempt count and the
last 16 results. Native qualification must measure scheduling and dispatch
within `L` and physical completion within `S`. The native watchdog remains
necessary if a driver clock read or stop call itself hangs.
An in-process lease blocks replacement for the same ownership handle while
either worker remains active. A halt result obtained while a mutation is
pending leaves inventory unknown. Once the mutation returns, the binding reads
fresh inventory and stops any late generation before reporting a definitive
stop. The driver must reject late mutations to stopped or superseded generations. Include scheduling, driver calls and worker timeouts
when qualifying the `L` and `S` budgets. Use a dedicated privileged boundary
or service identity and prevent daemon or hypervisor auto-start. Daemon crash
leaves this process, its durable floor, and the independently armed timer in place.
Supervisor crash requires a service-level interlock that inhibits an existing
VM before any replacement supervisor takes requests. The driver does not
supply it: losing driver control neither pauses nor stops a guest. An unarmed
guest keeps running, and an armed one is fenced only by its armed deadline.
The replacement forces
stop on surviving execution and takes fresh authority only after proof. The
driver watchdog or helper is the final enforcement layer if the supervisor
stalls. A supervisor tick also enforces expiration even if that timer is
unresponsive.

| Driver | Execution gate | Native work required |
| --- | --- | --- |
| Protected mutation handles | Prepare through `Driver::for_supervisor` and scope each mutation to the token in the authority record. On a protected instance an ordinary handle cannot start, arm, pause, resume, stop or destroy, and its observation never attaches to a detached helper. | Keep the authority record private to the supervisor process and preserve it across restarts. |
| Linux QEMU | The supervisor owns the paused start, arm and resume sequence. The QEMU watchdog uses a boot-time timer and the VM must run outside any auto-restart unit. | Qualify the generation-bound stop and timer checks at arm and resume, supervise helper and VM containment, and provide pre-wake and supervisor-loss interlocks. A userspace timerfd can react only after an unannounced wake. Test dedicated identity and common-cgroup freeze behavior. |
| Apple Virtualization | The supervisor configures a supervised, unstarted VM, arms it and then resumes it through the helper. Planned sleep pauses an armed guest and wake never resumes it. Only an explicit `resume` continues a paused guest; `start` and attach never do. Detach and reattach leave the guest and its armed deadline as they were. | A dead helper does not prove its separate VM service stopped. Qualify an independently runnable timer and physical power-off path even if the helper's main actor blocks. Lost helper and cross-instance contention can leave driver calls uncertain. |

After an arm whose reply is lost, the driver's timer may hold the later
deadline reported as `arming`, not the confirmed `armed` one. The guest can
therefore execute until that later deadline. The control plane must reserve
the workload through the later deadline, including its initiation and
completion bounds, before it issues a grant that relies on the earlier one or
releases the workload elsewhere. Granting a renewal must count as possibly
armed from the moment the grant is sent.

Tokens protect against incorrect daemon wiring and components holding an
ordinary driver handle. A same-user process with filesystem access can read
the authority record or tamper with local state. A separate service identity
or equivalent process boundary is required against that threat.

The daemon wiring package must quiesce or contain every outstanding driver
worker before replacing its binding. A timeout alone does not establish that
an old driver mutation has finished.

Linux host-join installations publish `canaveral-supervisor.service` beside
the daemon. The worker runs as `canaveral-supervisor` and keeps its authority
journal in its private state directory. The separate-process fixture
exercises the length-framed Unix socket exchange. Package 8 must attach an
active binding before the installed daemon uses that transport. Both sides
check the peer UID. The supervisor verifies forwarded control signatures
using the roster pinned to its binding. The daemon can neither present a
placement grant as a renewal nor mutate a driver through this socket.

The privileged broker has two operations. It certifies the startup fence
and submits the connecting watchdog's kernel-pinned pidfd to systemd as a
transient scope. Names derive from the execution UUID. Each watchdog checks
its own membership before spawning QEMU. The broker supplies neither VM
arguments nor elevated execution credentials. Scopes have no restart
policy and retain their deadline when the daemon or the supervisor service
stalls. This path requires cgroup v2 with `cgroup.kill`, Linux 6.5 or later for
`SO_PEERPIDFD`, and systemd 255 or later for `PIDFDs`.
Protected QEMU launch requires the broker. The lab can explicitly select
its own containment through the test-only driver entry point.

The startup and shutdown fences kill any surviving scopes in the dedicated
slice and require `populated 0` for the whole subtree. When the slice is
absent, it contains no scopes. A failed read or a populated slice at the
recovery bound leaves admission closed. The machine retains the authority
journal, and recovery of a binding denies old authority and durably advances
its process origin. Scope emptiness allows the service to accept requests.
The binding still requires matching halt evidence before it permits another
execution of the workload. Restart neither renews nor resumes the old run.
Daemon upgrades keep the supervisor running with its own protocol-pinned
executable. A supervisor protocol replacement fences the VMs. Drain-first
replacement belongs to package 16.

A process stop or a freeze of only the supervisor unit leaves the VM-scope
watchdog runnable. The policy for a freeze that includes both cgroups remains
open. The macOS service must satisfy the same proven-halt gate. The
[Apple host trial](../../../../tools/lab/cluster-results.md#supervised-apple-host-on-21-december-2026)
verified the separate test supervisor with a signed helper. Installed macOS
services provide no protected VM admission. VM dispatch must attach admitted
bindings to the Linux renewal service in the next package. Native timing and
physical-containment trials remain open.

The inventory oracle exhausts 11,837,184 six-step continuations from five
prepared checkpoints: empty, running, paused, awaiting a stop of a replaced
run, and after the resume intent is saved. Every saved record must keep the
provisioned token. The enabled actions vary by
checkpoint. They cover lifecycle events, observations of named and unnamed
runs, delivered or lost replies, refusals, failures, timeouts, worker
return, replacement, exit and removal, crash before dispatch or reply, same-boot
restart with a clock below its saved floor, and reboot. Every prefix checks
live and saved evidence against independent generation and execution ledgers.
It checks that unresolved identities survive, admission remains closed when
required, stale mutations are not retried within a tick, and a tick reaches
a return within ten commands. The normal suite also runs four fixed-seed
histories of 2,048 steps each and the separate lease-authority simulator.

The finite model assumes generation-scoped driver proof and trusted boot
identity. A crash can lose an observation before its identity reaches a
checkpoint. A clock fault that still returns samples at or above the saved
floor cannot be detected from the record alone. Native hardware trials
must verify the boot clock, stop evidence and driver timing. The renewal
oracle always prints its effective seed. `CANAVERAL_RENEWAL_SEED` sets it for
replay or soak runs.

`Event::Unsupported` for promise, membership, recovery and maintenance
authority returns `NotSupportedYet` without changing the deadline.
Maintenance activation uses only the
[checked path above](#maintenance-preparation-and-activation). Loss
decisions, returning-node cleanup and readmission, including detaching
obsolete volumes, are later packages. Mesh ingress, relay expiry and
revocation enforcement belong to the mesh layer.
