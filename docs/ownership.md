# Core ownership

Use this map to find the one place allowed to change a fact. It describes
the owner crates and their transaction adapters. [The coordinator](../src/core/domain/src/lib.rs)
re-exports owner contracts. The record layout is public through
`canaveral_domain::persistence`. Outside the domain and the store,
`persistenceAccessExceptions` lists the daemon files that still name it.
[Architecture](architecture.md) takes precedence. Its open decisions stay open.

[`tools/ci/boundaries.json`](../tools/ci/boundaries.json) is the machine copy
of the workspace and module rows below: `components` gives every manifest
directory a kind and, inside the owner graph, an owner, and `modules` gives
every domain and daemon module one owner. `npm run check:boundaries` fails on an unmapped or stale module, and
`npm run check:boundaries -- --report` prints the map. See
[the module map](../tools/README.md#the-module-map).

* **Refactor** (default for every table) means keep behaviour and move the
  decision behind the named owner's interface.
* **Reuse** keeps an implementation behind an adapter.
* **Roadmap** keeps a reference outside the first release.
* **Retire** removes the old path. Under D67, release 0.9 has left `main`:
  tag `v0.9.0` is the reference copy of every retired 0.9 path, and nothing
  retired is ported back except the behaviour a row names.

## Permitted dependencies

Each writer publishes its own typed contract and test fake. Read the last
column as the complete list of domain consumers of that contract. A consumer
imports only the contract. Composition can bind all ports. Clients see only
the [public contract](api-ownership.md).

| Writer and publisher | Crate | What crosses the boundary | Domain consumers |
| --- | --- | --- | --- |
| Identity | `canaveral-domain-identity` | Actor, scope, grant or denial at a revision | Cluster, Storage, Network, Compute, Container, Environment, Access |
| Cluster | `canaveral-domain-cluster` | Node incarnation, capacity reservation, placement, fence and execution permit | Storage, Network, Compute, Container, Environment, Access |
| Storage | `canaveral-domain-storage` | Verified image handle, copy charge and attachment grant | Compute, Container |
| Network | `canaveral-domain-network` | Project attachment, endpoint lease and publication result | Compute, Container |
| Compute | `canaveral-domain-compute` | VM observation and power or stop result | Environment, Access |
| Container | `canaveral-domain-container` | Replica observation, stop proof and bounded ready endpoints | Environment, Access |
| Environment | `canaveral-domain-environment` | Current target, lease generation, deadline and allowed actions | Access |
| Access | `canaveral-domain-access` | Capability session and operation result | None |
| Foundation primitives | `canaveral-domain-foundation` | IDs, versions, time values, errors, workload state and attachment references | All eight |

Each owner with a crate links only the crates of the owners it may use, of
strictly lower rank in the order below, and the workspace crates its row in
`ownerAllowances` names; `ownerCrates` in
[`tools/ci/boundaries.json`](../tools/ci/boundaries.json) gives each owner
crate its rank, and `npm run check:boundaries` fails on an upward or sibling
edge, of any kind, and on an unlisted owner crate. `canaveral-domain` is the
transaction coordinator and the record encoding, at composition level above
every owner crate. It re-exports the owner contracts below Access and adapts
their decisions into atomic transactions. `canaverald` composes the owner
crates and the coordinator.

The order below runs from consumers to providers. Only the table grants
imports. Foundation primitives are a leaf. The Foundation coordinator is
part of composition and cannot be imported by any domain.
`owners` in [`tools/ci/boundaries.json`](../tools/ci/boundaries.json) is the
machine-readable copy of the consumer table, and `npm run check:boundaries`
enforces it, between crates and between converted modules, locally and in
the validate job; a test fails when the two differ. See
[the owner order](../tools/README.md#the-owner-order).

```text
daemon composition and transaction coordinator
  > Access > Environment > {Compute, Container}
  > {Network, Storage} > Cluster > Identity > Foundation
```

| Outer publisher | Contract and consumers | Permitted dependencies |
| --- | --- | --- |
| Foundation coordinator | Atomic apply, receipts, read views and change stream for daemon entry points | Domain ports and persistence port |
| Host | Committed dispatch and recovered observations for composition | Execution, storage, network and cluster ports |
| Lifecycle | Installation and repair results for local entry points | Service and filesystem adapters, version and format probes |
| Clients | SDK bindings for CLI, MCP and dashboard | Public wire contract only |
| Models, Pipelines | Roadmap only | No first-release edges |

Composition binds Host and Lifecycle. Neither imports composition. The
persistence adapter and host drivers implement ports without importing
consumers. SDK generation reads assembled wire artifacts offline.

* An owner's implementation depends on its own ports and allowed published
  interfaces. Each adapter depends on the port it implements. Provider
  contracts contain no implementations. Persistence implements transaction
  ports privately. Only composition knows concrete adapters. No peer
  implementation imports, wildcard re-exports, reverse dependencies through
  tests or platform features, or public types pointing into private records.
* Return data through composition to avoid a reverse import. For example,
  Container supplies ready replicas. Composition validates project, revision,
  incarnation, permit and attachment deadline and passes a Network-defined
  endpoint input to Network. Stale or missing evidence cannot publish.
  Cluster similarly takes resource requirements and copy charges as data.
  Access submits lifecycle intents to the target owner.
* One deterministic apply transaction binds actor and prepared facts to the
  same revision, stages owner changes, validates grants and charges together
  and commits once. Preserve savepoints, proof checks, receipt replay,
  change order, pruning and snapshots. No external effects during apply.
  Dispatch committed work only. On uncertainty recover the journal and
  submit observations to the writer before retrying.

## Replicated records

Cross-check [apply.rs](../src/core/domain/src/apply.rs),
[model.rs](../src/core/domain/src/model.rs) and
[store.rs](../src/core/domain/src/store.rs). Names below are
`RecordKey` families. A trailing `*` includes every matching variant.
The writer above is also the only source of projections to its listed readers.
`key_owner` and `handler_owner` in
[apply/scope.rs](../src/core/domain/src/apply/scope.rs) encode
these tables and the dispatch index below, and change together with them;
the `recordAccess` entries in
[`tools/ci/boundaries.json`](../tools/ci/boundaries.json) list the modules
that still name the record layout, and
[Foundation](../src/core/foundation/guide.md#owner-scoped-record-access) describes the path.
In test builds every prepared plan is checked against them: a handler that
stages another owner's key fails unless `LEGACY_FOREIGN_WRITES` lists the
write with the issue that removes it, or marks a composition arm.
Families added since this map was first written fall under the wildcard
rows: VolumeCopy, VolumeCopyIdentity, VolumeRecoveryAudit,
VolumeFloorRevision, VolumeConsumerStopped, VolumeUsage and
VolumeOperationSequence under `Volume*`, and ServiceHealth under `Service*`.
ServiceReplicaSpan and ServiceRestartStreak resolve by the kind of their
object, which is a service. `handler_owner` classifies Initialise and the
tenant arms Delete and EditProjectMember as composition, because they stage
several owners' rows in one plan.

| Writer | Keys |
| --- | --- |
| Identity | OrganisationGrant, ProjectGrant, Password, AccountMemberships, MembershipRevision, OrganisationWatchRevision, ProjectWatchRevision, OrganisationRevision, Session, SessionId, BootstrapSetup, ProjectKey, Setup, PendingSetup, LeaseCredential |
| Cluster | NodeDefaults, RecoveryKey, JoinVerifier, JoinBinding, HostContact, LeaseAdmission, LeasePermit, ProtectedHostLiveness, LossTimingProfile, ProtectedHostLoss, StatelessReplacement, ReplacementGeneration, CapacityLedger, AssignmentNode, AssignmentRevision, PermanentReservation, PermanentUsage, PermanentPermit, PermanentPermitSequence, PermanentFence, PermanentDrain, PermanentExecutionFence |
| Storage | Volume*, ExecutionVolumes, PinnedServiceImages |
| Network | MeshPlacementAdmission, ProjectNetwork*, Ingress*, Hostname*, SharedWeb*, ProjectHostnames, NodeHostname* |
| Environment | Ephemeral* |
| Container | Service*, RemoteProgress |
| Execution owner by kind | PermanentRuns, PermanentRestart, PermanentProtection |
| Foundation transaction coordinator | Receipt, ReceiptQueue, BudgetReceipt, Maintenance, LabLossTiming, ProtectedHostFailover, PruneQueue, SchedulerMaintenance, SchedulerPruneQueue |
| Resource owner below | Subject |

`Subject` dispatch is exhaustive. For an object, use its collection.
The same owner stages its indexes, change and deletion.

| Writer | Subject or collection | Resource payload |
| --- | --- | --- |
| Identity | Account, Organisations, OrganisationMembers, Projects, ProjectMembers, ProjectKeys, SetupCredentials | Account, Organisation, OrganisationMember, Project, ProjectMember, ProjectKey, SetupAudit |
| Cluster | Installation, Nodes, JoinTokens, node defaults key | Installation, Node, JoinToken, NodeDefaults |
| Storage | Volumes, LiveVolumes, VolumeReferences, VolumeEngineFloors | Volume |
| Environment | Ephemeral* | Ephemeral |
| Network | HostnameReconcile | Route hostname index |
| Execution owner by kind | Permanent, PermanentLive, PermanentReconcile, PermanentRuns | Permanent with VM → Compute, Service → Container, Route → Network |

Each “execution owner by kind” row expands into three disjoint logical
families. Only Compute can stage VM keys, only Container can stage service
keys and only Network can stage route keys. This includes restart, runs,
protection and reconcile indexes where applicable. Give each a typed view
restricted to its kind. Reject a mismatched kind or missing binding. Derive
kind from the bound object or committed work and preserve it on cleanup.
The shared physical encoding stays private to persistence. For shared scans the coordinator merges owner projections
in cursor order. A reference to a volume belongs to Storage even when a VM
edit triggers it. Ingress permission is Network policy evaluated with an
Identity grant. Identity issues lease credentials using a prepared Environment
generation. Environment alone advances that generation.

The shared quota stays with Environment (decision 13): the organisation
ceiling, the organisation and project ephemeral policies and ephemeral held
usage. Composition passes the owners of permanent compute (Compute and
Container) a read-only `TenantQuota` fact, `limits` and `ephemeral_held`,
and those owners write only `PermanentUsage`. Environment reads permanent use
through `total_held`. The `/ephemeral-policy` and `/ephemeral-ceiling`
operations stay with Environment. Preemption holds run the other way:
Cluster defines the `PlacementHolds` port and Environment implements it, so
Cluster and Container no longer import Environment.

### Stored values

The key determines the writer even when the same `Record` encoding serves
several indexes. Grant can index a tenant grant, join token or volume copy.
Maintenance can describe receipt retention or Network queues. Tombstone reserves a resource ID. Pruned removes the key.
Only the persistence adapter serializes values, commits staged writes and
restores snapshots. It cannot originate policy changes.

| Writer | Record variants |
| --- | --- |
| Identity | LeaseCredential, Password, AccessRevision, Memberships, Session, Setup, PendingSetup |
| Cluster | CapacityLedger, AssignmentNode, PermanentUsage, PermanentReservation, PermanentPermit, JoinBinding, HostContact, LeaseLedger, LeaseExecution, ProtectedHostLiveness, LossTimingProfile, ProtectedHostLoss, StatelessReplacement |
| Storage | PinnedServiceImages, Volume* |
| Network | Hostname*, SharedWebListeners, Ingress*, MeshPlacementAdmission, ProjectNetwork* |
| Container | RemoteProgress, Service* |
| Environment | Ephemeral* |
| Execution owner by kind | PermanentRuns, PermanentRestart, PermanentWork, PermanentCleanupRun, PermanentProtection |
| Foundation | ReceiptQueue, BudgetReceipt, PruneEntry, Receipt, LabLossTiming, ProtectedHostFailover |
| Key owner above | Grant, Maintenance, Resource, ExecutionRevision, PermanentObject, Tombstone, Pruned |

## Handlers

Paths are relative to `src/core/domain/src`. A directory includes
its children and tests unless split below. The handler owner also publishes
the command result and corresponding query view. The `modules` key of
[`tools/ci/boundaries.json`](../tools/ci/boundaries.json) holds the same
assignment per module; a module still marked `unsplit` there names the
issue that splits it.

| Owner | Current source and responsibility |
| --- | --- |
| Foundation | the `canaveral-domain-foundation` crate (IDs, versions, time values, errors, resource references and shared permanent-spec validation), lib composition, persistence (the record layout's one public path), store ports and memory adapter, testing, boundary_fixtures, wire watch envelopes, routes, apply dispatch, settle, replay, relative time, generic get/list/scan, apply/maintenance receipts and change retention |
| Identity | the `canaveral-domain-identity` crate (resources, credentials and role policy), apply/identity (session, setup and tenant handlers, identification and watch access), apply/mutation tenant CRUD, apply/identity/lease_key credential checks |
| Cluster | the `canaveral-domain-cluster` crate (node identity and roles, capacity ledgers, placement, protected-execution lease types, the execution permit, reservation identity, run observations, restart values, host contact and the control role's rules), cluster_records (the protected-execution, host contact and standing records, the control role's row effect and the relay rules over commands), apply/mutation/cluster enrolment, inventory and assignments, installation bootstrap and edits in apply/mutation, placement explanation in apply |
| Environment | the `canaveral-domain-environment` crate (ephemeral specs, policies, scopes, capacity and usage, and the lease scope and target types published to Access), apply/environment queue, preemption, expiry and cleanup, its typed record view (apply/environment/records), the lease facts and liveness rule that Identity's lease-key checks read (`lease_facts`, `live_lease`) |
| Compute | the `canaveral-domain-compute` crate (VM spec, validation, lease binding and exit restart); apply/compute projects committed facts and stages runs, restart and protection through `VmView`; apply/permanent stages VM transitions. Cluster's protected admission asks it through the binding facts that composition passes from apply/execution |
| Container | the `canaveral-domain-container` crate (service spec, validation, remote progress, slot planning and readiness); container_output; remote_service dispatch commands; apply/container and apply/permanent read facts and stage placement, readiness and restart |
| Storage | the `canaveral-domain-storage` crate (volumes, their specs, copies, requirements, operations, recovery and engine floors), apply/storage and apply/storage/images, copy and attachment accounting in apply/permanent |
| Network | the `canaveral-domain-network` crate (ingress, hostname, hostname_keys, hostname_order and the project network values), network (the endpoint snapshot, mesh admission and route values, and the reads over Network's records), apply/network (hostname and ingress handlers), apply/project_network, apply/project_endpoints, permanent route spec |
| Access | the `canaveral-domain-access` crate (capability dispatch over authorized targets, lifecycle delegation, network channels, providers, the remote relay, RFB and SSH), which reads committed state only through its `CommittedState` port. No separate replicated session writer |
| Foundation contract assembly | Retire the manual routes table. Split model resource types, commands, errors and views by the tables here. `model.rs` contains resource types, not inference |

### Dispatch index

Each name is a `command:` or `query:` suffix from the
[coverage map](../tools/ci/coverage.yaml). “By kind” uses the
execution-owner rule above. Foundation routes generic reads to owner views.
Identity deletes only tenant records. For project deletion, composition
supplies same-revision usage facts from Environment, Storage and Cluster.
Reject nonempty projects with `ParentNotEmpty`. Only composition can
coordinate cleanup intents and each affected owner deletes its own rows.

| Handler | Mutations | Queries |
| --- | --- | --- |
| Cluster | Initialise, ReportInventory, EditInstallation, RegisterRecoveryKey, RotateRecoveryKey, EditNode, ConfigureNode, SetNodeDefaults, CreateJoinToken, RevokeJoinToken, EnrolNode, ActivateNode, PublishControlCa, RemoveNode, RotateNodeIdentity, Assign, Unassign, WithdrawUnadmittedVm, SetPlacementHold, SetNodeDraining, ReplaceNodeEnrolmentKey, PermitPermanentReport, FencePermanentExecution, AssignPermanent, ConfirmControlSet, ObserveHost, AdmitProtectedExecution, RenewProtectedExecution, RetireProtectedExecution, ObserveProtectedHostSilence, SetLossTimingProfile, DeclareProtectedHostLost | LocalNode, LocalInstallationStatus, NodeDefaults, RecoveryKey, CapacityLedger, ExplainPlacement, PlanPlacement, AssignmentNode, LocalCluster, NodeUsage, JoinMaterial, HostContact, LeaseAdmission, ContainerFenceFloor |
| Identity | RefreshOperatorSetup, IssueFirstOwnerSetup, CreateOrganisation, EditOrganisation, CreateOrganisationMember, EditOrganisationMember, IssueSetup, CreateProject, EditProject, CreateProjectMember, EditProjectMember, CreateProjectKey, Delete, EditMe, RedeemSetup, AcceptSetup, SignIn, SignOut, IssueLeaseKey | CheckSetup, Login, Session, GrantCandidates, Me, LeaseKeyPrevious |
| Foundation | RelativeTime | WatchCheckpoint, Get, List, Replay |
| Environment | SubmitEphemeral, SetEphemeralPolicy, CancelEphemeral, ReadyEphemeral, RenewEphemeral, ExpireEphemeral, AdmitEphemeral, NoticeEphemeralPreemption, FinishEphemeralPreemption, ReleaseEphemeral, DestroyEphemeral, AdvanceClock, SetEphemeralCeiling, FailEphemeral, CancelEphemeralPreemption | EphemeralPolicy, EphemeralQueue, ExplainEphemeral, PlanEphemeralAdmission, Clock, EphemeralCeiling, LeaseTarget, LifecycleLeaseTarget, BulkLease |
| By kind | CreatePermanent, CreateClusterVm, EditPermanent, DeletePermanent, ManagePermanent, ReportPermanent, ConfirmPermanentRemoval, SetPermanentProtection, UpdatePermanentRun | PermanentReconcile, PermanentExecution, PermanentRunScan, PermanentCleanupRun, PermanentScanAfter |
| Storage | CreateVolume, GrowVolume, DeleteVolume, AllocateVolume, GrantVolumeAttachments, BeginVolumeOperation, ReportVolume, ClearVolumeHold, RefreshPermanentVolumes, DiscardVolumeCopy | PlanVolume, VolumeCopy, VolumeEngineFloor, VolumeEngineFloors, VolumeRecovery |
| Container | FinishServiceScaleDown, ReportServiceProbe, RefreshServiceReadiness, RemotePlacement | ServiceEndpoints, ServicePlacement, RemoteDispatch |
| Network | IssueIngressProjection, SetIngressLimits, SetIngressAddresses, SetIngressDelegation, SetIngressPermission, PublishIngress, WithdrawIngress, ConfirmIngressWithdrawal, CheckHostnameWrappingKey, UpdateHostnameAcmeAccount, SetHostnameLimits, SetSharedWebListeners, ClaimHostname, VerifyHostname, RefreshHostnameProof, WithdrawHostname, AuthorizeHostnameServing, ObserveHostnameNode, BeginHostnameOrder, UpdateHostnameOrder, FinishHostnameOrder | ProjectEndpoints, Ingress, Hostname |

## Workspace and daemon

The [workspace](../Cargo.toml) has 31 members, and the Console is a
workspace of its own that the core excludes. Every one is a component in
[`tools/ci/boundaries.json`](../tools/ci/boundaries.json); the kind column is
its `components` entry, and the owner column its owner. `Mixed` crates name
`mixed` there and divide by module; contracts, tools, the SDK and clients
stay outside the owner graph. The owner publishes the adapter interface to
composition. Reuse applies to the implementation, even where callers need
narrower interfaces. The 0.9 crates the first version of this table listed
(guest-agent, guest-protocol, libvirt-native, apple-satellite, runner-client,
execution-core, host-installer and model-execution) left `main` under D67;
tag `v0.9.0` keeps them.

| Owner | Member directory | Kind | Disposition |
| --- | --- | --- | --- |
| Mixed | `src/core/domain` (split above) | library | Refactor |
| Foundation | `src/core/foundation` (IDs, versions, time values and errors, permanent workload state, attachment references and spec validation helpers, lifted out of the domain and re-exported by it; links no workspace crate) | library | Reuse; the first owner crate |
| Identity | `src/core/access/identity` (Identity resources, credentials and role policy, lifted out of the domain and re-exported by it; links only the Foundation crate) | library | Reuse |
| Cluster | `src/core/cluster/placement` (node identity and roles, capacity ledgers, placement, protected-execution lease types, execution permits, reservation identity, run observations, restart values and host contact, lifted out of the domain and re-exported by it; links only the Foundation crate) | library | Reuse |
| Network | `src/core/networking/domain` (ingress, hostnames and the project network values, lifted out of the domain and re-exported by it; links only the Foundation crate) | library | Reuse |
| Storage | `src/core/storage/domain` (the volume contract, lifted out of the domain and re-exported by it; links only the Foundation and Cluster crates) | library | Reuse |
| Compute | `src/core/compute/domain` (VM spec, boot and attachment validation, protected lease bindings and exit restart policy) | library | Reuse; links Cluster and Foundation |
| Container | `src/core/compute/backends/container/domain` (service spec, validation, launch identity, slot planner, remote progress, readiness and exits) | library | Reuse; links Cluster and Foundation |
| Environment | `src/core/compute/environments` (the ephemeral contract and the lease scope, lifted out of the domain and re-exported by it; links only the Foundation and Cluster crates) | library | Reuse |
| Access | `src/core/access` (capability dispatch, lifecycle delegation, network channels, providers, the remote relay, RFB and SSH, lifted out of the daemon; links the Environment, Cluster, Identity and Foundation crates and Access's contract and wire crates, never the coordinator, the store or the daemon) | library | Reuse; the daemon implements its `CommittedState` port in `capability_store` |
| Foundation | `src/core/cluster/store` (SQLite with Raft and snapshots) | persistence | Refactor |
| Mixed | `src/apps/daemon` (composition below) | daemon | Refactor |
| None (contract) | `src/core/api` (the server's generated wire types) | contract | Reuse; generated, never edited |
| None (tool) | `tools/build/api-gen` (assembles `src/core/api/openapi.yaml` and `src/core/api/openapi.json` and generates `canaveral-api`) | tool | Reuse |
| None (tool) | `tools/build/sdk-codegen` (`canaveral-sdk-codegen`: writes the SDK route table, error codes and wire types from `src/core/api/openapi.yaml`) | tool | Reuse |
| Clients | `src/sdk/rust` (the one SDK, D72) | sdk | Refactor onto the generated contract |
| Clients | `src/apps/cli` (CLI and MCP) | client | Refactor onto the SDK |
| Clients | `src/apps/console` (excluded from the workspace, D73) | client | Reuse |
| Lifecycle | `src/apps/daemon/install` | library | Reuse service, layout, state format and rollback |
| Compute | `src/core/compute/backends/vm`, `src/core/compute/supervisor` | library | Reuse drivers and supervisor behind permits |
| Compute | `src/core/compute/backends/vm/providers/apple/ownership` | library | Refactor ownership helper into the Apple driver; kept until a real-hardware Apple trial |
| Container | `src/core/compute/backends/container` | library | Reuse containerd, registry transport, unpack, task recovery and output |
| Storage | `src/core/storage/volumes`, `src/core/compute/images` | library | Reuse disk and image custody |
| None (tool) | `src/core/compute/backends/vm/boot` (an image tool for Storage: boot bundle construction and bootstrap inputs, outside the daemon's link closure) | tool | Reuse |
| None (test) | `src/core/api/tests/contract-probe` (a test-only operation that proves the contract, bindings and routes come from one source; nothing may depend on it) | test | New |
| Network | `src/core/cluster/mesh`, `src/core/networking/workloads` | library | Reuse mesh, attachment and resolver adapters |
| Access | `src/core/access/capabilities`, `src/core/compute/backends/vm/guest-agent`, `src/core/compute/backends/vm/guest-agent/protocol` | library | Reuse capability bounds, guest and wire implementation |
| Environment | `src/core/compute/backends/mobile`, `src/core/compute/backends/mobile/native` | library | Reuse lease logic and the native lease supervisor for the mobile drivers |

### Daemon modules

Under [canaverald/src](../src/apps/daemon/src) names omit `.rs`.
`main.rs` is the binary root: its modules are `canaverald-bin::…` in the
module map, and the library's are `canaverald::…`. A module owns its subtree
except the explicit carve-outs. Local commands serve, provision, inspect or
recover a node. Under D50, running-installation commands, MCP and dashboard
assets stay outside the daemon.

| Owner | Module or responsibility |
| --- | --- |
| Composition | main, lib, config and the api envelope (`composition` in the module map). Split operation handlers per [API map](api-ownership.md) (`api` is `unsplit`, CVRL-105) |
| Foundation | limits, private_file, transport, diagnostics, cursor, watch, openapi (the contract that the `--openapi` probe prints), api/input decoding |
| Lifecycle | local_cli, local_status, install_cli, version and format probes |
| Identity | auth, request actor and scope validation |
| Cluster | control_features, control_membership, control_proof, control_renewal, host bootstrap and inventory, node_enrolment root, control, member, replica, renewal, first_placement and placement authority (`node_enrolment` is `unsplit`, CVRL-95) |
| Host | workload_host driver port (`unsplit` with Compute, CVRL-97), the virtual-machine-only local reconcile loop with reconcile/journal and reconcile/slot, remote_placement scan and retry (the only service lane), node_enrolment/host_executor_native and executor queue, liveness, threads, recovery, fence_floor, worker and worker/driver |
| Compute | every kind decision of the local reconcile lane, which runs virtual machines only: reconcile/compute (the VM restart after a committed exit) and the VM driver contract in workload_host, and compute (VmWorkloadDriver, the execution journal and the protected launch), the only daemon module besides the executor worker and its driver adapter (carve-outs until CVRL-98 and CVRL-103) that names `canaveral_vm` |
| Container | every service decision, made only in the remote lane: the Container owner's slot planner (formerly remote_placement/plan) and remote_placement/images, node_enrolment/placement, api/output, container_output, node_enrolment/output, executor/output and executor/probes, and the test-only registry_fixture |
| Network | ingress, acme, api/hostname, remote_placement/routes (deleted-route removal on the control scan), node_enrolment/{mesh,ingress,control/ingress_control}, executor/{endpoints,project_endpoints,worker/ingress,worker/routed} |
| Access | api/{capabilities,capability_display,capability_network} and capability_store, the adapter that answers Access's `CommittedState` port from the store. The Access module itself is the `canaveral-domain-access` crate, which the library names `access` |

### Local durability

The named adapter alone writes its journal and publishes recovery results to
the consumers shown. A worker reports evidence through composition. No
consumer opens another adapter's journal to infer authority.

| Writer | Local record or implementation | Result consumers |
| --- | --- | --- |
| Foundation store | database, records, schema versions, raft log, snapshot, replication persistence, archive, loss history and leader-command replay | Coordinator, Cluster recovery |
| Cluster node adapter | Enrolment identity, membership proof and renewal state | Local recovery, Host |
| Host reconciler | reconcile pending operation and dispatch identity | Compute |
| Host executor | executor intents, receipts, terminal acknowledgements, renewals, natural exits and fence floor | Cluster and execution owner |
| Compute supervisor | supervisor record and renewal journal, VM engine store, QEMU ownership and Apple helper state | Host recovery |
| Container runtime | container journal, task lifecycle, namespace, stop proof and retained output | Host, authorized output adapter |
| Network mesh | mesh revision, key rotation and peer floor journal | Mesh worker, Cluster admission |
| Network attachments | network journal, generation watermark, resolver and route projections | Host executor, Network ingress |
| Network ingress | worker/ingress listener journal, ACME custody files | Listener recovery and certificate worker |
| Storage disk | Volume markers, staging ownership and watermarks | Storage recovery |
| Storage image cache | Image journal, pins and verified digest handles | Compute, Container |
| Lifecycle installer | install ledger, service and state-format markers | Local repair, upgrade and rollback |
| Access providers | Retained relay sessions and pending SSH operations | Access recovery within the session lifetime |

### Other sources and the 0.9 boundary

Specific rows override the general retirement of the old controller.
See [existing code](architecture.md#existing-code) for D19, D33 and D67.
Under D67 every 0.9 path below except `VirtualMachines/` (now
`src/core/compute/backends/vm/providers/apple/helper/`), `tools/` and
`tools/build/verify-linux-boot-inputs.mjs` has left `main`; tag `v0.9.0` keeps
them, and a Refactor or Roadmap row ports behaviour from that copy.

| Owner | Sources and responsibilities | Disposition |
| --- | --- | --- |
| Compute | VirtualMachines/ and coordination/src/providers/apple-native.rs | Reuse Swift helper and ownership checks |
| Storage | tools/{linux-guest-builder,browser-image,desktop-image,macos-image}, script/build_guest_bundle.mjs (0.9 only), tools/build/verify-linux-boot-inputs.mjs | Refactor builders behind verified image inputs |
| Lifecycle | src/os, dual-slot image and rollback | Roadmap |
| Lifecycle | coordination/src/updates, control/updates, protocol update definitions, script/build_runtime_release.mjs and script/publish_release.mjs | Retire old delivery path after extracting signed verification, drain, health and rollback behaviour for node and engine updates |
| Access | coordination/src/protocol/capabilities and guest/windows | Refactor contracts, use Windows behaviour as reference only |
| Access | Node guest worker and seven-agent service | Retire |
| Environment | Android and iOS providers | Refactor proven lease logic into future mobile adapters |
| Environment | Browser automation | Roadmap adapter for the browser workload kind |
| Environment | Legacy warm pools | Roadmap under D33 |
| Clients | dashboard/, sdk/typescript/ | Retired by D73. The Console (`src/apps/console`) and the Rust SDK replace them |
| Clients | coordination/src/dashboard.ts, canaveral/web, legacy SDK and consumer schema | Retire gateway, embedded copy and 0.x client path |
| Foundation | Remaining coordination/ controller, host, CLI, tests, runner enrolment, two-ledger mapping, migration fixtures, Kubernetes node deployment | Retire after consulting behaviour and failure cases |
| Compute | Hyper-V provider | Retire |
| Models | Legacy jobs and model-jobs APIs | Retire both |
| Storage | Cold storage and device baselines | Refactor into moves, backups and snapshots |
| Network | Private previews | Refactor into routes |
| Pipelines | Dashboard builds | Roadmap |
| Access | Legacy recording, live view and tunnels | Roadmap. Current display and tunnel capabilities stay in Access |
| Foundation | Events, usage, alerts, qualification/ and script/qualification.mjs | Roadmap. Keep current watch, capacity accounting and real hardware acceptance separate |

## Coverage ownership

Use [core testing](testing.md) and [coverage.yaml](../tools/ci/coverage.yaml).
Each family has one inventory maintainer below. That maintainer checks
completeness, including job-to-test mappings. The owner of a behaviour
supplies the tests. For feature and trait IDs, use the implementing module
above. For cross-boundary traits use the publisher. Foundation owns the
inventory mechanism and integration checks. Prefixes include
all suffixes. Keep existing uncovered and unhosted cases visible.

| Maintainer | Coverage families | Inventory under tools/ci (omit .coverage.mjs) |
| --- | --- | --- |
| Foundation | api, command, query, state, trait, error, feature, config-limit, limit, watch-refusal | check-coverage.mjs, lab, native |
| Clients | cli, mcp-tool | mcp, sdk, console |
| Lifecycle | daemon, installer-* | installer, release |
| Cluster | gate-change, leader-command-*, lease-wire-*, loss-history-op, membership-*, node-deadline, renewal-*, replication-limit | check-coverage.mjs cluster inputs |
| Compute | apple-*, supervisor-* | vm, supervisor |
| Container | container-*, registry-* | container, remote-service |
| Network | mesh-*, network-* | mesh, linux-mesh, macos-mesh, project-network |
| Storage | image-*, volume-* | image-cache, storage |
| Access | agent-*, capability-*, stream-conformance | capability |

For unhosted trials, Compute owns vm-*, firecracker-* and supervisor-*.
Network owns mesh-*, linux-mesh-* and macos-mesh-*. Lifecycle owns
bootstrap-host-* and installer-*. Storage owns local-volume-*, Container
owns container-* and Access owns agent-*. Cluster owns the six uncovered
lease features.

For review, compare Cargo workspace members, domain and daemon modules
(`npm run check:boundaries -- --report` prints them with their owners),
`RecordKey`, `Record`, `Subject`, `Collection`, `Resource`, `Mutation` and
`QueryKind` with these tables. Check the API inventory in both directions
and run `node tools/ci/check-coverage.mjs` with the testing guide's
dependencies. A new family needs a writer, disposition and consumers before
extraction. Fixture and coverage checks cannot establish hardware support.
