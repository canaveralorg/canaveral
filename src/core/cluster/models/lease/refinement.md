# Runtime refinement obligations

The table gives the evidence available to the process that acts. Immutable
wire certificates stand for authenticated messages sent by the named
process. The physical clock, watchdog and fence assumptions require native
tests. The tables describe obligations for a later implementation.

## Raft and host lease

| Model action | Local inputs | Required persistence and ordering |
| --- | --- | --- |
| `Heartbeat`, `HearHeartbeat` | Host monotonic send time and request identity. Receiving leader's term and authenticated request inbox. | Preserve original send time, epoch and incarnation through the log and reply. The model fixes epoch and incarnation in this layer. |
| `AppendGrant` | Local applied prefix and owner, received request, term, and next index. | Serialize with loss proposal. Append the request identity and send time. An append alone cannot emit an executable grant. |
| `AppendLoss` | Local installation anchor, applied grant cutoff, applied assignment and reservation table. | Serialize with signing promises and grant proposal. Wait before appending. Persist the loss and conflicting-promise exclusion pin together before using local storage as a vote. |
| `AppendBarrier` | Local log end and current term. | Append a current-term record without waiting for application of the inherited suffix. |
| `SendAppend` | Local predecessor index and term, suffix and commit index. | Send the payload from the local log. An acknowledgement must correspond to this exact prefix in the current term. |
| `StoreAppend` | Sender term, matching local predecessor, local commit prefix, newly written loss entries and local reservations. | Persist term, the matching log splice and any new pins before the success response. Enforce the reservation gate on the actual durable write, including bulk replication. An overwritten but unresolved index retains its pin. |
| `HearAppend`, `CommitPrefix` | Authenticated term/prefix match evidence already received and local voter configuration. | Advance the commit index through a current-term index with a quorum under Raft. Acks have one identity per voter. Commit advances over earlier entries without lease checks. |
| `Apply` | Next local committed entry. For a grant reply, the leader's current term and the acknowledgements it has received. | Apply effects and resolve that slot's pin before advancing application. Persist the grant/owner state and the safe grant cutoff before acknowledging or opening another lease-sensitive slot. Recover the cutoff conservatively if the local monotonic origin changes. Keep the grant's original host timestamp in the reply. Reply only for an entry in the leader's own term and only with fresh majority contact; an inherited grant records its cutoff and gets no reply. |
| `Campaign`, `Ballot` | Durable vote, candidate leadership and full last-log evidence. | Order votes by `(term, leader node ID)` and identify each leadership by that full pair. Persist the vote before responding and preserve the vote and log across restart. Compare freshness using the full log ID. |
| `HearBallot`, `Install` | Authenticated election replies bound to the active campaign's full leadership identity. | Install from the local quorum certificate and take a new local wait anchor. Clear volatile leadership evidence on restart. The stored entries and pins survive. |
| `Challenge`, `Promise` | Host send stamp and running-authority status. Voter's current membership authority, local reservation clock and unresolved pins. | Bind signed promises to their originating challenge, incarnation, epoch and list. Persist the reservation, including its physical stop tail, before reply. Use the same durable exclusion as the AppendEntries store path. |
| `UseGrant`, `UsePromise` | Local monotonic clock, assignment and authenticated authority with original send stamp. | Extend only to the calculated send-time deadline. An exact replay is idempotent. Verify incarnation, epoch, current admission and revocations. Carry requires a blocking set under one eligible list and continuing live execution. A promise cannot create a new execution. |
| `Start` | An authenticated placement message emitted on applying the committed assignment. Current incarnation, revocation position and generation validation are required for later starts beyond the one modelled generation. | Persist enough admission state to reject obsolete authority across restart. Applying a matching committed assignment precedes emitting the placement message. |
| `Fault`, `Tick`, drop and flip | Native process state, monotonic clocks and directed communications. | Persist durable log, votes, applied assignments, the reservation table and pins under power loss. Clear leadership/election and queued volatile evidence on restart. A missing packet or reachable address supplies no authority. |

Native proof obligations include identifying an OpenRaft storage path that
allows the promise gate and pin to be serialized with the actual append,
and needs a safe (non-success) response while a conflicting reservation
exists. A wrapper that observes a successful append afterwards cannot
supply this contract. Verify leader self-append, batched follower append,
splice, snapshot import and compaction, crash before and after each
durable boundary, and delayed acknowledgement after a term change.
Snapshot installation must preserve unapplied pins and materialize the
applied authority state before advertising readiness. A committed grant
and a later loss must use the same applied prefix and conservative time
origin. Verify that with stored entries inherited from a crashed leader.

### Mapping model terms to OpenRaft leadership

Canaveral uses OpenRaft 0.10.2 with `leader_id_adv`. Its leadership checks
bind the term to the leader node ID. Read each model term as one OpenRaft leadership
`(term, leader node ID)`, ordered by that pair. Several leaders can be
elected in one numeric term. At most one can commit in that term. Mapping
the ordered leaderships to model terms is a refinement argument. A
higher-ID candidate campaigns at its local vote term plus one, so it
cannot already hold the lower leader's entry from the campaign term.
A voter in both the lower leader's write quorum and the higher leader's
election quorum either grants the higher vote first and rejects the
lower append, or stores the lower entry first and rejects the higher
candidate's less fresh log. A follower's `append_entries` calls
`update_vote` before storing the append. The checker does not verify
this argument mechanically. Recheck vote ordering, election freshness
and vote-before-append ordering when upgrading OpenRaft.

Recovery compares uncommitted tails across survivors. Two leaders of the
same numeric term can leave entries in those tails, so recovery compares
the full OpenRaft log ID `(term, leader node ID, index)`, in vote freshness
order. `RecoveryLogOrder` checks that case explicitly.

## Membership and timing boundary

- Map each actual storage vote to authenticated evidence for the same
  unresolved index, epoch, and list at storage. Derive historic quorums
  for that index from Raft entries and their effective configuration.
  A recovered node must reconstruct the same meaning after log trimming.
- A voter seals old promise authority durably before attesting to a
  membership cut. Raft activation must be conditioned on a sealing
  majority of that old list. Joint loss uses independent storage
  majorities of both lists. A host learning a view must verify the view
  and count only certifying voters in that view. Exercise disjoint
  sides, old and new list receipts arriving out of order, and a crash at
  the seal/cut boundary. The checker has no seal rollback path.
- `Tick`, `BeginStop` and `Pause` represent a physical elapsed clock
  and an independent supervisor. Enforce a bounded time from due or
  unannounced sleep to initiation and bounded initiation-to-termination
  time regardless of daemon responsiveness. Both the timer and durable
  meaning of the deadline survive suspend. Measure drift, forward
  discontinuities, lost elapsed intervals, wake while overdue, VM pause
  latency and last physical execution under I/O and process hangs.
- `WakeHost` preserves nonexecuting state. `Resume` uses current local
  epoch, incarnation, revocation position and an unexpired lease. Verify
  that the hypervisor cannot run a guest instruction between wake and
  validation. `HangOrRecover` only changes daemon responsiveness.
  `SleepController` and `WakeController` use a local sleep flag and
  cumulative error envelope. After an uncertain clock discontinuity,
  inhibit new loss authorization until a safe fresh anchor is known.
- `AuthoriseLoss` uses a local wait threshold. `StartReplacement` uses
  delivered authorization. The one-grant timing model proves the elapsed
  portion of the append precondition. The same proof must apply to the
  actual cutoff maintained across repeated grant and membership changes.

## Recovery

Phase 1 enables recovery only in a stable pair with one survivor or a
stable four-voter group with two survivors. With three survivors, 1 and
2 can both self-pledge while 3 pledges to 2. Once 2 records 3's receipt,
2 cannot convert and 1 cannot collect every receipt. Every guard can
hold in this permanent impasse.

Phase 1 refuses recovery when two of three control nodes are lost. The
single survivor does not intersect every write majority, so recovery
could lose an acknowledged write. The owner kept this refusal in D119.

| Model action | Local inputs | Required persistence and ordering |
| --- | --- | --- |
| `Fence`, `Approve` | Exact stable roster and external attestation that named machines are powered off, or cut off from every host and running no protected execution. Recovery candidate's current epoch and own surrender journal. | Verify the installation recovery key signature (D124) and bind the approval to installation, epoch, candidate, exact lost and survivor lists, creation time, expiry and nonce. Reject and record expired or replayed approvals. No process reads live peer or model fence state. Test loss of reachability without actual fencing and power-on of a fenced controller. |
| `Shutdown`, `Pledge`, `Receive` | Authenticated approval, old-group identity and the stopped store's frozen log and snapshot base. Candidate receives a reply from one survivor. | Shut down the old store, then persist the exclusive surrender and frozen frontier in one FULL transaction before replying. Read the journal before starting Raft. Retry the same surrender idempotently and durably record receipts before using them. |
| `Convert` (D120) | Its own self-pledge and the lower candidate's authenticated durable self-pledge for an otherwise identical manifest. | Convert the self-pledge once, before recording a receipt from anyone else or seeding. Persist that decision before sending the new receipt. A converted survival pledge cannot become a self-pledge again. |
| `Promise`, `Fault` | Old epoch authority and local pledge/fence status. | A surviving voter cannot grant renewed old authority after surrender, even following restart. Previously delivered host authority may remain physically live until its original deadline and stop tail. |
| `Anchor`, `Seed`, `Publish`, `Start` | Complete durable surrender set, frozen suffixes and snapshot bases, stable-roster evidence and local elapsed bound. | Start the conservative wait after all receipts are durable. Restart the full wait after uncertain clock continuity. Extend the ordinary wait through each possibly live, drift-adjusted maintenance hold within the certified clock-loss bound and its stop tail, even when all holding hosts are fenced. Beyond the bound, refuse unless the approval fences every holding voter or host-only node. With that approval skip the uncertified hold and observe the ordinary wait. Require a survivor cut intersecting every write majority of one stable configuration. Refuse joint or later membership evidence. Select the complete frozen log and snapshot base with the greatest full OpenRaft log ID, using vote freshness order. Replay with replies and signing disabled. Journal the selected image, its boot node ID and new epoch durably before exposing placement authority. Publish and Start boot under the candidate's own node ID with the replayed state and a sole-voter roster, including when another survivor supplied the selected log (D123). |
| `Join`, `Clean`, `Promote`, `OldCommand` | New group's committed admission, local incarnation and epoch, revocation and cleanup results. | Persist the new epoch and a higher incarnation before accepting new commands. Discard old vote/lease authority and complete revocation catch-up before new-group promotion. Reject old-epoch commands after reboot. Verify joint promotion and surviving old processes on real multi-controller runs. |

`RecoveryFrontier` checks a one-way split with a follower that durably
stored an acknowledged write whose commit it never learned. It also
checks the intersection witness for a joint entry with both write
majorities, including evidence compacted into a snapshot base.
`RecoveryContest` assumes the stable four-voter cut with two survivors.
It searches interleavings of its bounded actions, including lossy
proof and receipt delivery, crashes and retries. It counts physical
executions by host and generation. Its progress property checks for an
irreversible pledge impasse. It does not assume eventual delivery or
prove recovery under indefinite crash or packet loss. The two-voter
frontier completion check assumes fair drain and seeding once frozen.
The pair's `SingleExecution` holds by construction because the original
execution is absent. The `RecoveryFrontierMembership` baseline never
seeds. The overlap becomes reachable only with `ignore-membership`.
`SurrenderFences` restates the model guard that
a voter shuts down before pledging and stays shut down across restart.

