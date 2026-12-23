# Canaveral architecture

Status: accepted direction, 5 December 2026. This document defines what
Canaveral is and how it should work. It is the target design, not a description
of release 0.9. For the design of new work it wins over every other document
in this repository. Release 0.9 and its contract documents are at tag `v0.9.0`.

It was written from an interview with the project owner after a survey of the
repository. Four kinds of statement appear and are kept apart:

- **Decided**: an answer the owner gave. Listed in the [decision log](#decision-log)
  with a D-number and cited where it is used.
- **Derived**: a consequence that follows from the decisions. Stated as plain
  design text. A derived point can be challenged without reopening a decision.
- **Default**: a recommendation of this document, adopted as the working
  design so that work does not wait. Not the owner's wording. Listed under
  [adopted defaults](#adopted-defaults) as A1 to A11 and cited where it is
  used. Work may build on a default; the owner can overturn one without
  reopening a decision.
- **Open**: not decided. Listed under [open decisions](#open-decisions) with
  the lead's recommendation, or "No recommendation yet" when there is none. Do
  not build on an open point as if it were settled.

Each contract document in `docs/` says what is implemented; the
[existing code](#existing-code) section says what carried over from 0.9.

## What Canaveral is

Canaveral is a one-stop shop that links all the compute you own into one
system (D1). You install it on one machine or on many. It forms them into a
cluster, places work where there is room, moves storage and other resources
between machines, and lets the operator say what each machine provides and how
much.

It offers two buckets of compute:

| Bucket | What it is for | Lifetime | Defined by |
| --- | --- | --- | --- |
| **Permanent** | Virtual machines, containers, services, models and storage that stay until someone removes them | Indefinite; kept running and restarted or failed over when something breaks | Desired state that Canaveral reconciles |
| **Ephemeral** | Environments on loan, for agents and automation | Bounded; requested, queued, leased, used and destroyed | A request with a size and a deadline |

Canaveral is open source and built for anyone to self-host (D2). The owner's
own installation is one installation among others, so nothing site-specific
belongs in this repository, and the public interfaces must be stable enough for
strangers to depend on once they are declared stable.

### Principles

1. **One machine is a complete installation.** Every feature that does not
   need a second machine works on one. Adding machines adds capacity and
   resilience, not a different product.
2. **One daemon per node.** Roles and budgets determine what a node does.
   One daemon binary contains both roles (D9).
3. **The core is the API.** The CLI, MCP server, dashboard and other clients
   ship separately and use the same public API (D14, D50). They reach it
   through one SDK, written in Rust, and none of them builds its own requests
   (D72).
4. **Orchestrate, do not reinvent.** Canaveral owns the experience: one API,
   placement, lifecycle, credentials, backup and failover decisions. Data paths
   are proven open-source engines that Canaveral installs and supervises behind
   an interface, so an engine can be swapped (D7).
5. **Self-healing by default.** Operations are idempotent and the system
   reconciles toward the desired state by itself. It stops and asks only where
   a wrong guess destroys data or runs something twice (D18).
6. **Declared, then reconciled.** Every permanent resource has a desired state
   stored in the cluster. Buttons, commands and files in git are
   different ways to edit that one state (D12, D134).
7. **Untrusted by default.** Code inside an ephemeral environment is treated as
   hostile, and organisations sharing an installation must not be able to see
   or affect each other (D11).
8. **Real hardware is the bar.** Support requires a recorded run on real
   hardware (D18). For the first release (D91), clean VMs can prove the
   single-node installer on macOS on Apple silicon (D107) and both Linux architectures
   (D108). Each trial includes a guest reboot before setup.

### Not goals

- Windows machines and Kubernetes nodes as hosts (D8). Windows runs as a guest.
- Physical phones, watches and TVs. Devices are Android emulators and Apple
  simulators.
- Writing a storage engine, a database, an inference engine or a container
  runtime. Canaveral wraps existing ones (D7).
- Compatibility with the 0.x API, SDK exports or database (D19).

## Concepts

| Term | Meaning |
| --- | --- |
| **Installation** | One Canaveral cluster: one or more nodes sharing one cluster state. |
| **Node** | A machine running the Canaveral daemon, `canaverald`. A Mac on Apple silicon or a Linux machine with KVM (D8). |
| **Role** | What a node does. The **control role** holds a replica of the cluster state and takes part in decisions. The **host role** runs workloads and engines. A node has either or both (D9). |
| **Organisation** | The isolation boundary between tenants. Organisations cannot see or affect each other (D11). |
| **Project** | A group of resources, members, keys and quotas inside an organisation. |
| **Resource** | Anything with an identity in the API: a VM, a container, a volume, a bucket, a lease, a route. Every resource belongs to one project. |
| **Workload** | A resource that runs: a VM, a container, a service, a model, an environment. |
| **Environment** | An ephemeral workload: a Linux sandbox, a desktop, a mobile device or a browser session. |
| **Request** | A project's ask for an environment. It waits in the queue until capacity is free. |
| **Lease** | A granted request: the right to use one environment until a deadline, with its own scoped key. |
| **Volume** | A block device or filesystem with a lifetime of its own, attachable to a workload on any node. |
| **Managed service** | A storage or model service Canaveral runs for a project: a bucket, a database, a share, a model endpoint. |
| **Engine** | The third-party software that implements a data path (an S3 server, PostgreSQL, a block replication layer, an inference server), installed and supervised by Canaveral. |
| **Driver** | The part of the host role that runs one kind of workload on one kind of node (Apple virtualisation, KVM, containers, Android emulator, iOS simulator, browser). |
| **Target** | Something a client reaches into: an environment or a permanent VM. |
| **Capability** | One thing a client can do with a target (files, terminal, display and so on), defined once for every kind of target. |

"Host" is used for the role and for a node that has it. "Controller",
"runner", "satellite", "application" (as an identity) and "machine" (as an API
resource) are 0.9 terms and are not part of this design.

## System shape

```text
 Separately deployed clients (all reach the one API through the one SDK)
 ┌───────────┬─────────┬──────────┬─────────────┬───────────────────┬──────────┐
 │ Console   │   CLI   │   MCP    │ Your code   │ GitOps            │ Scripts  │
 └─────┬─────┴────┬────┴────┬─────┴──────┬──────┴─────────┬─────────┴────┬─────┘
       └──────────┴─────────┴──── SDK ───┴────────────────┴──────────────┘
                                   │ API
 ┌─────────────────────────────────┼────────────────────────────────────────────┐
 │ canaverald on every node        │                                            │
 │                                                                              │
 │  Control role (1, or 3+ nodes)         Host role (any node)                  │
 │  ┌──────────────────────────────┐      ┌──────────────────────────────────┐  │
 │  │ API · identity and tenancy   │      │ node agent: inventory, budgets   │  │
 │  │ replicated cluster state     │ ───▶ │ drivers: VMs, containers,        │  │
 │  │ scheduler · queue · quotas   │      │   devices, browsers              │  │
 │  │ reconcilers · failover       │ ◀─── │ engines: storage, databases,     │  │
 │  │ ingress config               │      │   models, ingress                │  │
 │  └──────────────────────────────┘      │ guest channel to each target     │  │
 │                                        └──────────────────────────────────┘  │
 └──────────────────────────────────────────────────────────────────────────────┘
        Encrypted mesh between all nodes: control traffic, storage, workload networks
```

A single machine runs both roles and is a full installation. A larger
installation may add host-only nodes and control-only nodes. A control-only
node is cheap, which makes it the natural tiebreaker for a two-machine
installation (see [clustering](#clustering-and-failover)).

A control node dedicated to one organisation may run tenant containers
(D43). The containers share the host kernel with the cluster CA key and the
control database. A kernel or container runtime escape can expose the key
and every organisation's state in that database. Operators who host more
than one organisation should keep control nodes free of tenant containers.

### Control role

The control role owns intent and never executes workloads:

- **The API**, the only way in (see [clients](#clients-and-the-api)).
- **Cluster state**: every resource's desired and observed state. It lives in
  a SQLite database on each control node, and changes are agreed between
  control nodes with the Raft protocol, built into the daemon (D24). A change
  is applied to the copies only after Raft has committed it. One
  control node is a cluster of one. There is no external database to install,
  and a host-only node holds no copy.
- **Identity and tenancy**: organisations, projects, members, keys and quotas.
- **Scheduler and queue**: decides which node runs what, admits waiting
  requests, enforces budgets and quotas, and chooses what to preempt.
- **Reconcilers**: one per resource kind, each comparing desired with observed
  state and issuing idempotent work to nodes.
- **Failover**: detects lost nodes, fences them and restarts their permanent
  workloads elsewhere, or asks the operator when it cannot decide safely.

### Host role

The host role owns one machine's resources and executes:

- **Node agent**: reports inventory and health, enforces the node's budgets and
  carries out work issued by the control role.
- **Drivers**: one per workload kind per platform, all behind one driver
  interface. A driver declares what it can run and which capabilities its
  targets support.
- **Engines**: installs, configures, supervises and upgrades the third-party
  engines this node has been given a role for.
- **Guest channel**: the node's link to the agent inside each target.

A node keeps running what it already runs when it cannot reach the control
role. It takes no new work, and workloads that are protected by failover stop
themselves when their lease on the cluster expires
(see [fencing](#fencing)).

## Clustering and failover

The first node creates an installation. Another node joins with a short-lived
join token from the dashboard or CLI. Joining enrols it in the mesh, gives it a
node identity and adds it to the cluster state with no roles or budgets beyond
the defaults the operator chose.

### Two kinds of loss

The owner chose automatic failover that works at any size, with operator
approval where no quorum can exist (D6). Losing a node can mean two things,
and they are handled separately:

- **Losing a host**: the workloads on that machine are gone. The question is
  whether to restart them elsewhere.
- **Losing a control node**: a replica of the cluster state is gone. The
  question is whether the cluster can still decide anything, which needs a
  majority of its control nodes.

| Control nodes | A host-only node is lost | A control node is lost |
| --- | --- | --- |
| 1 | Automatic failover of its workloads | Nothing can be decided until it returns. Other nodes keep running what they run, except that failover-protected workloads stop about 90 seconds after their last [lease](#leases-and-timing) renewal and start again on its return. If it never returns, the cluster state is restored from backup. |
| 2 | Automatic while both control nodes can form a majority | No majority is left. A host that reaches a control node reporting no majority keeps running unless that voter holds a durable pin for the host's own pending loss. In that case the host stops at its deadline and its workloads stay down until the majority returns or the operator approves [recovery](#recovery-by-approval). The survivor proposes recovery and waits for approval. |
| 3 or more | Automatic while a majority remains | Automatic while a majority remains. |

A two-machine installation that wants failover without approval adds a
control-only third node.

### What can fail over

A permanent workload is restarted elsewhere only when both hold:

- **A compatible node has room.** Compatible means the same CPU architecture
  and a driver for the workload. A Linux VM built for Apple silicon does not
  restart on an x86 machine, and a macOS VM restarts only on another Mac.
- **Its data is usable there.** The workload is stateless, or each of its
  volumes has a copy that the storage engine reports as in sync and can
  promote, or lives on a node that is still up. A stale or read-only copy is
  not enough.

Otherwise the workload waits for its node and is never started a second time.
Ephemeral environments are not failed over; their leases end and their
requests may be queued again.

### Fencing

Starting a workload on a second node while the first still runs it corrupts
data. A lost node cannot be asked to stop, and its daemon may be hung while its
workloads keep running, so fencing cannot depend on the lost node's daemon.
Canaveral layers three mechanisms:

1. **Storage exclusion** is the authority for data. Before a volume is
   attached anywhere else, its storage engine revokes the old node's right to
   write and confirms it. An engine that cannot exclude the old writer cannot
   back a failover-protected volume.
2. **Network exclusion.** The lost node's mesh key is revoked, which ends its
   existing sessions as well as new ones and cuts it and its workloads off
   from project networks, storage and ingress. Every node fails closed: a
   node whose own lease has run out stops acting as ingress and as a relay,
   and a node that regains its lease applies every revocation it missed
   before it carries traffic again. The check sits in the mesh layer and does
   not depend on the daemon being responsive. Exclusion counts as confirmed
   when the revocation is committed and every other node has either applied
   it or run out of lease (D110).
3. **Self-stop.** A failover-protected workload runs under a small supervisor
   process, separate from the daemon, that stops the workload when the node's
   lease runs out (D31). Release 0.9 supervised leased devices this way, and
   `src/core/compute/backends/mobile/native` still does. The stop is a forced power-off that
   completes within a fixed time, not a graceful shutdown. Before a machine
   sleeps, its supervisors pause the protected workloads, and after waking
   they resume them only once the lease has been checked.

A replacement starts only after storage and network exclusion are confirmed.

Two limits remain and are stated, not hidden. A machine that is frozen with no
warning and thawed after its deadline may run a workload for a moment before
its supervisor acts. And network exclusion does not cover what a workload
sends straight to the internet through its node's own connection. Storage
exclusion bounds the damage to data in both cases; a workload whose outside
effects must never happen twice needs its own guard.

### Leases and timing

With the defaults, a replacement runs about two minutes after a failed node's
last heartbeat (D30). That figure assumes heartbeats and control decisions
are not themselves delayed and that exclusion is confirmed promptly; a slow
storage engine or other unreachable nodes lengthen it. An operator can change
the figures per installation within bounds that keep the guarantee below.

| Moment | Default | What happens |
| --- | --- | --- |
| Heartbeat | every 5 s | A node reports to the control role. Each renewal extends the node's lease. |
| Signing freshness | 5 s | The leader signs within this interval from the start of its majority round. The operator can adjust the bound below the lease duration (D109). |
| Suspect | 15 s without a heartbeat | Nothing new is placed on the node. |
| Lease end, on the node | 90 s after it sent its last renewed heartbeat | Supervisors stop the node's failover-protected workloads. |
| Lost, in the cluster | 90 s without a renewal, plus a 15 s margin | The control role records the node as lost, then excludes it and starts replacements. |

**The guarantee.** A failover-protected workload never runs on two nodes at
once, and a node never keeps running a workload the cluster has replaced.
The only exceptions are the ones this document names: an operator who lists
a live machine as down, a machine frozen without warning, and what a
workload sends straight to the internet.

**The protocol is a checked model, not this prose.** Three independent
reviews of earlier wordings of these rules each found a sequence of events
that broke the guarantee. Prose is therefore not accepted as the
specification. The first deliverable of phase 1 is a formal model of the
lease protocol, checked exhaustively for small clusters, kept in the
repository beside the code, and no failover code is written before it
passes. The model must hold the guarantee under crashes, any network split
including one-way and flapping ones, delayed and reordered messages, a hung
daemon, sleep, and bounded clock drift, and it must cover at least these
cases, each of which a review raised:

1. Acknowledgements for one majority round arriving at different moments
   while different control nodes hold promises. A promise and an
   acknowledgement must exclude each other for a whole round.
2. A control node whose clock runs faster than a host's, and the time a
   forced stop takes after a deadline.
3. A host whose list of control nodes is out of date, a change of control
   membership in progress (both lists count), and promises from a control
   node that has since been removed.
4. A renewal tied to a majority round that began after the heartbeat
   arrived, to the heartbeat's original send time, and to the node's current
   incarnation, so a late or repeated message renews nothing.
5. A deposed leader that still receives heartbeats.
6. A maintenance lease whose request is lost in a crash before it is
   committed or before a node hears of it, and a host-side stop bound for
   maintenance leases too.
7. A node that ran out of lease, gets a new one, and has not yet applied a
   revocation it missed.

TLS admission at active replicated controls uses locally applied, committed
trust. Every request except promise issuance checks fresh authority behind a
read barrier. Promise issuance still requires an eligible promise roster.
Applied trust can lag a joining control's own admission, so a control destroys
its local CA key only after a fresh read shows it is no longer an active
control, or after it has applied committed trust evidence that drops its CA
following evidence that named it. A departed replica can no longer pass a read
barrier, and a joining one has applied no evidence that names it. A voter
removed outright stops replicating at the joint configuration, so it never
applies its final removal and keeps its CA until a later decision covers that
case.

**Derived protocol and verification status.** The
[lease model](../src/core/cluster/models/lease/README.md) checks the following under its stated
finite bounds. D30, D31 and D109 define timing, cut-offs and signing freshness.

- **Only a leader with a current majority renews.** Design requirement:
  a control node that loses its majority stops renewing leases. It signs
  a grant only for a renewal entry it appended in its own term, that a
  majority stored and that it committed and applied, and only with
  contact to a majority confirmed after the renewal's heartbeat arrived
  and within a freshness bound. Checked on bounded schedules: the leader
  never signs an inherited grant entry (signing one breaks the check),
  and it signs only when a majority acknowledged a round sent at its
  current clock reading, so a leader whose contact predates that reading
  sends no grant and removing the guard sends one. The model sends a
  grant only on applying a committed entry whose stamp is a heartbeat
  the leader received; that ordering is part of the model's structure,
  not a separate mutation check. The ordinary-renewal model checks the
  own-term rule exhaustively within its bounds, with commit and apply as
  inputs. **Not checked:** freshness finer than one clock reading (a cut
  within that reading is not distinguished, and a witness shows the
  isolated leader signing), the freshness bound itself, discarding
  acknowledgements after an observed loss of contact, and freshness in
  the ordinary-renewal model. The signing contract makes these
  implementation requirements with tests. The guarantee is shown not to
  rest on freshness in two checked cases only: the stale-contact
  schedule with the guard removed, where the isolated grant is
  delivered, and the same-reading cut, where the guard passes despite
  isolation. In both, deadlines run from the heartbeat's send time.
- **Armed only where it matters.** Self-stop applies only to
  failover-protected workloads in an installation with at least one other
  node. A single machine never stops its workloads because its daemon restarted.
- **Pending Raft refinement.** Renewal and loss are immutable log entries.
  A renewal binds a heartbeat the leader has already received. The host
  uses the original send time and rejects authority for a previous
  incarnation or epoch. An inherited entry applies with the committed log
  prefix; an inherited grant records its cut-off but is never signed.
- **No majority, no stopping (D31).** A voter without fresh proof of
  majority contact can promise to a host. Half the voters in one list
  must answer the same challenge for that host to continue an already
  running workload. One promise suffices with two voters and is
  insufficient with three. A promise cannot start a stopped workload.
  Before replying, the voter durably reserves the host through the
  promised deadline and forced-stop tail. It cannot store a loss for
  that host while the reservation is live.
- **Durable pins.** A voter storing a loss pins its log index and the host
  being declared lost before acknowledging the write. It cannot promise
  to that host until it applies the committed entry at that index. Time,
  restart, and a local log overwrite do not release the pin. It can still
  promise to other hosts. If the target reaches only voters that cannot
  give it a blocking set because of its own pin, it stops at its deadline
  and its workloads stay down until a majority returns or recovery is
  approved.
- **Replication can wait.** A loss may have to wait for a voter's existing
  reservation on the target host. That voter can issue further promises
  while it lacks fresh majority evidence. The loss and later entries
  behind it can stall if an accepting majority cannot be assembled. A
  voter that receives continuous fresh majority evidence drains its last
  reservation without issuing another. Quorum probes can check a matching
  prefix without storing the deferred loss. Continued replication also
  needs a stable leader and delivery.
- **Proven by finite induction in the reservation abstraction.** Joint
  decisions require separate majorities of both lists. A host may learn the
  new list before finalisation. An old-list
  promise cannot count towards its new-list threshold. An old majority
  must seal its old promise authority before the new list acts alone.
  An unsealed removed voter can still answer a stale host.
- **Pending Raft refinement.** Before proposing a fresh loss, the leader
  waits from the later of its local applied grant cutoff and its
  installation, within bounds for drift, wake error, watchdog latency
  and forced stop. Committing and applying an inherited decision does
  not rerun this wait. Maintenance-grant installation and missed
  revocation catch-up remain to be checked in the composed protocol.
- **Assumed.** Authenticated messages, a durable serialized control log,
  monotonic controller clocks that keep counting across process restart,
  and a supervisor that can stop protected execution within its configured
  time even when the daemon hangs. Real clocks and watchdog behaviour have
  to meet these assumptions before the default timings can be used.
- **Proven by finite induction in separate timing layers.** The
  ordinary proposal wait and the promise reservation each cover the
  forced-stop tail under their configured clock and supervisor bounds.
  Their composition with the Raft wire model is pending.
- **Pending.** The Raft refinement does not cover all membership and
  crash schedules. Timed recovery is inductive for the checked fixed
  rosters. Cross-epoch return is witnessed in a bounded recovery
  schedule and still needs a refinement for actual Raft admission.
  Native storage exclusion, mesh enforcement and wake behaviour still
  need acceptance on real machines.

In practice, subject to the model and native acceptance gates:

- **One control node.** If it goes down unexpectedly, hosts cannot distinguish
  its failure from their own isolation. They stop protected workloads about
  90 seconds after their last renewal and can start them again when the
  control node returns. An installation that protects workloads should run
  three control nodes.
- **Two control nodes.** If they lose contact or one goes down, a host can
  keep an already-running protected workload running with a valid promise
  from either voter. A host that reaches neither stops at its deadline.
  The pending-loss case follows the durable-pin rule above.
- **Three or more control nodes.** Hosts that can renew through the majority
  carry on. A host on an isolated minority side stops its protected workloads
  when it can obtain neither a renewal nor the required set of promises.
  The majority can replace them after the loss and fencing requirements are met.

A host that reaches no control node follows its own lease deadline. The
alternative of relying on what peer hosts can see is deferred until after
the phase 1 proofs (A11).

### Recovery by approval

When the control role has lost its majority and cannot get it back (one of two
control nodes is gone, or two of four), the survivors cannot commit a change
and cannot tell a dead peer from an unreachable one. Approval is therefore not
an ordinary change. It is a forced recovery in which the operator states which
machines are really down:

- The operator approves the recovery on one surviving control node, the
  **recovery node**. It shows what it would restart, and the approval lists
  the machines the operator states are powered off or disconnected.
- The recovery node acts only after every control node that is not on that
  list has acknowledged this recovery and this list. Before it replies, a
  survivor durably gives up its authority in the old epoch, so that it can
  never again help form a majority there, even after a crash and restart. A
  survivor that cannot be reached must come back or be added to the list by
  the operator. A control node takes part in at most one recovery of an
  epoch, its own included. A bare self-pledge does not count as taking part
  (D120). A control node that has pledged only to itself may convert once to
  a lower-ID candidate's authenticated, durable self-pledge for an otherwise
  identical manifest, before recording a receipt from another node or
  seeding. It persists the
  conversion before replying. A converted pledge can never become a
  self-pledge again.
- The recovery node boots the selected image under its own node ID, keeps
  the replayed state and makes itself the only control node (D123). It starts a new
  **recovery epoch**, revokes the mesh keys of the listed nodes and carries
  out the failover. The survivors that acknowledged join it as new members.
- The epoch is a number kept with the cluster's identity in the cluster state
  and on every node, and every message between nodes carries it. A node from
  an older epoch is refused and told to [rejoin](#a-node-returns).
  Recovery slice 5 temporarily refuses all control-port traffic after
  switching epochs, including traffic from survivors. Slice 6 opens
  cleanup-gated rejoin so survivors can receive new credentials.
- If the operator lists a machine that is in fact running and only
  unreachable, both sides may run the same workload until they reconnect,
  because that machine may be holding promises. Canaveral cannot rule this
  out, and the approval prompt says so. A volume whose engine excludes the
  old writer is still protected.

At installation, the Canaveral CLI generates an Ed25519 recovery key pair
on the operator's machine (D124). It writes the private key to a mode-0600
file for the operator to move offline, so the private key never reaches a
node. Nodes retain only the public key in replicated state and in each
control node's durable local state. The CLI signs the installation ID,
epoch, candidate ID, exact lost and survivor lists, creation time, expiry
and nonce. Each survivor verifies the signature and binding against its
durable state and records refusals of expired or replayed approvals.

Losing the private key makes recovery by approval impossible. Rotate the key
while the cluster is healthy with normal operator authentication and a
signature from the current key. Installations without a key must create one
while healthy before they can use recovery by approval.

`canaveral setup` creates the key for an operator account once setup
succeeds. `canaveral recovery-key create` creates one for an installation
that predates this. Both refuse to overwrite an existing file and send only
the public key, which an installation registers once. `canaveral
recovery-key rotate` signs the new public key, the installation ID and a
fresh nonce with the current key; the cluster refuses a reused nonce and a
stale revision. `canaveral recovery-key show` prints only the fingerprint.
When the installation refuses the public key, the CLI keeps the key file it
wrote and reports its path; it never deletes a key file. `--recovery-public-key`
on setup and `--public-key` on create register a public key generated on
another operator machine, and write no file.
`canaveral recovery-key verify` recomputes the public key from the private
key in a file, without following a symlink, and compares it with the
registered key. It is supported only on Unix and refuses elsewhere.
`canaveral recovery-key approve` signs a recovery manifest with the key in
such a file, on Unix and without any connection, and refuses a manifest no
survivor would accept. An approval is valid for at most an hour. Each
survivor takes in a nonce once. Sending the same approval again returns the
same receipt, and a refusal of an approval with a valid signature is recorded
on the survivor. Taking in an approval changes nothing else, and recovery by
approval stays disabled in this build.
Until a public key is registered, each survivor refuses to pledge or
acknowledge recovery, so an existing installation upgraded without a key
cannot recover by approval.

Phase 1 refuses recovery when two of three control nodes are lost, because the
single survivor may lack a write the cluster has already acknowledged (D119).
If the selected frozen log or its snapshot shows a maintenance hold that may
still be live and is within the certified clock-loss bound, recovery waits
through its drift-adjusted deadline and stop tail even when every holding host
is fenced. Recovery refuses a hold beyond the bound unless the approval lists
every holding voter or host-only node as powered off or disconnected. With that
approval it skips the uncertified hold and still observes the ordinary wait
(D121).

### A node returns

A node that was recorded as lost, or that comes from an older epoch, is let
back in automatically, and its old data is kept (D32):

- It cannot use the mesh, because its key is revoked. It returns over the
  same authenticated TLS path a joining node uses, proving its node identity.
- It returns as a new incarnation of the node. Commands addressed to its
  earlier incarnation are rejected, however late they arrive.
- It reports what it still runs. It stops every workload the cluster state
  does not currently assign to it and detaches its volumes, and it is given a
  new mesh key and its roles only after it has confirmed that against the
  current revision of the cluster state. Until then nothing found on it is
  treated as current. Leftovers of ephemeral
  environments are swept.
- A control node from the current epoch catches up from the others. A node
  from an older epoch discards its copy of the cluster state and joins as a
  new member.
- Its old copies of volumes are never deleted automatically. They are kept,
  marked as stale copies and left unattached, until the storage engine has
  resynchronised them from the current copy or the operator discards them.

### What phase 1 must prove

Before any stateful workload is failed over with real data, the model of the lease protocol
passes its checks, including the forced recovery and the return of a node,
and the following are shown with a stateless VM, on both Macs and Linux, with
timestamps from both sides. Items 1, 2 and 4 to 10 may be shown with Linux
hosts in virtual machines on one Mac (D106). Item 3 on a Mac, item 11, and
every item with a Mac host running Apple virtualisation need real machines.
Until the whole list has passed, stateful failover runs only in the lab with
disposable data. That is enough to finish a project, but no installation may
turn it on for real data:

1. Three control nodes, one host powered off: the replacement runs within the
   stated time.
2. A host cut off from the network but still running: its supervisor stops
   the workload before the replacement starts. Repeated with the daemon
   paused and with the daemon killed.
3. A host put to sleep past its deadline and woken: the workload was paused
   before sleep, does not run on waking, and the node has no mesh access.
4. A deposed leader that still receives a host's heartbeats renews nothing,
   and the host stops on time.
5. Control nodes that lose and regain the leader in turn, and a split in
   which messages pass in one direction only: no host keeps a workload that
   was replaced.
6. A leader change and a change of control membership inside one lease
   period: no node is recorded as lost early.
7. Two control nodes split from each other with no pending loss pin: both
   keep running and nothing is failed over. Repeat with a pin to show
   that only the affected host has to stop. One control node is then
   powered off, recovery is approved on the other,
   and when the first is switched on again it rejoins by itself and no
   duplicate remains.
8. Two of four control nodes lost and recovery started on both survivors: at
   most one proceeds. A survivor that crashes after acknowledging a recovery
   cannot help form a majority in the old epoch when it restarts. A returning
   node from the old epoch is refused until it has rejoined and confirmed its
   cleanup, and a command sent to its earlier incarnation is rejected.
9. An ingress or relay node that misses a revocation stops forwarding when
   its own lease runs out, and applies the revocation before it forwards
   again.
10. A single control node stopped for planned maintenance: no host stops a
    workload. A crash before the maintenance lease is committed, or before a
    host has acknowledged it, leaves every lease as it was. Stopped without warning for longer than the lease: protected
    workloads stop and are started again on its return.
11. A soak test on an ordinary home network with the default timings and no
    false failover.

Stateful failover additionally needs each storage engine's writer
exclusion shown the same way.

Failover, volume attachment and the deletion of persistent data are the places
where Canaveral stays strict and never guesses (D18).

## Networking

### Mesh

Canaveral builds its own encrypted overlay between its nodes when they join
(D10). It carries control traffic, storage traffic and workload networks, and
it works across home networks, offices and cloud machines without the operator
arranging a VPN.

The overlay is WireGuard, managed by Canaveral (D25). A Linux node uses the
kernel's WireGuard. A Mac runs a userspace WireGuard inside the daemon. The
control role holds every node's public key and known addresses, tells each
node which peers to accept, and rotates and revokes keys. No operator edits a
WireGuard configuration.

Nodes connect directly where they can. Each node learns its own outside
address from a node it can reach and tries to open a direct path to its
peers. Where that fails, a reachable node relays (D26). It passes on the two
nodes' own WireGuard packets as they are, so it cannot read them; traffic is
not routed through the relay's own tunnel. An installation therefore needs at least one node that
the others can reach: a public address, a forwarded port, or the same local
network. A small control-only node on a cloud machine fills that role and is
also the tiebreaker for a two-machine installation. Canaveral does not depend
on a relay or discovery service run by anyone else.

A joining node cannot use the mesh yet. Its join token names a reachable
control node and that node's public CA certificate. The first exchange runs
over an ordinary TLS connection to that node. Each control node keeps its own CA
private key locally and publishes its public CA certificate to the replicated
trust bundle. The issuing control node is recorded when activating a node.
Node certificates are short-lived. Removing a control node or taking away its
control role drops its CA in the same commit (D34). Peers need the updated
bundle before accepting certificates issued by a new control node.

A member advances automatically when a majority of its last verified
control set signs the next checkpoint. A sole voter is a majority of one,
and operators can see which members have confirmed the current set.
Someone holding the first node's CA key could mislead a member that was
offline since before the installation grew (D35).

### Workload networks

Each project gets a private network that spans the cluster. Workloads in a
project reach each other by stable name on any node. Networks of different
projects and organisations are separate by default. Control commits distinct
IPv4 prefixes for projects and a separate slice within each prefix for each
host incarnation. Hosts route those slices over the existing WireGuard mesh
with project filtering on both ends (D38).

Service names give all ready and reachable replica addresses in the project.
The resolver lists local replicas first and rotates each group independently
for each querying attachment and name (D39). Bounded DNS over TCP carries a
full answer of up to 32 addresses when UDP would truncate it (D40).

The single-voter executor reads committed project endpoint and prefix evidence
from a dedicated snapshot path with no ReadIndex. It admits eight active
projects per node, with one request per project every 700 ms and 64 accepted
reads per node per five seconds (D42). Multi-voter reads need proof of current
authority and applied clock freshness within the consumer margin. That proof is
deferred beyond 0.10: until then service names need a single-voter control
cluster.

An ephemeral environment starts with no route to its node, to other
environments or to the mesh. A request states the access it needs (public
internet, named project services, a tunnel to the lease holder), within what
the project allows.

### Ingress

Canaveral runs its own ingress on the nodes the operator chooses (D16). A
route attaches a hostname or a TCP port to a service or to a port of an
environment, and Canaveral handles routing and TLS certificates. Every route
has one of three audiences: public, signed-in members of the project, or
mesh-only. A preview of an agent's work is an ordinary short-lived route.

For installations with no public address, a **tunnel provider** publishes a
route through an external edge instead. Providers are adapters behind one
interface.

The project connection cap applies across the installation (D49). The
control role commits equal per-node shares across a project's ingress nodes.
The lowest node ID receives the remainder. A lone node receives the entire
cap. During a change, retained nodes continue at the smaller of the old
and new shares. New nodes wait until incompatible grants expire. A reduced
cap takes effect once those grants fit the new split. Uneven traffic can
exhaust an individual node's share while another node still has room. The
route reports that refusal to the project.

A public HTTPS route reserves a name when control verifies the project's
generation-bound DNS TXT record at `_canaveral.<hostname>` (D53). Pending claims consume capacity in
their own project. All verified names share the operator's reserved web
listeners on allowlisted addresses (D54). Each name has one managed
certificate order for its selected ingress nodes. Control rechecks DNS
before ordering or renewing, commits order attempts against rolling limits,
and encrypts private keys before committing them (D55–D58). The CLI uses
the public HTTP API (D59).

The ingress engine and the first tunnel provider are
[adopted defaults](#adopted-defaults) (A3).

## Storage

Storage is a first-class resource that any node can provide, separate from
compute, so that a workload can run wherever there is room while its data
lives elsewhere (D5).

| Resource | What it is | Notes |
| --- | --- | --- |
| **Volume** | A block device or filesystem for VMs and containers | Local to a node, served to another node over the mesh, or replicated between nodes |
| **Image** | A VM disk, container image, device image or model | Stored once, distributed to the nodes that need it, cached and garbage-collected |
| **Bucket** | S3-compatible object storage | Created per project with its own keys |
| **Database** | A managed database instance: PostgreSQL, SQLite, Valkey or MariaDB (D135) | Created per project with credentials, backup and restore |
| **Share** | A network filesystem (NFS, SMB) | Created per project, mountable by workloads and by devices on the mesh |

Database declarations and their optional service binding are committed project
resources. The database name is a lowercase DNS label unique in its project.
Project owners and members may create and bind a database. Viewers may list,
read and watch it. A binding can reference one permanent service in the same
project. Deletion of a bound service is refused until the database is unbound or
rebound. The declaration and binding express desired state.

For each storage role the operator says which nodes contribute and how much.
A volume has a placement policy: one copy on a named node, one copy anywhere,
or several copies on different nodes. Only volumes with more than one copy, or
with a copy that survives the lost node, allow failover, and only when that
copy is in sync and its engine can exclude the old writer (see
[what can fail over](#what-can-fail-over)).

Managed database records, commands and receipts require SQLite schema and state
format 57, snapshot marker `CNVSNP45`, and store ALPN `canaveral-store/33`
(`canaveral-store/33-vm-dispatch` for protected VM dispatch). Raft format 47
and frame magic `CNVV` are unchanged. A local upgrade reseals previously
stored snapshots inside the schema migration. Mixed versions cannot replicate
across this format boundary.

**Backup** is separate from replication. Any volume, bucket or database can be
backed up on a schedule to another node or to an external S3 target, and
restored to a new resource.

**Engines are pluggable** (D7). Each storage kind has one interface (create,
attach, snapshot, replicate, back up, restore, report health) and at least one
engine behind it that Canaveral installs and runs itself. An operator can
choose another engine or point Canaveral at storage they already run. The
first engine for each kind is an [adopted default](#adopted-defaults) (A3),
confirmed or replaced by the real-hardware trial of the
[project](#build-order) that builds it.

Macs cannot run most of these engines natively. A Mac contributes storage
through a Linux VM that Canaveral runs for that purpose, or contributes
compute only.

## Capacity and scheduling

The operator sets, centrally, what each node provides and how much (D1, D13):

- **Roles**: which workload kinds and engines the node offers (VMs,
  containers, mobile devices, browsers, models, each storage kind, ingress).
- **Budgets**: how much CPU, memory, disk and GPU each bucket may use on that
  node, and how much stays free as headroom for the machine itself.

Budgets are edited from the dashboard, the CLI or config files and live in the
cluster state. A node has no local configuration beyond its identity and how
to reach the cluster.

Each node has one capacity ledger. Every workload reserves from it before it
starts, whatever its kind, so two workloads can never be promised the same
memory.

- **Permanent workloads** reserve from the node's permanent budget when they
  are placed and keep the reservation while they exist.
- **Ephemeral requests** queue for the ephemeral budget. The queue is durable,
  ordered by priority and fair between projects, and every request has a
  deadline and can be cancelled.
- **Quotas** bound what an organisation and a project may hold and how much
  they may have waiting.
- **Preemption** (D13): a request may be marked preemptible. A preemptible
  environment can be stopped early, with notice, when a permanent workload
  needs the capacity to fail over or when a higher-priority request arrives.
  An environment that is not preemptible keeps its allocation until its
  deadline.
- **Failover reserve.** The two budgets are limits on one ledger, not separate
  pools. The operator may let permanent workloads that are failing over take
  a stated part of a node's ephemeral budget, which is what preemptible
  environments make room for. Without a reserve, a failover needs free
  permanent budget on the target node. Only preemptible environments may
  occupy the reserve (D76), so a failover is never blocked until a
  non-preemptible environment's deadline.

CPU architecture is a hard placement constraint: a workload runs only on a
node whose architecture matches its image. GPU and unified memory are
scheduled explicitly, as their own budget, not inferred from CPU and memory.

## The ephemeral bucket

Four kinds of environment (D4):

| Kind | What the holder gets | Runs on |
| --- | --- | --- |
| **Linux sandbox** | A disposable Linux machine with a shell, files and controlled network | A microVM: Firecracker on Linux nodes, Apple virtualisation on Macs (D28) |
| **Desktop** | A Linux, macOS or Windows desktop driven by screen, input and accessibility | Linux desktops anywhere; macOS on Macs; Windows on Linux nodes |
| **Mobile device** | An Android emulator (phone, tablet, Wear OS or Android TV) or an Apple simulator (iPhone, iPad, Apple Watch, Apple TV or Vision Pro) (D136) | Android on Linux or Mac nodes; Apple devices on Macs |
| **Browser session** | A real browser driven through an automation API | Linux or Mac nodes |

### Lifecycle

```text
request ──▶ waiting ──▶ admitted ──▶ ready ──▶ released | expired | preempted ──▶ destroyed
   │           │
   │           └─ cancelled | deadline passed
   └─ refused (over quota, nothing can ever satisfy it)
```

1. A client holding a project key sends a request: the kind, what it should
   run, its size, how long it is needed, the access it needs, a priority and
   whether it may be preempted. The request carries a client-chosen ID, so
   sending it twice returns the same request.
2. The request waits until a node has room, then becomes a lease with a
   deadline and a key valid only for that environment.
3. The holder uses the environment through the [capabilities](#reaching-into-a-target),
   renews the lease if it needs longer, and releases it.
4. On release, expiry or preemption the environment is destroyed and its
   capacity returns to the budget. If the node cannot confirm the destruction,
   it keeps trying, and a sweep removes anything that outlives its lease.

A sandbox can also leave and re-enter `ready`:

```text
ready ──▶ paused ──▶ waiting to resume ──▶ ready
             └──────────────┴─ released | retention ended ──▶ destroyed
```

**Pausing.** A Linux sandbox can be paused and resumed, from its first version
(D137). How it works is the lead's default: pausing stops the machine and gives
its CPU and memory back to the budget, while its disk stays and still counts.
Resuming brings the files back as they were, on the node where it was paused,
and waits in the queue when there is no room. Keeping running programs in
memory is not promised. Only the holder can resume.

While a sandbox is paused, its lease deadline and maximum lifetime do not run;
a separate retention deadline does. It keeps running while a resume request
waits for room, and the sandbox is destroyed when it passes, which also ends the
request. The holder can release the sandbox in either state. Once the resume is
admitted, the retention deadline ends and a new lease deadline starts. How long the retention is, is an
[open decision](#open-decisions). The VM drivers can pause a machine, but
holders cannot: no request, state or deadline for it exists yet. The other
kinds are not paused.

### Saying what you want

A request is free-form within the project's quota (D17). It can name any
image, device model or OS version available in the installation and any size.
A project may also keep named templates as a convenience (a saved request with
defaults), but a template is never required and is not a permission system.
Organisation and project policy limits what is allowed: maximum size and
lifetime, which image sources may be used, which network access may be asked
for.

### Isolation

An environment is isolated from its node and from every other workload by a
virtual machine boundary, not by a shared kernel. One platform cannot do this:
an Apple simulator is an ordinary process of the Mac's user, with that user's
files and network, and cannot be fenced from the Mac. A simulator on a Mac
node is therefore a **shared-host** workload: it is offered only when the
node's operator opts in, only for code the organisation trusts, and never as
if it were isolated. A node that offers shared-host workloads must hold
nothing they could use against the cluster beyond the node's own identity.
A Mac that offers simulators serves one organisation (A5). Running simulators
inside macOS guests would isolate them properly, but Apple allows two guests
per Mac, so it is not the default.

## The permanent bucket

Four kinds of workload (D3), plus the [storage](#storage) resources:

| Kind | Notes |
| --- | --- |
| **Linux VM** | With or without a desktop. Any node. |
| **macOS VM** | Macs only, at most two per Mac at a time. Apple's macOS licence sets that limit and restricts offering macOS guests to others as a service, so an operator who serves several organisations must check the licence. |
| **Windows VM** | Linux nodes with KVM. The operator supplies the licence and install media. |
| **Container or service** | One or more containers with ports, volumes, health checks, a restart policy and a replica count. Containers need a Linux kernel, so a Mac runs them inside a Linux VM. On a node shared by several organisations, each organisation's containers run inside that organisation's own VM; on a node dedicated to one organisation they run directly (A4). |
| **Model** | A model served as a long-lived endpoint (see [models](#models)). |

Every permanent resource has a desired state in the cluster. Reconcilers keep
reality matching it: they start what should run, restart what crashed, move
what must move and report what they cannot fix.

### Three ways to edit the same state

The owner asked for both imperative and declarative use, with GitOps (D12). The
Terraform provider that D12 also named is no longer planned (D134).

- **Directly**: the dashboard, CLI and API create and change resources one at
  a time.
- **Stack files**: a file describes a set of resources for one project. The
  CLI applies it and can export the current state back to a file.
- **GitOps**: a project is linked to a repository and path. Canaveral applies
  the stack files there when they change and reports drift.

All three write the same resource model through the same API. A resource
records which of them manages it, so that a change made in the dashboard to a
resource managed from git is reported as drift, not silently overwritten.

## Reaching into a target

Clients reach into a target through **capabilities**: one contract each,
identical for every kind of target (D15).

| Capability | Operations |
| --- | --- |
| Files | list, stat, read, write, upload, download, delete |
| Terminal | open, attach, resize, write, reconnect, close |
| Commands | run, inspect, cancel |
| Display | open a view, receive frames, close |
| Input | pointer, keys, text, gestures |
| Accessibility | tree, query, act |
| Apps | install, launch, terminate, list |
| Network | tunnel, forward |
| Lifecycle | start, stop, restart, snapshot, restore |

A target advertises which capabilities and operations it supports. A client
uses the same call on every target, and an unsupported operation returns one
stable error, never a platform-specific one.

Three ways a target implements them:

1. **The Canaveral guest agent.** One agent, written in Rust and built for
   Linux, macOS and Windows, runs inside a VM, speaks one protocol to its node
   and implements every capability the platform allows. This is the full
   experience.
2. **A host-side adapter**, for targets that cannot run an agent. Android
   emulators, Apple simulators (every type in D136) and browser sessions get an adapter in their
   driver that presents the same contracts.
3. **Standard protocols as a fallback.** An image without the agent still
   works with reduced capabilities, provided it runs the standard service and
   accepts a credential: shell, commands and files over SSH, display and input
   over VNC or RDP. Canaveral injects the credential at first boot where the
   image supports that, and otherwise the user supplies one. Users can
   therefore bring most existing images without rebuilding them.

Capability traffic goes through the API and the target's node, so a client
never needs a network route to the target to use a capability. Traffic to
what a workload serves is separate and goes through
[workload networks and ingress](#networking).

A person's own device reaches what a workload serves in **client mode**
(D126): an authenticated outsider that consumes workloads without joining
the node network. Project owners and members, and project keys with
`client:connect`, reach ports marked `clients: true` through streams in
the API first (D127 to D130); see [client mode](client-mode.md).

In 0.10, capability routes reach environment leases only (D102). A permanent
virtual machine target needs its own reviewed API change first: a route, a
credential, and its lifecycle as intents on Compute's desired state. The
daemon's internal target key has a lease variant only, so that a virtual
machine variant can be added later. See
[lease capability routes](../src/core/access/capabilities/guide.md#lease-capability-routes).

## Models

A model is a managed service (D20). A project picks a model and an engine.
Canaveral places it on a node with a suitable GPU or memory budget, downloads
and verifies the weights, keeps it running and exposes an OpenAI-compatible
endpoint with per-project keys. A model can unload when idle and reload on
demand so that it does not hold a GPU it is not using. Engines are pluggable
like every other engine; the first one is an
[adopted default](#adopted-defaults) (A3). There are no one-off model jobs.

## CI/CD

**Not planned.** On 23 December 2026 the owner canceled this work (D134). The
design stays here in case it returns; do not build it.

Canaveral would serve CI/CD in two ways, and the user chooses (D21):

- **Runners for GitHub.** Canaveral registers short-lived, single-job runners
  with GitHub Actions. Each job gets a fresh environment that is destroyed
  afterwards. Workflows stay in GitHub and Canaveral is the compute. The
  integration is an adapter, so other CI systems can follow.
- **Canaveral pipelines.** A pipeline is a graph of steps. Each step runs in
  an ephemeral environment and may produce artifacts, deploy to permanent
  resources or call another pipeline. Pipelines are built visually from blocks
  in the dashboard and stored as files, so they can also live in git. There
  is one documented file format, which the block editor reads and writes
  without loss (A10). A
  pipeline is triggered by a repository event, a schedule, the API or a
  person.

Both use the same queue, quotas and environments as any other ephemeral
request.

## Identity and tenancy

An installation can host several organisations that must not see or affect
each other (D11).

```text
Installation
└── Organisation            isolation boundary; quotas; members
    └── Project             resources, keys, quotas, private network
        └── Resource        VM, container, volume, bucket, lease, route, ...
```

| Identity | What it is | Authority |
| --- | --- | --- |
| **Operator** | A person who runs the installation | Nodes, roles, budgets, engines, organisations. No access to an organisation's data by default. |
| **Member** | A person in an organisation | A role per project: owner, member or viewer |
| **Project key** | A credential for an automation, such as an agent or a script | Scoped to one project and to named actions |
| **Lease key** | Issued with a lease | That one environment, until the lease ends |
| **Node identity** | Issued when a node joins | Lets the node take part in the cluster; grants nothing in the API |
| **Client** | An enrolled device of a member, or of a project key with `client:connect` (D126 to D131) | Proves who connects to a port marked `clients: true`; grants nothing by itself |

People sign in with local accounts first; OpenID Connect follows, so that an
organisation can use its own identity provider (A7). An operator who needs to
read an organisation's data takes a break-glass grant that is recorded and
visible to that organisation (A9).

Workloads get their secrets from a **secret** resource that
belongs to a project. Secrets are encrypted in the cluster state and injected
when the workload starts, and no external secret manager is required (A8).

A credential valid at one level grants nothing at another. Isolation between
organisations applies to scheduling (quotas and fairness), networking
(separate networks), storage (separate keys and volumes) and placement.

## How Canaveral behaves under uncertainty

Self-healing is the default (D18):

- Every mutating API call accepts a client-chosen ID and is safe to send
  again. A lost reply is retried, not parked for a person to resolve.
- Reconcilers run continuously. A workload that should exist and does not is
  started; one that exists and should not is removed.
- Each node sweeps for leftovers of ephemeral environments (processes, scratch
  disks, device instances) that no resource in the cluster state claims, and
  removes those it can prove it created. A node sweeps only against cluster
  state it has confirmed is current. The sweep never removes persistent data:
  a volume, bucket or database is deleted only on a deletion recorded in the
  cluster state.
- Capacity is recovered automatically once a node confirms a workload is gone.
  If a node is lost, its reservations are released when the node is fenced.

Canaveral stops and asks only for:

- failover without quorum;
- attaching a volume that may still be attached elsewhere;
- deleting persistent data, or anything it cannot prove it created.

Every such stop appears as a named condition on the resource with the choices
available, in the dashboard and the API.

## Clients and the API

The daemon exposes one versioned API and nothing else (D14). It is
resource-oriented: every kind of resource is created, read, changed, listed,
watched and deleted the same way, and streams (terminals, display, logs,
events) use one streaming transport. The API is HTTP and JSON described by
OpenAPI, with WebSocket for streams (A6). The API description is the contract
against which the SDK is checked and from which the reference documentation
is generated. It is assembled from `src/core/api/root.yaml` and one fragment in
each owner's local `api/` directory (D105). The daemon serves the contract it was built with at
`GET /api/v1/openapi.json` to signed-in callers only, and an anonymous request
gets 401 (D87). The document describes the build, not the node's enabled roles
or features. `canaverald --openapi` prints the same bytes offline (D86).
These are the two discovery interfaces, and both return the generated
`src/core/api/openapi.json` byte for byte; `canaveral openapi` prints what the route
returns. The server's wire types and handler traits, and the SDK's route table
and methods, are generated from the contract (D98). The
[API contract guide](api-contract.md) describes the fragments, the generated
files and the extension keys, and [extending the core](extending.md) traces one
operation from its fragment to its handler, the SDK and the CLI.

There is one SDK, written in Rust (`src/sdk/rust`, D72). Every first-party client
reaches the API only through it: the Console, the CLI and the MCP
server. No client builds its own HTTP or WebSocket requests, so
transport, credentials, retries, errors and streams behave the same
everywhere, and an operation a client needs is added to the SDK first. The
operation identifier in the API description is the common name of a method.
An SDK for another language is a binding over the Rust SDK, not a second
implementation.

The dashboard is the Console: a native application written in Rust with GPUI
(D73). Where this document says "dashboard", it means the Console. The CLI,
Console and daemon live under `src/apps/`. The core libraries are grouped
under `src/core/` by access, cluster, compute, networking and storage. Each
crate keeps its manifest, Rust entry point and tests. The SDK lives under
`src/sdk/rust/` and Canaveral OS under `src/os/`. Project-wide guides live
under `docs/`. Build, CI, rehearsal and release tools live under `tools/`
(D105). See the [technical guide](project-guidance.md) for the area guides.

| Client | Language | Notes |
| --- | --- | --- |
| **Console** | Rust and GPUI (D73) | `src/apps/console`, shown as Canaveral Console. A native desktop application that talks only to the API, through the SDK. Its supported platforms are set when it is built and run on each (principle 8). Covers both buckets, storage, nodes and budgets, the queue, live screens and administration. |
| **SDK** | Rust (D72) | `src/sdk/rust`. Checked against the API description, with helpers for streams. The only way a first-party client reaches the API. |
| **CLI** | Rust, separate program (D50) | `src/apps/cli`. `canaveral`, for operators and scripts. Built on the SDK. |
| **MCP server** | Rust, separate program (D50) | Lets coding agents request and drive environments through the public API. Built on the SDK; it ships inside the `canaveral` program today. |

## Implementation

- **Core**: Rust, one binary, no runtime to install (D14). It contains both
  roles, the cluster state, the mesh control, the drivers and engine
  supervision. The implementation reading of D50 keeps local node commands in
  `canaverald`: serve, install and uninstall, enrolment, local status and
  recovery, version, state-format and contract probes, and local worker entry
  points. These start or provision the API, use a node protocol, or operate on
  local files and processes. `canaverald --openapi` prints the build's
  contract, the same bytes the API serves, without configuration, credentials,
  state or services (D86). Commands for a running installation belong in
  `canaveral` and use the public API.
- **Apple virtualisation**: Swift, the native language of Apple's framework
  and of the existing package that has booted real guests. A helper process
  the Apple VM driver supervises.
- **Guest agent**: Rust, one codebase, built for Linux, macOS and Windows.
- **Everything visual**: Rust with GPUI, in the Console (D73). It is a native
  application that ships separately from the daemon (D50) and reaches the API
  through the SDK like every other client. The daemon embeds and serves no
  interface. There is no web client: the TypeScript dashboard and SDK were
  removed on 15 December 2026, before the Console existed. The daemon still
  requires its configured origin scheme to match the listener scheme and sets
  Secure on session cookies only when the listener uses TLS.
- **Third-party engines** are separate processes that Canaveral downloads at
  pinned, verified versions and supervises. They are not linked into the
  binary.

The domain owners are crates named `canaveral-domain-<owner>`, in the order of
D84: `canaveral-domain-access` above `canaveral-domain-environment`, above
`canaveral-domain-compute` and `canaveral-domain-container`, above
`canaveral-domain-network` and `canaveral-domain-storage`, above
`canaveral-domain-cluster`, above `canaveral-domain-identity`, above
`canaveral-domain-foundation`. Each links only owner crates below it, and CI
refuses an upward, sibling or coordinator edge. The transaction coordinator,
`canaveral-domain`, sits above every owner crate. The daemon, `canaverald`, composes the owner crates and the
coordinator and binds each owner's ports to its adapters.

The foundations chosen so far:

| Part | Linux node | Mac node | Decision |
| --- | --- | --- | --- |
| Cluster state | The openraft library with SQLite, inside the daemon | The same | D24 |
| Mesh | WireGuard in the kernel | WireGuard in userspace inside the daemon (GotaTun) | D25 |
| VMs and desktops | QEMU with KVM, driven directly by the daemon, not through libvirt | Apple's Virtualization framework through the Swift helper | D27 |
| Windows VMs | QEMU with UEFI firmware and a virtual TPM | Not available | D27 |
| Linux sandboxes | Firecracker | Apple's Virtualization framework, direct kernel boot | D28 |
| Containers | containerd with runc | containerd with runc inside a Linux VM | D29 |

Two cautions follow from these choices. openraft is still before version 1.0
and may change its interfaces between releases, so the daemon pins a version
and keeps it behind one internal interface. Firecracker runs Linux guests
only and has a deliberately small set of devices, so a sandbox that needs
more than a disk, a network and the agent channel runs under QEMU instead.
Both choices sit behind the driver interface and can be revisited with
measurements.

## Installation and updates

Two first-class routes (D22):

- **Install command.** One command on an existing Mac or Linux machine
  installs the binary as a service and either creates an installation or joins
  one.
- **Canaveral OS.** An image that turns a spare Linux machine into a node:
  flash it, boot it, join it. It has two system slots, updates by writing the
  inactive slot and falls back if the new one fails to boot.

In both cases the cluster updates its own nodes, one node at a time, and only
with signed builds: releases for nodes set up with the install command, and
[track builds](#update-tracks) for Canaveral OS. A node is drained first where its workloads allow it, and an update
that fails its health check is rolled back. Engines are updated the same way,
separately from the daemon.

### Update tracks

Canaveral OS nodes follow one of three tracks (D138). The three tracks are the
owner's decision; the rules in the table are the lead's defaults:

| Track | A new build appears | A node installs it, unless configured otherwise |
| --- | --- | --- |
| **Dev** | After every merge to `main` that changes the OS or Canaveral | At once |
| **Nightly** | Once a night: the newest dev build that passed the longer lab test | In a time window at night |
| **Stable** | When the owner approves a nightly build | After approval |

A build moves from dev to nightly to stable without being rebuilt, so the build
that was tested is the build that is installed.

**Nodes pull; nothing pushes to them.** The repository is public, so no
workflow, pull request or outside service gets a way in to a node. A node looks
for builds itself and accepts only one that is signed and belongs to its track.
Builds are public downloads and hold no private keys, host names or other private data.

What a node trusts (lead's default):

- **Signing happens after the merge,** in a protected workflow that runs only
  for `main`. A pull request or a fork cannot start it, reach the signing key or
  publish to a track.
- **The image carries the public keys** it accepts. Replacing a key takes an
  update signed with one the node already trusts.
- **Each track has a signed index** that names the platform, version and digest
  of its newest build and has an expiry date. A node refuses an index that is
  expired, older than the last one it accepted, or meant for another track or
  platform than its own, and a build whose digest differs.
- **Going back stays local.** When a new build fails its health check, the node
  returns to the slot it came from without asking anyone. That is not an older
  build offered from outside, which it refuses.

A track decides which build is offered. The node, or the cluster it belongs to,
decides when to install it, and drains the node first as described above. Track
builds are not public releases: dev and nightly need no approval, stable needs
the owner's, and a public release still needs the tag of D93.

This is the design. OS prototype images are still built by hand and unsigned,
and no node follows a track yet. The two-slot update and rollback have been
shown in the lab; see [Canaveral OS](../src/os/README.md).

## Existing code

The owner decided to start the core fresh in this repository and port what has
proved itself, with no compatibility promise for 0.x (D19). On 14 December
2026 the owner decided that release 0.9 leaves `main` now instead of staying
until its replacement exists. The kept parts are ported and the rest is
deleted. The reference copy is tag `v0.9.0`, and logic still to be ported is
read from there. Later fixes to the deleted code are in the history of `main`
up to commit `740d1e6d`.

| Disposition | What | Why |
| --- | --- | --- |
| **Port** | Swift virtualisation package (`VirtualMachines/`, moved on 2026-12-15 to `src/core/compute/backends/vm/providers/apple/helper/`, beside the driver it serves) | Booted Linux guests on real hardware; becomes the Apple VM driver's helper. Its 0.9 products (the runner `CanaveralVMRunner`, the `CanaveralMachines` library, the manager apps and the configuration check) were deleted on 2026-12-15 by owner decision; the VM helper, `CanaveralVMCore` and the macOS guest helpers stay |
| **Port** | Apple ownership helper (`src/core/compute/backends/vm/providers/apple/ownership`) | Used in the real-hardware Apple trials; becomes part of the Apple VM driver |
| **Ported** | Mobile lease supervisor (`src/core/compute/backends/mobile/native`) and the Android and iOS lease logic from `coordination/src/providers/`, now `src/core/compute/backends/mobile` | No real lease has run through it, the daemon does not call it yet, and the device capability operations are not ported (D70); see [mobile drivers](../src/core/compute/backends/mobile/guide.md) |
| **Ported** | Rust guest agent and wire protocol (`crates/guest-agent`, `crates/guest-protocol`) | Ran in real Linux guests. Its vsock channel, Linux boot and workspace disk checks moved into `src/core/compute/backends/vm/guest-agent` and `src/core/compute/backends/vm/guest-agent/protocol`, which have not booted a guest yet. [What was ported and dropped](../src/core/compute/backends/vm/guest-agent/guide.md#release-09-agent) |
| **Port** | Image builders (`tools/`, `src/core/compute/backends/vm/boot`) and Canaveral OS (`src/os`) | Still needed; Canaveral OS becomes first-class |
| **Ported** | Capability contracts (`coordination/src/protocol/capabilities` in the reference copy) | The same idea, restated as part of the API: the contract is now in `src/core/api/openapi.yaml` (`96d0422a`, #271). See [capability contracts](../src/core/access/capabilities/contracts.md) |
| **Deleted 2026-12-15** | Dashboard (`dashboard/`) and the TypeScript SDK (`sdk/typescript`) | First kept as the TypeScript client on the new API, then removed by D73. The Console in `src/apps/console` replaces the dashboard and the Rust SDK in `src/sdk/rust` replaces the SDK. Its Node gateway (`coordination/src/dashboard.ts`) was deleted on 2026-12-14. The last commit with both is `16062282`. |
| **Deleted 2026-12-14** | TypeScript controller, host, CLI and tests (`coordination/`), with its `Dockerfile`, `compose.yaml` and scripts | Replaced by the Rust core; read for behaviour and edge cases |
| **Deleted 2026-12-14** | Rust runner path (`crates/apple-satellite`, `runner-client`, `execution-core`) | Its job merges into the host role |
| **Deleted 2026-12-14** | Model executor (`crates/model-execution`; its `socket_owner` sources moved to `crates/mobile-native`, now `src/core/compute/backends/mobile/native`), libvirt guardian (`crates/libvirt-native`) | Useful logic for engine supervision and the KVM driver |
| **Deleted 2026-12-14** | Host installer (`crates/host-installer`), signed update code | Useful logic for install and updates |
| **Deleted 2026-12-14** | Windows guest worker (`coordination/src/guest/windows`) | No recorded run on real hardware; informs the agent's Windows build |
| **Deleted 2026-12-15** | Node guest worker (`crates/guest-agent/worker.ts`) and `seven-agent` service (`VirtualMachines/LinuxAgent`) | Duplicates, leftovers or out of scope |
| **Deleted 2026-12-14** | Both model job APIs (`/v1/jobs` and `/v1/model-jobs`); Hyper-V provider; runner enrollment; the two-ledger mapping; legacy migration fixtures (`fixtures/`) | Duplicates, leftovers or out of scope |
| **Deleted 2026-12-14** | Kubernetes node deployment and the other manifests in `deploy/`; the built dashboard copy in `canaveral/web`, with the 0.9 schemas and Android transfer helper beside it; `examples/` | Duplicates, leftovers or out of scope |
| **Deleted 2026-12-14, not ported now** | Qualification records and tooling (`qualification/`, `script/qualification.mjs`); warm pools; recording, live view and tunnels; events, usage and alerts | Set aside by the owner in favour of working VMs, containers, simulators and browsers (D33). See the note below the table. |
| **Subsumed** | Cold storage, device baselines, private previews, dashboard builds | Become volume moves and backups, snapshots and routes |

D33 sets aside the four 0.9 features as built. It does not remove what the
target design defines in its own terms: the display, tunnel, snapshot and
restore capabilities of [reaching into a target](#reaching-into-a-target),
snapshots as a storage operation, and real-hardware trials as the bar for
"supported" all stand. Whether warm pools, recordings, usage figures and
alerts return is asked again once every workload kind runs on real hardware.

The 0.9 contract documents directly under `docs/` were deleted on 2026-12-14
and are in the reference copy. What they said about the kept macOS guest helpers
moved to [macOS guest helpers](../src/core/compute/backends/vm/providers/apple/guest-helpers.md) and [macOS desktop
image](../src/core/compute/backends/vm/providers/apple/desktop-image.md). The documents for the kept boot bundle and
Canaveral OS were rewritten for the new core and are contracts of it, like those in `docs/`.

## Build order

The owner chose to build the cluster before the workload features (D23). The
first two phases cover that:

| Phase | Result | Proven by |
| --- | --- | --- |
| 0. Foundation | The Rust daemon with both roles on one node, the API, organisations, projects and keys, the dashboard on the API, the install command | Complete the single-node release trial on Linux x86-64 and macOS on Apple silicon. Clean VMs qualify for every Phase 0 trial, including the Linux arm64 trial (D91, D107, D108). See the [evidence matrix](evidence.md). |
| 1. Cluster | The checked lease model and its recovery-epoch extension, then joining, replicated state, the mesh, roles and budgets, the scheduler, node loss detection, fencing and failover decisions including two-node approval | One simple workload kind (a stateless Linux VM, under QEMU on Linux and Apple virtualisation on Macs) placed, moved and failed over, passing every item in [what phase 1 must prove](#what-phase-1-must-prove) |

On 23 December 2026 the owner replaced the later phases with eight projects and
put Canaveral OS first (D133). The order after it is derived and may change.
Projects may overlap where one does not wait for the other.

| Project | Result | Proven by |
| --- | --- | --- |
| 1. Canaveral OS | A small image that updates itself from the dev, nightly or stable track, is controlled through the API and gets its runtimes from an operator | A real machine that installs without a login, runs a container and a VM, updates itself and returns after a power cut |
| 2. Containers and services | Private networks and names, egress, volumes on the node's own disk, secrets, stack files, releases and rollback, ingress, tunnels and client mode, cold start and rolling updates | A multi-container app with saved data on a real machine, reachable at a public hostname |
| 3. Managed databases | PostgreSQL, SQLite, Valkey and MariaDB with backup, restore and upgrades; volumes served to and copied between nodes; stateful failover for databases; buckets and shares | Every database kind created, backed up and restored on a real machine |
| 4. Virtual machines | Linux, macOS and Windows VMs with disks, networks, images, automatic setup and access to screen, terminal and files; desktops on loan; stateful failover for VMs | Linux and Windows on a real Linux machine, macOS on a real Mac. Access to a permanent VM first needs its own API change (D102), and failover beyond stateless Linux VMs first needs D116 to be extended and writer exclusion to be shown |
| 5. Agent sandboxes | Leased microVMs that pause and resume, with controlled egress and secrets, on Linux and Macs; browsers | An agent finishes a coding task on a real Linux machine and a real Mac, with a pause in between |
| 6. Device simulators | Every device type of D136, with control of screen, input and apps, and a choice of OS version | Every Apple type on a real Mac, every Android type on a real Mac and a real Linux machine |
| 7. GitOps | Projects and whole installations that follow a repository | A wiped lab installation rebuilt from its repository, and a real machine that follows one |
| 8. AI models | Managed model endpoints within GPU memory budgets | A real model served from the GPU of a Mac, and of a Linux machine on Canaveral OS |

A project is complete when it works on one real machine of each kind it needs.
What needs several nodes, such as stateful failover, is proven in the lab with
virtual nodes. Checks across several physical machines follow separately and do
not hold a project open, and until they have run, such a feature is not called
supported on real hardware (D18). Stateful failover also stays off outside the
lab until everything [phase 1 must prove](#what-phase-1-must-prove) has passed.

Phase 1 keeps its own finish line: it is complete only when every item passes.
The items D106 leaves to real machines (item 3 on a Mac, item 11 and every item
with a Mac host) are among those physical checks. They hold phase 1 open and
hold back its support claims, but no project waits for them.

Older documents and decisions name the replaced phases. They map as follows:

| Phase | Now |
| --- | --- |
| 2. Ephemeral | Agent sandboxes (with browser sessions), device simulators, and the desktops in virtual machines |
| 3. Permanent | Containers and services, virtual machines |
| 4. Storage | Local volumes in containers and services; failover of VMs in virtual machines; images in the project that uses them (VM images, container images, device versions, models); everything else in managed databases |
| 5. Models | AI models |
| 6. CI/CD | Canceled (D134) |
| 7. Declarative | GitOps and Canaveral OS; the Terraform provider is canceled (D134) |

## Adopted defaults

On 5 December 2026 the owner asked for the remaining open decisions to be
settled. These are this document's recommendations, adopted as the working
design. They are not the owner's wording: A1, A2 and A4 to A11 were put to the
owner as a set and not ruled on one by one, and A3 comes from a comparison of
candidate engines made that day. Work may build on them. The owner can
overturn any of them, and a real-hardware trial can replace an engine.

| # | Was | Topic | Default |
| --- | --- | --- | --- |
| A1 | O2 | CLI and MCP server | **Superseded by D50.** Rust, inside the one binary. Every node needs the CLI to install and join, and it then needs no second runtime. |
| A2 | O3 | Dashboard files | **Superseded by D50.** The daemon serves the dashboard's built files as static files only. No dashboard logic in the daemon. |
| A3 | O6 | First engines | See the table below. One engine per kind; alternatives stay behind the interface. |
| A4 | O8 | Containers on a shared node | Each organisation's containers run inside its own VM on a node shared by several organisations, and directly on a node dedicated to one. |
| A5 | O9 | Apple simulators (every type in D136) | One organisation per Mac, for trusted code only. macOS guests would isolate properly, but Apple allows two per Mac. |
| A6 | O10 | API transport | HTTP and JSON described by OpenAPI, WebSocket for streams. Revisit only if generated clients prove inadequate. |
| A7 | O11 | Sign-in for people | Local accounts first, then OpenID Connect so an organisation can use its own identity provider. |
| A8 | O12 | Secrets | A secret resource per project, encrypted in the cluster state, injected at start. No external secret manager required. |
| A9 | O13 | Operator access to data | None by default. A recorded, visible break-glass grant when needed. |
| A10 | O14 | Pipeline file format | **Not in use while CI/CD is not planned (D134).** One documented format that the block editor reads and writes without loss. |
| A11 | O16 | A node that reaches no control node | It does not rely on what fellow hosts can see, so it stops its protected workloads at the deadline. A gentler rule would spare a single-control-node installation when that node crashes, but is safe only if the node's list of hosts is provably current. It is weighed after the phase 1 proofs, not before. |

The first engine for each kind (A3). Each was chosen by licence, footprint on
one node and behaviour with two or three nodes. Licences and project status
come from public sources read on 5 December 2026 and are checked again when
the project that builds the kind starts. None of these has run under Canaveral,
so each stays a first candidate until its project's trial passes.

| Kind | First engine | Why | Watch |
| --- | --- | --- | --- |
| Volume, local | The node's own disk, managed by the daemon | Needs no engine | |
| Volume, served to another node | NVMe over TCP from the Linux kernel | Already in the kernel; its reservations can exclude an old writer | Does not replicate |
| Volume, replicated | DRBD 9 | Synchronous copies on two or three nodes; a third node without a disk can break ties | Its kernel module is not in the mainline kernel, so Canaveral OS ships it and other Linux nodes must build it. Ceph is the alternative for larger clusters. |
| Bucket | Garage | One small process made for a few self-hosted nodes, with capacity set per node | AGPL licence, run unmodified as a separate process. SeaweedFS (Apache-2.0) is the alternative. MinIO is ruled out: its community repository was archived in 2026. |
| Database | PostgreSQL, one instance on a volume | Availability comes from the volume's copies and ordinary failover, so no second consensus system is needed | Database-level replicas come later. |
| Database, other kinds | SQLite, Valkey and MariaDB (D135) | SQLite needs no server. Valkey is the BSD-licensed fork of Redis. MariaDB is developed in the open and serves most apps that ask for MySQL | MySQL itself is added only when an app needs it |
| Share | The Linux kernel's NFS server; Samba for SMB | The standard implementations | |
| Ingress | Traefik | HTTP, TCP and UDP routes and automatic certificates in one MIT-licensed process | Caddy needs a custom build for TCP routes |
| Tunnel provider | Cloudflare Tunnel | An open-source client and an API to create tunnels | A self-hosted provider is the second adapter, so that no installation depends on one company |
| Model endpoint | The llama.cpp server | MIT licence; runs on Apple GPUs and on Linux GPUs; OpenAI-compatible | vLLM is the alternative for Linux GPU nodes that need more throughput |

## Open decisions

New questions are added here with the lead's recommendation, or "No
recommendation yet" when there is none. Work does not build on an open
question until it is settled.

**Dashboard deployment (D50).** Closed by D73: the Console is a native
application, so no gateway serves dashboard files and no browser-origin policy
is needed for it. If a browser client returns, the question returns with it:
the recommended option was a same-origin HTTPS gateway that re-encrypts API
traffic to the daemon and forwards Host, Origin and WebSocket upgrades.

**Console in a browser (D73).** Not decided. GPUI can compile to WebAssembly,
but on 15 December 2026 that route had no accessibility support, no credential
storage and no WebSocket client, a component gallery weighed about 9 MB
compressed, and the SDK would need a second transport with cookie sign-in and
a same-origin gateway again. The recommendation is to ship the native
application, accept that browser and phone access end with the web dashboard,
and keep the Console's view state free of native calls so a later experiment
stays possible.

**Viewing a lease you did not submit (D73).** The API lets only the submitter
of an ephemeral request claim its lease key, once, and capability routes accept
nothing else. The Console therefore cannot show an operator the screen,
terminal or logs of an environment that an agent or a script requested, which
the dashboard is meant to do. Deciding this needs an authority (which role may
watch), whether watching is view-only or allows control, and an audit record
of each use. The recommendation is a view-only grant for organisation and
project administrators that is audited, with control left to the submitter.
No live screen, terminal or log view is built in the Console before this is
settled.

**Full image pull on every launch.** A container launch pulls, scans and
imports its images in full even when containerd already holds them, which
cost about 10 s for `nginx` in lab runs. A launch could skip the transfer
only under the three conditions listed in
[containers](../src/core/compute/backends/container/guide.md#registry-resolution-and-pull): the manifest and
config fetched again by digest, a durable local acceptance record and a
containerd lease held until create. The recommendation (lead, 15 December
2026) is to keep the full pull for 0.10.0, because correctness of the pulled
bytes matters more than 10 s per launch, and to build the skip after the first
release, only with all three conditions. The skip is not built.

**Probe count after a control cut.** After a control cut longer than the
observation deadline, control resets a health-checked replica's probe count,
so its name returns only after a running report and `success_threshold`
passing probe reports. The option not taken credits a fresh passing probe that
arrives with the first running sample after the cut. The recommendation (lead,
15 December 2026) is to keep the reset: a replica that comes back after a cut
longer than the deadline earns its name again from probes observed after the
cut, which is slower but never trusts a probe that may predate it.
See [containers](../src/core/compute/backends/container/guide.md#service-readiness-timing).

**Egress default and placement on egress.** The network adapter defaults to
no external egress and can offer `Egress::Outbound` through the uplink, but
the host executor attaches every workload with no egress. The owner sets the
product default. Placement does not consider egress: adding an egress
requirement to the service specification, with a host egress capability and a
placement reason for hosts without it, is a format change. The recommendation
(lead, 15 December 2026) is to keep no egress as the default and to add
egress as an explicit opt-in on the service specification, with the host
capability and placement reason, as one format change with a forward
migration. See [workload networks](../src/core/networking/workloads/guide.md#linux-data-path).

**How long a paused sandbox is kept (D137).** A paused sandbox uses disk until
someone resumes or releases it. Needed are a retention time and a limit on the
disk that a project's paused sandboxes use together. The recommendation (lead,
23 December 2026) is 14 days after the pause by default, with a warning to the
holder before the end, and paused disks counted against the project's disk
quota. Both would be settings of the installation.

**A separate user for agent commands.** Commands in a guest run as the agent's
own user, so they can signal it and lower its resource limits. A separate user
would stop that, but the agent would need privileges to switch users and to
manage that user's processes and files, while it now starts with none. The
recommendation (lead, 15 December 2026) is to keep one user: a guest serves one
lease and is discarded, so the agent is not a boundary against its own
commands, and giving it the privileges to switch users would widen what a
compromised agent can do. Revisit if a guest ever serves more than one
tenant. See [guest
agent](../src/core/compute/backends/vm/guest-agent/guide.md#what-a-command-can-do-to-the-agent).

**Borrowed charges and replica spreading.** A permanent failover that borrows
from the failover reserve keeps that charge until release. Whether to move it
back to the permanent budget when space frees up is not decided. Service
replica placement already prefers the host with the fewest replicas of the
same service, which only orders the candidates; whether placement should
spread further, across services or by moving running replicas, is not
decided. The recommendation (lead, 15 December 2026) is to move a borrowed
charge back to the permanent budget when space frees up, as an accounting
change that moves no workload, and to keep spreading to the current candidate
ordering, with no moving of running replicas, until real clusters show a
need. See
[cluster](../src/core/cluster/README.md#open-placement-decisions).

The earlier numbers are retired and not reused: O1 became D33, O4, O5, O7 and
O15 became D24 to D32, and the rest became A1 to A11 as listed above.

## Decision log

Decisions from the owner interviews of 5 December 2026. D1 to D23 come from
the first interview, D24 to D32 from the second, which settled the four
decisions that blocked the cluster phase, and D33 from the third. The owner
settled D34, D35, D36 and D37 on 6 December 2026, D38 to D60 on 9 December
2026, D75 and D76 on 10 December, D67 to D71 on 14 December, and D72 to D74 and
D77 to D96 on 15 December, D118 to D124 on 18 December, D126 to D131 on 22 December and D133 to D138 on 23 December 2026. D61 to D66 and D97 to D104 were taken by the lead as
recommended and await owner confirmation. Quoted text is the owner's own wording where it differed from
the offered options.

| # | Topic | Decision |
| --- | --- | --- |
| D1 | Purpose | "A one stop shop to link all your compute together" with two buckets, "permanent virtual machines and containers" and "ephemeral compute for things like agents and ci/cd". Works "with one machine or many", handles "the clustering and distributing of storage and other resources", and "you need to be able to set what each host provides and how much". The CI/CD part is dropped by D134. |
| D2 | Audience | Open source for anyone to self-host. |
| D3 | Permanent kinds | Linux VMs, macOS and Windows VMs, containers and services, model serving. |
| D4 | Ephemeral kinds | Linux sandboxes, full desktops, mobile devices, browser sessions. |
| D5 | Storage | "Native support for creating S3, databases, nfs and other shares from any machine", and volumes for VMs "hosted on other machines", "so the compute can run anywhere there is place while the storage is elsewhere". |
| D6 | Host loss | Automatic failover. "Make it work anywhere so when someone has two machines it should still work but with approval from the user", "because no quorum can be achieved". |
| D7 | Build or wrap | Orchestrate proven engines, each behind an interface so it is pluggable. |
| D8 | Node types | Macs on Apple silicon and Linux machines with KVM. Not Windows hosts, not Kubernetes nodes. |
| D9 | Topology | One program with a control role and a host role that can be enabled separately. |
| D10 | Node networking | A built-in encrypted mesh. |
| D11 | Tenancy | Multiple organisations in one installation, isolated from each other. |
| D12 | Configuration | Imperative and declarative on one model, "with support for gitops and terraform provider". Terraform is dropped by D134. |
| D13 | Capacity | Central budgets per node for each bucket, plus preemption of ephemeral environments marked preemptible. |
| D14 | Language | "Rust core single binary, remove anything that is not the api and make the dashboard and all the visual stuff typescript that connects into the core." The TypeScript part is superseded by D72 and D73: the visual client and the SDK are Rust. |
| D15 | Guest access | One agent and one contract per capability, with a standard-protocol fallback for images without the agent. |
| D16 | Exposure | Built-in ingress plus tunnel providers. |
| D17 | Requests | Free-form within quota. |
| D18 | Caution | Self-healing by default; strict only where a wrong guess destroys data or runs something twice. Real-hardware trials remain the bar for "supported". |
| D19 | Existing code | A new core in this repository; port what proved itself; no 0.x compatibility. |
| D20 | Models | Models as managed services. The two existing job paths are retired. |
| D21 | CI/CD | "Integrate with GitHub but also be its own pipeline (visual blocks) so it's up to the user." Dropped by D134. |
| D22 | Install | The install command and Canaveral OS are both first-class. |
| D23 | Build order | Cluster first, then workload kinds one by one. "One by one" is superseded by D133: projects may overlap. |
| D24 | State store | Raft inside the binary with SQLite state: the openraft library, each committed change applied to a SQLite database on every control node. |
| D25 | Mesh | WireGuard, managed by Canaveral: the kernel's WireGuard on Linux, a userspace WireGuard in Rust inside the daemon on macOS. |
| D26 | Reachability | Any reachable node relays. An installation needs at least one node the others can reach. No hosted relay service. |
| D27 | VMs on Linux | QEMU for full VMs and desktops, plus a separate microVM monitor for sandboxes. libvirt was offered and not chosen. |
| D28 | Sandbox monitor | Firecracker. |
| D29 | Containers | containerd with runc. |
| D30 | Failover timing | About two minutes, adjustable: suspect after 15 seconds of silence, lost after 90. D109 sets the signing freshness bound. |
| D31 | A cut-off node | **Amended 2026-12-06.** Stops its failover-protected workloads at the deadline. A node that can reach a control node reporting no majority keeps running unless its own pending loss is pinned and it cannot collect enough promises. It then stops at its deadline and its workloads stay down until a majority returns or the operator approves recovery. Pins are per target host so unrelated hosts retain minority continuation without letting a new promise conflict with an unresolved Raft loss. Superseded wording: “A node that can still reach a control node reporting no majority keeps running.” |
| D32 | A returning node | Rejoins automatically. Its out-of-date cluster state is discarded; its old volume copies are kept as stale copies until resynchronised or discarded by the operator. |
| D33 | Features built in 0.9 | Asked which of four built features stay (warm pools and snapshots; recording, live view and tunnels; events, usage and alerts; the qualification-record system): "Forget about it just focus on getting working vms and containers, simulators and browsers." |
| D34 | Certificate authority custody (6 December 2026) | One CA per control node. Its private key stays local. Replicate public CA certificates in a trust bundle and drop a CA in the same commit as removal or loss of its control role. Record the issuer at activation and issue short-lived node certificates. This leaves former control nodes without a trusted signing key once peers apply the update. Peers need the updated bundle before accepting certificates from a new CA. |
| D35 | Control trust growth (6 December 2026) | Asked whether a member with a single pinned control authority should advance automatically when the control set grows or require operator confirmation. Answered "Automatic". |
| D36 | Service replica (6 December 2026) | Asked what one replica means for a service with several containers: "The whole service". Each replica places a complete copy of the containers together on one node. |
| D37 | Failing health checks (6 December 2026) | Asked what happens when checks fail but the container has not exited: "Stop sending traffic only". Mark the replica unready. Restart only after a container exits, according to its restart policy with bounded backoff. |
| D38 | Cross-host project networking (9 December 2026) | Control commits nonoverlapping per-project, per-host prefixes bound to the project and node incarnation. Hosts route them directly over the existing WireGuard mesh. Mesh authority and member policy both gate forwarding. Route and filter intents are journaled. Release an empty host slice after exact local cleanup or confirmed fencing. |
| D39 | Service answer order (9 December 2026) | Put replicas on the querying host first, followed by replicas on other hosts. Rotate both groups on each lookup with state scoped to the resolver, querying attachment and name. |
| D40 | Full replica answers (9 December 2026) | Provide bounded DNS over TCP fallback for answers with up to 32 ready replicas. Bound connections per network and per querier, request time and message size. |
| D41 | Cross-host networking formats (9 December 2026) | On integration use SQLite schema and state 48, Raft format 45, snapshot magic `CNVSNP40`, frame magic `CNVT`, TLS ALPN `canaveral-store/28` and the network checkpoint to `CNVNET04`. Refuse incompatible formats in both directions. Add an authenticated versioned mesh prefix projection and extend the placement protocol with a separate request and reply. |
| D42 | Project endpoint read authority and budget (9 December 2026) | Read from a dedicated single-voter committed snapshot with no leader barrier. Keep the generic read contract. Admit eight active projects per node and one read per project per 700 ms, for at most 64 admitted reads per node per five seconds. Report a placement refusal at the project limit and log endpoint rate limiting at warn level. |
| D43 | Tenant containers on a dedicated control node (2026-12-09) | A control node dedicated to one organisation may run tenant containers regardless of how many organisations the installation hosts. Document the shared-kernel risk. A kernel or runtime escape there can expose the cluster CA key and every organisation's state in the control database. Operators who host more than one organisation should keep control nodes free of tenant containers. |
| D44 | Container output custody (9 December 2026) | The executor keeps a node-local tail of stdout and stderr. It retains the bounded last exit output while the same host holds the replica slot. Control authenticates the project reader, then relays a bounded read to that host over the enrolled TLS channel. Output can contain tenant secrets. It never enters replicated state, control logs, snapshots or backups. The service read names a missing tail or unreachable host. |
| D45 | TCP ingress scope (9 December 2026) | Publish public TCP service ports first. Add hostname routing, TLS and certificates in a separate slice. Keep connection matching separate from backend selection. Existing route records remain inert until explicitly published. |
| D46 | Publication authority (9 December 2026) | The operator delegates port ranges to projects and configures exact allowed bind addresses on each ingress node. Project owners grant and revoke publication permission per member. It is independent of ordinary permanent-resource writes. A project claims a port exclusively across the installation and chooses explicit addresses from the node allowlists. Refuse wildcard, loopback, mesh and project-network addresses. |
| D47 | Ingress backend access (9 December 2026) | Control reserves an attachment on a committed routed project slice for the ingress node. It counts against the node's eight-project limit. Expiring authority allows access to the published service's exact replica permits and named backend port. |
| D48 | Ingress balancing and withdrawal (9 December 2026) | Rotate new connections over ready, reachable replicas and close each withdrawn replica's existing connections. Stop at the ingress node's lease deadline independently of daemon progress and apply missed revocations before resuming. Release claims after exact acknowledgement bound to node incarnation and claim generation once the listener and connections are closed, or after confirmed fencing and the listener deadline. API deletion or expiry alone releases no claim. |
| D49 | Ingress budgets (9 December 2026) | By default allow 16 published routes and 1,024 concurrent connections per project, 64 listeners and 8,192 concurrent connections per ingress node, and bound projection refreshes. The operator can adjust these limits. Refusals name the exhausted limit. The lead interprets the project cap as installation-wide. Commit equal shares across each project’s ingress nodes, and give the lowest node ID the remainder. During changes, retained nodes continue at the smaller of the old and new shares. New nodes wait for incompatible grants to expire. A reduced project cap takes effect after outstanding grants fit the new split. |
| D50 | Client deployment boundary (9 December 2026) | "Things like the CLI, MCP or a dashboard app all use the same API, and there is a strict boundary where no CLI, MCP or dashboard code is attached to the Canaveral you deploy." See [clients and the API](#clients-and-the-api). The dashboard deployment question was closed by D73 (see [open decisions](#open-decisions)). Amended 15 December 2026: the implementation reading includes the offline contract probe, `canaverald --openapi` (D86), and contract discovery at `GET /api/v1/openapi.json` requires a signed-in caller (D87). |
| D51 | Ingress formats (9 December 2026) | On integration use SQLite schema and state 49, Raft format 46, snapshot magic `CNVSNP41`, frame magic `CNVU` and TLS ALPN `canaveral-store/29`. Refuse incompatible formats in both directions. Version and authenticate the ingress projection separately. Advance the network checkpoint only if its persisted intents change. |
| D52 | TCP ingress lifetimes (9 December 2026) | Admit new connections for up to three seconds after a fresh projection. Existing connections can continue to the earlier of the node lease or grant deadline less the 11-second margin. Withdrawn backends stop immediately. Require at least four refreshes per node per five seconds. The operator sets a connection idle timeout of 1 through 86,400 seconds, with a default of 60 seconds. Per-route idle timeout control remains an open owner decision. |
| D53 | Hostname proof (9 December 2026) | A project proves control of an exact hostname with a DNS TXT value at `_canaveral.<hostname>` bound to the installation, project, name and claim generation. Pending claims use project capacity. The first accepted proof makes the name exclusive. Recheck DNS before every new certificate order, including renewal. Transfer requires confirmed withdrawal and proof observed after that withdrawal. |
| D54 | Shared web ports (9 December 2026) | The operator reserves ports 80 and 443 on exact allowlisted ingress addresses. Verified names share those listeners. Reserving either port excludes new plain TCP claims installation-wide and respects existing TCP claims. |
| D55 | Certificate scope (9 December 2026) | The platform manages exact-name certificates. Wildcards and uploaded certificates are outside this release. |
| D56 | Certificate key custody (9 December 2026) | Encrypt certificate private keys before committing them to the control store. Plaintext key material stays out of commands, receipts, logs, snapshots and public replies. |
| D57 | Hostname limits (9 December 2026) | Default to 16 pending or live hostnames per project within its route budget, 256 connections per hostname per ingress node within the existing connection limits, and four new-order attempts per project and 20 per installation per rolling day. The operator can adjust the limits and each refusal names the limit. Commit order attempts before performing them. |
| D58 | Multi-node hostname service (9 December 2026) | Keep one order for each hostname and explicitly record its serving nodes. Every advertised node answers the same challenge, receives the same certificate and acknowledges readiness. Acknowledge withdrawal for the exact claim generation and node incarnation, or prove fencing and grant expiry. |
| D59 | Hostname CLI (9 December 2026) | The CLI operates through the public HTTP API. |
| D60 | Hostname store format (9 December 2026) | On integration use SQLite schema and state 50, Raft format 47, snapshot magic to `CNVSNP42`, frame magic to `CNVV` and TLS ALPN to `canaveral-store/30`. Refuse incompatible formats in both directions. The TCP ingress projection keeps its own version. |
| D61 | Managed certificate orders | Use Let's Encrypt ACME HTTP-01 with a selectable staging directory. The control leader records new-order and finalisation intent before sending either request. Recover known orders by their authority locator. If creation has an unknown outcome, wait five committed minutes from each dispatch, recheck DNS and repeat new-order under the same attempt and budget slot. Withdrawal cancels the local attempt even when no locator is known. |
| D62 | Certificate renewal and retry | Start renewal at two-thirds of the certificate's validity period and retain the current certificate through failed renewals until it expires. Retry confirmed failures after five committed minutes, within the project and installation budgets. Allow up to 60 committed seconds for challenge acknowledgement. |
| D63 | ACME directory trust | The operator selects one of the Let's Encrypt production and staging directory URLs. The adapter verifies HTTPS with the control node’s system trust roots and confines every directory, account, order, challenge and certificate request to that directory’s origin. Commit a supplied account key through the wrapping layer before using it to register. |
| D64 | HTTP-01 ingress acknowledgements | Version 2 of the ingress projection carries short-lived HTTP-01 grants for exact claim generations and order attempts. Acknowledge the installed projection revision on the authenticated refresh. The local control leader commits the all-node acknowledgement check before asking the authority to validate. Store the order and acknowledgement records in the unreleased 34/31 format step. |
| D65 | Managed certificate wrapping key | The operator provisions one 32-byte random wrapping key outside the store and supplies it to each control node before promotion. Commit a write-once HMAC check tag and require the local key to match for account and leaf custody. Seal account and leaf keys with authenticated record identity. Deliver the leaf key to an advertised, unfenced ingress incarnation through the mutually authenticated ingress channel within its serving grant. Generate a new leaf key on renewal. Keep the wrapping key in a separate backup for control recovery. |
| D66 | Managed certificate worker | Enable ordering through explicit acceptance of the selected ACME directory terms. Only the leader with the existing committed ingress clock dispatches authority requests. Use the certificate lifetime and retry bounds from D62. Expose certificate state, expiry, last attempt and named failure through hostname status. |
| D67 | Release 0.9 leaves `main` (14 December 2026) | "We should have switched over fully." Release 0.9 is removed from `main` now instead of staying until its replacement exists. The kept parts are ported into the new core and the rest is deleted. The reference copy is tag `v0.9.0`; later fixes are in the history of `main` up to commit `740d1e6d`. See [existing code](#existing-code). |
| D68 | Validation during the port (14 December 2026) | "Remove the CI if you need to get it done quickly and fix failing tests after." CI validation is suspended while 0.9 is removed and ported, then rebuilt for the new core only. Nothing runs on a schedule: "get the nightlies out, those are useless at our speed." Pull requests of this work merge when their local checks pass, and each names the tests it leaves failing. The suspension ended on 15 December 2026, when validation for the new core was turned back on; the [core testing guide](testing.md) describes it. Repository validation still never runs on a schedule. Moving builds of the OS to the nightly track is separate (D138). |
| D69 | First release of the new core (14 December 2026) | Version `0.10.0`, with `0.10.0-rc.1` first. It ships `canaverald` and the CLI as archives for Linux x86-64, Linux arm64 and macOS on Apple silicon, with an install script, checksums, an SBOM and build provenance. D22 stands. That Canaveral OS images and node self-update follow in a later release is superseded: the public launch is deferred (D134), and Canaveral OS comes first (D133) with its own track builds (D138). Releases are signed keyless with Sigstore under the identity of the release workflow at the release tag. macOS binaries are signed with a Developer ID and notarised once the owner has added the credentials. Published releases are immutable. Amended 15 December 2026: candidates may carry ad-hoc signed macOS binaries and a final release is refused until Developer ID signing is in place (D92); the platform floors are glibc 2.36 and macOS 15.0 (D104); what supported means for 0.10.0 is D91. |
| D70 | Mobile capability operations (14 December 2026) | The operations release 0.9 offered on leased emulators and simulators and D15's contract lacks (app uninstall, open-url, permission, logs and inspect-install; rotate and location; the raw view hierarchy) return as contract operations when the mobile drivers are bound to the core. See [capability contracts](../src/core/access/capabilities/contracts.md#decided-for-later-changes). |
| D71 | Accessibility contract version 2 (14 December 2026) | Accessibility nodes gain bounds, states and actions, and an action is checked against the snapshot it was read from, in a version 2 of the contract that lands before the first accessibility adapter. |
| D72 | One SDK for every client (15 December 2026) | "I want a single SDK to be what all the apps (dashboard, CLI, MCP, Terraform, etc.) go through." "Most SDKs should use Rust." There is one SDK, written in Rust at `sdk/rust`, and no first-party client builds its own requests. The first wording named Rust and TypeScript; the same day the owner removed the TypeScript SDK ("perhaps we can leave the TypeScript SDK for now, remove it"). An SDK for another language is a binding over the Rust SDK, not a second implementation. The Terraform provider (dropped by D134) was to be written in Rust on the SDK and speak Terraform's plugin protocol directly, which replaces the Go provider of the first design. Amended 15 December 2026: no Go product code remains. Go is used only as an independent tar test oracle (`crates/canaveral-container/tests/fixtures/tar_header.go`, built by the container fixture script) and to install actionlint in CI. See [clients and the API](#clients-and-the-api). |
| D73 | The Console replaces the web dashboard (15 December 2026) | "Dashboard should become full Rust + GPUI", "using that same Rust SDK". The dashboard is a native application written in Rust with GPUI, named Canaveral Console. The TypeScript web dashboard and the TypeScript SDK are deleted now, before the Console exists ("delete both now"), as release 0.9 was in D67; the last commit with both is `16062282`. This supersedes the TypeScript part of D14 and closes the open dashboard deployment question of D50. Browser access to the dashboard ends with this change; whether the Console can run in a browser is an [open decision](#open-decisions). |
| D74 | Repository layout (15 December 2026) | "Create proper folders in the repo, so `apps/cli`, `apps/dash`." Programs a person or agent runs live under `apps/`: the CLI at `apps/cli` and the Console at `apps/console` (the owner chose the name Console). The SDK lives under `sdk/`. The daemon and its libraries stay under `crates/`. Package and binary names do not change with the move. Amended 15 December 2026: the remaining Swift package moves to `crates/canaveral-vm/apple-helper/` (D78), and `script/core` and `docs/core` are flattened last (D79). |
| D75 | Reservations per node (10 December 2026) | Each node holds at most 1,024 ordinary reservations: every reservation that is not a failover claim, preemptible or not. Failover claims do not count toward that number and are never refused for lack of a slot. See the [capacity ledger](../src/core/cluster/README.md#capacity-ledger). |
| D76 | Failover reserve occupancy (10 December 2026) | Only preemptible environments may occupy the failover reserve. Non-preemptible ephemeral usage is capped at the ephemeral budget minus the reserve, because such an environment keeps its allocation until its deadline and would otherwise block a failover until then. See [failover reserve admission](../src/core/cluster/README.md#failover-reserve-admission). |
| D77 | 0.9 Swift products (15 December 2026) | The 0.9 Swift products in `VirtualMachines/` are deleted. Only the Apple VM helper, `CanaveralVMCore` and the macOS guest helpers stay. |
| D78 | Swift package location (15 December 2026) | The remaining Swift package moves to `crates/canaveral-vm/apple-helper/`, as a Swift package and not a Cargo member, and its documents move into `docs/`. This amends D74. |
| D79 | Script and document folders (15 December 2026) | `script/core` becomes `script/ci`, and the documents in `docs/core/` are flattened into `docs/`. Both moves come last, after all other restructuring. Done on 15 December 2026. |
| D80 | Volume owner name (15 December 2026) | `canaveral-storage` is renamed `canaveral-volume`. Done on 15 December 2026: the host volume engine is `src/core/storage/volumes`. |
| D81 | Pre-release compatibility code (15 December 2026) | Compatibility code written from 10 to 12 December 2026 for formats that no release tag contains is removed. The Apple VM helper speaks protocol version 2 only. |
| D82 | Dependency updates (15 December 2026) | Renovate proposes dependency updates, with automerge off. |
| D83 | Owner shape (15 December 2026) | Owners are modules now and become crates of their own as the last step of the restructuring. Updated 15 December 2026: the owner crates are named `canaveral-domain-<owner>`. Compute and Container own their specs and policy. The coordinator keeps the atomic transaction adapters and record encoding. |
| D84 | Owner tables and dependency order (15 December 2026) | The owner tables of [ownership](ownership.md) and [API ownership](api-ownership.md) are adopted and enforced in CI. The dependency order is Access > Environment > Compute and Container > Network and Storage > Cluster > Identity > Foundation. |
| D85 | API contract fragments (15 December 2026) | OpenAPI fragments live under `api/`: `api/root.yaml` plus one `api/<owner>.yaml` per owner. See [clients and the API](#clients-and-the-api). |
| D86 | Contract probe (15 December 2026) | `canaverald --openapi` is a daemon probe. It prints the contract of the build without configuration, credentials, state or services. This extends the implementation reading of D50. |
| D87 | Contract discovery (15 December 2026) | `GET /api/v1/openapi.json` answers signed-in callers only; an anonymous request gets 401. |
| D88 | Service placement lane (15 December 2026) | Services run in one lane, remote placement. The local reconciler handles virtual machines only. |
| D89 | Shared quota (15 December 2026) | Environment keeps the shared quota. Composition passes a read-only quota fact to the owners of permanent compute. |
| D90 | State migration promise (15 December 2026) | Forward state migration is promised from 0.10.0. The state goldens are frozen at the `0.10.0-rc.1` tag. |
| D91 | Supported in 0.10.0 (15 December 2026) | "Supported" in 0.10.0 means a single-node install on Linux x86-64 and on macOS on Apple silicon that passed the release trial. Linux arm64 gets one trial run or is listed as "builds, not trialled". Everything else is "preview: fixture evidence only". See principle 8 and [releasing](releasing.md). |
| D92 | macOS signing of candidates (15 December 2026) | Release candidates may carry ad-hoc signed macOS binaries. A final release is refused until Developer ID signing is in place. This amends D69. |
| D93 | Publish approval (15 December 2026) | An administrator's annotated release tag is the only approval to publish a public release. Builds on the OS tracks follow D138. |
| D94 | Quarantine at release (15 December 2026) | The quarantine list must be empty for first-release acceptance. |
| D95 | Code-owner review (15 December 2026) | Code-owner review stays advisory for now. |
| D96 | Failure alerts on main (15 December 2026) | Failures on `main` are reported through GitHub's own notifications: no notifier workflow and no secret. |
| D97 | Restructuring order (15 December 2026, taken by the lead, awaiting owner confirmation) | Behaviour-preserving extractions may land before record-access scoping and the boundary checks finish. |
| D98 | Generated SDK surface (15 December 2026, taken by the lead, awaiting owner confirmation) | The SDK route table and methods are generated from `src/core/api/openapi.yaml`; the hand-written helpers stay. The SDK owns its generated types, and `canaveral-api` is server-only. |
| D99 | First-release formats and goldens (15 December 2026, taken by the lead, awaiting owner confirmation) | The D60 formats ship unchanged. Replay goldens pin current behaviour as the first-release contract: a re-proposed Initialise returns Empty, RedeemSetup returns `invalid_credentials` and an internal SignIn returns `already_exists` or `invalid_credentials`, and those commands gain no receipts. A committed operation is still refused, before its receipt is read, once the actor's own access is revoked. Goldens are regenerated with `CANAVERAL_UPDATE_GOLDEN=1`, and format constants are edited by hand when a format is rebased on purpose. |
| D100 | Deferred evidence and kept rules (15 December 2026, taken by the lead, awaiting owner confirmation) | Failover exclusion evidence, service DNS across several voters and the Storage host adapters (then phase 4, now [spread over the projects](#build-order) that replace it) are deferred. Ingress permission keeps D46. Virtual machines keep local self-placement, as amended by D116. |
| D101 | Where bindings belong (15 December 2026, taken by the lead, awaiting owner confirmation) | Binding the mobile drivers belongs with the Environment work, and binding the Identity operations to their contract with the daemon composition work. |
| D102 | Capability targets (15 December 2026, taken by the lead, awaiting owner confirmation) | Capability targets are lease-only for 0.10. See [reaching into a target](#reaching-into-a-target). |
| D103 | First-release scope (15 December 2026, taken by the lead, awaiting owner confirmation) | No Windows client in the first release. The Apple ownership helper (`src/core/compute/backends/vm/providers/apple/ownership`) stays until a real-hardware Apple trial. The daemon's `dashboard_config_removed` error is dropped. The workspace carries one shared version. |
| D104 | Platform floors and trial evidence (15 December 2026, taken by the lead, awaiting owner confirmation) | The platform floors for 0.10.0 are glibc 2.36 (Debian 12) and macOS 15.0. The SBOM references the Rust standard library notices by file name and SHA-256. D107 and D108 allow clean VMs for every Phase 0 installer trial. Other local VM rehearsals do not qualify as trial records. See the [mandatory proof](evidence.md#mandatory-proof) for each platform. |
| D105 | Product-area repository layout (15 December 2026) | Group product source under `src/`: applications in `src/apps/`, core crates by area in `src/core/`, Canaveral OS in `src/os/` and the Rust SDK in `src/sdk/rust/`. Keep VM provider helpers with the provider and the guest agent with the VM backend. Keep owner API fragments and guides beside their code, the assembled contract in `src/core/api/` and cross-area guides in `docs/`. Group build, CI, lab and release tooling under `tools/`. This supersedes the path clauses of D72, D74, D78, D79 and D85. Package names, binaries and API ownership are preserved. |
| D106 | Virtual machines as phase 1 evidence (16 December 2026) | Phase 1 items 1, 2 and 4 to 10 may be shown with Linux hosts and control nodes in virtual machines on one Mac, each running the workload VM under nested KVM, with faults injected inside the guests and timestamps from both sides. Real machines remain required for item 3 on a Mac (real macOS sleep), item 11 (the home-network soak) and every item with a Mac host running Apple virtualisation. D104 still applies to release trials. See [what phase 1 must prove](#what-phase-1-must-prove). |
| D107 | Phase 0 macOS installer trial (16 December 2026, owner decision) | A clean macOS 15 or later VM on Apple silicon can run the full 0.10.0 single-node [installer trial](lab.md#phase-0-macos-installer-trial). A dedicated second Mac is unnecessary because the guest runs its own launchd, account database and persistent state across a guest reboot. Record the virtual environment explicitly. This amends D18 and D104 for this installer proof only. See D108 for Linux. |
| D108 | Phase 0 Linux installer trials (16 December 2026, owner decision) | A clean Linux x86-64 or arm64 VM can run the full 0.10.0 single-node [installer trial](lab.md#phase-0-linux-installer-trial). The guest exercises its own systemd, accounts and persistent store across a reboot before setup. Record the virtual environment and any CPU emulation. Together with D107 this amends D18 and D104 for all Phase 0 proofs. No dedicated physical trial machine is required. Phase 1 requirements are unchanged. |
| D109 | Renewal signing freshness (17 December 2026, owner decision) | The maximum age of the leader's majority round at signing defaults to five seconds, one heartbeat interval. The operator can adjust the bound. It must remain positive and strictly below the lease duration D. This completes D30's signing freshness bound. |
| D110 | Mesh fencing (17 December 2026, taken by the lead, awaiting owner confirmation) | Control commits a mesh key revocation for the exact lost or excluded host incarnation. Surviving peers remove the key, routes and sessions from their enforced plans and report committed read-back. A survivor that misses the revocation stops forwarding at its own mesh deadline, 20 seconds from its original plan challenge on the suspend-counting boot clock. The target's supervisor enforces its execution deadline. Mesh exclusion is confirmed after every survivor has acknowledged or drained its old mesh authority. Fresh plans include missed revocations before forwarding can resume. A revoked host needs confirmed cleanup, a new incarnation and a fresh key. Phase 1's host-only revocation refuses voters and learners. With automatic failover enabled under D115, qualified loss that closes authority initiates host-only revocation. |
| D111 | Protected host loss detection (17 December 2026, taken by the lead, awaiting owner confirmation) | Track protected hosts from their five-second renewal stream and commit suspect after 15 seconds of silence. Idle hosts keep inventory reporting. Detecting stale idle-host inventory for placement is follow-up work. Loss requires a versioned, Raft-committed timing profile that covers every execution the store checks. The profile carries an evidence reference and provenance (`measured-native`, `measured-lab` or `unqualified`). D106 lab measurements qualify only in installations whose bootstrap committed lab mode. With no qualified coverage, record suspect and report the loss refusal. Loss stays an inert record and failover remains gated. Native trials will determine production values. |
| D112 | Lease-aware membership (17 December 2026, taken by the lead, awaiting owner confirmation) | Joint renewal and loss require separate majorities of the exact old and new voter lists. A leader from either list may issue a joint renewal. Declaring loss during a joint configuration requires a leader in both lists, so a new-list-only leader waits for the final configuration. For D109, count eligible same-term responders to one post-heartbeat round within the configured freshness bound, with unchanged observed-loss counters. Before Raft admits a final configuration, an old-list majority must durably seal old promise authority at the exact cut after reservations drain through their stop tails. Delayed grants keep their original deadlines. A successor resumes a partially sealed cut. Joint recovery remains refused. Applied grant cutoffs and unresolved historical pins survive overwrite and snapshot installation. Fresh loss under a successor requires a fresh installation wait. Inherited loss applies under its original exact-prefix admission. |
| D113 | Durable promise reservations across clock changes (17 December 2026, taken by the lead, awaiting owner confirmation) | Each replica persists the original conservative hold, including the stop tail, before replying. Reservation writes and loss admission serialize with local pin checks and replies follow the SQLite FULL commit. On restart or loss of clock continuity the hold stays active. The first qualified sample durably restarts the full original hold. Earlier elapsed time and time spent catching up to a same-origin watermark do not count toward the restarted hold. A seal checks the exact old voter list for drained reservations inside its own transaction. |
| D114 | Activation-scoped membership seals (17 December 2026, taken by the lead, awaiting owner confirmation) | Promise scopes and seals bind to the committed activation that introduced each voter list. Recreating the same voter identities introduces a new scope and requires its own seal. Existing holds drain conservatively before the seal. The original placement admission stays immutable. Every renewal and its replay use exact applied-roster evidence for that renewal. |
| D115 | Loss closes execution authority before replacement (17 December 2026, taken by the lead, awaiting owner confirmation) | Failover defaults off and is enabled only by a committed installation bootstrap. With failover enabled, qualified loss and the cutoff for new protected admissions, renewals and promises for the exact incarnation apply atomically. An inert loss requires fresh timed confirmation. D110 read-back or a same-origin drain under committed, deployment-qualified mesh clock bounds confirms exclusion. A successor without comparable observations waits a full drain. One receipt bound to the exact loss and revocation atomically releases the source reservation and assigns a surviving host with a fresh execution generation. |
| D116 | Cluster placement of stateless Linux VMs (17 December 2026, owner decision) | The cluster may place, move and replace stateless Linux VMs on enrolled host-only nodes with the VM role. Phase 1 excludes attached volumes, secret references and GPU memory. Automatic failover requires the committed opt-in at cluster creation under D115. VMs with their own storage and macOS guests stay on the machine where they were created. This amends D100's VM self-placement rule. |
| D117 | Protected VM supervisor trust boundary (17 December 2026, taken by the lead, awaiting owner confirmation) | The supervisor trusts the authenticated host daemon to relay committed state and fresh mesh read-back. It remains safe across crashes, restarts, stale reads and lost or duplicate messages. A start or extension still requires the roster-signed grant for the outstanding challenge. The supervisor owns the deadline and confirms stop from its own scope proof. A compromised daemon or another process with its UID is outside Phase 1. |
| D118 | Maintenance acknowledgement boundary (18 December 2026, owner decision) | When one maintenance offer names several hosts, it activates only after every named host has durably prepared the new deadline and acknowledged the offer. A crash before the last acknowledgement leaves every lease as it was. This settles the boundary in phase 1 item 10 and matches the checked maintenance models. |
| D119 | Recovery after losing two of three control nodes (18 December 2026, owner decision) | Phase 1 refuses recovery by approval when two of three control nodes are lost. The single survivor does not intersect every write majority, so it may lack a write the cluster has already acknowledged. Phase 1 enables recovery only for one survivor of two control nodes and two survivors of four. This matches the checked lease models and corrects the recovery section, which listed two of three as recoverable. |
| D120 | Recovery self-pledge conversion (18 December 2026, owner decision) | A bare self-pledge does not count as taking part. A control node that has pledged only to itself may convert once to a lower-ID candidate's authenticated, durable self-pledge for an otherwise identical manifest, before recording a receipt from another node or seeding. It persists the conversion before replying. A converted pledge can never become a self-pledge again. This follows the model's Convert rule and lets simultaneous approvals on two survivors converge on the lower-ID candidate. |
| D121 | Recovery with a maintenance hold (18 December 2026, owner decision) | For a possibly live hold within the certified clock-loss bound, recovery waits through its drift-adjusted deadline and stop tail even if all holding hosts are fenced. Beyond the bound, recovery refuses with a named error unless the approval lists every holding voter or host-only node as powered off or disconnected. With that approval it skips the uncertified hold and observes the ordinary wait. |
| D122 | Epochless join offers (18 December 2026, owner decision) | An epochless offer counts as epoch 1, the epoch before any recovery. Older builds can still join a cluster that has never recovered. Once a recovery has started epoch 2 or later, they are refused as an older epoch and told to rejoin. |
| D123 | Recovery seed identity (18 December 2026, owner decision) | The approved candidate boots the selected image under its own node ID and keeps the replayed state. The new epoch starts with that candidate as its sole voter. |
| D124 | Recovery approval authentication (18 December 2026, owner decision) | The operator keeps an offline installation recovery key and uses it to sign approvals. Every survivor verifies the signature using its durable copy of the installation public key, independently of quorum. |
| D125 | Short name (16 December 2026, owner choice, compatibility policy selected during implementation) | `cvl` is the short form of Canaveral. The installer links `cvl` and `canaveral` to one CLI. The binary names `canaveral` and `canaverald` and `CANAVERAL_*` environment variables stay unchanged. For the 0.10 release line, new installations use the new prefix and upgrades accept the previous `cnv` form. Preserve existing group names, numeric ownership, running cgroups and service discovery so an upgrade does not interrupt a workload. A missing group prefix in the installer journal means a legacy account. The old DNS label remains reserved during the transition. Changing a versioned wire identifier or an operating-system resource that coordinates old and new processes requires its own compatible transition. |
| D126 | Client mode (22 December 2026, owner decision) | A person's device reaches workloads through "a full client mode that is not part of the node network perhaps but more a 'outsider' that needs to consume things running on it but in an authenticated fashion". A client is never a node: it holds no cluster state and is outside the mesh peer plans and fencing. See D127 to D131 and [client mode](client-mode.md). |
| D127 | Who may connect as a client (22 December 2026, owner decision) | Project owners and members. Viewers may not. |
| D128 | Project keys as clients (22 December 2026, owner decision) | A project key can act as a client only with a `client:connect` action in its allowlist. |
| D129 | Client exposure (22 December 2026, owner decision) | A port is reachable by clients when its declaration in the spec says `clients: true`. |
| D130 | First client transport (22 December 2026, owner decision) | The first release streams client connections through the API (`cvl connect`). The access gateway tunnel follows later. |
| D131 | Client device validity (22 December 2026, owner decision) | A client stays valid for 30 days after its last use, and use renews it. After it lapses, its person signs in again. |
| D133 | Projects instead of phases (23 December 2026, owner decision) | Eight projects replace phases 2 to 7: Canaveral OS, containers and services, managed databases, virtual machines, agent sandboxes, device simulators, GitOps and AI models. Canaveral OS comes first: "we first get an os working that can be easily updated". A project is finished on one real machine of each kind it needs; checks across several physical machines follow separately. The order after Canaveral OS is the lead's. See [build order](#build-order). |
| D134 | Work that is dropped (23 December 2026, owner decision) | CI/CD (runners for GitHub, Canaveral pipelines and the block editor) and the Terraform provider are canceled. The public launch of 0.10.0 (D69) is deferred until the owner plans it again. This replaces D21 and the Terraform parts of D12 and D72. |
| D135 | Database kinds (23 December 2026, owner decision) | PostgreSQL, SQLite, Valkey, and MySQL or MariaDB. That MariaDB comes first is the lead's default. |
| D136 | Device types (23 December 2026, owner decision) | iPhone, iPad, Apple Watch, Apple TV and Vision Pro simulators, and Android phone, tablet, Wear OS and Android TV emulators. |
| D137 | Pausing sandboxes (23 December 2026, owner decision) | A sandbox can be paused and resumed from the first version, so it is not always destroyed when its holder stops working. The [design](#lifecycle), including that files return and running programs may not, is the lead's. |
| D138 | Update tracks (23 December 2026, owner decision) | Canaveral OS has a dev, a nightly and a stable track, because development moves too fast for nightly builds alone. "this project is public so nothing should be directly pushed to the nodes": nodes fetch signed builds of merged code themselves. What starts a build, when a build moves to the next track, that it is not rebuilt, and when each track installs are the lead's defaults. See [update tracks](#update-tracks). |

D61–D66 were taken as recommended by the lead and await owner confirmation.
