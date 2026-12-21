# Canaveral store

The daemon calls `SqliteStore::create(path, options)` to bootstrap the first
voter in epoch 1, `SqliteStore::open(path, marker)` to reopen any store, and
`SqliteStore::create_empty_member(path, marker)` to stage a joined node.
Creation needs a private, empty directory. An empty member holds its marker
until it receives replication. Reopen never initializes Raft. Reopen waits
for leadership only when the local node is the sole voter. The daemon uses the single-node startup path.

Persist the `StoreMarker` returned by `marker()` atomically and durably before serving.
It contains installation ID, node ID and epoch. Phase 0 markers without
an epoch decode as epoch 1. Phase 0 callers can still pass `OpenOptions`
to `open`, which expects epoch 1. An existing database with a missing marker
can recover its marker after a successful open. `open` returns
`BootstrapPending` if first-voter creation stopped after the identity commit
and before membership applied. Retry `create` with the original options to
resume the bootstrap and reuse the stored IDs. An empty database file left
before the identity commit still requires explicit recovery.

The store holds an OS lock on the empty `-lock` sidecar until its SQLite
connections close. Keep the database and sidecars on a local filesystem.
Drain callers before invoking `shutdown()`. The file is created with mode
0600 on Unix.

## Disk format

The SQLite application ID identifies Canaveral. Schema 51 adds the local
recovery surrender journal. Schema 54 keeps a local copy of the applied
installation recovery public key. Schema 55 records the signed recovery
approvals a survivor took in and its refusals of authentic ones (D124).
Schema 56 is the old-reader gate: a noninitial committed epoch and
replicated maintenance activations exist only from this schema, with
`CNVSNP44` and ALPN `canaveral-store/32`, so every earlier binary refuses
the store, its snapshots and its peers instead of ignoring the epoch record
or dropping activations. Its tables are unchanged; the upgrade reseals the
stored snapshot under `CNVSNP44`.
Schema 57 adds managed database declarations, name indexes and service binding
counts to the same record tables. It gates the new record, command, receipt
and watch variants with `CNVSNP45` and ALPN `canaveral-store/33`.
Opening a schema 50 database with Raft format 47
migrates it in place. Raft format 47 is unchanged. Schema 50 added hostname
claims and certificate orders. Formats 49, 46 and `CNVSNP41` persist ingress delegations, claims and attachments. Formats 48, 45 and `CNVSNP40` persist project network
allocations. Formats 47 and 44 bound container admissions
to the launch digest and record proven absence. Formats 46 and 43 added host
observations to format 45 and Raft 42. The previous markers added
remote placement progress and issuer margins to format 44 and Raft 41, which added
protected execution admission, renewal ledgers and retirement to format 43
and Raft 40. Those markers added
leader-proven internal commands, retained loss positions and pins, the loss
prefix hold and renewal confirmations to format 42 and Raft 39. Those markers added leaf
pins, endpoint updates, departing-voter dispositions, domain-effect versions
and trust checkpoint archives to format 41 and Raft 38. These added service
replica health, retiring replica spans, restart streaks and the service probe,
readiness and scale-down commands to format 40 and Raft 37, which added control
membership intents, effects, receipts and trust evidence to format 39 and
Raft 36. Those markers added volume resources, copy charges, attachment epochs and
engine floors. Schema 38 and Raft 35 introduced the standalone or replicated
store mode. An opener for the other mode is refused before Raft starts.
Open refuses formats earlier than schema 50 and mismatched Raft formats.
Recreate incompatible stores in a fresh state directory. New stores initialize
the epoch, snapshot storage, bootstrap flag and snapshot size fields added
in schemas 3 and 4.

| Table | Contents |
| --- | --- |
| `identity` | Installation UUID, node UUID, epoch, Raft format, bootstrap flag and replication mode |
| `raft_log` | Encoded Raft entries by log position |
| `recovery_surrender` | Local approval and frozen log and snapshot positions. A receipt is committed before the offline operation replies and blocks normal Raft startup. |
| `recovery_public_key` | Local copy of the applied installation recovery public key and its revision, read without quorum to verify approvals |
| `recovery_approval` | Each signed approval taken in, by nonce, committed with its receipt. The identical approval returns the same receipt; any other use of the nonce is refused as a replay. |
| `recovery_approval_refusal` | Refusals of approvals with a valid signature, one row per nonce and reason with the first refused approval, first and last local time and a saturating count. Unauthenticated approvals are not recorded. |
| `raft_state` | Vote, applied log ID and membership, snapshot metadata, size and boundary entry identity, purge boundary, committed control state, the pending leader-command intent, replicated `renewal_history`, local `renewal` cutoff and commit attribution, local loss anchor and committed frontier, the replicated loss prefix hold, a frozen candidate's `recovery_seed` receipt and a published store's `recovery_publication` receipt and `recovery_copied_clocks_forgotten` first-start marker |
| `loss_positions` | Exact append evidence, origin-local timing and local leader commit attribution for retained loss entries |
| `loss_pins` | Replica-local historical voter pins by index and entry digest |
| `renewal_confirmations` | Latest exact renewal confirmation by active execution ID |
| `snapshot_chunks` | Published logical snapshot file, split into bounded chunks |
| `records` | Typed domain rows, including receipts, tombstones, maintenance watermark and pruning state |
| `changes`, `change_bounds` | Retained change records, floor and latest cursor |

The log and vote use Openraft's serialization under the exact version pin.
Changing that pin requires a checked migration of the persisted values and a
bump to `raft_format`. Schema 2 introduced that field. The foundation and
cluster prototypes both used Raft format 2 with different persisted values.
Raft format 3 identifies the combined format, which carries first-owner setup
state, recorded outcomes and changes, and cluster commands and records.
Raft format 4 adds placement holds, assignment commands, the scheduler
receipt queue, node tenancy and workload metadata on assignment records.
Raft format 5 stores failover provenance on each reservation and applies
the limit of 1,024 ordinary reservations per node, from which failover claims
are exempt, so an assignment that format 4 accepted can be rejected; its
rejection code is new in outcome version 1. Raft format 6 adds ephemeral
requests, leases, quotas, policies, the fair queue indexes and the
replicated logical clock. Raft format 33 combines the permanent model with
lease-key records bound to the request generation and one-time claim
receipts. Raft format 34 adds permanent reconcile records to that format.
Raft format 35 carries those records forward for control replication.
Raft format 36 adds durable volume accounting and operation records.
Raft format 37 adds control membership intents, effects, receipts and trust
evidence. Raft format 38 adds service replica health, retiring replica spans,
restart streaks and the service probe, readiness and scale-down commands.
Raft format 39 adds leaf pins, endpoint and pin updates, pin retirement,
departing-voter dispositions, versioned domain effects and trust archives.
Raft format 40 adds leader-command intents and confirmations and loss
retention releases.
Voter data carries the node ID and an optional address list.

Exact record lookups and pruning use the complete encoded key. Collection
queries match the complete encoded scope and page over UUID bytes. Retained
changes page over integer cursors.

Pruning deletes the row inside the apply transaction. SQLite
`secure_delete=ON` scrubs deleted content from ordinary table pages.
Older WAL frames may retain prior page images until checkpoint and reuse.

## Snapshots and compaction

Snapshot install requires the exact marker `CNVSNP45` and Raft format 47.
`CNVSNP45` keeps the framing of `CNVSNP44`, `CNVSNP43` and `CNVSNP42`.
Opening an older store reseals its stored image inside the schema transaction.
The header includes committed control membership state. `CNVSNP37` adds
remote placement progress. `CNVSNP36` adds
protected execution ledgers to `CNVSNP35`, which added
the identity of the boundary entry, a pending leader-command intent and
retained renewal history to `CNVSNP34`, which added
leaf pins, endpoint overrides, retiring pins, revoked learner CAs and
archived checkpoint signatures to the control state of `CNVSNP33`, which added
service replica health, retiring replica spans and restart streaks to
`CNVSNP32`, which added control membership state. `CNVSNP31` added
volume records to `CNVSNP30`, which carried permanent reconcile records
forward for control replication. `CNVSNP29` added those reconcile records,
including execution runs and restart deadlines. That format builds on the lease-key
records of `CNVSNP28` and the permanent resource records, report permits and
quota totals of `CNVSNP27`. Each JSON frame has an eight-byte
big-endian length. The header holds the installation ID, epoch, last applied
log ID and entry digest, committed membership with its log ID, retained change floor, latest
cursor and number of record frames. Records follow in encoded-key order and
changes in cursor order. The footer holds the total file length and the
CRC-64/ECMA-182 of the preceding bytes as eight-byte big-endian integers.
The store verifies the record count and refuses an image whose
capacity ledger holds more than 1,024 ordinary reservations, counted by
stored provenance, or a reservation marked as a failover claim that is not
permanent and non-preemptible, or that borrows without being one. Files are staged privately
and copied in chunks of at most 64 KiB.

Local builds stream to disk without the receiver's size limits. Receivers
default to 512 MiB per file and 32 MiB per frame. `health()` reports the
latest published size, configured total install limit and whether the
published size has reached 80% of that limit. Before growing past either
ceiling, raise it with `set_snapshot_limits` on every receiving store and
provision the disk and memory needed to receive and decode the image.
Limits are held in memory. The daemon applies its configured
`snapshot_total_bytes` and `snapshot_frame_bytes` on every start.

A dedicated SQLite read transaction fixes the snapshot view while writes
continue. Publication stores the file and Raft metadata in the same writer
transaction. Install validates the header, checksum and whole body before
opening its write transaction. It then replaces domain state, its applied
position and the published snapshot atomically. The receiver's node ID,
epoch, vote and local files stay intact.
Restoring across epochs is a separate recovery operation.

The stored snapshot can roughly double the database size because it copies
the domain state. Each `get_current_snapshot` call reconstructs a private
file from SQLite chunks and rechecks its checksum. Reusing an open file
descriptor would share its seek position across transfers. Serving without
the copy would need a way to give each transfer an independent reader and
keep the corresponding published image alive.

The log backend checks the durable snapshot covers the requested purge
position. Its transaction records the purge boundary and deletes the covered
prefix. Openraft selects the prefix and
can keep covered entries for catch-up. `StartupOptions` configures the
triggers and retention. Defaults are 16,384 applied entries or 64 MiB of
applied log since the last snapshot, retaining up to 1,024 covered entries.
As usual, SQLite can reuse freed pages without shrinking the database file.
The byte monitor uses a read connection and retries after a failed probe.
Optional snapshot builds run outside Openraft's worker. After an I/O failure
they retry with exponential backoff from 5 seconds to 2 minutes. Store health
reports consecutive build failures and the last durable snapshot index. Both
are available via the daemon's local status. Shutdown signals the builder to
stop at frame or copy-chunk boundaries. Openraft's forced startup builder
still reports I/O errors to Raft.

SQLite uses WAL and keeps votes, appends, membership apply, snapshots and
purges at `synchronous=FULL` with full fsync enabled. Replicated batches of
domain commands use `NORMAL` after the writer checks that the durable log
covers the batch. The writer lock covers the mode change and restoration to
`FULL`. Before apply commits, none of the effects can be acknowledged. If
power loss drops a completed apply transaction, records, changes, receipts
and the applied position roll back together. The next leader commits an
entry in its term and replays the missing prefix from the fully durable log.
A receipt that survived its transaction already has the matching applied
position. An older applied position cannot outlive purging its replay log
because snapshot publication and purge use `FULL`. A replica with lost
history is excluded from voting under its old incarnation. Linearizable
reads require ReadIndex and a local applied boundary. The single-node
path keeps `FULL` for apply.

Concurrent local and forwarded proposals enter a bounded 64-slot queue.
A one-millisecond interval collects up to 32 proposals for one Raft log
append. Replies remain per command and depend on that command being
committed and applied. A lost reply can be retried with its original
operation ID.

## Recovery publication

`recovery::publish` turns a recovery candidate's durable seed into the
store that boots the recovery epoch (D123). It is offline, refuses while
`RECOVERY_ENTRY` is disabled and has no production caller. It reads the
candidate's frozen store under its ownership lock and never writes it. It
sends no Raft message, signs nothing and replies to no one.

It needs the candidate's own pledge taken in from a signed approval that
verifies under its durable recovery key, a receipt from every survivor and
the seed journal written after the full drain. The seed journal names the
candidate as the boot node ID even when another survivor supplied the
image. The image must still be exactly the selected survivor's frozen log
and snapshot base, replayed, at the seeded epoch. It must hold an
installation record, which every store after the initial epoch needs to
open, and one stable roster that names the candidate. A membership change,
its seal or a leader command in flight is refused. Each missing premise
refuses with a named error and leaves no store.

Publication preserves the replayed state and its obligations, including
loss pins, renewal ledgers, promise reservations, activated maintenance
holds and revocations. On first start the candidate discards the copied
renewal cutoff and restarts the full waits from its own first usable
clock sample. A missing clock or nil boot ID gives no credit for elapsed
time, even when the candidate supplied the selected image.

The new epoch starts with the following changes.

- The identity is the candidate's node ID in the new epoch.
- One membership entry in a fresh term, above every vote and entry in the
  image and led by the candidate, is appended and applied with a matching
  committed vote. The candidate is the sole voter and keeps its member
  metadata from the old roster.
- The control state starts a trust chain of the new epoch at that entry and
  keeps endpoint and pin overrides only for the candidate.
- The old epoch's snapshot is dropped. When the log was purged, Raft
  rebuilds a snapshot from the replayed state at start.
- The selected survivor's local surrender, seed, approvals and refusals are
  left in its frozen store.