The [offline store journal](../../store/src/recovery.rs) claims the same
ownership lock as normal Raft startup. It matches the approval to the
local stable activation, refuses a later membership in the unapplied
suffix and commits the intent and frontier before returning a receipt.
Startup refuses the journal even if the original reply was lost. Schema 51
stores one pledge in a singleton row without an epoch key. Before a later
epoch can surrender, conversion must replace the database or a later slice
must key the journal by epoch.
The [tests](../../store/src/recovery/tests.rs) exercise local pledge
exclusivity, WAL recovery before an old-epoch open for
`SurrenderFences`, and preserving the unapplied suffix for `AcknowledgedWriteSurvives`.
The offline selector requires one matching receipt from every survivor.
It orders the frozen frontiers by term, leader node ID, then index and
breaks equal-log-ID ties by lowest survivor node ID. The selected receipt
identifies both the log frontier and its own snapshot base.

Two availability cases still need a decision before enabling intake.
If the candidate pledges before expiry and another survivor first receives
the approval after expiry, that survivor cannot accept it. A new nonce
cannot replace the candidate's pledge. Also, survivors with different
applied recovery keys may be unable to verify one common approval.
In both cases the missing receipt prevents seeding. An operator must
never clear a surrender to work around either refusal.

The signed intake verifies the approval against the local copy of the
installation recovery key and binds it to the survivor's frozen state (D124). It retries
the identical approval idempotently, refuses any other use of a taken nonce
and records refusals of authentic approvals. Its entry point is disabled in
this build. Authentication of the roster, receipt exchange and conversion,
the drain, and new-epoch startup still need runtime wiring.

The offline [publication](../../store/src/recovery/publish.rs) covers
`Publish` and `Start` for D123. It requires the candidate's pledge to come
from a signed approval that verifies under its durable key, every
survivor's receipt and the seed journal written after the drain, which
records the candidate as the boot node ID. It checks that the image is
still the selected frozen log and snapshot base, replayed, at the new
epoch, with an installation record and one stable roster naming the
candidate, and refuses a membership change, seal or leader command in
flight. It boots the replayed state under the candidate's node ID with one
membership entry in a fresh term that makes the candidate the sole voter,
also when another survivor supplied the log. It keeps every replayed pin,
hold, offer and revocation and never writes the frozen stores. It stages,
syncs and renames the result, so a crash leaves no store or the complete
one and a retry confirms the same receipt. A retry first removes the
staging file with any write-ahead log, index or journal an interrupted
attempt left beside it, because a stale log would replay into the fresh
copy.

The sole-voter roster drops every other old issuer's CA from the trust
bundle, so the same transaction removes their control authority from the
domain (D34), as an applied membership change does. The caller supplies
the membership domain effect, which must be the version the last control
entry of the frozen log recorded. It runs for every old voter and learner
the new roster no longer trusts, then for any other node row that still
carries the control role or a CA, such as a row of another incarnation or
a node outside the old roster. The candidate's row is left as it is. If any
other row still grants control authority afterwards, publication refuses
and leaves no store, so mesh TLS, join material and report admission in
the new epoch trust only the candidate. The candidate keeps its own
authority: its row must leave the domain effect unchanged, and when the
new roster trusts the candidate's CA, the row must carry the control
role and that CA at the roster's incarnation. Otherwise publication
refuses and leaves no store. Old membership receipts stay only
under a trusted roster, whose snapshot can carry them.

The same transaction revokes the mesh key of every node the verified
approval lists, lost voters and host-only nodes alike, so the recovery
epoch never runs with a listed key admitted. Each listed node row gets
the revocation an ordinary lost host gets (D110): its current
incarnation under the key the row records, uncleaned and without a
recovery successor, so cleanup, rejoin and replacement treat it as they
treat any revocation. A listed incarnation already revoked under that key
keeps its revocation; one of an earlier incarnation does not stand in for
the current key. Every replayed revocation and read-back stays. A mesh
revision is the log index of the entry that committed it, and one entry,
the sole-voter membership entry, commits all of these, so they share its
index in consecutive slots by node ID. The first plan of the epoch has
that revision and carries them together, one read-back through it covers
them all, and no old-epoch read-back reaches it. The journal keys slot 0
by the bare index as before and later slots as `index.slot`, which only
publication writes. A listed node without a row has no mesh key in the
replicated state. Publication refuses instead of skipping a listed key
when an unlisted node holds the same key (`ListedMeshKeyShared`), when
the listed incarnation is revoked under another key
(`ListedMeshFenceConflict`) and when the journal lacks room
(`MeshFenceCapacity`), and it checks that every unlisted node keeps
exactly its mesh authority.

A candidate store has one publication target, derived and never chosen
by the caller: `recovery-publication/store.db` inside the frozen store's
own physical directory, which holds no other store. Every retry, restart,
symlink, redundant path or rename within that directory reaches the same
target, finds the publication there and confirms it, so one frozen
candidate never yields two stores of the recovery epoch. Publication
refuses a frozen database file with a second hard link and a target
directory that is a link or not a directory, and it creates the
directory durably only after every premise holds. The binding needs no
schema change and never writes the frozen store. A copy of the frozen
store, or a database moved to another directory, is another file with a
target of its own, so the runtime must not copy or move a frozen
candidate store and must start the recovery epoch from
`publication_target`.

A target returned as usable may hold acknowledged writes of the recovery
epoch, so it is never built again from the seed. A durable witness,
`recovery-publication.witness` in the candidate's directory and outside
the target directory, binds the frozen candidate file, the publication
receipt, the new epoch and, once published, the target file. It is
written under the candidate's ownership lock, through a synced
temporary file and rename, as staged before the target is renamed into
place and as published before publication returns, so Start must follow
a successful `publish`. A retry after a crash at any step stages the
same store again or confirms it. Afterwards a missing target or target
directory refuses with `PublicationLost`, another file in its place, a
target without a witness or a target changed under a staged witness
with `PublicationReplaced`, and a damaged witness or one of another
candidate file, publication or epoch with `PublicationWitnessInvalid`.
The witness depends on the storage system preserving both identity and
history. A file-by-file copy that changes the recorded device or inode
numbers refuses. Device renumbering on reboot can also reject the original
candidate or target. Keep the node offline, verify the original volume
and its mount, and restore the original storage mapping before retrying.
If that identity cannot be verified, leave the node fenced. There is no
supported way to rebind a witness. Never delete or edit it to force a
retry.

A snapshot or block restore can roll back the witness and database while
preserving both identities. Publication can then confirm an older store
that has lost acknowledged writes. In-place rollback and inode reuse can
also go undetected. Losing both witness and target can look like first
publication. A staged witness restored without its target can look like
an interrupted publication and permit restaging. Never start a recovered
epoch from a rolled-back volume or a mixture of backup generations.

The [tests](../../store/src/recovery/publish_tests.rs) cover a candidate
booting the other survivor's image, the lone survivor, crashes before and
after the rename with stale sidecars, a retry after start, each missing
premise and byte-identical frozen stores. Crashes before and after the
staged witness, after the rename and after the published witness
converge, and a target never returned as usable is staged again even
when its directory is gone. After start and a write, a moved, missing
or replaced target, a missing target directory, a deleted or
rolled-back witness and an aliased, torn, edited or rebound witness are
refused without regenerating the target. They show one fixed target
through a file link, a directory link, a redundant path and a rename,
and refusal of a hard-linked store and of a linked or non-directory
target. With a trusted roster they
show removed voters, a learner, a row of a newer incarnation and a node
outside the roster losing control authority in the publication, its
snapshot, a restart and the join material, while the candidate keeps its
own. A domain effect that removes nothing, fails, has another version or
also strips the candidate is refused, and so is a trusted candidate row
without the control role, with another CA or at another incarnation.
For mesh keys they show two of four lost voters revoked at one cut, one
under a newer incarnation, through start, the rebuilt snapshot and a
restart; one of two with listed host-only nodes, an earlier
incarnation's revocation, an already revoked host, a host without a row
and the newest old read-back, through a retry and crashes before and
after the rename; unlisted survivors, learners and hosts keeping their
authority; and each refusal, and a read-back that would already reach
the cut, leaving no store.

The domain [rejoin transition](../../../domain/src/apply/compose/rejoin.rs)
covers `Join`, `Clean` and `Promote` for a non-control survivor (D32). It
refuses outside an epoch a recovery started, so it cannot run while
`RECOVERY_ENTRY` keeps publication refused, and no command reaches it.
`Join` takes an older-epoch offer (D122: an epochless one counts as epoch
1) for the node's current incarnation, with its recorded enrolment key and
a fresh mesh key that no node or revocation holds. It refuses a node that
still has control authority, a reservation or a project network slice. In
one write it makes the node the next incarnation in `Joining`, clears its
certificate, bumps its ledger revision, revokes the earlier incarnation's
mesh key, marks the copies that incarnation held stale while keeping their
bytes charged, and drops its cleanup-run tracking. Commands for the earlier
incarnation are refused as stale. `Join` marks the exact returning
incarnation on the previous key's revocation, including one committed
before the return. If the key has since rotated or that revocation is
already cleaned, the request is refused without changing the journal.
Only the marked successor is quarantined. Ordinary token enrolment after a
loss still activates before confirming mesh cleanup. An operator can
remove the quarantined incarnation, discard its copies and enrol a later
incarnation with a new token. The mesh gate still requires cleanup.
`Promote` checks the cleanup report against the current state in the same
write that activates the node. It checks the incarnation and keys, the current
ledger revision, a revocation journal at least as new as the committed one,
no execution outside its assignments, no ephemeral leftover, no attached
volume, exactly the charged copies kept stale, a new unique certificate
fingerprint and an issuer that is an active control node's current CA. It
then closes every open revocation of that node's earlier incarnations.
The report covers the entire journal and stale-copy inventory. Leaving
one open would still exclude the new key. The revoked keys stay barred.
Both steps are idempotent, change nothing when refused and read only
committed records, so a restart or snapshot keeps the quarantine.
 The [tests](../../../domain/src/apply/rejoin_tests.rs)
cover each refusal, stale commands, a copy discarded after the report,
replay from the same records and corrupt fences.

The store's [survivor rejoin](../../store/README.md#survivor-rejoin)
commits both steps through leader-local Raft entries that apply only in a
recovery epoch. Each entry is bound to its committing leader, term, exact
roster, installation and epoch. Promotion needs mesh exclusion for every
revocation it closes, bound to that revocation's position, incarnation and
key. Exclusion means committed read-back or a full drain under the
committed, qualified mesh drain bounds, and the certificate's issuer must be
the committing leader. A store of the initial epoch never proposes either
entry and refuses both at apply. The
[tests](../../store/src/recovery/rejoin_tests.rs) publish an epoch from an
initial-epoch store with an enrolled host, commit the join, keep the
quarantine across restart and against ordinary activation, and refuse a
dirty report. After the drain they promote and rerun. They also refuse
forged authority of an old epoch, term, roster, leader, incarnation or
installation, stale actors and senders, foreign issuers and missing,
partial, short, rebound or reordered exclusion. They wait for qualified
bounds and a continuous clock, and refuse everything on an initial-epoch
store. The [store integration test](../../store/src/recovery/store_integration_tests.rs)
uses a two-of-four cut without VM dispatch history. It keeps slot 1 in
quarantine across a restart, refuses stale cleanup and a proof for slot 0,
then promotes the returning node after a full drain. That node joins as an
empty learner and catches up across another restart. Slot 0 stays open.
A second run of that cut selects an image with a real keyed grant and
dispatch activation; the learner joins only after the epoch certifies its
own voter afresh, and keeps the grant and both slots across restart.
There, before and after the restart, a report forwarded as the earlier
incarnation is refused at the leader, and committed commands addressed to
it apply as `StaleIncarnation`. The same commands for the rejoined
incarnation apply on both nodes.

The runtime must meet these requirements before enabling rejoin.

- Call the store paths only after releasing or moving the earlier
  incarnation's assignments and network slices.
- Authenticate the enrolment key on the join path and the cleanup report
  as the new incarnation, as the store's authenticated wrappers require.
  Former control nodes without a recorded enrolment key need another
  identity proof.
- Issue the certificate from the leader's (the candidate's) CA and hand it
  over only after promotion commits.
- Run a build that decodes the rejoin entries on every member of the
  recovery epoch.
- Have the returning node discard its old store and persist its new
  epoch and incarnation before taking commands. Restore any control role
  through membership.
- Exclude any interim reader or peer that would discard the quarantine
  marker.

These gates remain before recovery by approval can be enabled:

1. **Old readers (met).** Publication writes the first noninitial epoch
   with schema 56, `CNVSNP44` and ALPN `canaveral-store/32`, which
   changed together. Every earlier binary refuses that store at open,
   refuses its snapshots by marker and fails ALPN negotiation with its
   peers, so none can open the new epoch or install its state. The
   [old-reader tests](../../store/src/tests/old_readers.rs) pin those
   checks. `RECOVERY_ENTRY` still keeps publication refused for the
   remaining gates.
2. **Snapshots for new members (met in the store).** The rebase keeps
   every replayed renewal confirmation, maintenance offer, activation and
   dispatch capability exactly as its old leader wrote it, and records the
   sole-voter entry that opened the epoch as a recovery base in the
   control state, one per recovery. Snapshot validation derives from the
   bases the epoch that wrote each position. A claim stays valid only when
   its leader is of that epoch, its position lies after the base that
   opened the epoch and in a term below the base that closed it, and its
   roster revision lies in the same epoch. An activation belongs to its
   offer's epoch. A store of the initial epoch has no base and an
   initial-epoch snapshot carrying one is refused, so ordinary acceptance is
   unchanged. A new-epoch snapshot needs exactly one base per recovery. An
   old claim retagged with the new epoch, an old claim on the new roster or
   past the base, and a missing, extra or misplaced base are each refused.
   Restoring a keyed protected confirmation checks its ledger at the epoch
   that wrote it, never at a later one, and a confirmation must name an
   execution of its own leader's epoch. Publication refuses with
   `InheritedStateInvalid`, and leaves no store, when a replayed hold would
   not stay valid in such a snapshot, or when a keyed protected
   confirmation is not filed under its execution or would not restore
   against the published inventory and ledger
   ([keyed grant tests](../../store/src/recovery/grant_tests.rs)). The
   [tests](../../store/src/recovery/publish_tests.rs) publish an image
   carrying old-epoch holds, start the epoch, build its snapshot and install
   it on a member of the new epoch, which then holds the same obligations.
   The store also provisions a genuinely empty learner of a non-initial
   epoch behind the disabled entry point (`recovery::create_learner`). It
   holds no installation or epoch record, stores and applies no log before
   its first snapshot, takes the epoch only from a snapshot of exactly its
   installation and epoch, and then catches up, restarts and holds the same
   obligations as a learner that cannot vote or campaign. Publication
   compacts the replayed log, so Raft starts every new member from a
   snapshot. VM dispatch support is per epoch: the inherited capability
   stays exactly as the old leader wrote it and certifies only old-epoch
   identities, so before its first membership entry the recovery epoch's
   leader negotiates support afresh and commits a capability of its own,
   and promotion certifies each new voter again. The
   [dispatch tests](../../store/src/recovery/dispatch_tests.rs) add a
   genuinely empty, gated learner through Raft to an epoch published from a
   store with a real keyed protected grant and a real dispatch activation,
   and the [publication tests](../../store/src/recovery/publish_tests.rs)
   join and promote a learner on the hold-carrying image. The daemon still
   has to create such a member (gate 4). Pruning inherited holds once they can no longer be used
   stays with the activation-record work.
3. **Holds bound to the old epoch (met).** The published store keeps the
   source's renewal floor, promise reservations and loss anchor, but
   their samples come from the source's clock. An origin names one boot
   of one machine, and a cloned or restored machine can report another's
   origin, so no sample of the candidate's clock is ever compared with a
   copied one. The [first start](../../store/src/recovery/clock.rs) of a
   publication forgets the copied renewal cutoff and watermark and marks
   the promise journal uncertain, in the transaction that starts the
   renewal state, and records that it did so. The floor, each
   reservation's full original hold and every maintenance offer and
   activation stay. The first qualified sample then stamps a fresh cutoff
   and restarts each hold in full, so every wait ends no earlier than the
   original. This also applies when the candidate publishes its own log.
   Later starts keep the candidate's own samples under the ordinary
   restart rules. The copied loss anchor names an
   old-epoch leader, which no recovery-epoch authority matches, and every
   startup discards it. The
   [clock tests](../../store/src/recovery/clock_tests.rs) publish another
   survivor's image and a lone survivor's own image. For the other
   survivor's image they check a different clock origin and a reused
   origin both ahead of and behind the copied reading. They check a
   missing clock and a nil boot ID at first start, then a valid sample.
   They also cover restart on the same clock, reboot and a lone survivor
   reusing its own clock. Without the first-start rule, a reused origin
   admits the copied cutoff and a journal from before clock sessions
   drains a reservation early.
4. **Runtime.** A production entry point, the fixed epochs listed below,
   starting the recovery epoch from the candidate's fixed publication
   target, the daemon's control domain effect passed to publication,
   the runtime wiring of survivor rejoin listed above and acceptance on
   real machines. Publication itself revokes the listed nodes' mesh keys;
   serving and acknowledging the epoch's plans is the existing D110 path.

The older `RecoveryProof` timing model assumes an approval-time
anchor and covers a joint cut given independent authentication of both
lists. Under the assumed cut and real fencing, self-surrender already
blocks a new old-epoch authority. The wait from the final durable receipt
is conservative. The safety checks require the drain and do not depend
on using that later anchor.
The joint result does not authorize joint recovery. Neither model
constructs the production roster certificate or proves new-group Raft
admission, cryptography, snapshot installation, or native execution
and mesh timing.

The initial epoch is represented by an absent committed epoch record and
a store marker at the initial epoch. Recovery must publish the first
noninitial committed epoch with a matching marker and an incompatible
durable format version in the same cut. Earlier binaries validate the
marker but can ignore an unknown committed record at open. The format
version forces those readers to refuse the recovered store: schema 56,
`CNVSNP44` and `canaveral-store/32` changed together, so old peers receive
an explicit refusal before installing state.

Renewal authority, roster selection and protected VM issuance in the
daemon no longer use the fixed `LEASE_EPOCH`. They compare exactly against
one `AuthorityEpoch` in `control_renewal.rs`, taken only from local
evidence:

- The consensus gate takes it from the store marker the replica opens.
  It refuses campaign, vote and append requests from a peer of another
  epoch, durable votes, appends and acknowledgements that name another
  epoch, relays from a node of another epoch, and renewal, loss and
  promise authority for an execution of another epoch, including at
  signing.
- The renewal lane takes it from the store marker and pins it at
  startup. It requires the applied membership view and the roster
  checkpoint to carry the same epoch. Renewal refuses a request of another
  epoch. Renewal, first placement and VM stop project the roster only at
  the lane's epoch. A lane whose store marker no longer matches its pin
  refuses everything.
- First placement and VM stop also require the execution to carry the
  trusted local epoch of the decision, never one a claim, report or reply
  names. Control takes the lane's pin when issuing a grant or accepting a
  stop and its own store marker when checking running and withdrawn work.
  A member verifying a grant takes its own verified checkpoint.
  Each checks the claim's own shape first, so a malformed claim is still
  refused as such before an unavailable lane. The
  [first placement](../../../../apps/daemon/src/node_enrolment/first_placement.rs)
  and [VM stop](../../../../apps/daemon/src/node_enrolment/control/vm_stop.rs)
  tests cover matching and crossed epochs.
- A joining member saves the offer's epoch before contacting a voter.
  Older enrolment files and offers without an epoch mean epoch 1 (D122).
  A retry, the first unsigned checkpoint and each subsequent checkpoint
  must match the saved epoch. A first voter hosting workloads pins the
  epoch of its own committed checkpoint. A roster handoff must carry the
  verifier's epoch in its anchor and every step. The protected VM host
  refuses admissions, rosters, records and handoffs of any other epoch.
- A running member takes its epoch from its saved pin and starts only in
  epoch 1, so an authentic or edited pin of a later epoch starts no lane.
  Dispatch replies, the member's mesh plan binding and the local VM
  sessions it renews, reports and starts must name that pin exactly.
  The heartbeat worker checks the same pin before it asks the supervisor
  to record a request. A lane that sees another epoch in the watched
  member state skips that round.

Epoch 1 stays the bootstrap epoch. Under D122 an epochless offer belongs
to epoch 1 (`AuthorityEpoch::admits_offer`). A process never moves to
another epoch: a recovered epoch starts a new process from the published
store. The [tests](../../../../apps/daemon/src/control_renewal.rs) cover
older, current and newer epochs for each of these paths.

These fixed epochs remain, and each still refuses everything outside epoch
1, so recovery by approval stays disabled:

- `EPOCH` in the daemon's `node_enrolment.rs`. It gives the enrolment
  subject's replication identity its epoch and fixes the epoch in control
  request defaults and enrolment (`control.rs`), the container executor,
  mesh scopes and plan projection, the mesh worker's scope, control's
  local mesh, ingress control, the key a member VM session is prepared
  under and replica provisioning (`replica.rs`).
  The container executor takes its placement epoch and the epoch its
  driver admits for each deadline from the verified checkpoint that
  projects its roster. It refuses a checkpoint outside `EPOCH`, including
  one a member reaches by editing its private state, before control
  contact, and admits no deadline outside epoch 1
  ([tests](../../../../apps/daemon/src/node_enrolment/executor.rs)).
- The daemon's store open in `config.rs`, which refuses any marker outside
  epoch 1.
- In the store, the `create_replicated` bootstrap guard in `lib.rs` and
  the `OpenMode::EmptyMember` creation guard in `database.rs`. Only
  `recovery::create_learner`, which refuses while `RECOVERY_ENTRY` is
  disabled, creates an empty learner of a later epoch.
- `ProtectedVmHost::new` has no production caller yet. The host executor
  must pass the host's verified epoch when it is wired.

The enrolment certificate subject has no epoch. Rejoin must make old
credentials ineligible and require a new incarnation and fresh key.
Session admission must match the peer's epoch and admitted incarnation
and key before allowing any Raft or execution authority.

Admission compares each peer-supplied epoch with the local one and never
takes it for the local one. The store's local epoch is its marker, which
open matches with the committed epoch record and the transport's own leaf.
Its TLS handlers, frame check and request handlers admit exactly that
epoch. An older peer gets the structured old-epoch refusal, and zero or a
newer one gets the plain refusal. The daemon's control port uses the
store marker as its local epoch. It refuses an older request with the
structured reply, as before. It refuses epoch zero as invalid and a
newer request with the reply its handler gives an invalid one, before
any handler runs. Enrolment requires the offer's epoch to equal the
marker's. A member accepts its first checkpoint only at the offer's
persisted epoch. Legacy files without a pin belong to epoch 1 (D122).
Every later checkpoint keeps the anchor's epoch. The
[store](../../store/src/replication/tests.rs),
[TLS](../../store/src/replication/tests/tls_processes.rs),
[control](../../../../apps/daemon/src/node_enrolment/recovery_tests.rs) and
[member](../../../../apps/daemon/src/node_enrolment/member.rs) tests cover
current, older, newer and zero epochs.

## Heartbeats and ordinary lease renewal

Build ordinary renewal for an execution that already has verified placement
and admission in one established epoch with one pinned, applied roster.
The heartbeat worker exposes only heartbeat submission and ordinary grant
delivery. It has no API for promises, loss, placement, maintenance, or
recovery. The supervisor rejects every non-ordinary authority envelope.

### Host requests and deadlines