The candidate publishes to `recovery-publication/store.db` in its own
directory. It syncs a staged witness alongside the target directory
before renaming the prepared image, then verifies the installed store and
syncs the published witness before returning. A retry can finish an
interrupted publication. Once the witness records success, the candidate
refuses a missing or substituted target. If the file was moved, move the
original back. Do not edit the witness or roll back the files. A storage
snapshot can restore matching file identities while losing acknowledged
writes.

Start only after successful publication with `open_replicated` and the
returned marker. The [lease refinement](../models/lease/refinement.md#recovery)
lists the remaining gates and storage assumptions.

## Recovery-epoch learners

A node joins a recovery epoch as a new member with an empty store (D32).
`recovery::create_learner` provisions one for an epoch after the initial
one. Like publication it refuses while `RECOVERY_ENTRY` is disabled, and it
refuses before writing anything for the initial epoch, without a seed peer,
for a transport whose identity is not exactly the marker, and for a seed of
another installation or epoch. The ordinary creation paths still refuse
every epoch but 1, and `create_replicated` still bootstraps only epoch 1.

Such a learner holds its marker, also as a `recovery_learner` row in
`raft_state` written in the creating transaction, and nothing else: no
installation or epoch record, log, applied position, roster or snapshot.
Reopen it with `open_replicated`, the same marker and a seed peer. Any other
open is refused: standalone, under another installation, node or epoch, as
a bootstrap, for recovery, or when the row and the state are not exactly
what provisioning wrote. It stores no log entry and applies none while its
committed epoch differs from its marker, so a log alone, including one of
epoch 1, can never give it the epoch. Its first snapshot must carry its
installation and epoch, and an installation record; that install writes the
epoch record and removes the row in one transaction. It then catches up
from the log like any learner, holds the old epoch's renewal confirmations,
offers and activations exactly as their leaders wrote them, and is no voter
and never campaigns until it is promoted.

Publication compacts the replayed log through its last entry, as it drops
the old snapshot: those positions are the old epoch's. Raft therefore starts
every new member of the recovery epoch from a snapshot, also when a lone
survivor publishes its own log, instead of sending old entries the learner
refuses.

VM dispatch support is per epoch. `vm_dispatch` in the control state is the
initial epoch's capability; a recovery epoch keeps it exactly as inherited
and never counts it, because it names identities of the old epoch only.
Each recovery epoch records its own capability under `recovery_dispatch`,
keyed by epoch, from fresh negotiation under its own leadership: before its
first membership entry the leader certifies each current voter the epoch has
not certified, and promotion certifies each new voter while it is a learner,
as in the initial epoch. An offer or activation applies only under its own
epoch's capability. Snapshot validation places each capability at the epoch
that wrote it: an inherited capability relabelled to the new epoch, one filed
as a recovery epoch's own, one before its epoch's base, or one for the
initial epoch or an epoch not yet entered is refused. A store of the initial
epoch never writes `recovery_dispatch`, so its format and behaviour are
unchanged.

## Survivor rejoin

`SqliteStore::rejoin_survivor` and `SqliteStore::advance_rejoin_promotion`
commit the domain's `Join` and `Promote` (D32) through Raft. They have no
production caller, and no store they could act on exists while
`RECOVERY_ENTRY` keeps publication refused. A store of the initial epoch
refuses both without proposing anything, and apply refuses either entry
there, so initial-epoch logs, snapshots and formats are unchanged.

Both are leader-local. Each entry carries the leader's command authority
and travels in the existing mesh fence entry wrapper as a new variant.
Apply refuses it with `Forbidden` unless:

- the store is in an epoch a recovery started, its committed epoch and
  recovery bases match its marker and the entry lies in that epoch
- the installation record and the authority name the store's installation
  and epoch
- the committing entry's leader and term are the authority's
- the authority is a voter of the exact applied roster, which is stable and
  has no membership operation pending
- the returning node is not a Raft member.

`Join` revokes the earlier incarnation's key at the committing entry's
own position. Promotion carries one exclusion proof for each open
revocation of the node's earlier incarnations: its position, incarnation
and key, plus committed read-back or a full drain. Apply recomputes that set
from the committed journal and refuses with `VersionConflict` a missing,
extra, reordered or rebound proof. It accepts read-back only as the mesh
gate computes it from the committed rows. Any recorded incarnation above
one rules that out, so a returning node always needs a drain. It accepts a
drain only under the mesh drain bounds of the committed timing profile that
qualifies for the deployment, at the version the entry names. Without
that profile apply refuses with `PreconditionRequired`, and there are no
default bounds. The driver samples the drain start on the leader's
suspend-counting clock after a linearizable read of the revocations. Only
that start is volatile: a new leader, process, clock origin or revocation
set starts the drain again. The certificate's issuer must be the committing
leader, with its recorded CA. The domain step runs under its own savepoint,
so a refusal writes nothing.

The daemon owner keeps these contracts:

- `AuthenticatedRejoin::from_authenticated` requires proof, over the
  authenticated join path, of the enrolment and fresh mesh keys.
- `AuthenticatedRejoinCleanup::from_authenticated` requires the report's
  sender to be authenticated as the exact returning incarnation.
- `IssuedRejoinCertificate::from_issued` requires a certificate the local
  control CA issued for that incarnation and key, held back until promotion
  commits.

The local transport, the control API endpoint and certificate issuance stay
outside the store.

A binary without these variants cannot decode such an entry, and a decode
failure stops apply. Every member of a recovery epoch must therefore run a
build that has them, and enabling recovery must gate on that. The proof
list is a list, not a map, because the log's untagged entry wrapper cannot
decode integer map keys.

## Replication

Use `create_replicated` to bootstrap the first voter, `create_replicated_learner`
for a provisioned member with an empty database, and `open_replicated` to
reopen. An empty learner needs an explicit seed peer list and can neither
campaign nor grant a vote. The leader sends initial log or snapshot state to
an empty peer only while that incarnation is a configured learner. A peer
without durable history refuses voter replication with
`replication peer lost durable history`. Openraft's log-reversion
allowance remains disabled. Remove a wiped voter, issue a new incarnation,
add it as a learner and promote it after catch-up. Promotion requires the
learner to have applied the enrollment revision and to be within 64 entries
of the leader's log. Otherwise it returns `LearnerBehind`. Membership
changes use the effective membership log ID as their compare-and-set revision.
A voter change commits the joint voter sets before appending the final set.
After an interruption, supply the committed joint revision and the same final
set to resume. Removed voters are removed from the peer list.

The daemon can pass an already-bound Tokio TCP listener to
`TlsTransport::from_listener`. The transport takes ownership and uses the
socket's existing address, so a port can be handed over without a
release-and-rebind gap.

Each TLS connection uses TLS 1.3, client and server certificate validation,
and ALPN `canaveral-store/33`, or `canaveral-store/33-vm-dispatch` from a
peer that supports protected VM dispatch. Version 2 carried the membership entries and
reports applied positions in append replies. Version 3 adds leaf pins,
endpoint updates, trust archives and the `ActiveLeafPin` query. Its single leaf needs the URI SAN
`urn:canaveral:store:<installation>:<node>:<incarnation>:<epoch>` and the
server DNS SAN `node-<uuid>.canaveral.invalid`. The client checks the
expected full identity. The receiver checks the peer's identity, the frame's
destination, and the peer's current membership before Raft dispatch.
Only a Raft voter the receiver lists, or one that such a voter vouched
for, can send election and replication requests, with an explicit seed
serving as the authority for an empty learner. Any member with durable
history grants votes and takes the log, whatever its own role (see
[Raft participation and trust](#raft-participation-and-trust)).
Either side can open the shared channel. When both dial concurrently, the
connection initiated by the lower node ID takes precedence. An empty learner
dials its seeds, and a follower dials its known leader. A peer can therefore
join with no advertised address if it can reach the other voters. Each node
allows 16 concurrent incoming handshakes and caps them at two per source IP.
`TlsTransport::replace_trust_roots` replaces the whole trust bundle while the
listener runs. A replacement closes existing channels and authenticates
reconnects against the new anchors. An open channel also closes when the
earlier of the two leaf certificates expires, so a short-lived certificate
bounds the channel as well as the handshake. The whole of each frame read
and write races that deadline, so a peer that stalls inside a frame or
stops reading cannot hold the channel past it. Renew a node's certificate
before it expires and bind a new transport with it.

On TLS, a four-byte network-order length prefixes each wire v30 `CNVV` frame. The
frame header contains a request, reply, snapshot-chunk or keepalive discriminator, a
64-bit correlation ID and the sender and destination identities. Control
bodies use JSON. Snapshot chunks carry the byte offset and raw file bytes.
Each connection has up to eight in-flight calls in each direction and bounded
queues. Up to eight incoming requests run concurrently. Snapshot payloads
remain ordered within their transfer. Frames are capped at 8 MiB, appends at 64 entries and 4 MiB, and
proposals at 1 MiB. A store supports up to 32 members with up to four addresses
each. A receive stream holds one private file per connection and enforces the
configured snapshot size before and during transfer. The private file lives beside the SQLite store. Startup removes stale
receive files under the store lock. If the connection breaks, the receiver
discards the incomplete file and the next transfer starts at zero.

The receiver calls the crate-private `snapshot::validate` before
`install_full_snapshot`, compares the header with the RPC metadata, and checks
the current vote and committed position again before dispatch. The
validated file carries its checked header into storage. The sender
reauthorizes the responder after receiving the install reply. Successful
install acknowledges the SQLite commit containing the replacement state,
membership, applied position and snapshot. An append reply follows SQLite's
durable vote and log flush. A granted vote follows durable persistence of that
vote. Pre-vote probes do not write a vote. Client replies follow committed,
durably applied commands and receipts. A follower forwards writes with the
original operation ID and forwards read authorization to the leader, and
waits for the leader's ReadIndex boundary to apply locally before reading
SQLite. Transport failures and missing leaders surface as retryable
unavailability.

### Forwarded authority

Every replica, voter or learner, holds the full cluster state, credential
verifiers included. Replication gives no confidentiality from a learner:
anything in the store is readable by every node that holds a replica.

Holding a verifier therefore proves only that a node holds a replica, not
that a client presented the credential. A forwarded command carries only
the authority the leader can verify itself: the forwarding member's own
authenticated identity (node and incarnation from its certificate). A
learner forwards only commands about its own node and incarnation.
Authority to change state for anyone else belongs to a voter, which is a
control node: it forwards commands made with a client credential, which the
domain then checks, signs in an account whose password it verified, and
relays reports and confirmations from a node it authenticated over mutual TLS.

The leader checks the rule below before proposing a forwarded command,
against both its committed and effective membership. The log entry records
the forwarding member, and every replica checks the rule again when the
entry applies, against the membership committed before it. An entry that
fails there applies nothing and returns `forbidden`. A membership change
between admission and apply therefore cannot widen a forwarded command, and
a removed member's queued command does not apply. "Voter" means a voter of
every voter set, so a voter that is joining or leaving during a joint change
holds only what a learner holds. Local entries keep the bare command
encoding; forwarded entries wrap it with the member's identity.

| Mutation | Who may forward it | What the leader verifies | What a learner can do |
| --- | --- | --- | --- |
| `EnrolNode`, `ConfigureNode`, `SetNodeDraining`, `SetNodeDefaults`, `SetEphemeralCeiling`, `SetEphemeralPolicy`, `SubmitEphemeral`, `CancelEphemeral`, `RenewEphemeral`, `ReleaseEphemeral`, `IssueLeaseKey`, `CreateJoinToken`, `RevokeJoinToken`, `RemoveNode`, `EditInstallation`, `EditNode`, `CreateOrganisation`, `EditOrganisation`, `CreateOrganisationMember`, `EditOrganisationMember`, `IssueSetup`, `IssueFirstOwnerSetup`, `CreateProject`, `EditProject`, `CreateProjectMember`, `EditProjectMember`, `CreateProjectKey`, `Delete`, `EditMe`, `RedeemSetup`, `AcceptSetup`, `SignOut` | A voter, with a session, project key, setup or join credential | The member is a voter; the domain checks the credential | Nothing: refused, because its replica holds every verifier |
| `RotateNodeIdentity` with an operator session | A voter | The member is a voter; the domain checks the session | Nothing: refused |
| `RotateNodeIdentity` as a node | The member's own node | The node and incarnation are the member's own | Rotate its own node's identity |
| Conditional mesh publication relayed | A voter for a nonmember | Exact node and incarnation, version and mesh endpoint required. The domain preserves other endpoints and certificate identity. | Nothing: refused |
| `ReportInventory`, `ConfirmControlSet`, `IssueIngressProjection`, `ConfirmIngressWithdrawal` or `ObserveHost` for itself | The member's own node | The node and incarnation are the member's own | Report or confirm only for itself |
| `ReportInventory`, `ConfirmControlSet`, `IssueIngressProjection`, `ConfirmIngressWithdrawal` or `ObserveHost` relayed | A voter, for a node outside the replication membership | The member is a voter; the reported node is no member when the entry applies | Nothing: refused |
| `ActivateNode`, `ReplaceNodeEnrolmentKey` | A voter acting as its own node | The member is a voter; the domain checks its control role and, for activation, that the issuer is its CA | Nothing: refused |
| `Assign`, `AssignPermanent`, `Unassign`, `SetPlacementHold` | A voter acting as its own node, as the scheduler, for any target node | The member is a voter; the domain checks its active control role and the target's ledger revision | Nothing: refused, because the target may be any node |
| `AdmitEphemeral`, `ExpireEphemeral`, `NoticeEphemeralPreemption`, `CancelEphemeralPreemption`, `FinishEphemeralPreemption` | A voter acting as its own node, as the ephemeral scheduler | The member is a voter; the domain checks its active control role | Nothing: refused, because the lease may be on any node |
| `ReadyEphemeral`, `FailEphemeral`, `DestroyEphemeral` | The member's own node, as the lease's host | The node and incarnation are the member's own; the domain binds the command to the lease assigned to that node | Act on a lease assigned to its own node |
| `CreatePermanent`, `EditPermanent`, `DeletePermanent`, `ManagePermanent` | A voter carrying the caller's credential | The member is a voter; the domain checks the credential and project authority | Nothing: refused |
| `SetPermanentProtection`, `PermitPermanentReport`, `FencePermanentExecution`, `FinishServiceScaleDown`, `ConfirmPermanentRemoval` | A voter acting as its own node | The member is a voter; the domain checks its active control role | Nothing: refused |
| `ReportPermanent` | The member's own node, as the replica's host | The node and incarnation are the member's own; the domain checks the report permit | Report through a permit issued to its own node and incarnation |
| `UpdatePermanentRun`, `ReportServiceProbe`, `RefreshServiceReadiness` | The member's own node, as the execution's host | The work names the member's node and incarnation; the domain checks the grant | Update a run, or report its service probes and readiness, on its own node and incarnation |
| `PublishControlCa` | A voter, for its own node | The member is a voter; the domain checks its control role | Nothing: refused, because a CA is a trust anchor for every node |
| `Initialise` | A member, internal, for its own installation and node | The installation and node are the member's own | Initialise only an empty store as itself |
| `SignIn` | A voter, internal | The member is a voter; the domain checks the account version the voter verified the password against | Nothing: refused |
| `RefreshOperatorSetup`, `AdvanceClock`, `RemotePlacement` | Nobody | — | Nothing: refused |
| `SetHostnameLimits`, `SetSharedWebListeners`, `ClaimHostname`, `VerifyHostname`, `WithdrawHostname` | Voter | Domain checks the caller’s credential | None |
| `ObserveHostnameNode` | Own node | The actor must match the node and incarnation | Own observation only |
| `RefreshHostnameProof`, `AuthorizeHostnameServing`, `CheckHostnameWrappingKey`, `UpdateHostnameAcmeAccount`, `BeginHostnameOrder`, `UpdateHostnameOrder`, `FinishHostnameOrder` | Local internal command | Never forwarded by a peer | None |
| `SetIngressLimits`, `SetIngressAddresses`, `SetIngressDelegation`, `SetIngressPermission`, `PublishIngress`, `WithdrawIngress` | Voter | Client credential checked by the domain | None |
| `CreateVolume`, `GrowVolume`, `DeleteVolume`, `ClearVolumeHold`, `DiscardVolumeCopy` | Voter | Client credential checked by the domain | None |
| `CreateDatabase`, `BindDatabase` | Voter | Project owner or member session checked by the domain | None |
| `AllocateVolume` | Voter | The domain checks the actor's active control role | None |
| `BeginVolumeOperation`, `ReportVolume`, `GrantVolumeAttachments`, `RefreshPermanentVolumes` | Current member | Authenticated node and incarnation, with copy or execution authority checked by the domain | Own node only |
| `RelativeTime` | Whoever may forward the wrapped mutation | The rule of the wrapped mutation; a nested wrapper is refused | What the wrapped mutation allows |

Every other combination is refused, including a command acting as another
incarnation of the member's own node, internal authority for any other
mutation, and node or internal authority under a credential actor. The
tests in `replication::admission` cover every row, as the member's own
command and under a session credential, from a voter, a learner, a removed
member, a previous incarnation, a member naming another node and a joining
or leaving voter.

Two screens sit on top of the table. A durable gate can narrow a voter's
relay of another node's command with `ConsensusGate::allow_node_relay`,
which sees the authenticated sender, the named node actor and the exact
command. The leader asks only after the table admits the relay, and the
default adds nothing. A command that the gate classifies as needing leader
proof (see [Leader-proven internal commands](#leader-proven-internal-commands))
is refused through the local write path and from followers, whatever the
table says, and applies nothing if it reaches the log as an ordinary entry.

Client writes requiring voter authority are rejected locally with
`voter_required` (HTTP 503). The leader checks forwarded requests again.
A stale follower can therefore receive retryable unavailability instead.
Learners do not proxy client requests.

`proposal_route` sends every command proposed on a leader with voter
authority down the local path, including a command that no row of the table
above admits. The table limits what a peer may forward on another member's
behalf; it is not domain authorization. A local entry carries no forwarding
identity, and the domain authorizes it from its own actor and credential,
as on a standalone store. The write path checks voter authority again
before the gate or the write queue sees the command.

A control voter has the current incarnation in **every voter set in both
the committed and effective configurations**. A member present in only one
set of a joint configuration has learner authority for domain commands.
If it is the Raft leader, it still runs consensus and finishes the exact
pending membership change (see [membership transitions](#membership-transitions)).
It cannot serve client reads, watches or writes until it has voter
authority again. Raft elections and replication use Openraft's joint quorum
and the union of the voter sets for eligibility.

| Store entry point | Who may call | What is checked and where | Regression test |
| --- | --- | --- | --- |
| `create` | Local installer | Private directory and new or pending bootstrap identity in `Database::open` | `create_resumes_only_pending_bootstrap` |
| `open` | Local operator | Existing database, epoch, node, installation and exclusive file lock in `Database::open` | `empty_member_startup_and_identity`, `shutdown_releases_duplicated_lock` |
| `create_empty_member` | Local installer | Empty directory, provisioned marker and no Raft bootstrap in `start` / `ready` | `empty_member_startup_and_identity` |
| `create_replicated` | Local installer | The transport identity matches bootstrap options and epoch, then `start` checks the database marker | `replicated_start_checks_provisioning` |
| `open_replicated` | Local operator | Database and transport match the marker and an existing member's incarnation in `ready` | `replicated_start_checks_provisioning`, `elect_forward_and_restart_three` |
| `create_replicated_learner` | Local installer | Transport identity and provisioned marker match, with at least one configured seed and no Raft bootstrap in `start` / `ready` | `replicated_start_checks_provisioning`, `stale_voter_cannot_elect_with_a_wiped_incarnation` |
| `identity` | Local process, including learners | Reports only the local installation and node from the durable marker | `learner_has_own_node_operations` |
| `marker` | Local process, including learners | Reports only the durable local marker | `learner_has_own_node_operations` |
| `is_sole_voter` | Local daemon startup | Both committed and effective Raft membership name only the local voter, with no learner or joint configuration | `provisioned_replica_refuses_to_bootstrap_after_database_loss` |
| `snapshot_limits` | Local process, including learners | Reads only this receiver's configured limits | `learner_has_own_node_operations` |
| `set_snapshot_limits` | Local operator, including learners | Updates only this receiver's limits in `Database` | `learner_has_own_node_operations`, `snapshot_install_enforces_configured_receive_limits` |
| `gate_faulted` | Local process, including learners | Reads only this process's persistence fault flag | `inconsistent_gate_fails_closed_and_recovers_on_restart` |
| `health` | Local process, including learners | Reports only local database and Raft health, including a pending membership transition read from local Raft state | `learner_has_own_node_operations`, `empty_member_startup_and_identity`, `interrupted_transition_resumes_on_the_old_leader` |
| `local_raft_role_term` | Local replicated process | Reads the local Raft role and term for diagnostics. A leader role can outlive quorum | `readme_classifies_every_store_entry_point` |
| `replication_leader_contact_age` | Local replicated process | Observes time since this replica accepted traffic from its current leader. Supplies no quorum evidence or catch-up guarantee | `three_daemons_grow_and_fence_lost_quorum` |
| `shutdown` | Local owner of the handle, including learners | Consumes the handle and stops its workers and database | `shutdown_releases_duplicated_lock` |
| `update_gate_state` | Local consensus policy, including learners | Runs a transaction under the local admission guard and writes only the local gate ledger | `learner_has_own_node_operations`, `durable_hold_defers_duplicate_vote` |
| `view` | Committed member, voter or learner | The local incarnation is a member of this replica's committed membership; returns that membership, the effective one and any pending transition from the same observation, and no domain state | `learner_transport_admits_only_its_own_proposals`, `disjoint_transition_resumes_after_an_interruption_at_each_step` |
| `add_learner` | Leader with control voter authority | Local authority, peer identity, limits and exact membership revision in `membership` | `learner_transport_admits_only_its_own_proposals`, `rejects_lagging_promotion_and_serializes_leader_removal` |
| `prepare_membership` | Operator authorized by the caller | Current leader, exact revision and one durable intent at a time | `control_membership_resumes_and_preserves_exact_evidence` |
| `applied_control_snapshot` | Local applied evidence | Reads domain state and committed membership from one SQLite snapshot; supplies no quorum read authority | `learner_reinstalls_seed_pins_on_restart_before_catch_up` |
| `read_control_snapshot` | Current voter with ReadIndex | Confirms a quorum before returning the same applied snapshot | `joined_daemon_reports_over_mtls_and_survives_restart` |
| `abort_membership` | Operator authorized by the caller | Commits an abort receipt for the exact pending intent before Joint after the membership policy allows `Abort` | `abort_before_joint_is_replay_safe_and_survives_snapshot`, `abort_releases_a_stalled_membership_intent`, `aborted_receipt_and_endpoint_survive_new_leader_and_snapshot` |
| `apply_membership` | Operator authorized by the caller | Matches the durable intent and revision before appending each membership step | `control_membership_sigkill_preserves_atomic_trust` |
| `committed_trust_evidence` | Local process | Exact applied membership position in the retained history | `control_membership_resumes_and_preserves_exact_evidence` |
| `archive_trust_checkpoint` | Daemon that gathered checkpoint signatures | Verifies the signer set and signatures against exact retained evidence, then commits the archive through the Raft leader. A self-verifying archive needs Raft leadership in the effective configuration, not voter authority in every set | `archived_checkpoint_survives_replacement_of_the_only_old_voter` |
| `leader_barrier` | Control voter | Leader ReadIndex or a forwarded barrier, then the producing leader's committed API endpoint from applied trust | `committed_endpoint_update_supplies_the_leader_api_address` |
| `applied_trust` | Local process, including learners | Reads only the committed trust view this replica applied | `committed_endpoint_update_supplies_the_leader_api_address` |
| `applied_departure` | Local process, including departed replicas | Returns the committed position where this replica applied trust evidence that drops its own CA after earlier evidence named it; a joining replica gets none. Authorizes only deleting its own local CA key | `departed_voter_listener_drops_its_ca_after_applying_its_departure`, `joining_control_keeps_its_ca_before_applying_its_admission` |
| `transition` | Leader with control voter authority. Any Raft leader of a committed joint configuration can finish the pending change or re-target it. | Exact revision, target, progress of joining voters, a re-target naming only voters of the joint configuration, the leader's confirmation that every other target voter stores the joint entry before the final configuration, and Raft leadership in `membership`. A failure after the joint configuration commits returns `Interrupted` with its revision, or `InProgress` while a target voter lacks the joint entry | `joint_leader_in_only_one_set_cannot_serve_clients`, `rejects_lagging_promotion_and_serializes_leader_removal`, `interrupted_transition_resumes_on_the_old_leader`, `interrupted_transition_resumes_after_a_leader_change`, `interrupted_leader_removal_resumes_and_service_returns`, `disjoint_transition_resumes_after_an_interruption_at_each_step`, `disjoint_transition_resumes_after_a_leader_change`, `manual_retry_finishes_a_disjoint_transition_after_the_leader_stops_before_followers_learn_the_joint_commit`, `a_failed_joint_append_reports_a_committed_joint_configuration`, `a_joint_append_whose_reply_outlasts_the_deadline_reports_interrupted`, `final_configuration_waits_for_a_joining_voter_that_missed_the_joint_entry`, `final_configuration_waits_for_a_continuing_voter_that_missed_the_joint_entry`, `a_new_leader_confirms_every_joining_voter_before_the_final_configuration`, `an_operator_retargets_a_joint_configuration_without_a_stranded_voter`, `a_retarget_keeps_every_member_that_stored_the_joint_entry_able_to_follow`, `membership_transitions_stay_live_under_random_faults` |
| `unavailable_cause` | Local diagnostics | Describes the last observed failure. Does not authorize a read or lease | `unavailable_causes_are_named_and_shutdown_releases_its_own_lane_holds` |
| `mesh_project_slices` | Local mesh planner | Snapshot must match the requested applied index and node incarnation | `project_endpoint_read_checks_applied_single_voter_and_refuses_a_learner` |
| `host_project_networks` | Local host reconciliation | Reads committed networks and the optional exact work address from one snapshot | `project_endpoint_read_checks_applied_single_voter_and_refuses_a_learner` |
| `read_project_endpoints` | Single-voter leader | Checks the membership revision, caller and consumer before returning endpoints | `project_endpoint_read_checks_applied_single_voter_and_refuses_a_learner` |
| `ingress_limits` | Local admission | Reads the committed refresh limits in one snapshot | `sqlite_store_ingress_conforms` |
| `commit_maintenance_offer` | Raft leader with committed protected VM support | Commits an inert offer for exact active host incarnations under the current leadership and voter roster. Changes no grant | `committed_offer_survives_restart_and_snapshot_without_changing_grants` |
| `commit_maintenance_activation` | Raft leader holding a complete set of authenticated host acknowledgements | Commits once for the current offer and its voter roster, the exact acknowledgement set and active host incarnations, no committed loss that closed a named incarnation's authority, and no staged loss intent. Changes no grant | `activation_counts_only_exact_authenticated_acknowledgements`, `activation_apply_rejects_stale_authority_offer_hosts_and_unresolved_loss` |
| `applied_maintenance_offer`, `applied_maintenance_activations` | Local process | Reads the applied offer and every applied activation. Grants no authority | `activation_survives_replacement_restart_and_snapshot` |
| `applied_maintenance` | Local process | Reads the applied offer, the latest applied activation, the applied position and roster and whether every named host is still its active incarnation, in one transaction. Grants no authority; feeds the [planned shutdown gate](#planned-shutdown-gate) | `planned_shutdown_reads_applied_coverage_and_recollects_under_a_new_leader` |
| `ingress_fence_maintenance_issue` | Local diagnostics | Reports a refused fence release without granting authority | `committed_clock_releases_fenced_ingress_claims_only_after_each_grant` |
| `ephemeral_clock_available` | Local clock driver, including learners | Requires stable single-voter membership and a current applied revision on a replica, or the sole voter on a standalone store (see [command time](#command-time)) | `replicated_clock_ticks_stay_closed_until_term_evidence_exists`, `clock_proposals_are_local_to_standalone_until_term_provenance_exists` |
| `protected_vm_dispatch_available` | Local API placement classifier | Requires failover-enabled replication and a leader read barrier before reading the committed dispatch gate | `create_selects_cluster_placement_only_for_eligible_vms_after_activation`, `all_voters_must_upgrade_before_a_new_entry_can_be_emitted` |
| `propose` | Control voter, or an enrolled member acting for its own node as listed above. An internal clock tick only from a store without replication, as its sole voter | `proposal_route`, leader admission and deterministic apply check for forwarded commands; replicas refuse ordinary clock proposals before Raft and reject inherited bare ticks at apply | `learner_refuses_what_needs_a_voter_before_forwarding`, `forwarded_control_authority_needs_a_committed_voter`, `replicated_clock_ticks_stay_closed_until_term_evidence_exists` |
| `read` | Control voter | Shared `barrier` before the SQLite snapshot, then domain authorization | `learner_transport_admits_only_its_own_proposals`, `elect_forward_and_restart_three` |
| `changes` | Control voter | Shared `barrier` before each watch/change scan, then domain authorization | `learner_transport_admits_only_its_own_proposals`, `domain_conformance` |
| `barrier` (internal) | Control voter | `require_voter` and leader ReadIndex, with the boundary applied locally before reading | `learner_transport_admits_only_its_own_proposals`, `joint_leader_in_only_one_set_cannot_serve_clients` |

Local lifecycle, diagnostics and gate methods require an in-process store handle
and have no replication RPC. The standalone store uses its local Raft group
for domain operations and has no replicated membership API.

| Transport entry point | Who may call | What is checked and where | Regression test |
| --- | --- | --- | --- |
| `Vote` / `PreVote` | Raft voter the receiver lists or a voter vouched for | `request_policy`, bound candidate, the receiver itself a member with its own incarnation, whatever its role, durable history and gate admission in `dispatch` | `learner_transport_admits_only_its_own_proposals`, `stale_voter_cannot_elect_with_a_wiped_incarnation`, `durable_hold_defers_duplicate_vote`, `disjoint_transition_finishes_when_the_leader_stops_before_followers_learn_the_joint_commit`, `a_member_that_missed_the_joint_entry_votes_for_the_next_leader` |
| `Append` (including heartbeat) | Raft voter the receiver lists, a voter vouched for, or configured seed before enrollment or before its committed configuration reaches the verified admission | `request_policy`, authenticated leader vote, history or learner bootstrap, valid membership and gate admission in `dispatch` | `learner_transport_admits_only_its_own_proposals`, `idle_learner_receives_only_paced_heartbeats`, `authenticated_leader_is_gated_and_failed_preflight_cannot_change_vote`, `a_replaced_voter_that_returns_admits_the_new_leader_through_a_voter_it_lists`, `tls_learner_catches_up_through_its_pinned_admission` |
| `SnapshotBegin` | Raft voter the receiver lists, a voter vouched for, or configured seed before enrollment or before its committed configuration reaches the verified admission | `request_policy`, authenticated leader vote, history or learner bootstrap, limits and gate admission | `learner_transport_admits_only_its_own_proposals`, `durable_hold_defers_already_covered_snapshot_at_finish` |
| `SnapshotChunk` | Same peer as the snapshot begin, still admitted for Raft | `request_policy`, active per-session transfer, exact offset and size | `learner_transport_admits_only_its_own_proposals`, `lagging_member_restarts_cut_snapshot_stream` |
| `SnapshotFinish` | Same peer as the snapshot begin, still admitted for Raft | `request_policy`, snapshot validation, membership recheck, vote, committed position and gate before install | `learner_transport_admits_only_its_own_proposals`, `slow_snapshot_install_keeps_channel_live_and_rechecks_removed_peer` |
| `Voters` | Current member, or a voter vouched for | `request_policy`. The responder reports only the Raft voters of its committed configuration and that configuration's log ID, never an uncommitted proposal. The asker believes the answer only from a Raft voter it lists or already vouched for. | `only_a_listed_voter_vouches_and_only_for_voters`, `a_replaced_voter_that_returns_admits_the_new_leader_through_a_voter_it_lists`, `an_abandoned_promotion_never_vouches_for_its_voter`, `an_older_committed_roster_never_vouches_for_a_removed_voter` |
| `Progress` | Control voter | `request_policy` checks committed and effective voter authority. The receiver reports only its own applied position. | `learner_transport_admits_only_its_own_proposals`, `rejects_lagging_promotion_and_serializes_leader_removal` |
| `ActiveLeafPin` | Control voter | `request_policy` checks committed and effective voter authority. The receiver reports only the SPKI of the leaf its own transport serves. | `leaf_rotation_waits_for_offline_learner_to_apply_overlap` |
| `Barrier` | Control voter | `request_policy` and post-ReadIndex recheck for the sender. The leader checks its own voter authority before and after the barrier. | `learner_transport_admits_only_its_own_proposals`, `joint_leader_in_only_one_set_cannot_serve_clients` |
| `Propose` | Current member, with the authority in the mutation table | `request_policy`, committed and effective admission and leader authority at submission, then committed admission at apply. A clock tick has no rule and is always refused | `forwarded_control_authority_needs_a_committed_voter`, `replicated_clock_ticks_stay_closed_until_term_evidence_exists` |
| `Reply` | Authenticated peer with a pending correlation ID | `Session` verifies the envelope and correlates the reply. RPC completion rechecks responder membership. Reads and proposals require a control voter reply. | `frame_and_membership_identity_are_checked_before_dispatch`, `slow_snapshot_install_keeps_channel_live_and_rechecks_removed_peer` |
| `Keepalive` | Authenticated channel peer | `Envelope` checks identities and an empty body. `Session` consumes it without Raft dispatch or authority. | `frame_and_membership_identity_are_checked_before_dispatch` |

A Raft voter here is a voter of the receiver's effective configuration, the
latest in its log, or of its committed one, with the same incarnation. The
same test decides whether a node campaigns and sends heartbeats, which
matches Openraft's own campaign rule, and whose votes, appends and
snapshots a receiver admits. A node grants its vote as any member with
durable history. A channel is admitted for a member of either
configuration, or a voter vouched for. During a change, a joining voter whose
committed configuration still lists it as a learner campaigns in the joint
configuration it holds, and a voter removed by a final configuration that
has not committed can still lead and commit it
(`restarted_leader_removed_by_its_uncommitted_final_configuration_commits_it`,
`joint_leader_replicates_to_a_voter_whose_uncommitted_final_configuration_removes_the_leader`).
This is Raft eligibility only. Client reads, watches, writes and forwarding
for another member keep requiring voter authority in both configurations.

Append and snapshot senders derive the learner bootstrap flag from Openraft's
locally committed membership and effective membership for the RPC's leader
vote. Both views must name the exact incarnation as a nonvoter. This check
issues no ReadIndex or other consensus traffic. A stale view can withhold
bootstrap from a new learner until the membership arrives, or an isolated
former leader can still offer its old learner history in its old term. It
cannot use that view to offer voter history or certify a promotion. The
receiver still verifies the authenticated sender and Raft rejects older
terms than its durable vote. Enrollment must never reuse a wiped incarnation,
including when a former leader might still hold the old learner configuration.

### Membership transitions

`transition` moves the voters to one target set in two configurations: a
joint one with the current and target sets, then the target alone. Former
voters leave the membership with the final configuration; other learners
stay.

**The membership view is not client data.** `view` returns the epoch, the
committed and effective configurations (revision, voter sets, and each
learner's identity and advertised addresses) and the pending transition.
Every committed member holds all of this in its replica and uses it for
transport admission. `view` reads no domain state: no tenant data,
credential verifiers, CA material or node records. It therefore serves any
local in-process caller on a node whose incarnation is in its own replica's
committed membership, voter or learner, including during a joint
configuration in which no node has voter authority. An empty learner, a
previous incarnation and a member whose replica has recorded its removal
are refused with `Unavailable`. The view is this replica's, read without a
ReadIndex, so a lagging member reports an older configuration. `add_learner`
and `transition` still need voter authority, or Raft leadership of the
joint configuration to finish it, and check the revision on the leader.
Reads, watches and writes keep the voter authority the tables above require.

**A pending transition is visible and resumable.** `view().pending` and
`health().pending_transition` report the joint configuration's revision,
the target set, whether the joint configuration has committed and, on the
Raft leader, `lagging`: the other target voters it has not yet seen store the
joint entry. Other nodes cannot tell and report `None` there. A
`transition` call that fails after this node has seen the joint
configuration commit returns `Interrupted(revision)`, or `InProgress` while
a target voter lacks the joint entry, as described below. That includes a call
whose deadline passes while the joint append's reply waits for the local
apply, if the commit is visible here by then
(`a_joint_append_whose_reply_outlasts_the_deadline_reports_interrupted`). To resume, call `transition` again with that
revision and the same target. Only the Raft leader can append the final
configuration; on another node the call returns `Interrupted` or
`Unavailable`, so a caller tries the node that leads. The other results:

| Result | Meaning |
| --- | --- |
| `Unavailable` | The call could not confirm that the joint configuration committed. If the call's deadline passed after the joint entry was appended, the entry may be in the log, and it may commit afterwards. When this node has already seen it commit, the call returns `Interrupted` instead. Read the view. If nothing is pending, repeat the call with the original revision. If the joint configuration is pending, resume from `view().pending` once `joint_committed` is true. |
| `InProgress` | The expected configuration has not committed, a later configuration, the final one, awaits commit, or a target voter has not stored the joint entry. Read the view again: the leader's `pending.lagging` names such voters. |
| `StaleRevision` | The membership has moved past the revision. If the view's committed voter set is the target and nothing is pending, the change is finished. |

A final configuration that is appended but not committed can be discarded
by a newly elected leader, for example when the old leader stops before
the target voters store it. The change is then pending at the joint
revision again. An old leader outside the target keeps leading until its
final configuration commits, because the committed joint configuration
still lists it as a voter.

**A joint configuration can elect a leader without the old one.** The old
leader can commit the joint configuration and stop before any follower
learns of the commit. Every follower then holds the joint configuration as
its effective one and the previous one as its committed one, where the
joining voters are learners. They campaign in the effective one, and every
member grants votes by term and log alone, so a majority of both sets
elects a leader of the joint configuration, which commits it and finishes
the change. The tests cover this with the leader worker on
(`disjoint_transition_finishes_when_the_leader_stops_before_followers_learn_the_joint_commit`)
and off, with a caller finishing the change
(`manual_retry_finishes_a_disjoint_transition_after_the_leader_stops_before_followers_learn_the_joint_commit`).

**The Raft leader finishes a pending change on its own.** A leader looks
for a committed joint configuration every second and appends its final
configuration on the second poll that sees the same one, which leaves the
first to a `transition` caller, once every target voter stores the joint
entry, as described next. A failed attempt doubles the wait, up to 16
seconds, and each attempt is bounded by the 5-second call deadline. It holds
the same membership guard as `transition`, so it never races a call on its
own node, and the membership precondition lets only one final
configuration follow a joint one. Nothing else is needed after a
`transition` call aborts, the caller crashes or the leader changes.

**A target need not overlap the current voters.** Joint consensus needs a
majority of both sets for every decision during the change, so overlap is
not needed for safety, and the store finishes a disjoint change like any
other: every member reports it, the error carries its revision, and the
leader completes it. The tests resume a disjoint change after an
interruption before the joint configuration is appended, after it commits,
and after the final configuration is appended, and after a leader change.
Overlap matters for client service only, as described next. To keep serving
clients throughout, replace voters in overlapping steps that keep the
leader in both sets.

**The final configuration waits for every target voter.** A member admits
Raft traffic only from voters it lists, its own or vouched for (see
[Raft participation and trust](#raft-participation-and-trust)). A target
voter that lacks the joint entry still holds the previous configuration,
where the target's new voters are learners. Were the final configuration to
commit without it, the old voters could leave and take with them every
voter it lists, and then it could neither follow a leader of the target set
nor learn of one, while that leader could need its vote: with one more
target voter down, no leader could be elected at all
(`without_the_confirmation_a_continuing_voter_can_deadlock_the_target`).
So before it appends the final configuration, `transition` and the leader
worker check that the leader has seen every other target voter, joining or
staying, store the joint entry. Every voter of a committed configuration
then lists every other one. The progress is the matched log index of the
leader's own replication: a follower acknowledges an append only after the
entries are flushed to its log, and a leader starts every term with no
match, so a new leader confirms each target voter itself. The entry has
committed, so no later leader truncates it, and the confirmation stays
true. A `transition` call waits up to its 5-second deadline for this; the
leader worker checks on each attempt and backs off as above. While a voter
lags, the change stays pending, `pending.lagging` names it on the leader
and the call returns `InProgress`
(`final_configuration_waits_for_a_joining_voter_that_missed_the_joint_entry`,
`final_configuration_waits_for_a_continuing_voter_that_missed_the_joint_entry`,
`a_new_leader_confirms_every_joining_voter_before_the_final_configuration`).
A target voter that is offline when the joint configuration commits,
including an old leader that stops then, therefore holds the change in the
joint configuration until it returns or the change is re-targeted
(`interrupted_transition_resumes_after_a_leader_change`). A lagging voter
that is online catches up from any leader it lists, or through a voter it
lists that vouches for the leader.

**When a target voter never arrives, re-target the change.** Call
`transition` on the leader with the joint revision and a target without
that voter. The leader replaces the joint configuration with one from the
same old set to the new target. Both keep the old set, so their majorities
meet, and the new joint configuration commits with a majority of the old
set and of the new target. Its final configuration waits under the same
rule, for every voter of the new target. The new target may name only
voters of the joint configuration, of either set; any other node returns
`InvalidConfiguration`. A member that stored the joint entry and then
missed the re-target lists only those voters, so it still admits every
voter that can lead afterwards and follows to its place; with an outsider
in the target, it would refuse that leader and keep reporting itself a
voter (`a_retarget_keeps_every_member_that_stored_the_joint_entry_able_to_follow`).
Promote another learner after the change instead. A target voter that was
left out stays a learner, as it was before the change, and catches up once
it returns (`an_operator_retargets_a_joint_configuration_without_a_stranded_voter`).
Overlapping steps that keep a leader in both sets avoid the wait.

### Raft participation and trust

This store keeps Raft participation apart from client authority. It
replaces an earlier, stricter rule under which a member granted votes and
admitted Raft traffic only by its own view of who was a voter. A member
that missed a configuration entry has an older view, so it refused exactly
the peers Raft needed it to cooperate with: a joining voter that missed the
joint entry would not vote for any candidate, and a member that missed the
entries adding the current voters refused their leader. Four successive
reviews found a new way for a joint transition to lose liveness that way.
Raft itself never asks a voter's opinion of roles: safety rests on the
candidate counting votes against its own configuration and on the term and
log checks (Ongaro, *Consensus: Bridging Theory and Practice*, section
4.2.1, and Openraft's vote handling, which has no voter check).

Holding to the store's trust model, the rule does not go as far as Raft's
crash-fault model. Raft trusts any server to lead; this store does not
trust a learner, whose replica holds every credential verifier, to forward
commands for others (see [forwarded authority](#forwarded-authority)), so
it cannot let a learner claim leadership either: a member that accepted a
learner's appends would accept any entry it chose to write, including a
configuration that made it a voter. The sender check therefore stays, and
what changed is where a stale member's knowledge of senders comes from.

**Safety.** Raft's guarantees are unchanged: a candidate counts votes
against its own configuration, a majority of every voter set while a change
is joint; a member grants at most one vote per term, to a candidate whose
log is at least as up to date; a member takes a leader's entries by term
and log matching; one change is pending at a time and its final
configuration follows only its committed joint configuration.

- A member, voter or learner, with durable history grants votes and takes
  the log whatever role its own configuration gives it.
- It admits votes, appends and snapshots only from a sender that is, with
  its exact incarnation, a Raft voter of its committed or effective
  configuration, or that such a voter vouched for while that configuration
  is unchanged and older than the voucher's committed one. An empty
  learner admits only its explicit seeds. A learner whose transport pinned
  them from a verified admission checkpoint keeps admitting them, and dials
  them as its leader, until its committed configuration reaches that
  checkpoint.
- A learner cannot campaign, lead or vouch, so it cannot write the log.
  Like any authenticated member it can open a channel, ask a voter for the
  voter list that every member holds, forward its own node's commands and
  grant its vote.
- Client authority, which is reads, watches, writes, barriers, forwarding
  for another member, `add_learner` and `transition` from one voter set,
  needs a voter of every set of both the committed and effective
  configurations in the member's own log, as before. Vouching never grants
  it, and learners serve no client API.

**Liveness.** Whenever a majority of the old set and a majority of the
target set are online and mutually connected, a leader is elected and the
pending transition can be completed or re-targeted through the public API.
Four rules carry this: a member votes by term and log, not by its own role
(`a_member_that_missed_the_joint_entry_votes_for_the_next_leader`); a member
whose configuration is behind learns the current voters from the voters it
lists (`a_replaced_voter_that_returns_admits_the_new_leader_through_a_voter_it_lists`,
`without_vouching_a_replaced_voter_that_returns_can_block_every_leader`);
the final configuration waits for every target voter; and a re-target names
only voters of the joint configuration.

**Vouching.** When a member refuses a peer of its installation that its
configurations do not list, it asks each Raft voter it lists, and each it
already learned of, for the voters of their committed configuration,
with a one-second bound and at least 250 ms between rounds. It believes an
answer only from a responder it admits as a Raft voter, keeps the answer
from the responder with the latest committed configuration, and drops what
it learned once its own effective configuration changes: the leader it now
admits sends that configuration first. A voter it lists could already lead
it and write any entry, so believing that voter's list widens nothing such
a voter could not do. Vouched voters are admitted for Raft traffic and
channels only (`only_a_listed_voter_vouches_and_only_for_voters`).

An answer counts only while it is newer than the asker's own committed
configuration. An asker that has committed the same or a later
configuration is not behind the responder, and an older roster can name a
voter that the newer one removed. Such an answer is dropped when it
arrives, and a list learned while the asker was behind stops counting once
the asker's committed configuration catches up, even if its effective
configuration stays the same, as when a final configuration it already
stored commits (`an_older_committed_roster_never_vouches_for_a_removed_voter`).

Only committed authority crosses members. A responder never reports its
effective configuration while that is an uncommitted proposal: a later
leader can abandon the proposal, the responder then falls back to an
earlier configuration, and the asker, which never stored the proposal,
keeps the same basis. An answer learned from the proposal would outlast it,
because the corrected answer carries an earlier revision and counts as
older. Committed configurations are never truncated and lie on one chain
for every member, so a later committed revision is always the newer answer
(`an_abandoned_promotion_never_vouches_for_its_voter`). Liveness keeps its
footing: a voter that stored the joint entry lists every voter of it, and
each member admits the senders of its own effective configuration, so the
joint configuration can still elect and commit without vouching for it.

**Limits.** Completing a transition needs every target voter online; while
one is not, re-target to those that are. A member that is not a voter of
the current configuration, and missed the entries since every voter it
lists left, cannot verify the current voters. It keeps reporting its old
configuration in `view`, and the other members refuse its campaigns. Bring
back a voter it lists, or remove it and enrol a new incarnation. A removed
voter that missed its removal behaves the same way and holds no client
authority. A voter of the current configuration is never in this state:
the final configuration waited for it.

**Randomized check.**
`replication::tests::liveness::membership_transitions_stay_live_under_random_faults`
runs transitions of six shapes (add, remove, replace one, disjoint replace,
grow and shrink) on the in-memory network with paused time. It places
members that miss the joint entry or the notice of its commit, leader loss
before, during and after the call, loss of a target follower, a member down
for the whole change, stops, restarts, partitions and dropped, delayed,
duplicated and reordered frames, then heals to a bare or larger majority of
each set and checks, through the public API: a leader emerges, the
transition completes or is re-targeted, every online member's own committed
configuration matches the cluster's, no node served a client without voter
authority in the latest committed configuration, and every acknowledged
write is committed on every final voter. Each run starts from a
time-derived seed and runs at least six seeds and for 40 seconds;
`CANAVERAL_LIVENESS_SEED` and `CANAVERAL_LIVENESS_SEEDS` choose the seeds,
and a failure prints the seed to rerun.

**How long client service is refused.** During the joint configuration,
only a voter of both sets has voter authority, and only a leader with voter
authority serves client reads, watches and writes; followers forward to it.

- The leader is in both sets: clients are served throughout. Only nodes
  joining or leaving refuse them, with `voter_required`.
- The leader is in one set only, which includes every change that removes
  the leader and every disjoint change: every node refuses clients from the
  commit of the joint configuration until the commit of the final one. When
  the call is not interrupted, that is one replication round. When it is,
  the leader finishes the change within two seconds of the joint
  configuration committing, plus a replication round, if the target set can
  commit; while it cannot, until it can, with attempts at most 16 seconds
  apart. A leader change adds an election, 500–849 ms without contact.
  When the final configuration removes the leader, the target set elects a
  new one, again 500–849 ms, before clients are served.

### Command time

Time is not the caller's to set. The domain keeps a committed clock that
only internal `AdvanceClock` ticks move, and apply judges every command at
that clock, whatever time the command names (only `Initialise` of an empty
store sets the starting time). Expiry of sessions, setups, join tokens and
receipts, replay windows, pruning and ephemeral deadlines all follow it.
Apply reads no wall clock, so every replica replays the same log to the same
state. A store therefore needs no bound on command time.

- A store without replication drives the clock exactly as main does: as
  its sole voter, `ephemeral_clock_available` is true, and the daemon's
  driver proposes one tick per elapsed second (at most five at once) from
  the committed time it read.
- A replicated store accepts a tick only as a leader command under a stable
  single voter. Intent and confirmation must belong to the same term and
  membership revision. The driver resets its elapsed-time baseline when
  authority changes. Forwarded or bare ticks cannot advance replicated time.
- A tick carries the committed time it expects and does nothing unless the
  clock is still there, so a duplicate cannot move time twice and time
  never runs back.

Joint and multi-voter configurations keep committed time frozen. New work
that needs elapsed time remains unavailable until stable single-voter
authority returns. Reads and receipt replays retain their usual checks.

### Consensus gate

The gate runs its admission hooks synchronously.

- `requires_durable_admission(&self) -> bool` defaults to true. A gate
  that returns false must have no durable policy, writes, or observations.
  The built-in allow-all gate returns false. The store skips the SQLite
  admission transaction and persistence hooks for that gate.
- `check(&self, GateRequest<'_>) -> GateDecision` screens campaigns,
  local writes, and authenticated inbound requests. Local proposals and
  campaigns use this screen before Raft assigns an index or term. Inbound
  append screens receive only the suffix that would be written, using
  the same SQLite splice calculation as durable admission. A batch that
  only probes or repeats an existing prefix passes an empty entries slice.
  An already applied membership entry can be repeated without triggering
  the renewal fence or a membership policy. A mismatch in retained applied
  entry identity or contents returns a Raft conflict before any write.
  Compaction leaves an exact boundary log ID. When a batch ends before
  that anchor, the reply includes it as a conflict hint. The sender
  compares it with its own log and uses it to direct another probe.
  Only a successful Raft reply can advance the match.
- `authorize(&self, &DurableChange<'_>, &mut GateState<'_>) -> io::Result<GateDecision>`
  checks the exact vote, append suffix, truncation, purge, snapshot or
  append acknowledgement. A vote includes the candidate's last position
  when known. An append supplies assigned entry positions and the durable
  predecessor. Before inbound dispatch or local command submission, the adapter evaluates this policy
  under the SQLite writer in a rollback transaction. This also covers
  duplicate votes, already-covered snapshots and matching-prefix replies.
  At persistence it re-evaluates the policy in the write transaction. Local
  command admission is conditional on the same leader term and exact log
  predecessor at append time. A refused batch returns retryable store
  unavailability. No command in the batch reaches the engine.
- `persisted(&self, &DurableChange<'_>)` runs once after each guarded commit
  and before the writer is released. Rollback checks and repeats without
  a commit emit no observation. A process crash can skip an observation
  after commit, so recovery reads the durable ledger.

Put durable holds in `GateState` during an admitted change or through
`SqliteStore::update_gate_state`. The latter shares the admission guard.
Inbound admission holds that guard through the Raft reply and commit checks
even if the session times out. Local command admission holds it through
the durable append or engine rejection.

For a fixed change and explicit holds, advancing the applied index, purging
an admitted prefix, or persisting an autonomous vote or leader blank entry
must preserve an earlier `Allow`. Applied progress may release a hold.
It may never create or extend one. Autonomous votes, blank entries and
purges must leave the set of permitted changes unchanged. Use the campaign
screen to defer an election. Derive durable eligibility from the supplied
change and the transactional ledger. Wall time, callback counts, metrics
and transient process state cannot affect that decision. Keep authoritative
effects inside the transaction. `persisted` is an observation hook.

A persistence-time refusal aborts the transaction and stops local Raft.
`SqliteStore::gate_faulted()` distinguishes this result from an I/O failure.
It is a process-local diagnostic. Resolve the cause before restarting. The
durable ledger and acknowledged prefix survive the restart.

Keep loss proposal generation disabled until the daemon supplies the
record-only domain command, exact inventory checks and validated clock and
supervisor bounds. The store exposes the pinned configuration at each
eligible intent and confirmation and retires pins atomically with committed
apply. See [Assigned loss positions and historical pins](#assigned-loss-positions-and-historical-pins).

A routine inbound refusal produces a retryable deferral before Raft sees the
request. A stale authenticated candidate receives a denial with the higher
durable vote and no log position. Other vote deferrals supply no grant.
A suffix deferral supplies no match or conflict. Each call sends at most
one suffix. The peer's cooldown survives calls and grows through 20, 40,
80 and 160 ms. An append reply without a deferral clears the cooldown. Empty
matching-prefix heartbeats run independently and still need authorization for
the position they acknowledge. Snapshot transfers check admission before
upload and again after validating the received image. A deferred finish
discards the staged file. The sender waits 160 ms before asking Raft to retry.

### Replicated control operations

Supply `ReplicationOptions::bootstrap_ca` and `bootstrap_control_endpoints`
when creating the first managed voter. Control service endpoints are separate
from the replication addresses in `Peer`. Keep the same bootstrap inputs
when resuming a creation interrupted before the first membership commit.
An installation without a bootstrap CA can use the plain membership API.

Authorize the operator at the daemon before calling
`prepare_membership(MembershipIntent { operation_id, expected_revision, change })`.
This commits one outstanding intent and returns its log position. Call
`apply_membership(operation_id, expected_revision)` to stage a learner,
remove a learner, or transition the voter set. For an interrupted voter
transition, find the intent and committed joint revision in `view().pending_intent`
and retry with that revision. Only the exact intent
can finish that joint configuration. The final applied membership, public
CA removal, control endpoints, receipt and applied position commit together
at full durability. Use the same operation ID on retries. The store retains
the latest 128 completed membership receipts. Before Joint, call
`abort_membership(operation_id, intent_position)` to clear the pending intent
and record an aborted receipt. The membership policy screens the abort as
`MembershipStep::Abort`. Retrying the same abort returns that receipt, and
`apply_membership` for that operation returns it too, with `aborted` set.
After Joint, resume the intent using the joint revision when the target voters
can catch up. The joint step authorizes finalization, so the policy does not
screen the final step and cannot strand a cluster in joint consensus.
Retargeting a managed joint configuration is deferred.

A transition names the disposition of every departing voter:
`DepartingVoter::Remove`, or `RetainLearner { keep_ca }`. A retained learner
can keep its CA or remain in the roster without control authority. Promotion
checks the learner's applied position against the same tail used for
admission. Retained voters and an old-set majority must have applied the
learner's admission before promotion. An unavailable departing voter can be
skipped when the informed old majority is already present. Before removing
voters, resolve any retained learners by promoting or removing them. The
store reports `StaleLearner` rather than rotating away their known leaders.
A single transition cannot both promote new voters and retain a departing
voter as a trusted learner.

Provision the same versioned `MembershipDomainEffect` on each daemon through
`ReplicationOptions::membership_domain_effect`. The apply transaction invokes
it when control authority leaves the bundle. It receives the exact peer
identity, log position and transactional domain rows. Implement it as a
deterministic projection with no network, clock or authorization checks.
Snapshot install restores its resulting rows. Each control proposal records
the provisioned version, and a replica whose version differs fails to apply
it rather than diverge.

Its `eligible_learner` predicate receives the exact node row, peer, CA and
proposed leaf SPKI, and must decide deterministically from those inputs. The
store checks it before submitting the intent and again while applying it.
Promotions check the newly added voters. A refused intent applies nothing and
`prepare_membership` returns `PolicyRefused`. On a replicated store, ordinary
commands execute in a savepoint. They cannot invalidate the eligibility of a
pending admission or remove the role or CA of a voter or trusted learner.
Every Raft member keeps its domain incarnation and cannot be marked removed
while it remains in the configuration. This includes learners whose control
role and CA have already been revoked. These membership conflicts return
`control_membership_required`. A write that invalidates a pending candidate
returns `forbidden`. A refused command rolls back its domain writes, receipts
and change records together.

`AddLearner` and `UpdateEndpoints` carry an optional leaf SPKI pin, and
`ReplicationOptions::bootstrap_leaf_spki` pins the first voter. Pins are
part of the committed trust configuration and the checkpoint bytes. A pin
must be a valid DER SubjectPublicKeyInfo, unique across members, and once
any member is pinned every new learner needs one. Reissued CA keys are
refused. `MembershipChange::UpdateEndpoints` commits replication, enrolment
and HTTP API addresses separately from Openraft’s immutable member data.
The checkpoint binds all three address types. When no API address is set,
its map is omitted to preserve the earlier canonical encoding. An
endpoint intent that changes the leaf SPKI first admits the prospective key
alongside the current key. Applying that update makes the new pin primary
only after every trusted replica reports application of the overlap intent,
so a lagging member can still authenticate the old certificate to catch up.
The previous pin stays as an alternate until `RetireLeafPin` names the
activating revision and the target's transport reports the new key through
`ActiveLeafPin`. Otherwise the store reports `LeafKeyInactive`.
Provision each first leaf pin at bootstrap or learner admission. An existing
unpinned member cannot gain its first pin through an endpoint update.

`applied_trust()` publishes the committed issuers, pending learner, leaf pins,
alternate pins and endpoints on a watch channel. The store reconciles it on
reopen, membership apply and snapshot install, and passes it to
`Transport::apply_trust`. On membership apply, SQLite commits before the
store updates the transport and publishes the watch value. A snapshot
can therefore show a departure while the watch still names the voter.
To check the issuers for a particular membership change, wait for the
watch to reach its revision and check the revision and issuers together.

The TLS transport in this crate reports its active leaf SPKI. It still
authenticates peers by trust chain and identity. Binding each peer to
its own issuer and pin belongs with the enrolment change that
provisions pins on the daemon. `leader_barrier()` returns the quorum
boundary, producing leader and optional committed HTTP API address. A local
leader can repair its endpoint while its address is absent. A forwarding
daemon needs a remote leader's address and handles its absence separately
from failure to establish a quorum.

A learner whose TLS transport was configured with
`TlsTransport::pin_seed_issuers` treats the verified admission checkpoint's
revision as a floor. Catch-up replays configurations older than that
checkpoint, whose issuers can omit the voters that now lead the learner.
Applied trust below the floor is not installed, because the newer
checkpoint already reflects every change it records. Applied trust at the
floor's index from a different entry is refused as another history. The
first applied trust at or past the floor replaces the seed issuers for
good, including any withdrawal or revocation it records. On every start
with saved admission, the daemon pins the checkpoint again. It reconciles
stored trust before starting replication, so a restart behind the floor
keeps the seed and a restart at or past it drops the seed at once.
`Transport::seed_revision` reports the floor to the lane for seed admission.
Transports without one report none.

Managed control CAs use ECDSA P-256 for checkpoint signatures. The final
joint step reports `CheckpointRequired(position)` until the cluster holds a
verified archive for every retained predecessor edge through the joint
checkpoint, and `view().checkpoint_blocker` names the first such edge. The
daemon obtains signatures from the checkpoint's required signer set and calls
`archive_trust_checkpoint(TrustCheckpointArchive { position, signatures })`.
The store verifies the signer identities and bytes against exact evidence,
then replicates the archive before finalization. `committed_trust_evidence`
returns the archived signatures with the evidence, including after snapshot
restore, so members never need a removed voter to verify the control set.
Resume the final step at the joint revision after archiving each blocker.


Set `ReplicationOptions::membership_policy` to screen bootstrap, intent
preparation, and each individual local configuration proposal. The default
allows. The store also runs assigned-index gate admission before Raft accepts
each membership payload. A detached admission guard survives caller timeout
until durable append or engine rejection. Separate operation serialization
lets inbound traffic proceed during the wait for commitment.

`committed_trust_evidence(position)` returns evidence for an exact, locally
applied membership position. It includes the predecessor and resulting
configurations with voter sets, authenticated member identities and leaf
pins, the resulting public CA bundle, the control endpoints and, for a joint
step, the departing-voter dispositions. `checkpoint_bytes` is the canonical
signing encoding; a golden test fixes it. Use the predecessor
revision to link to an already trusted configuration. A verifier must check
distinct signers from the pinned authorities and each constituent majority
whenever the trusted step requires a joint quorum. The store does not sign
or distribute attestations. It retains the latest 16 membership evidence
records across compaction and snapshot install. Missing or conflicting
positions return `EvidenceUnavailable`.

`view().progress` and `health().peer_progress` expose diagnostic matched and
applied positions, last authenticated contact age and promotion blockers.
Remote applied positions come from authenticated responses. Unobserved values
remain unknown. Promotion always queries the learner again.

### Enrolment contract

- Issue one key per node and incarnation. Never reissue an old incarnation.
- Assign a new incarnation on every wipe and enroll it as a learner.
- Issue short-lived, directly signed leaf certificates with both required
  identities. Membership and trust-bundle removal replace a revocation list.
- Keep each control node's CA private key on that node. Replicate the public
  CA certificates as a trust bundle.
- Remove a departed control node's CA in the same membership commit.
  Enrolment must install the committed bundle on each transport. The
  transport exposes replacement independently of certificate issuance.

The lane uses a 100 ms heartbeat and checks for election after 500–849 ms
without contact. Dial attempts have a 750 ms timeout and reconnect backoff
of 60–960 ms plus up to 79 ms of seeded jitter. The normal call deadline is
5 seconds, further limited by Openraft for vote and append calls. A partial frame
has a 15-second deadline. Idle sessions send a keepalive every five seconds.
Snapshots have a 180-second deadline.

`raft::config` sets Openraft's timings explicitly, because the lane drives
heartbeats and elections and Openraft's defaults assume a local network:

| Setting | Value | Role on this lane |
| --- | --- | --- |
| `heartbeat_interval` | 200 ms | Deadline of each heartbeat and append call. A reply after it counts as a lost call, also for renewal signing. Openraft's 50 ms default is below the round trip of a routed network, which left every heartbeat unanswered. |
| `election_timeout_min` | 300 ms | Deadline of vote, pre-vote and transfer calls. |
| `election_timeout_max` | 400 ms | Leader lease: how long ReadIndex waits for a quorum to acknowledge a heartbeat sent after the read began, how long a leader accepts proposals after its last quorum acknowledgement, and how long a follower refuses votes after it last heard its leader. |

The lease leaves a read one lost heartbeat and the next lane heartbeat
within its wait, stays below the 500 ms election wait so that a campaign is
never refused by a lease that outlived its leader, and bounds how soon an
isolated leader refuses reads and renewals. The calls tolerate round trips
of up to about 200 ms; a longer one needs these values raised together.

### Leader-proven internal commands

Enable durable admission and implement `ConsensusGate::requires_leader_proof`
with the same classification on every replica. Classified commands are
refused through ordinary local proposals and follower forwarding. Submit an
internal command only through `propose_leader_command`. Sample the expected
local identity, term and membership revision through `leader_command_authority`.
A queue driver must reset its monotonic baseline when this authority changes.
The sample alone conveys no quorum authority.

The adapter commits and applies an inert intent before submitting a
confirmation. OpenRaft compares the expected leader and exact durable log
tail at each append. The durable gate can inspect both phases. Every replica
matches confirmation to the exact pending intent, command bytes by decoded
equality, originating leader and term, and applied roster. Applying an intent
inherited from a deposed leader has no domain effect. A valid same-term
confirmation can itself be inherited. It witnesses that its originating leader
already observed the intent committed and applied. It gives the successor
no signing authority for the old term. The store admits up to eight local
leader commands, including the one running. Waiting calls take turns and
leave the queue if their caller is dropped. A full queue returns
`Unavailable`. Once running, the writer keeps the operation guard through
both phases even if its caller is dropped. A live caller awaits the
writer's completion, and each phase has its own commit response deadline.
A dropped call or timed-out commit may leave an intent or a committed result,
so retry with the consumer's original operation identity. The returning leader
rechecks its committed vote, term and effective revision after the confirmation
applies. A committed roster change or a new-term entry discards an outstanding intent. One bounded
pending intent survives compaction and snapshot transfer.

`ConsensusGate::apply_leader_command` runs on every replica applying a valid
confirmation. Its local gate writes share the FULL SQLite transaction with
the domain outcome and applied index. An error rolls back apply and stops
local Raft. The hook sees the domain outcome,
including a rejection or an exact replay, and the precise confirmation position.
Gate data is replica-local. Snapshot install does not replay this hook.
The renewal path persists its cutoff and verifies signing authority separately.

A confirmation rejected for a proof mismatch leaves the staged intent in
place for an exact retry in the same term and configuration. It returns
the generic domain `InvalidRequest` rejection. This receipt alone conveys
no signing authority.

Register clock ticks through `ConsensusGate::requires_single_voter`. This
class requires proof and one stable effective and committed voter
configuration. Submit with the permit's exact membership revision in
`LeaderCommandAuthority`. Both entries compare the engine tail associated
with that view against the durable tail and use it as an append
precondition. A new membership entry invalidates the permit.

Forwarded commands follow the rules in
[Forwarded authority](#forwarded-authority). A durable gate can narrow a
voter's relay for another node with `allow_node_relay`. A session
verifier is replicated state, so it cannot establish that the sending
voter received a request from the client. A stronger scheme would need
leader-side proof of client possession that a replica cannot manufacture,
bound to the actual request. That belongs to the authentication layer.

### Assigned loss positions and historical pins

A durable gate can classify an internal command with `loss_subject`. For
each stamped intent and confirmation, `authorize_loss_append` receives
the exact entry and predecessor identities with the locally pinned
configuration, including learners. It runs in preflight and again in
the SQLite append transaction. Admission refuses a stale revision,
a changed roster, missing predecessor identity, pending membership, and
targets present in the Raft roster. Keep the same classification on every
replica, including when proposal generation is disabled. Before proposing
loss, pin the same stable revision on every replica, including learners.
An unpinned replica defers every loss entry.

Use `propose_leader_command` with local authority and a non-nil operation ID.
It establishes a locally applied current-term ReadIndex in the pinned roster.
Loss holds the operation
guards shared with renewal and membership through both phases. Each phase
uses the next index after the exact applied predecessor. The confirmation's
predecessor must be its applied intent. A verified snapshot boundary retains
the exact digest if the predecessor itself has been compacted. An origin-local durable authorization
binds both entry identities and advances the sampled clock watermark before
Raft dispatch. The append transaction checks those identities, clock origin
and cutoff revision again. A refusal before dispatch leaves the suffix
untouched. If the check changes after Raft accepts the append and before
SQLite flushes it, Openraft 0.10.2 treats the storage refusal as fatal. Restart
the replica and obtain a fresh barrier and full local wait.

For each classified loss, the originating store walks the lease keys in
the applied predecessor in the same writer transaction as the timed check.
It checks both directions of the admission and permit index. A list supplied
by the proposer cannot omit an execution. Supply `loss_timing` for every
admission on the target incarnation, including retired rows. The default
refuses. Ordinary placements without an admission do not require a bound.
Supply `authorize_timed_loss` for any additional policy checks. Both checks
run at preflight and durable append for both intent and confirmation.

Each execution must pass its own wait from the later of leader installation
and its last locally applied grant. The store rounds up once after applying
the host and controller clock rates, stop bound, clock loss, initiation delay
and controller error in the [loss contract](../models/lease/refinement.md).
Missing limits and arithmetic overflow refuse the proposal. The daemon
reads each bound from the committed timing profile during both timed
checks. It applies the 105-second policy floor to each conservative
wait. Production measurements are still pending.

The SQLite writer keeps local samples for grants applied since installation
in a temporary table. Each sample commits or rolls back with its grant.
Retirement clears signing evidence and retains the sample for the stop tail.
An unrelated renewal changes the replica-wide revision without moving the
target's deadline. A new leader, restart or snapshot installation requires
a fresh barrier and full wait, which covers all grants before that barrier.
This lets the receiver discard earlier samples without copying clock values
between machines. Snapshot installation checks each active protected grant
against its restored admission, last renewal and permit binding. A writer
that restarts below the durable grant reading in the same clock origin must
catch up before it can establish the new barrier. If the next grant applies
without a clock reading, the optional local `pending_watermark` field keeps
the previous reading across restart. It cannot authorize signing or supply
the missing cutoff. Recovery must sample and persist a new cutoff. An older
binary ignores the field, so a node rolled back below this version loses the
watermark. Once loss is enabled in production, such a rollback must either
restart every loss wait or be refused.

Use a suspend-counting clock that reports uncertainty and changes origin whenever
elapsed continuity is lost. Each replica persists its own cutoff and revision
with newly applied renewal authority. Startup, a failed quorum barrier or
observed clock uncertainty invalidates the local loss anchor. A cutoff read
or signing check can be the only observer of a missing or regressing
sample between loss proposals. It invalidates the old wait while keeping
the durable grant floor. The store orders samples from the same database
and records each break in continuity before returning to the caller.
Signing requires the same uninterrupted interval before ReadIndex, during
SQLite validation and at the final Raft check. A failed clock-progress
check also invalidates the interval. Cancelling the caller cannot hide a
break already observed by the store. The short synchronous signer holds
the clock lock through invocation and must never reenter the store.

The next fresh loss proposal needs a new barrier and a full wait after
a discontinuity. The clock must remain continuous across that barrier.

`prepare_loss_wait(authority)` lets the leader install that wait before it
has a loss to propose, so the first proposal does not start the wait
itself. It runs the installation step of a loss admission without a command:
the same authority check, the membership lock taken without waiting, a fresh
own-term ReadIndex in the pinned roster applied locally, and one store RPC
budget. It records the installation sample and keeps sampling grants applied
after it. A repeat under the same authority with an unbroken clock keeps the
original installation time. This check uses the local clock and durable
anchor without taking the membership lock or repeating ReadIndex. A new
term or membership revision, restart, snapshot installation or clock break
still starts a full wait, and a failed barrier or refused clock drops the
anchor. Contention on the membership lock during installation returns
`Unavailable` and leaves the anchor untouched. The call appends nothing and admits nothing. Each loss still
passes the full timed admission, the inventory and maintenance checks and the
gate. It cannot shorten a wait, so the earliest fresh loss stays the later of
installation and the last applied grant plus the conservative wait.

#### Maintenance hold

Each committed maintenance activation holds fresh loss of every incarnation
of each node it names. The hold runs for the offer's full duration plus the
stop and clock allowances, from the later of the leader's installation and
the activation's local apply. Grants, a successor offer and other cut-offs
never shorten it. Supply `maintenance_loss_timing` with limits qualified over
the whole offered interval. The default refuses without expiry, as does an
interval the limits do not cover or a zero stop bound. Canaveral ships no
qualified value, so no production loss can follow an activation yet.

The writer samples an activation applied after installation in the same
temporary table set as grant samples. Without a sample from the installed
interval it drops the anchor, so the next proposal installs again. A new
leader, restart, snapshot installation or clock break also waits the whole
hold from its new installation. Loss appends only after the exact applied
predecessor, so every activation earlier in the log has applied and counts.
A staged loss intent refuses a later activation. A committed conflict frees
the slot for one; a valid earlier activation is never revoked. Recovery
still holds every retained offer, activated or not.
The store keeps the last good reading through missing or lower readings
from the same origin, so catching up earns no elapsed time.
A valid read advances the clock watermark without moving
the installation time. These observations stay in memory because startup
discards the loss anchor. Snapshot install charges a new cutoff from the
receiver's clock.
Supply deterministic
`validate_loss_target` for the
transactional host-only, placement and authority checks at append and apply.
The store applies the classified domain command through the usual transaction.

Openraft counts matches from distinct voters in the active replication
session. The transport binds a successful response to the authenticated
request's exact prefix. Deferral credits none of the refused suffix, and
independent empty probes can deliver the matching prefix's commit position.
A retry must pass the same admission and durable append. The store saves
Openraft's committed frontier before applying a loss confirmation.
`loss_commit_evidence` reports local leader attribution for an exact retained
confirmation, including a successor's committing term. An inherited
confirmation applies without rerunning the origin timer. If the committed
frontier contradicts the durable fixed roster recorded at admission, the
store stops Raft with a corrupt-storage error. Raft already committed the
entry, and a replica-local refusal at that point could diverge from peers.
`lookup_loss_outcome` uses a linearizable domain view and the daemon's
`ConsensusGate::lookup_loss_outcome` to reconcile an ambiguous receipt.
The domain must retain the immutable operation ID and payload with the
decision across snapshots. Proposal generation and record-only effects
belong to the daemon package.

`assigned_configuration` reads local evidence by exact entry identity.
Overwrites and compaction remove that evidence. Snapshot-only positions
have no local append evidence. The lookup supplies neither a commit
receipt nor a quorum proof.

Each voter stores a confirmation pin with the log before reporting
durable storage. `historical_loss_pins` reads unresolved local pins for an
index, including pins left by overwritten suffixes. A FULL SQLite apply
transaction resolves the actual committed slot, including conflicts.
A snapshot ending before every unresolved pin can install and preserves
the pins. A snapshot crossing a pin is refused until the slot can be
resolved by log apply or a future exact snapshot resolution proof is
available. Pins have no elapsed expiry.

`loss_pin_summary` reads every unresolved local pin in one statement on the
writer: the total count and up to `LOSS_PIN_SUMMARY_LIMIT` (eight) of the
oldest, each with its index and loss subject, in index and then digest
order. It omits the assigned configuration and digest, needs no quorum or
leader, and refuses a listed pin whose evidence names another index as
corrupt. Only the listed rows are decoded.
The daemon reports it as `lossPins` in local status.

Applying a loss intent holds compaction before the intent on every replica.
A leader can append a release only after verifying a durable match and
durable application through the last possible confirmation slot for every
voter in that pinned roster. Applies use FULL while the hold is active,
including on voters without a local pin. The leader reads per-voter matches
from its Raft replication session and separately requests each peer's durable
applied position over the authenticated transport. Progress replies carry
no term. The store binds release admission to the leader's term and
membership revision and checks both positions through the same retained
slot. Each replica applies the release before publishing an image that
crosses the hold. A newer intent outside the proven range keeps the hold in
place. If a replacement wins the slot, its committed apply resolves the old
pin. A successor can verify release again using its own term.

The [protected loss replay tests](src/replication/tests/loss_inventory/replay.rs)
exercise three SQLite voters, two protected grants and an ordinary VM
placement on the same host. The next leader reopens below its local grant
clock. With and without a sample for the second grant, the leader must
catch up and wait the full bound. Omitting either protected execution's
timing information still prevents a fresh decision.

| Confirmation when the writer stops | Required recovery |
| --- | --- |
| The successor stored it but its reply was delayed | Commit the inherited entry under the successor's term even while the clock is unavailable. |
| Only the writer stored it | Apply a conflicting barrier at the old index, clear that pin without a decision, then wait and retry both phases at new positions. |

Both tests inspect the writer's exact pin before reconnecting it. Once
every voter releases the prefix, the tests force snapshot transfer and
reopen the receiver. Its new leadership requires a fresh wait, and replay
preserves the original decision receipt. The tests use a fixture loss
command, simulated clocks and in-memory Raft transport. They exercise
neither workload shutdown nor replacement.

The current implementation uses a 256 MiB held log budget and warns at
192 MiB. Configure these through `ReplicationOptions::loss_retention` at
startup, with a positive warning threshold below the maximum. Health
reports the oldest retained slot, last resolving slot, entry count, encoded
log bytes, thresholds and voters whose durable progress lacks proof. A
follower can report only its own proof. Snapshot deferral emits a rate-limited
log message. Once the projected held span exceeds the budget, the leader
returns `StoreError::LossRetentionFull` before appending. The same refusal
reaches forwarded writers. Releases, the entry that can resolve the current
slot and Raft's own progress entries can still append. The limit covers
serialized log bytes, so leave disk headroom for SQLite pages, WAL and these
recovery entries. Fresh loss intents also stop at the 4,096-entry watermark.

Use `oldest_retained_loss_slot`, `oldest_historical_loss_pin` and
`historical_loss_pins(index)` to identify a blocked prefix or local pin.
A returning voter needs its original identity, database and durable history.
Restore connectivity and let the quorum replicate and apply through the
resolving slot. An operator restore needs an intact copy of that voter's
database and vote, log and local pin history consistent with the durable
matches already reported. A wiped voter or an older restore cannot claim
its previous progress. The hold has no timer. If every reachable copy of
the resolving log is lost, preserve the databases and escalate for epoch
replacement. Rebuilding as a learner requires a fresh identity and safe
retirement of the old voter authority. Epoch replacement and learner rebuild
inside a pinned epoch are outside this store interface. A future model could
allow snapshot-based pin retirement with proof of the committed result at
the exact position and digest.

The optional `ConsensusGate::apply_loss_command` callback runs before ordinary
domain apply in the FULL transaction for a new accepted confirmation. It
receives the original command, a domain transaction and `LossApplyEvidence`.
The evidence binds the operation, host incarnation, installation and epoch,
checked roster revision and exact intent and confirmation identities.
Application-specific observations such as the window belong to the unchanged
command. The callback can record the decision and return its outcome. Return
`None` with no writes to use ordinary domain apply. A callback rejection or
storage error rolls back its writes. Replay uses the existing outcome and
does not run the callback again. Store durable callback results in domain
rows to carry them through snapshots.

The required foundation job covers these loss mutations:
`probe-acks-loss`, `stale-retry`, `serialize-probe`, `ignore-grant-cutoff`,
`reuse-clock-origin`, `ignore-cutoff-revision`, and `follower-sign`.

#### Planned shutdown gate

`PlannedShutdownConfirmations` is the controller side of
[D118](../../../../docs/architecture.md#decision-log) for phase 1 item 10:
a control node may stop for planned maintenance only while the latest
applied activation covers every live protected execution, each of them has
confirmed its installed deadline in reply to this controller's
solicitation, and every confirmation still covers the stop tail and the
whole outage. It is a library gate. Nothing calls it, nothing is persisted
and Canaveral ships no qualified timing, so no planned shutdown is cleared
yet.

`applied_maintenance` reads, in one transaction, the applied offer and
latest activation, the applied position and roster, whether the named hosts
are still active, every live (not retired) lease ledger of the
installation's epoch, and the placements still in flight: hosts of
permanent permits with a reservation revision whose permit ID no ledger,
live or retired, holds. The admission check refuses a permit without a
reservation revision, so only these can still become protected executions.
This is conservative: a placement that is never admitted, including an
unprotected workload whose permit has a reservation revision, blocks every
planned shutdown until it is admitted and covered or its permit is replaced
or released.

`new` takes the leadership from `leader_command_authority` and that state.
It refuses unless the leader has applied an entry of its own term, which
commits and applies an inherited activation, the applied roster and the
offer's and activation's rosters are the leadership's, and the latest
applied activation is for the applied offer. It also refuses while any
placement is in flight, and unless the offer names exactly the hosts with
live protected executions, each at their incarnation and with one request
per execution.

`solicit` issues a `ConfirmationSolicitation` for one named request: a
random, never nil `SolicitationId` with the leadership, host incarnation,
request and the offer and activation positions. The caller takes the
controller sample `issued` before calling it, so the ID did not exist
before that sample. The latest four solicitations per request stay
outstanding.

`record` counts one `InstalledMaintenanceConfirmation`, a field-for-field
copy of the supervisor's `MaintenanceConfirmation` including the
solicitation ID the supervisor bound into it, from the host
incarnation the caller authenticated, with the echoed solicitation and the
controller sample taken at receipt. It counts only the exact offer and
activation positions, a request in that host's challenge list, the
supervisor's digest of the whole list, the local installation and epoch, an
execution that is exactly a live protected execution of the collection's
inventory (host incarnation, workload, placement and driver generations and
supervisor clock origin), a deadline for the offered duration, and a
sample at or after the deadline's `sent` and before its due time. The
gate checks only the deadline's shape: `sent` before `due`, `due` at most
the duration after `sent` and no later than `initiate_by`, which is before
`complete_by`. That `sent` is the original request sample, and that
`initiate_by` and `complete_by` follow the host's timing, rest on the
supervisor's anchoring, which the gate has no record to check. The echo
must be an outstanding solicitation issued to that host, identical in
every field including the term, for the same request; each is answered
once. The confirmation must be bound to the echoed ID: the supervisor binds
the ID its install call carried into a sample taken after the call arrived,
so a confirmation sampled for an earlier solicitation, cached or delayed,
cannot be relabelled as the reply to a later one (`OtherSolicitation`), and
a missing or wrong binding uses the echoed solicitation up. An unsolicited,
crossed or repeated reply, or a receipt on another controller clock origin
or before the solicitation, does not count.

A reply replaces the counted one for its request only when it was both
solicited and sampled later; a reconfirmation for a new solicitation keeps
every field of the installation, including its deadline, and changes only
the solicitation and the sample. A reply to a solicitation issued strictly
after an earlier reply from the same host boot arrived must carry a later
host sample; otherwise the host did not sample after the solicitation, and
its requests stay blocked as stale. A different installation, clock origin
or deadline for the same request, one execution for two requests, or two
host boots for one host leaves those requests ambiguous for the rest of the
collection.

`decide` clears an outage only under the same leadership, applied roster,
offer and activation, with every named host still active, no placement in
flight, the offer still covering the applied protected executions, the same
protected executions as when the collection began, and every request
confirmed by a distinct one of them. `PlannedShutdownTiming` must be
qualified and its stop tail positive; without it the gate refuses. For each
confirmation the usable real time is `floor((due - sampled) / fast_host)`,
less `ceil((now - issued) / slow_controller)`, the stop tail and the outage;
it must stay positive. Because the host sample follows the solicitation,
the age from `issued` bounds the sample's real age, including delivery both
ways, so no delivery bound is assumed and a first reply after any delay is
charged in full. The arithmetic is widened to `u128`. A changed or
reversed controller clock origin blocks.

A new leader, a restarted controller, a successor offer or activation, or a
changed protected set starts a new collection, which needs every
solicitation and confirmation again. The maintenance hold above is
unchanged: a lost confirmation leaves the loss gate holding through the
deadline and stop tail.

The supervisor samples after each solicitation: its install call binds the
solicitation's ID into a confirmation sampled after the call arrived. The
host daemon's session bridge, `answer_solicitation` in the
[session worker](../../../apps/daemon/src/node_enrolment/supervisor/sessions/live/maintenance.rs),
refuses a solicitation for another host incarnation or request, passes the
ID to that call, refuses a confirmation bound to another ID or positions,
and converts it field for field into `InstalledMaintenanceConfirmation`.
`the_store_gate_counts_a_live_confirmation_only_for_its_own_solicitation`
carries that confirmation from a live session's confirmed watchdog arm into
this gate on a replicated store that applied the session's exact protected
execution, offer and activation, and shows the gate counting it and
refusing stale, unsolicited, cached, wrong-sender and wrong-execution
replies. The test relays each message itself with test-only controller
samples. Between the host daemon and its supervisor, the private session
socket now carries the request, prepare and install calls: the daemon's
`Client::answer_solicitation` sends the solicitation's ID, host incarnation,
request and positions with the committed activation, the supervisor refuses
any mismatch before installing and binds the ID untouched, and the client
returns this store's solicitation unchanged with the converted
confirmation.
`the_socket_carries_each_phase_through_lost_replies_into_the_store_gate`
shows this gate counting a reply taken over that socket after a lost install
reply. Nothing in a shipping build calls it. No channel yet relays a
solicitation from the controller to the host daemon or its reply back, so an
honest, authenticated relay is still needed, and the gate
stays closed without qualified timing. The binding makes the first reply of
a collection checkable too: a confirmation bound to this solicitation was
sampled after it was issued. It rests on the daemon relaying the
supervisor's confirmation unchanged; nothing authenticates the supervisor
to the controller, so a daemon that rewrote the binding and sample could
still forge freshness. The stale check above stays as a second check. The store also has no record
binding a request to an execution, so the one-to-one match between requests
and executions comes from the confirmations, checked against the applied
inventory.

### Durable promise reservations

A durable gate may implement `authorize_promise` for an authenticated
challenge. It checks continuing authority and the voter's fresh-majority
evidence in the durable term, and returns qualified timing bounds for the
target. The store checks the exact applied voter list and unresolved pins
for the target, caps the host duration at the ordinary lease duration D,
and scales it with the clock bounds and stop tail. `reserve_promise` returns
the exact challenge only after a FULL SQLite commit. Each reserve rewrites
the local journal, which holds at most 512 live challenges with voter lists
bounded by the store's peer limit. Once full, it refuses new challenges
until holds expire. Eligible retries for existing challenges still work.
The daemon still supplies no promise issuer or transport.

Loss confirmation preflight advances the local clock before checking the
journal. A held target defers before Raft dispatch and the durable append
rechecks the exclusion. Prefix probes can proceed. The reservation journal
is private to each voter, including across restart and snapshot installs.
A stored confirmation pins its target on every storing voter in the
assigned voter lists. An uncertain sample leaves existing holds active.
The first qualified sample after a break or process restart restarts the
original full intervals, as specified in D113.

Lease-aware membership refreshes local holds, then checks
`GateState::promise_scope_drained` again in the seal's writer transaction.
The seal persists a local issuance refusal before the voter replies with its
signature over the exact joint cut. Final append requires valid old-list
majority signatures. A successor confirms the joint prefix in its own term
before it can finish the same transition. Snapshot installation retains the
receiver's local seal, reservations and unresolved loss pins.

D114 scopes promises to the activation that introduced their voter list.
`applied_promise_scopes` returns the ordered scopes at the locally applied
view. The incoming scope survives final application. Recreating the same
list uses a new activation and needs new seals to retire it. The drain
includes any remaining holds for the same list from an earlier activation,
as well as unscoped D113 holds, through their full stop tails.

### Lease-aware renewals and loss

When every replica uses the lease-aware gate, renewal and loss use the exact
applied view and wait for committed and effective Raft membership to agree.
During a joint view, Raft commits with separate majorities of both lists.
The renewal leader may belong to either list. It counts only replies from
one same-term, exact-view round within D109's configured freshness bound.
Each voter counts in each list that contains it, subject to unchanged
observed-loss counters. The immutable admission identifies the execution and
the retained confirmation carries the applied-roster evidence for its renewal.
A replay from a previous view cannot be signed by the current leader.

A fresh loss in a new term needs a new installation sample, even with an
applied cutoff from a previous view. Inherited loss commitments use their
stored exact-prefix admission. The membership command waits for the
preceding log suffix to apply before it can introduce a new quorum.

`applied_loss_timing_profile` reads the replica's applied loss timing
profile for local diagnostics. It reads one record on the reader connection,
takes no Raft barrier and never holds the writer. It separates no profile
(`None`) from an invalid record (`Corrupt`). It grants no loss authority:
the detector and apply path read the profile themselves.

### Signing renewals in a fixed epoch

Pin the same stable revision on every replica with `pin_renewal_roster`.
The first pin requires stable, equal effective and committed Raft membership,
the exact durably applied roster and no pending membership intent. A learner
that installed a snapshot before promotion can pin a later revision after
applying it. Snapshot rosters observed after the pin must agree with it.
The store preserves the full Raft membership and applied trust metadata.
Learners count towards roster equality. Local and authenticated inbound
membership entries are refused while pinned. A catch-up batch may repeat
an already-applied membership entry in its committed prefix. If a changed
effective suffix is nevertheless stored, the append transaction durably records
`RenewalMembershipChanged`. Truncation, restart and snapshot install
preserve the local refusal. The pin has no reset within its epoch.

Classify renewal commands in `ConsensusGate::is_renewal` and use the durable,
local-only leader-command path. Return the admission ledger's immutable
execution generation UUID from `renewal_execution_key`. Return that UUID
from `retired_renewal_execution_key` for the domain's retirement command.
Keep both classifications identical across replicas, including when
signing is disabled. The domain validates active admission on renewal.
`validate_renewal_signing` rechecks the applied request through the domain
reader before signing.

The store keeps one successful confirmation per active execution across
restart and snapshot install. A later successful renewal for that execution
replaces its prior confirmation. Successful retirement removes the receipt
and its local quorum attribution in the same apply transaction as the
domain changes. For VMs the store tracks the actual retired ledger writes
during replicated apply. A node fence may retire several executions in
one FULL transaction. Receipt replay and rejected reports cannot select
new confirmations for deletion. Retirement preserves the global renewal
cutoff and other executions' evidence. The store supports up to
`MAX_ACTIVE_RENEWAL_CONFIRMATIONS` (512) such records per epoch, at 16 KiB
per encoded record. At capacity a new key returns `ReceiptQuotaExceeded`
before the domain writes its grant. Unkeyed renewal commands use a separate
64-entry window.

A caller must settle admission before retiring the same execution. A
retirement that returns `NotFound` does not cancel an in-flight admission.
If admission later commits, retry retirement against the committed ledger.
Admission alone reserves no confirmation slot. Account for the 512-key limit
before starting work and retire obsolete executions explicitly. Replacing a
node incarnation alone does not release its retained confirmations.

`lookup_renewal_confirmation(term, command)` requires the full original
envelope and heartbeat stamp. A same-term retry reuses the exact retained
confirmation and outcome. Missing, superseded or retired confirmations are
refused. After a term change, submit a fresh proposal with the original
heartbeat stamp.

Before apply, OpenRaft 0.10.2 supplies the committed frontier. The originating
leader durably records its same-term quorum attribution for the exact
confirmation. Applied receipts travel in snapshots. Local attribution stays
on the originating replica and survives reopening and snapshot install for
retained positions. `sign_renewal` requires both the exact retained receipt
and its local attribution, obtains a fresh ReadIndex, and rechecks leadership,
roster, applied boundary and clock before calling the local signer with the
original command. The sample immediately before signing must advance past
both the sample before ReadIndex and the durable cutoff in the same origin.
The elapsed interval from before ReadIndex through signing must stay within
`ReplicationOptions::renewal_freshness`. Keep the leader and the pinned
voters with fresh acknowledgements in that term whose loss counters still
match the pre-round snapshot. Their count must meet the stable roster's
majority.
An equal sample refuses signing and preserves the cutoff. Recovery accepts
nondecreasing samples. An inherited confirmation may apply and be found in
history. Signing requires a confirmation committed in the current term.

Supply a suspend-counting `renewal_clock` with a local origin identity.
The successful apply transaction persists the grant, its position and its
local cutoff together. Snapshot install conservatively charges a fresh
wait from the receiver's clock. A new boot origin needs a durably written
cutoff and a full wait in that origin. An absent sample or a same-boot sample
below the durable cutoff makes `renewal_cutoff` unavailable. A restart
preserves that cutoff until the clock catches up. The caller must enforce
the model's full wait from the returned cutoff.

The [grant recovery tests](src/replication/tests/grant_recovery.rs) interrupt
a three-voter test process on either side of the follower's SQLite apply
commit. They read the applied position and local cutoff before Raft can
replay the log, then elect that follower. A committed grant keeps its
receiver-local sample on the same clock origin. Replay of a pending grant
or a new clock origin charges the receiver from its own new sample. The
fixture checks the exact cutoff passed to loss admission, refusal one
tick before the bound and application at the bound. Production loss
proposals and physical stop validation remain outside this fixture.

`sign_renewal_with_check` gives the daemon a bounded local check after the
quorum read and confirmation validation. The store rechecks leadership,
membership, the committed frontier and clock continuity before calling the
synchronous signer. Use `renewal_roster_pin` for a read-only local diagnostic
of the pin revision and any persisted membership refusal.

The lane clock drives these timings and compaction retries. Openraft's
leader lease and metrics use Tokio's monotonic clock, which stops during
suspend on the target platforms. After a successful ReadIndex, the signing
path uses per-peer acknowledged send times only to distinguish fresh
responders from earlier traffic. The suspend-counting clock bounds signing
age. Lease reads are forbidden. Leadership and membership decisions
use Raft state and reads use ReadIndex. The clock can be paused in tests. Raft startup and transfers never
acknowledge a log flush or apply before commit because startup log-hole
recovery can otherwise ask to purge beyond the durable snapshot.

The ignored release-mode test `measure_snapshot_storage` reproduces the
snapshot size, timings, concurrent write latency and compaction measurements.


## Hosted regression tests

The required Foundation job in `core.yaml` runs the store suite on
Ubuntu and macOS. It covers bounded seeded faults, history-loss recovery,
gates, membership, the randomized membership liveness check, TLS processes,
trust replacement, crash tests and the authority lint. The same job runs the single-node daemon tests. The
scheduled `core-soak.yaml` workflow runs the long seeded schedule on Ubuntu
and macOS. The memory schedule counts only noise-driven faults and also
restarts seeded nodes. Two seeds in the required TLS suite kill a voter
at a parked append boundary and verify the receipt after recovery.
Windows is outside the Foundation
platform set and lacks the Unix process fixtures. Hosted tests cover SIGKILL
and simulated loss of an apply checkpoint. Physical power cuts, hardware
fsync verification and stable disk-throughput measurements require a
controlled machine.