1. Use the host's monotonic clock that counts through suspend. Use
   `CLOCK_BOOTTIME` on Linux and `mach_continuous_time` on macOS.
   Persist its origin identity and bind every request and deadline to
   it. A machine reboot establishes a new origin. Reject grants tied
   to an old origin.
2. Before sending each heartbeat, durably record its unique request ID
   and local send stamp. The default heartbeat interval is five seconds.
   Bind the request to installation, epoch, roster,
   host, incarnation, workload, placement generation, and clock origin.
   Keep a persisted set of outstanding requests. A new request leaves
   earlier requests eligible until their individual send stamp plus
   `D` expires or the execution is fenced. Retry with the same ID and
   stamp. The controller rejects an ID reused with different contents.
   An exact duplicate shares the same renewal record in a term. A new
   term can commit a new record for the same request and original stamp.
3. Authenticate the whole reply. Verify installation, epoch, host,
   incarnation, workload, placement generation, roster, required
   admission/revocation position, issuer, term, committed renewal log
   ID, request ID, clock origin, echoed send stamp, and duration. Reject
   any term below the durable authority floor. Reject any duration other
   than the installation's fixed `D`, defined in the
   [architecture](../../../../../docs/architecture.md#leases-and-timing) and
   covered by the future loss wait [`W`](README.md#timing).
4. Read the send stamp from the host's persisted record for that request
   ID. Reject a reply with a different stamp or at or after the stamp
   plus `D`. For the same still-authorised execution, set the deadline
   to the maximum of the installed deadline and that request's send
   stamp plus `D`. Duplicate or reordered replies cannot move it backward
   or extend it from the receipt time.
5. The supervisor fences the execution during a supervisor restart.
   Even if its previous deadline is still in the future, that fenced
   execution is ineligible for in-flight renewal. A grant cannot start
   or resume it. Expiry and stop initiation are also irreversible for
   this execution. On wake, verify the existing deadline before allowing
   any instruction. A workload left down by expiry reports the named
   condition `ProtectedLeaseExpired` in the API and dashboard.
6. Every other placement or restart path, including reconciliation,
   ordinary driver start, and automatic driver restart, refuses
   lease-protected workloads. Ordinary renewal can only extend an
   execution through the supervisor that already controls it.

### Commit and signing

1. Verify the committed placement and applied admission/revocation
   position. Propose the exact request with its original send stamp.
   Before signing, require a current-term leadership entry and that
   renewal entry committed and locally applied in the same term and
   pinned configuration, with durable storage by that configuration's
   majority. Include the issuer, term, exact committed renewal log ID,
   pinned roster log ID, required admission/revocation position, and
   fixed `D` in the signed reply. Carry the original request fields
   through commit and reply.
2. Every replica that applies a grant persists its own local elapsed
   clock cut-off atomically with the applied authority and index. Use
   its own suspend-counting clock with the same platform clock choices
   as the host. Persist the cut-off's clock-origin identity. On reboot
   or uncertain elapsed time, keep
   loss disabled until a fresh origin and cut-off are durable. Treat any
   previously applied grant as if applied at that fresh cut-off, so a
   future loss must wait a full `W` from it. Neither side uses OpenRaft's
   Tokio clock for execution or loss cut-offs. The store documents that
   it stops during suspend on the target platforms.
3. Revalidate local leadership, term, and effective configuration when
   signing. A cached leadership flag, a quorum-contact time, or an
   inherited uncommitted record confers no signing authority. After
   election, commit and apply the new term's leadership entry and an
   exact renewal in that term before replying to a retried request.
   Never re-sign the inherited entry. The wire model checks this on the
   `InheritedGrant` schedule: the successor applies the inherited grant
   and sends nothing, and the `sign-inherited` mutation sends it and
   violates `OwnTermGrant`. `OrdinaryRenewal` checks the same rule
   exhaustively within its bounds (`sign-inherited` fails `Certified`).
   An earlier grant already installed
   on the host retains its deadline until expiry or a locally applied
   fence. After controller restart, refuse until durable epoch, roster,
   restriction state, term, and applied authority have been recovered
   and the signing requirements are satisfied. A restarted follower
   cannot grant.
4. Compare the consensus library's effective configuration, including a
   possibly uncommitted last membership entry, with the pinned
   configuration by exact equality. Include the membership log ID,
   voter sets, all peer metadata and learners, and the membership
   metadata from any installed snapshot. Require the applied roster to
   agree too. Any observed difference, including adding a learner,
   durably disables signing for this epoch before further replies.
   Recover that refusal across restart, including after overwrite of
   the changed entry. If the effective or snapshot configuration cannot
   be verified on restart, refuse signing. Report
   `RenewalMembershipChanged` on refusal for a configuration change.
   Already installed deadlines still apply. The test for equality
   suffices here because every difference disables renewal. This
   package needs no membership-at-index rule for a changing roster.
5. In `check`, refuse entries with voter sets for both local proposals
   and authenticated inbound dispatch. The authenticated request
   wrapper supplies the envelope and store epochs to the gate policy
   because `GateRequest` does not expose them both. The pre-dispatch
   screen and its durable admission path refuse any epoch other than the
   pinned one. If an external membership path or inherited state
   introduces a different effective configuration, apply the durable
   refusal even for a request already in flight. Only the later
   membership and admission packages may establish a new epoch with
   authenticated admission and matching placement.
6. **Freshness at signing (required by the architecture).** A leader
   that has lost its majority signs no renewal. Immediately before
   signing, require round-trip acknowledgements from a majority of the
   pinned configuration, counting the leader, for a round the leader
   started after the renewal's heartbeat arrived and within the
   freshness bound of signing, measured on the leader's local elapsed
   clock. Acknowledgements for the round that stored the renewal count
   only while they are that fresh. Once the leader observes a loss of
   contact with a voter, such as a transport error or a timed-out
   round, that voter's earlier acknowledgements no longer count. A cut
   the leader has not observed cannot be told apart from contact, so
   the freshness bound, not observation, limits how long an isolated
   leader can still sign; the host deadline still runs from the
   heartbeat's send time. The configurable default is one heartbeat
   interval (five seconds) under D109. The bound is strictly
   below the lease duration. The signer snapshots the pinned voters'
   loss counters and samples its suspend-counting clock before ReadIndex.
   At signing, count the leader and fresh same-term responders whose loss
   counters still match the snapshot. A voter without an eligible reply
   contributes nothing, including one whose dial is already in backoff.
   Refuse if the remaining voters cannot form a majority or the elapsed
   time exceeds the bound. Without fresh contact, keep the applied entry and its
   cut-off, send no reply, and let the host retry with a new heartbeat.
   This condition is necessary, not sufficient: item 3 still applies,
   and a quorum-contact time alone confers no signing authority.

   **What the model checks.** The wire model's `FreshMajority` guard is
   defined at the granularity of the leader's clock reading: a majority
   must have acknowledged a round sent at the reading at which the
   leader signs. It is checked on two schedules. On `StaleGrant` the
   leader loses both directions to the other voter and its clock
   advances before it applies, and it sends no grant
   (`NoIsolatedGrant`); `stale-sign` removes the guard and sends one.
   On `SameTickGrant` the cut falls within the reading of the
   acknowledgements; the guard cannot see it, the isolated leader signs
   (witness `NoIsolatedGrant`), the host uses the grant (witness
   `NoRenewal`), and `Guarantee` still holds through the replacement.
   The model does not check the freshness bound, the observed-loss
   rule, any schedule beyond these two, or the guard inside
   `OrdinaryRenewal`, so the tests below carry those obligations for
   package (c).

### Required implementation tests

| Scenario | Required observation |
| --- | --- |
| Stale contact at signing | Commit a renewal with a majority, then cut the leader off in both directions before it signs, separately for each direction and with a delayed acknowledgement that arrives after the freshness bound. Hold signing until the bound has passed, and separately until the transport reports the loss. No signature is sent and the host stops at its existing deadline. Restore contact and show that a new heartbeat is signed. Remove the freshness check, and separately the observed-loss rule, and the test fails. |
| Freshness guard regressions | `signing_refuses_an_aged_round_or_observed_voter_loss` checks the time boundary and an observed reply loss after ReadIndex. `signing_samples_clock_and_losses_before_read_index` holds the only available follower's reply path closed after queuing ReadIndex, then advances the leader's clock in the same origin or records loss before restoring replies. Moving either observation past ReadIndex independently turns the corresponding refusal into a signature. |
| Stopped and flapping voters | `signing_with_one_stopped_voter_survives_repeated_reply_cuts` signs with the two live voters, refuses across three one-way cuts of the remaining follower, and signs when replies recover. `stopped_tls_voter_does_not_block_durable_renewal` stops one of three real TLS store processes and signs ten times against the same committed receipt. |
| Unobserved cut inside the freshness bound | Cut the leader off after the acknowledgements and let it sign within the bound before any loss is observed. The host may use that grant, and a successor's replacement still waits until the host has stopped at the deadline from the heartbeat's send time. |
| Deposed leader | A host reaching only the old leader sends a heartbeat after the election and gets no signature for it. It stops at the deadline from the last valid send stamp. |
| Delayed, duplicated, and reordered grants | The deadline is the maximum of valid send stamps plus `D`. Reject a reply that reaches the host at or after its own stamp plus `D`. A deadline based on receipt time fails the test. |
| Controller crashes between commit and reply | The new leader grants in its own term for the retried ID and original send stamp. It never signs the old entry again. |
| Inherited uncommitted renewal | No reply before the new leader's barrier commits and applies. Only a fresh renewal committed and applied in its own term can be signed. |
| Membership in flight | Inject a joint entry and, separately, a learner-only entry behind the request via the Raft test seam. Refuse the reply even before that entry commits. Refusal survives restart. The host stops at its installed deadline and the API and dashboard report the conditions above. Separately test that the normal gate rejects each proposal. |
| Controller restart and cut-off | Refuse before recovering term, roster, refusal state, and applied authority. A restarted follower never signs. Interrupt grant application across the durable write on each replica. Show that the applied authority and cut-off recover together and that an uncertain origin requires a fresh full wait. |
| Mismatched replies | Independently change epoch, incarnation, generation, roster, request ID, origin, stamp, or duration, or supply a term below the authority floor. The installed deadline stays the same. |
| Supervisor restart, reboot, and suspend | A pending grant cannot resume an execution fenced by supervisor restart. Reject an old-origin grant after reboot. Sleep past expiry and verify no guest instruction executes on wake. |
| Alternate start and envelope paths | Exercise each reconciler or driver path that can start a workload and each unsupported envelope kind. Protected workloads stay down and the supervisor consumes only ordinary grants. |

### Store evidence for grant signing

The planned leader-proven internal command serves (c) if its proof binds
the exact immutable command and log position, installation and epoch,
effective voter configuration, originating leader and term, and the
leader and term that actually established commitment. It must say
whether commitment was established by a current-term quorum for the
originating leader or inherited through a later-term barrier. It must
be available only after durable commitment and local application.
The issuer still revalidates its own local term, leadership, and exact
pinned roster at signing and checks the durable apply cut-off. A
proof that an entry with this index was applied, or a proof supplied
only by the proposer, lacks the required commit provenance.

The store leader-command implementation uses an inert intent followed by
a same-origin, same-term confirmation. The origin waits for the intent's
commit and apply response before it submits the confirmation. The apply
hook verifies the pending intent's exact position, request and roster
in the domain transaction. A later leader cannot create a matching
confirmation for an inherited intent. A confirmation already appended
by the origin can itself be inherited. The apply comparison and
`LeaderCommandReceipt` identify the entries' originating term. They
carry no separate term for the commitment that advanced the prefix.
By this design the origin has observed its intent before it confirms.
It does not on its own supply (c)'s direct-commit provenance for signing
the confirmation. Keep that signing path disabled until the store
supplies the provenance required above.

At store revision `4d1ff783`, `leader_barrier()` returns an applied
ReadIndex boundary and the leader identity and API address.
`committed_trust_evidence(position)` returns evidence for an exact
applied membership entry. These interfaces serve discovery and trust.
Use the planned command proof for the commit provenance of the exact
renewal entry. Progress and contact reported by the store are diagnostics.

## Committed clock

The committed clock ages queue leases, sessions, join tokens, setup
credentials and receipts. Its ticks carry no authority for failover,
promises, supervisor deadlines, or physical stop. Those paths use their
own elapsed clocks and bounds.

1. Use the same suspend-counting clock as the supervisor:
   `CLOCK_BOOTTIME` on Linux and `mach_continuous_time` on macOS.
   The driver needs a conservative bound on how fast it can advance
   relative to physical time, including suspend. Reject an interval
   with an uncertain origin or discontinuity and take a fresh
   baseline. Deduct a conservative bound on cumulative forward error
   over the interval before rate discount and rounding. Disable ticking
   until a trustworthy baseline and error bound are available. Model
   rates 1 and 2 are illustrative.
2. Obtain the local leader authority and wait for application of a
   fresh current-term barrier in that exact epoch and configuration.
   The barrier includes every inherited committed confirmation in its
   preceding prefix. Discard elapsed samples from before acquiring
   the term. Take a fresh baseline after the local barrier applies as
   defence in depth and wait for a complete new interval. On reset,
   restart, term loss, or a changing authority revision, discard old
   baselines. Recheck authority before submitting and before returning
   a successful leader receipt.
3. Keep at most one outstanding tick that can advance the clock.
   Resolve an earlier term's pending confirmation by committed apply
   or overwrite before submitting a fresh tick. An inherited inert
   intent cannot advance the clock. Charge the integer floor of
   elapsed time divided by the maximum fast-clock rate, after
   applying the installation's scale with checked arithmetic. Reject
   a scale above 1 because it can overcharge elapsed time. Wait until
   the discounted interval contains a whole second. Cap the increment
   at five seconds.
   Consume the entire sampled interval before handing off the
   proposal, including its rounding and cap remainder. Consume it
   even after timeout, a lost response or a receipt that turns into
   an error at the final leadership recheck. Retry the immutable command
   under its exact original authority if the store supports that
   retry. A fresh `expected_at` requires a fresh interval from the
   advanced cursor.
4. Classify `AdvanceClock` as requiring leader proof on every replica.
   Route replicated ticks through the dedicated internal intent and
   confirmation path with exact authority, predecessor, configuration
   and durable quorum checks. Refuse bare and forwarded ticks. Keep
   the inert intent free of clock effects. Apply the matching confirmed
   command atomically with the clock and its effects only when its
   `expected_at` equals the applied clock and its delta is in 1–5.
   A duplicate or stale command is inert. Preserve the clock and its
   applied prefix across snapshots and recovery.
5. Apply an authentic inherited confirmation in committed prefix order.
   The origin must have appended its matching confirmation while it
   had the original term's authority. The term that later commits the
   prefix can differ from that originating term. A replica need not
   reject the inherited confirmation or know the later committing term.
   The term-acquisition reset, consumed sample cursor and exact applied
   `expected_at` prevent double charging. The fresh applied barrier
   also ensures the proposer knows its applied prefix. A mismatched or
   unconfirmed intent supplies no tick.
6. When issuing any expiry based on the committed clock, use
   `committed_now + duration + 2 * cap` with checked arithmetic. Read
   `committed_now` at issuance from the applied state that sets the
   expiry. With the five-second cap, add ten seconds to the expiry
   threshold. Keep the requested duration as the physical lower bound
   measured from issuance. Apply this rule to every resource listed
   above that uses the committed clock.

The bounded fixed-roster model checks never ahead, monotonicity and
at most one application per expected clock value with two or three
voters, horizons of 2–6 s and at most three terms. Its interval check
bounds committed-clock advance after an arbitrary issuance by physical
elapsed time since issuance plus two caps, exhaustively only with a
two-second cap. At the five-second cap a single-term witness without
failures shows the full ten seconds of slack is reachable; that the
ten seconds suffice in general is the serialization argument in the
[README](README.md#committed-logical-clock), which also assumes the
measured clock bounds in step 1. Commit notification and reply
may be delayed or lost. Real-clock time, Raft election and log safety,
and exact matching prefix evidence are inputs. It does not check a
liveness or finite lag bound. Leaderless periods, an
unconfirmed or rejected tick, a discarded discontinuity interval,
the delay before apply, the fast-rate discount, integer rounding
and discarding excess over five seconds all contribute to lag.
Even regular successful ticks can accumulate lag from the discount
and rounding.

### Required committed-clock implementation tests

| Scenario | Required observation |
| --- | --- |
| Replicated clock with stable two- and three-voter rosters | Commit and apply proven ticks. Read clock and expiration decisions through replicated reads. A minority supplies no applied increment. |
| Joint quorum | Commit with both required majorities. Block when either list lacks its majority. Reject a stale authority revision, including a learner-only membership change. |
| Inherited confirmation | Elect a successor with an already appended matching confirmation. Apply that tick before the successor takes its new baseline. Check that the successor's first tick covers only new time. An inherited intent alone has no effect. |
| Failed receipt and restart | Lose an applied reply and separately turn it into an error at the leadership recheck. Verify both leave the interval consumed. Replay the original command and restart the driver with unresolved work. A new baseline follows a barrier. |
| Invalid authority or payload | Refuse a follower, stale leader, noninternal actor, bare path and forwarded path. Reject stale `expected_at`, mismatched proof entries and deltas outside 1–5. Verify the standalone local path remains isolated. |
| Fast clock, suspend and discontinuity | Inject a bounded fast rate and measure against independent elapsed time. Exercise a long suspend, deduction of bounded forward error, a reboot, a subsecond discounted interval and an interval over the cap. Reject a scale above 1. |
| Issuance during pending apply | Issue while one capped increment is pending and the next interval already contains a cap of elapsed time. Check every committed-clock expiry path adds ten seconds to the threshold. No resource expires before issuance plus its requested duration in physical time. |

## Loss declaration and revocation

### Restricted authority

**Restricted implementation.** The [acceptance table](README.md#acceptance-table) records the remaining native qualification and enforcement gates. [LossCommit](LossCommit.tla) checks the first
durable majority through six ticks in one term with voters 1 and 2 active.
Three fixed schedules cover inheritance, conflict and retry, and delayed
renewal across one election. [LossPhases](LossPhases.tla) exercises the
applied-predecessor gate on one two-phase retry without a renewal.
[LossTurnover](LossTurnover.tla) combines two renewals, two successive
elections and two-phase loss in four scheduled orders. It checks both
orders of the final leader's installation and last local grant application.
[LossSample](LossSample.tla) models the intent and confirmation checks
locally. [LossReplay](LossReplay.tla) combines two grants with a follower
restart, clock catch-up and a third election. Its [scheduled cases](README.md#loss-recovery-through-a-third-election)
cover a majority-stored confirmation and a minority confirmation that
the successor overwrites. [LossComposition](LossComposition.tla) lets
two renewals, two elections and one voter crash or snapshot interleave
with a durable loss majority, including an inherited confirmation and
retry after an overwrite. It checks the fixed-roster model boundary for
Phase 1 package 9. Package 10 wires the detector to this store contract. Committed renewal observations and three complete intervals of silence determine suspicion. Only a qualified, committed timing profile can authorize a fresh loss proposal.

**Scope.** Record an inert loss for a host-only
incarnation in a fixed roster and epoch. Refuse a target that holds a
control vote or is acquiring one, including a learner being promoted.
Commit and apply the record using the timing rules below. Recheck
target eligibility at apply. A refusal advances the applied index
without a loss record. Treat the committed record as a decision
record with its own status. A record supplies no observation of a
physical stop. Unprotected workloads may continue to run.

**D115 cutoff.** The installation commits failover policy at bootstrap and
defaults to disabled. With failover disabled, the record leaves ordinary renewal
policy in force. With failover enabled, the same committed apply closes new
protected admissions, renewals, and durable promises for the exact host
incarnation. An inert record can be superseded only by a fresh timed
confirmation. Its original position and elapsed age supply no authority for
replacement. An inherited cutoff applies under its original exact-prefix
admission. The cutoff survives every leadership change and restart. In a joint
configuration, the committed lease-aware transition determines loss
eligibility. The confirmation binds the exact membership and leader from both
voter lists. Raft commits it through both majorities. Followers use the applied
roster for incoming loss entries, and the local renewal setting controls origin
admission and signing.

Replacement requires D110 mesh exclusion for that exact incarnation.
Survivor read-back is committed. A drain uses committed, deployment-qualified
mesh clock bounds and same-origin samples, restarting the full wait when a
successor cannot compare observations. Replicas validate the drain arithmetic
and trust the leader to take the start sample after the revocation commits.
Placement commits the source release,
survivor assignment and fresh execution generation with one receipt bound
to the cutoff and mesh revocation. Voters and learners stay outside this path.
[LossCutoff](LossCutoff.tla) abstracts the D111 timed stop and D110 mesh
confirmation. It toggles leadership between two conflicting local preferences
while keeping the committed policy fixed. Reopening authority, accepting an
inert loss, skipping loss, skipping revocation or skipping exclusion can
produce two live executions. The default-enablement, timing qualification,
voter and learner mutations check policy. Two more policy mutations check
what happens if a leader’s local preference controls cutoff or blocks
replacement. The model omits Raft election mechanics, late replicas, receipt
replay and drain clocks.

### Admission, timing and application

`LossDrain` assumes exact commit and apply and, within that
assumption, depends on four obligations; removing each one makes
`Guarantee` fail. A host cannot extend expired execution. Its original
local send stamp anchors the deadline (`host-stamp`). Only the leader
signs and only after its own local application resets its cut-off
(`follower-sign`, `ignore-grant-cutoff`). Each leader waits from
installation (`skip-install-wait`). In that model the exact applied
predecessor and the current-term barrier are not needed
(`late-predecessor`, `propose-before-apply` and `no-barrier` pass);
they remain required interface checks for the real store, which the
model does not represent. The [combined check](README.md#fixed-roster-loss-is-not-cleared)
derives the commit frontier from durable voter reports for a smaller
time horizon and a fixed roster.

1. Authenticate the installation, epoch, target node and incarnation.
   Bind the operation to the exact applied placement/authority and
   revocation positions. A retry of the same committed loss has the
   same result. A conflicting identity requires a fresh decision.
2. Obtain and apply a current-term leadership barrier and recover the
   committed predecessor prefix. Propose a fresh loss only at the
   next position after the applied prefix. Serialize grant, loss, and
   membership admission. Bind the timed authorization to the exact
   leader, term, predecessor, subject, and pinned configuration that
   were checked, including the durable controller clock origin and
   cut-off revision. Invalidate admission if elapsed time becomes
   uncertain between sampling and append, even when term and
   predecessor still agree. If any input changes, repeat
   authorization. `admit_local` binds the predecessor and leader it
   preflights. The caller must connect that predecessor to the timed
   check. A timestamp sampled from an older read supplies no admission.
3. Measure on the controller's suspend-counting clock, with a durable
   origin identifier. For the target, take the later of the leader's
   installation sample and that replica's latest applied ordinary grant
   cut-off. A node-wide record uses the maximum conservative bound
   for every protected execution on that incarnation, with its own
   last applied grant and applicable stop parameters. Refuse if
   coverage of any protected execution is uncertain. Refuse until at
   least `W = ceil((b/a)(D+S) + bL + E)`
   local units have elapsed, including any clock-loss and quantization
   allowances. A clock-origin change or an uncertain elapsed interval
   requires a fresh durable anchor and a full wait. Use the host
   send stamp only for the host's own lease deadline. A clock that
   stops in suspend, a contact age, an uncommitted roster and a
   cross-machine timestamp comparison cannot authorize loss.
4. Admission couples the historical pin and append in the same durable
   write on each voter. A pin identifies epoch, index, and target
   incarnation, and the historical entry/configuration under which
   that voter accepted it. Deferral emits no storage match. Keep the
   pin through crash and suffix overwrite. A local application
   transaction releases pins at its exact resolved position, including
   committed conflicts. Later retries take a fresh position and do
   not inherit evidence from the original slot.
5. Commit through Raft using durable exact-prefix majority evidence for
   the configuration effective at the decision index. Local apply
   couples the loss record, its enabled cutoff, and pin retirement. An
   inherited loss applies as part of the exact committed prefix using
   its original admission. Its new leader does not rerun the fresh
   loss timer on application. A locally stored or overwritten suffix
   authorizes nothing. Keep independent prefix probes available while
   a suffix is deferred.

### Bounded loss composition

| Boundary | Checked in `LossComposition` | Remaining implementation obligation |
| --- | --- | --- |
| Ordinary grants | Commit, local application and own-term signing can be separated by ticks and elections. A reply is conservatively considered usable through its original send deadline and stop tail. A deposed issuer can sign an already-applied grant until it learns the new term or that grant expires. The installation wait covers a preexisting grant newer than the successor’s initial local cutoff sample. Later log grants update each voter’s sample on application. | Check asynchronously collected contact, delayed and reordered traffic, complete protected-host inventory, independent clock rates, clock-origin changes, wake behavior and the measured stop tail. The proposed D109 five-second signing freshness bound is outside this model. |
| Durability | A loss becomes durable on each voter independently. A distinct exact-match majority is required for commitment, including under a successor. Loss application and replacement authorization are separate steps. A blocking set can extend an already-running host after the ordinary grant expires. Each voter retains its earlier reservations through their tails, and unresolved pins exclude that voter from new promise rounds. | Provide actual term- and prefix-bound acknowledgements, including barrier commitment, independent probes, retries, and joint or changing rosters. Both promise rounds are atomic and use an eligible blocking set as input. The model assumes a common committed prefix and models grant and intent writes as durably replicated to all voters in one step. |
| Recovery | One atomic crash/restart or exact-prefix snapshot at a voter with an unresolved pin, or at a leader with a pending grant application. Snapshot apply retires only covered slots. Historical pins for unresolved slots survive overwrite and recovery. | Check atomic storage and reply behavior, torn transactions, multiple faults, snapshot bytes, compaction, and retention across epochs and membership changes. Native watchdog, fencing, and replacement execution remain open. |

### Store requirements for the loss induction

- Return effective configuration at the exact position for both the
  intent and confirmation. Bind it to epoch, predecessor, entry
  identity, membership revision, and all constituent voter lists.
  At snapshots or compaction recover the same identity or refuse. In
  (d) any disagreement with the pinned stable roster is a refusal.
- Accept only durable authenticated matches from distinct voters for
  the exact prefix in the committing leader's term. Never substitute
  the current roster for a historical one or reuse a match at a
  later index. An origin-term loss confirmation may be inherited if
  it already passed fresh timed admission. Keep the separately
  identified committing term for (c)'s signing check.
- Bind the timed authorization to assigned-index admission and the
  predecessor the leader used. The loss intent is inert. Refuse an
  authoritative confirmation if the exact intent or protected target
  state changed. Serialize renewal and loss through both phases.
  Persist cutoff and identity with applied authority and floor on
  every replica.
- In the durable write of an authoritative loss confirmation, add
  the historical pin for the exact position and subject before any
  leader or follower storage credit. Keep pins across overwrite and
  crash. Retire only pins at the actual position reaching committed
  local application, including a committed conflict. Resolve those
  pins and apply the domain outcome and index in the same writer
  transaction. The conflict path needs this hook even when no
  `apply_leader_command` callback runs.

### What the store exercises

The [replication tests](../../store/src/replication/tests.rs) use a fixture
gate. Run the relevant cases with
`cargo test --locked --all-features -p canaveral-store --lib -- loss_ append_match_is_scoped_to_the_probe_or_exact_retry --test-threads=1`.
They exercise the [store contract](../../store/README.md#assigned-loss-positions-and-historical-pins)
without installing a production timing profile. The daemon test exercises the same admission path with a committed lab profile and simulated clocks.

| Boundary | Store evidence | Limit |
| --- | --- | --- |
| Sampling and append | `loss_admission_rechecks_applied_grant_revision_and_clock_origin` pauses before confirmation, varies the revision, origin and clock availability, and checks for no pin or result. `loss_clock_change_after_preflight_stops_before_storage_credit` moves the clock after preflight. | The fixture supplies the protected inventory and bounds. `LossSample` explores their timing separately. |
| Prefix and inheritance | `append_match_is_scoped_to_the_probe_or_exact_retry` scopes credit. `inherited_loss_commits_without_a_fresh_timer_under_its_successor` exercises successor commitment. | These are selected schedules with a pinned roster. |
| Independent retirement | `loss_history_retires_only_committed_slot_and_rolls_back_on_apply_error` checks overwrite, restart, exact retirement and rollback. | The test injects the neighbouring pin. The [append gate](../../store/src/replication/loss_history.rs) requires the predecessor to be applied before storing another classified loss. A trace with two unresolved positions on one voter exercises a broader log model. |
| Target role | `loss_apply_refuses_a_raft_member_and_resolves_its_slot` exercises committed refusal. | The fixture has no mesh, storage or restart consumer. |

### Required loss tests

| Scenario | Required observation |
| --- | --- |
| Two or more successive renewals, including delayed replies | Fresh loss waits through the last applied grant's cut-off and physical tail. Apply a follower grant later than on the leader and verify its local cut-off if it takes leadership. |
| Two successive elections with a directed partition | The final leader drains from its own installation and applicable cut-off. A fresh request sent only to a deposed leader cannot get a new grant. Captured legitimate replies keep their original deadlines. |
| Grant/cut-off durability and clock change | Crash across grant application, leader install and loss admission. Apply state and its cut-off recover together. Reboot or inject uncertain elapsed time and require a full fresh wait. |
| Matching-prefix race | Delay a follower success, overwrite an uncommitted loss, commit a conflict at that index, and retry loss at a later index. An earlier match never authorizes or retires the retry. Add an inherited committed loss case with a current-term barrier and no second timer. |
| Clock admission race | Pause between sampling and append. Change the clock origin, inject uncertain elapsed time, and separately advance only the cut-off revision with term and predecessor constant. In each case reject the sampled authorization and require a durable fresh wait. |
| Node-wide coverage | Run two protected executions on one incarnation with different latest grant cut-offs or stop bounds and one unprotected execution. Admit only after the later protected bound. Omit a protected execution from the known inventory and require refusal. The inert record changes none of their physical states. |
| Voter target refusal | Reject a voter and a promoting learner at both proposal and committed apply before any loss record or consumer effect. Partition a dual-role host while Raft is healthy and verify mesh and Raft access remain. |
| Configuration and authority refusal | Change effective membership, including an uncommitted entry or a learner. Reject local and inbound loss in the restricted mode. Exercise a stale epoch, incarnation and placement generation, and loss retries with changed bytes. |
| Pin and revocation boundaries | Crash before and after the durable append, match, apply and snapshot; keep only the correct historical pins and record loss only on committed apply. No mesh or storage changes and no replacement follow. |
| Native clock and stop bound | Measure controller elapsed time and the host's last instruction under drift, suspend, daemon hang and process kill. Model ticks and configured limits are inputs to this test. |

## Maintenance installation

The acknowledgement boundary in this section follows
[phase 1 proof item 10](../../../../../docs/architecture.md#what-phase-1-must-prove)
as the owner confirmed it in
[D118](../../../../../docs/architecture.md#decision-log); see
[the README](README.md#maintenance-acknowledgement-item-10s-boundary).
Item 10 requires that a crash before the maintenance lease is
committed, or before a host has acknowledged it, leaves every lease as
it was. For a multi-host offer, D118 requires every named host to
acknowledge durable preparation before activation. A crash before the
final acknowledgement leaves every lease unchanged.

Under that boundary the contract is as follows. A committed offer is
inert; activation is separate authority. Each named supervisor durably
prepares the prospective deadline and acknowledges the same
authenticated offer. The controller commits activation only after
collecting every named acknowledgement. Each supervisor installs an
activation only while its ordinary execution is still live. The
offer binds each named host incarnation to the original supervisor request
challenges for its protected executions. Each prospective deadline uses the
sample from the matching request, with a maximum duration of one hour.
Until proof 10 persists activation, recovery treats each committed offer
whose window could still be live as a hold for all its hosts, including
offers preserved in the snapshot base. The approval can fence host-only
machines separately from voters without changing the survivor cut.
The store has one pending offer slot for the cluster. A new committed offer
replaces the pending offer even when their host sets are disjoint. A second
confirmation from each supervisor reports that it installed the
activation before the planned shutdown. A missing installation
confirmation blocks the planned shutdown. Check each confirmation
against the exact installation while the host still has a conservative
usable interval covering the planned outage. Charge time since the
confirmation's local freshness sample, delivery delay, and clock
uncertainty. A cached confirmation whose usable interval has expired
cannot authorize shutdown. The controller retains the conservative
hold through the maintenance deadline and stop tail if a confirmation
is lost. An acknowledgement for an overwritten offer cannot count for
its successor even when the target roster is the same. An incoming
leader restores its own applied activation cut-off or charges a fresh
full maintenance wait on its local clock. An inherited activation can
apply only with exact committed-prefix evidence for the original offer
and the matching acknowledgement set.

Open implementation obligations:

- Before installation, establish a lost-time bound for maintenance. The
  supervisor's `maintenance_deadline` subtracts `lost_host_ns`, certified at
  250 ms over the supported 90-second lease hold. Maintenance needs a separate
  bound or certification over `MAX_MAINTENANCE_DURATION_NS` (one hour).
- Before enabling loss after maintenance, qualify a controller-side bound for
  `maintenance_loss_timing` over the offered interval. The store refuses fresh
  loss of an activated node until one is supplied.
- The supervisor checks that the challenge list passed to
  `VerifiedMaintenanceOffer::from_verified` names its request and binds
  the list through installation. The daemon still has to authenticate
  the committed offer, match its exact host incarnation and check the
  list against every local protected execution. It may deliver only an
  activation committed and applied for that offer.
- Before delivering an activation, require a format or capability fence
  that excludes readers which ignore or discard activations. Otherwise
  an older leader could admit a fresh loss during a maintenance hold.
- Gate any change to the one-hour cap on a cluster capability. The cap is
  consensus-relevant because both offer application and snapshot validation
  enforce it.
- The store's planned shutdown gate (`PlannedShutdownConfirmations`)
  charges each confirmation's age from a controller sample taken before
  issuing an exact, single-use solicitation for that request, so the age
  covers delivery both ways and the gate assumes no delivery bound. It
  refuses unsolicited, crossed, mismatched and repeated replies, receipts
  across a controller clock break, and a host whose reply to a later
  solicitation is no fresher than its earlier reply. It also requires the
  activation's offer to name exactly the live protected executions of the
  applied lease inventory, one request each, refuses while a permit could
  still be admitted, and refuses at the decision when that set changed.
  The supervisor binds the solicitation's ID into the confirmation it
  samples after the install call carrying it arrives, and the gate counts
  a confirmation only as the reply to the solicitation it is bound to, so a
  cached or delayed first reply cannot be relabelled as fresh. The daemon
  still has to deliver solicitations and relay the confirmation and its
  solicitation unchanged; nothing authenticates the supervisor to the
  controller. A qualified host and controller rate,
  a positive stop tail and a native outage remain open, and nothing calls
  the gate.
- The gate's clearance holds only at its decision. The stop comes later,
  and nothing at HEAD prevents the leader from appending, committing and
  binding a new protected permit before it. That execution has only
  ordinary authority, which lapses during the outage. Before the gate
  can authorize a stop, something must hold the cleared set until the
  stop. `MaintenanceFreeze` checks one proposal, which nothing
  implements and which is not part of this contract until the owner
  settles the decisions below. The leader commits a freeze before the
  clearance, and a permit that applies after the freeze in the log is
  refused at apply. Clearance requires the freeze applied and no
  release in the leader's log. Keep the existing store barrier as well.
  The leader must have committed and applied an entry in its own term
  before relying on its log, so a former leader's discarded release
  cannot later commit. The freeze survives a restart and a handover
  and ends only with a committed release, never on a timeout.
  A release is appended only while no clearance is outstanding. Open
  decisions: who may release, and how a pre-stop cancellation revokes
  an issued clearance; whether a frozen placement is refused or queued;
  whether a failover replacement may bypass the freeze; and whether the
  freeze is cluster-wide or limited to the offer's hosts. See
  [the admission freeze](README.md#admission-freeze-for-a-planned-shutdown-proposed-guard).

What the models check of this, within their bounds:

- `MaintenanceInstall` (one controller, two hosts, one offer, unit
  clocks, nine ticks) checks `LeaseUnchanged`: both ordinary deadlines
  are unchanged until both preparation acknowledgements are held. That
  covers a crash before the offer commits and a crash after one of the
  two acknowledgements. `commit-arms` and `partial-ack` fail it. After
  both acknowledgements the model permits activation, one host
  installing while the other has not, and a crash before either
  installation confirmation; there only `Guarantee` (no loss before
  every deadline plus the tail) and `SafePlannedShutdown` constrain the
  state.
- `MaintenanceRaftTiming` (two hosts, rates 1–2, two offers, one
  activation) checks `ExactInstallation`: once a host has armed, every
  host has prepared the current offer. It constrains only states after
  arming. Preparations of a replaced offer are kept in a stale pool;
  `replay-ack` lets one count for the successor and fails
  `ExactInstallation`. No delivered acknowledgement message is replayed
  in the model. `forget-inherited-hold` and `unscaled-maintenance` fail
  `Guarantee`. Commit and apply of offer and activation are atomic
  inputs.
- Both models check `SafePlannedShutdown`; `missing-shutdown-ack` and
  `expired-shutdown-ack` fail it.
- `MaintenanceWire` (two hosts, two offers, one handover, one follower
  restart, unit clocks, six ticks) composes this contract with
  delayed, reordered, duplicated and undelivered acknowledgements,
  offers, activations and confirmations. It checks
  `ActivationAcknowledged`, `ExactInstallation`, `LeaseUnchanged`,
  `Guarantee` and `SafePlannedShutdown`. Delivered acknowledgements
  for a replaced offer cannot activate its successor (`any-offer-ack`).
  The new leader holds committed activations through its own-term
  barrier (`skip-barrier`, `forget-follower-hold`,
  `restart-forgets-hold`). The host deadline is anchored at the
  request sample (`install-time-anchor`), and shutdown needs every
  exact, aged and delay-charged confirmation (`missing-confirmation`,
  `unaged-confirmation`, `uncharged-delay`). Each of these mutations
  fails its invariant. The confirmation delivery bound is assumed;
  `unbounded-delay` shows the shutdown rule depends on it.
- `MaintenanceFreeze` (three executions, one covered, one restart, one
  handover, one outage, no clocks) checks the proposed admission freeze
  above: `SafePlannedShutdown` and `ClearanceStable`. `no-freeze`, the
  gate at HEAD, fails `SafePlannedShutdown`, as do `uncommitted-freeze`,
  `volatile-freeze`, `append-time-only`, `ignore-pending-release` and
  `release-while-cleared`.

Drifting clocks on the composed wire, a measured bound on confirmation
delivery delay, multi-round activation across more than one handover
and the native outage remain open for (e).
The mixed check below includes ordinary renewals
and promises during active maintenance.

The combined loss gate must retain the maintenance hold alongside
the latest ordinary cut-off and each voter reservation. A short
renewal must leave a longer maintenance hold in force. Resolving a
promise-sensitive loss slot cannot retire or activate unrelated
maintenance authority. Keep these records separate even when their
physical deadlines happen to coincide. `MixedAuthority` checks
`Guarantee` with the three in the same execution for two voters at
fixed rate extremes, taking activation and loss commitment at the
exact prefix as single actions.
A fresh loss and a maintenance activation serialize at the applied
prefix. An unresolved loss blocks new activation. A subsequently
applied committed conflict releases the loss slot, so a new activation
can bind a later prefix. Do not retroactively revoke a valid activation
already in that committed prefix.

The store implements the inert offer step. Apply checks the producing
leadership, exact applied voter roster and host incarnations. Reopen
and snapshot install preserve the latest offer, including its original
Raft position. A later offer for the same hosts has its own position.
Offer submission requires committed protected VM support for the voters.
The same capability blocks sending offer entries and their snapshots
over connections negotiated with 0.10.0-rc.1 peers.

The store also implements replicated activation. The leader collects
acknowledgements in memory for the applied offer. The caller must
authenticate each sender as the exact host incarnation the
acknowledgement names. Each acknowledgement binds that incarnation, the
offer's full Raft position and the host's exact challenge set. Each host
counts once. An acknowledgement for a replaced offer, for another index
or term, from another sender or incarnation, or with a partial or extra
challenge set does not count. With a missing host the store appends
nothing. Apply commits an activation only for the current offer, once,
under the current leadership and the offer's voter roster. Every named
host must still be the active host incarnation, and no loss intent may
be staged unresolved at that prefix. An incoming leader can activate an
inherited offer with the same exact set. Activations stay in the
replicated control state after a successor offer, restart and snapshot
install. Snapshot validation ties each activation to its retained offer
before any successor. Activation changes no ordinary grant or cut-off,
and recovery still treats every retained offer as a hold. The log entry
uses the same capability gate as offers. Activations exist only from
schema 56 and `CNVSNP44`, which builds without activations refuse, so
none of them can open such a store or install such a snapshot and drop
the activation history.
No supervisor receives an activation from the store yet.

The loss gate retains each activated hold separately from ordinary
cut-offs and offers. A fresh loss of any incarnation of a named node waits
the offer's full duration through the stop and clock allowances, from the
later of the leader's installation and the activation's local apply. A
short renewal, a successor offer, restart, leader change or clock break
cannot shorten it; each of the last three restarts the whole hold from a
new installation. The bound must be qualified over the offered interval.
Without one, or with a zero stop bound, fresh loss of that node is refused
without expiry. Canaveral ships no such bound. Loss appends only after its
exact applied predecessor, so it sees every earlier activation, and a
staged intent refuses a later one. Activation also refuses a named
incarnation whose authority a committed loss already closed.

Recovery keeps its hold on every retained offer, activated or not. Holding
only activated offers would need the replayed image to report activations
and a host path that installs only a committed, applied activation. The
store format that a build without activations cannot open and silently
strip is in place from schema 56.
A zero maintenance stop allowance makes every retained offer count as
beyond the certified bound, which refuses unless D121's power-off approval
covers each holder. Since offers remain in history, this can require
power-off evidence even for a host that never installed maintenance.
Track that availability cost until recovery can prove which offers
activated and safely discard the others.
See the [runtime evidence map](../../../../../docs/testing.md#maintenance-lease-evidence)
for the covered crash windows and the remaining installation steps.

The supervisor journal stages an original request for one execution on the
supervisor clock. Preparing a verified offer checks that exact request and
the current execution, then persists its prospective deadline separately
from ordinary authority. In the same live execution and clock origin, a
retry can return the same preparation. A new request must wait while a
preparation can still extend the live deadline. A successor offer can prepare the same request at
its own Raft position and supersedes preparation evidence for the old offer.
A restarted supervisor needs a new request. The bounded `.maintenance`
sidecar follows the authority record's retention so same-origin reopen can
recover its preparation. An expired execution or a different clock origin
cannot use the retained preparation.

The supervisor can install an authenticated activation for the exact prepared
offer, execution and challenge list. It requires a lost-time bound qualified
for the offered interval. It persists the deadline and activation together
before arming, then confirms only after reading back the installed arm.
The [supervisor fixtures](../../../compute/supervisor/tests/supervision/maintenance.rs)
exercise this boundary with a synthetic clock bound. A production profile
still needs a qualified bound for the full interval.

The host daemon still needs to collect preparation evidence across its
protected executions and send a host acknowledgement for the exact offer.

## Durable promise reservations

D113 implements the `Held` exclusion in `LossComposition` with a
replica-local journal. It records a qualified hold including the stop
tail before the issuer can reply. A local loss append and a newly written
follower confirmation consult the same journal before accepting the loss.
An unresolved pin for the target prevents a later reservation, including
after a log splice. A snapshot leaves the receiver's journal in place.

`LossComposition` uses a continuous voter clock, including across restart.
With continuous time the runtime retires each hold only after its full
original interval. After a process restart, origin change or observed
break in continuity it keeps the outstanding rows and starts each full
interval again at the first qualified sample. A previous process may
have observed a break before persisting it. A return to a same-origin
watermark starts that interval with zero elapsed time. The host deadline still runs
from the original challenge send. Thus the runtime on a changed clock
may defer a loss write or a seal after the continuous-clock model would
permit it. It cannot grant an earlier write, make a usable promise last
longer, or make a smaller set sufficient to commit a loss. The existing
model can represent each extra deferral by leaving the corresponding
storage or seal action unscheduled. This uses the model's continuous-time
lower bound without adding a clock-reset action. Progress after a clock
change requires a subsequent continuous interval.

The store gate consumes verified eligibility and timing. The authenticated
follower-solicited contact proof and host-side promise use remain required
for enablement.

## Fresh majority contact and retry

1. A voter seeking fresh contact records a unique nonce and its own
   suspend-counting send sample. Bind both to its clock origin,
   identity, incarnation, installation, epoch, current term, and
   eligible voter list. Keep one current probe identity. A restart
   or authority change invalidates volatile contact evidence.
2. The leader opens a new matching-prefix round after receiving this
   exact request. It returns authenticated evidence for that round's
   exact prefix and distinct voter matches in the bound term and
   configuration. Verify the initiating nonce and the exact proof.
   The voter expires contact from its original local send sample.
   Receipt, retry, and replay cannot move that boundary. The model
   uses a fixed two-voter quorum, so both identities are necessary.
3. Keep prefix probes independent of deferred lease-sensitive
   suffixes. A prefix response only credits the prefix whose matches
   were verified. A voter deferring a suffix supplies no match or
   conflict for it. A known fresh quorum suppresses new promises.
   Existing durable holds drain on their original voter clock,
   including their forced-stop bound.
4. Retry a queued suffix before Raft consumes it, against its exact
   current request, term, roster, predecessor and destination. Recheck
   the reservation at actual durable admission. Drop an obsolete
   candidate, including one overwritten by a committed conflict.
   A retry can emit a match only after its own durable write.
5. Progress requires a stable matching quorum, a clock that advances,
   bounded local dispatch and two-way delivery, plus fair retry and
   acknowledgement. Start renewal early enough that another complete
   proof fits before the previous proof expires. Under those conditions
   the outstanding holds drain and the suffix can commit. A long
   partition, asymmetric delivery, or late probes can keep a suffix
   deferred. Preserve promise eligibility without fresh contact
   unless that voter has a durable pin for the target.

The progress claim begins with an eligible suffix outside Raft. It
has already passed the ordinary and maintenance waits. Renewed
workload authority can keep a new loss ineligible indefinitely. That
is different from a durable reservation delaying admission of an
already eligible suffix.

The actual follower-solicited proof is a store and transport interface
obligation. A generic last-contact metric or a prefix acknowledgement
unbound to the request cannot serve it. Exercise one-way loss of each
hop, a stale valid proof after election or reboot, held suffixes
with prefix progress, and retries across overwrite. In a bounded
two-way test, verify that the final reservation drains and that the
exact blocked suffix commits without reissuing a promise.

## Lease-aware membership

[MembershipTurnover](README.md#timed-membership-change) checks one
inherited joint entry with a local seal producer, a timed carry and
two possible loss positions. [JointLease](README.md#joint-lease-composition)
adds D112's joint signing round, partial seal resumption, snapshot
retention, and loss admission across the cut. Election certificates and
exact-prefix certification are model inputs. The signing configuration
models each voter's durable grant acknowledgement, joint commitment,
and local application. The turnover configuration takes a completed
grant replication exchange as an input and advances the cutoff only
on its participating voters. Exact-prefix catch-up can later advance
a successor's local cutoff. The following obligations remain for the
Raft wire and store.

D114 assigns a new scope when a voter list is introduced. Preserve
that identity through joint and final application and through metadata
changes that leave the list intact. Each retired scope keeps its own
durable seals. A seal for a prior activation of the same voter identities
can neither authorize finalization nor retire holds in the later scope.
Read older unscoped reservations conservatively until their full holds
drain. The original placement admission remains immutable. Check each
renewal and its replay against that renewal's exact applied roster
evidence in addition to the original execution admission.

Derive both voter lists from the exact entry and configuration at the
authority position. Joint renewal and loss each need a separate majority
of each list. At signing, count only the leader and eligible responders
from one same-term, exact-configuration round started after the
heartbeat arrived. The leader uses D109's configured bound (five seconds
by default) and discards responders whose observed-loss counters changed
since the round began. An overlapping voter may contribute to each list
once with the same eligible reply. The joint renewal issuer can be a
current leader from either list. Its own vote counts only in the lists
that include it. The protected host authenticates the
cut, issuer and grant, and uses the heartbeat's original send deadline.

Establish the producer and consumer of a durable old-list seal at the
exact configuration cut. Derive the old and new lists at that Raft
position, with their full identities, and authorize new-only operation
only after an old-list majority has durably stopped issuing old-scope
promises. A voter can seal only after its old-scope reservations have
drained through their physical stop tails. Bind seals and joint quorum
evidence to the exact transition and preserve their meaning through
overwrite, restart, and snapshot installation. Gate admission of the
final configuration entry before Raft can make its new-only list
effective. Store trust evidence supplies membership identity. It
does not itself stop old promise authority.

If the leader abandons finalization after a partial seal, preserve each
voter's durable refusal to issue old-scope promises. A successor
re-establishes the joint prefix in its own term and resumes at the same
cut. Proof of the exact cut can reuse a retained seal for that cut.
Snapshot installation must retain the local seal and unresolved
historical pins, and preserve the applied grant cutoff or conservatively
re-anchor it if its clock origin changed. A local overwrite cannot
retire a pin. Retire a pin on applying the committed entry or conflict
at its exact position. On restart discard incomplete exchanges and
recover durable reservations. If the clock origin changed, restart each
active hold in full.

A fresh loss under a successor waits from the later of its installation
sample and its applied grant cutoff, with the established stop margin.
An inherited loss applies under its original admission after current
Raft exact-prefix certification. Joint recovery remains refused. Before
enablement, check durable seal production and admission, retries and
resumption through leader changes, and wire recovery from snapshots.

## Store adapter contract

### Firm now

- The store interface at `3907d144` supports four boundaries. The lease
  gate must return true from `requires_durable_admission()`. Returning
  false skips durable admission and the persistence hooks.
  `check` is the coarse pre-Raft screen for campaign, local proposal
  and authenticated inbound dispatch. Refuse loss, promise, membership
  activation and recovery operations from the initial lease integration.
  `authorize` is the decision on the exact `DurableChange`; use only
  that change and durable `GateState`. Inbound preflight runs it under
  the writer in a rollback transaction and persistence re-evaluates it.
  For local command batches, `admit_local` preflights the exact proposed
  indexes under the shared authority lock. The Raft submission binds
  the expected leader and last log ID. The lock is held through the
  durable append or engine rejection. Storage rechecks the admitted
  change and fails stop on refusal. At `4d1ff783` the store also has
  assigned-index preflight for learner, joint, and final membership
  entries with leader, predecessor, and membership revision
  preconditions. Lease-aware sealing is a separate obligation.
- Both evaluations must return the same decision for the same change
  and guarded state. Do not read a live clock, network status, queues or
  other mutable state inside `authorize`. Represent any eligibility
  transition explicitly in `GateState` using `update_gate_state` under
  the shared admission guard. Until a future measured timer release is
  durably recorded, treat the hold as active. Do not use a routine
  storage-time refusal as a retry signal; the storage error is fatal.
- Put vote/append effects and future pins in the writer transaction.
  `persisted` is a post-commit observation only. It may be lost in a
  crash, and it does not run on the rollback evaluation or on a benign
  repeat without a commit. Restore authority from durable state. An
  append deferral yields no match or conflict, and a vote deferral
  yields no grant.
- Serialize suffix admission, promise reservation, term/vote writes and
  local committed application at the replica. The gate takes the verified
  group/epoch, effective list or lists at the index, sender term, local
  durable term and vote, predecessor, applied index and suffix. Extract
  the **old host being declared lost** from each newly written loss.
- While a same-host reservation is live, defer the write. Revalidate
  the request against the live term, log and reservation at retry.
  Pre-dispatch deferral changes no local term. It emits no append
  success, conflict reply, or vote grant. For an authenticated stale
  candidate, the held node may send a denial containing its existing
  durable vote.
  Once Raft handles the higher term, persist it before a response
  that attests to the new term, including a rejected vote. A future
  path that must learn a higher term despite a deferred suffix needs
  independently admitted term-only handling.
  Persist the suffix and its `(epoch, index, subject)` pins before
  any append success or leader self-storage vote. Accepted and submitted
  notifications do not certify durable storage.
- Preserve all historical pins if a suffix is overwritten. Local
  application of that committed index, including a committed conflicting
  entry, releases the pins there. Persist the applied prefix and cutoff
  with the authority state. Recover an uncertain clock origin by
  re-anchoring conservatively before any new loss proposal.
- Persist a granted vote before replying. Repeated votes can reuse the
  same durable vote only if current term, epoch, effective membership
  and surrender/fence permission still agree. A host-specific loss pin
  restricts promises and same-host storage. It does not prevent an
  otherwise eligible vote.
- Before a success for an already-covered snapshot, verify the current
  epoch, term, and admission/fence state and the exact durable coverage
  of the claimed applied position. A covered-snapshot fast path cannot
  bypass the gate or discard unapplied pins. A snapshot that advances
  local application must persist the resulting authority and the pin
  journal together, before acknowledging coverage.

### Depends on open parts

- `GateEntry.voter_sets` is populated only for membership entries.
  Neither `DurableChange` nor `GateState` supplies the effective
  configuration at an arbitrary index at `4d1ff783`. Lease-sensitive
  writes need membership-at-index evidence in addition to the
  existing assigned-index admission.
- Retiring a pin when the applied index reaches it could share the local
  domain apply transaction. At `3907d144`, apply never calls the gate
  and no test demonstrates atomic retirement. Verify the release on a
  committed conflict too. Snapshot installation must carry applied
  authority and retain all unresolved local pins. Require durable,
  authenticated epoch fences on repeated votes and covered-snapshot
  fast paths.
- Put retryable admission **before Raft consumes the suffix**. Keep
  pending writes keyed by target and ordering dependencies, and recheck
  them immediately before durable admission. Prefix-only probes and
  vote control must progress independently of deferred suffixes. A
  successful probe proves only the matched prefix. Track a voter-local
  nonce and freshness anchor for authenticated same-term majority
  evidence. The wire checker uses exact shared clock origins.
- OpenRaft 0.10.2 `RaftLogStorage::append` requires readable entries
  on return and uses `IOFlushed` for durability. The core awaits that
  storage call and treats errors as storage failures. Returning the
  store gate's refusal there currently stops local Raft. Blocking that
  call while the same core must service probes can also stall progress.
  At `3907d144`, store tests exercise pre-dispatch suffix deferral and
  independent matching-prefix replies with a held command. Exercise
  the same paths end to end with the actual lease policy and a held
  loss before enabling loss decisions. `AdapterAdmission` checks
  bounded enabledness and bypass safety. Once a loss is in the Raft
  log, later entries still obey prefix ordering.
- Membership-at-index certificates and old-list seals, full commit /
  abort / application refinement, repeated-clock composition, and
  cross-epoch admission remain separate obligations. Exercise leader
  self-storage, follower batches, deferred retry after a higher term,
  overwritten pins, repeated votes, covered-snapshot success, restart
  before and after each persistence boundary, and concurrent prefix
  probes with a deliberately held loss.

## Supervisor contract for the independent work

1. **Bind authority to a local request.** Before sending, persist the
   outstanding challenge, original send stamp and clock origin. Reject
   expired, foreign-origin and nonmatching replies. Replays use the same
   deadline. Verify committed placement and current admission separately
   from authentication. Bind workload, host, group epoch, incarnation,
   placement generation, admission/revocation position and duration.
2. **Prevent rollback.** Persist epoch, incarnation, generation and
   admission floors across supervisor restart. Fence existing execution
   while the supervisor restarts. A machine reboot invalidates every grant
   tied to the old clock origin. A process restart or stale on-disk grant
   cannot reopen execution.
3. **Fence physical execution.** No guest instructions may execute once
   fenced. The independent watchdog initiates stop within latency `L`
   of expiry and driver power-off completes within `S` host units.
   Disable hypervisor auto-resume and driver auto-restart outside the
   validated entry point. Test each supported driver. The README
   records the static review of QEMU and Apple entry points.
   Protected-path and physical-resume validation remain open.
4. **Fence across sleep.** Pause before planned suspend. Measure and
   enforce the unannounced pause bound `L`. Wake preserves physical
   non-execution through validation. Expiry and stop initiation are
   irreversible for that execution even if a renewal later arrives.
   Uncertain elapsed time calls for a conservative bound or refusal.
5. **Arm only protected workloads.** Ordinary workloads continue
   during disconnection. Mesh ingress/relay expiry and revocation
   enforcement belong to mesh.
6. **Report physical state.** Include identities, authority origin,
   deadline, running inventory, pause/stop initiation, last physical
   execution, completion and failures. Give unsafe uncertainty a named
   report condition. The return package confirms current assignments
   and detaches obsolete volumes before readmission.
7. **Measure timing inputs.** Native trials measure `a`, `b`, `L`,
   `S` and aggregate forward controller error `E`. Published example
   values are illustrative. Charge quantization and bounded lost host
   elapsed time. The controller's proposal and reservation formulas are
   interface obligations outside the supervisor package.
8. **Limit authority.** Promise counting or extension, membership
   activation, recovery and maintenance grants remain outside this
   contract. Build the ordinary send-time stop and resume path first.

Required tests cover delayed, duplicate and reordered grants retaining
their deadlines, restart and reboot rejecting stale grants, hung and
killed daemons with physical stop, planned and unannounced suspend with
overdue wake, stale epoch/incarnation/generation and missing revocation
inputs, and protected-only stop with no late resurrection.

### Controller timing interface

For a promise duration `P` in host units, reserve for at least
`ceil((b/a)(P+S) + bL + E)` in voter units from signing. Host authority
uses the earlier challenge send time. With duration `D` the same bound
applies to the ordinary-loss proposal wait. Charge `(b/a)Ehost` for
a bounded host clock loss or fence until the origin is re-established.
Charge clock and timer quantization where native resolution differs
from the checked lattice.
