# Core ownership

Use this map to find the one place allowed to change a fact. It describes
the extraction from the tree at `72bce1515`. Today
[`lib.rs`](../../crates/canaveral-domain/src/lib.rs) exports peer types and
the daemon can read the whole store. The boundaries below are targets.
[Architecture](../architecture.md) takes precedence. Its open decisions stay open.

* **Refactor** (default for every table) means keep behaviour and move the
  decision behind the named owner's interface.
* **Reuse** keeps an implementation behind an adapter.
* **Roadmap** keeps a reference outside the first release.
* **Retire** removes the old path once replaced. D19 leaves 0.9 intact meanwhile.

## Permitted dependencies

Each writer publishes its own typed contract and test fake. Read the last
column as the complete list of domain consumers of that contract. A consumer
imports only the contract. Composition can bind all ports. Clients see only
the [public contract](api-ownership.md).

| Writer and publisher | What crosses the boundary | Domain consumers |
| --- | --- | --- |
| Identity | Actor, scope, grant or denial at a revision | Cluster, Storage, Network, Compute, Container, Environment, Access |
| Cluster | Node incarnation, capacity reservation, placement, fence and execution permit | Storage, Network, Compute, Container, Environment, Access |
| Storage | Verified image handle, copy charge and attachment grant | Compute, Container |
| Network | Project attachment, endpoint lease and publication result | Compute, Container |
| Compute | VM observation and power or stop result | Environment, Access |
| Container | Replica observation, stop proof and bounded ready endpoints | Environment, Access |
| Environment | Current target, lease generation, deadline and allowed actions | Access |
| Access | Capability session and operation result | None |
| Foundation primitives | IDs, versions, time values and errors | All eight |

The order below runs from consumers to providers. Only the table grants
imports. Foundation primitives are a leaf. The Foundation coordinator is
part of composition and cannot be imported by any domain.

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

Cross-check [apply.rs](../../crates/canaveral-domain/src/apply.rs),
[model.rs](../../crates/canaveral-domain/src/model.rs) and
[store.rs](../../crates/canaveral-domain/src/store.rs). Names below are
`RecordKey` families. A trailing `*` includes every matching variant.
The writer above is also the only source of projections to its listed readers.

| Writer | Keys |
| --- | --- |
| Identity | OrganisationGrant, ProjectGrant, Password, AccountMemberships, MembershipRevision, OrganisationWatchRevision, ProjectWatchRevision, OrganisationRevision, Session, SessionId, BootstrapSetup, ProjectKey, Setup, PendingSetup, LeaseCredential |
| Cluster | NodeDefaults, JoinVerifier, JoinBinding, HostContact, LeaseAdmission, LeasePermit, CapacityLedger, AssignmentNode, AssignmentRevision, PermanentReservation, PermanentUsage, PermanentPermit, PermanentPermitSequence, PermanentFence, PermanentDrain, PermanentExecutionFence |
| Storage | Volume*, ExecutionVolumes, PinnedServiceImages |
| Network | MeshPlacementAdmission, ProjectNetwork*, Ingress*, Hostname*, SharedWeb*, ProjectHostnames, NodeHostname* |
| Environment | Ephemeral* |
| Container | Service*, RemoteProgress |
| Execution owner by kind | PermanentRuns, PermanentRestart, PermanentProtection |
| Foundation transaction coordinator | Receipt, ReceiptQueue, BudgetReceipt, Maintenance, PruneQueue, SchedulerMaintenance, SchedulerPruneQueue |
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

### Stored values

The key determines the writer even when the same `Record` encoding serves
several indexes. Grant can index a tenant grant, join token or volume copy.
Maintenance can describe receipt retention or Network queues. Tombstone reserves a resource ID. Pruned removes the key.
Only the persistence adapter serializes values, commits staged writes and
restores snapshots. It cannot originate policy changes.

| Writer | Record variants |
| --- | --- |
| Identity | LeaseCredential, Password, AccessRevision, Memberships, Session, Setup, PendingSetup |
| Cluster | CapacityLedger, AssignmentNode, PermanentUsage, PermanentReservation, PermanentPermit, JoinBinding, HostContact, LeaseLedger, LeaseExecution |
| Storage | PinnedServiceImages, Volume* |
| Network | Hostname*, SharedWebListeners, Ingress*, MeshPlacementAdmission, ProjectNetwork* |
| Container | RemoteProgress, Service* |
| Environment | Ephemeral* |
| Execution owner by kind | PermanentRuns, PermanentRestart, PermanentWork, PermanentCleanupRun, PermanentProtection |
| Foundation | ReceiptQueue, BudgetReceipt, PruneEntry, Receipt |
| Key owner above | Grant, Maintenance, Resource, ExecutionRevision, PermanentObject, Tombstone, Pruned |

## Handlers

Paths are relative to `crates/canaveral-domain/src`. A directory includes
its children and tests unless split below. The handler owner also publishes
the command result and corresponding query view.

| Owner | Current source and responsibility |
| --- | --- |
| Foundation | lib composition, store ports and memory adapter, testing, wire watch envelopes, apply dispatch, settle, replay, relative time, generic get/list/scan, maintenance receipts and change retention |
| Identity | authorization, credentials, apply identification and watch access, apply/mutation tenant CRUD, setup, grants and sessions, apply/lease_key credential checks |
| Cluster | cluster, lease, host_contact, scheduler, apply/mutation/cluster enrolment, inventory and assignments, installation bootstrap and edits in mutation, placement explanation and protected execution in apply |
| Environment | ephemeral, apply/ephemeral queue, preemption, expiry and cleanup, apply/lease_key target and generation checks |
| Compute | permanent VM spec and apply/permanent VM transitions |
| Container | permanent service spec, apply/permanent/service, remote_service and apply/remote_service replica planning, dispatch and probes, container_output |
| Storage | storage, apply/storage, copy and attachment accounting in permanent and image pins in remote_service |
| Network | apply/project_network, apply/project_endpoints, permanent route spec, ingress and apply/ingress (budget, projection), hostname, hostname_keys, hostname_order and apply/hostname (challenge, HTTP, HTTPS, keys, order) |
| Access | Capability dispatch over authorized targets in the daemon. No separate replicated session writer |
| Foundation contract assembly | Retire the manual routes table. Split model resource types, commands, errors and views by the tables here. `model.rs` contains resource types, not inference |

### Dispatch index

Each name is a `command:` or `query:` suffix from the
[coverage map](../../script/core/coverage.yaml). “By kind” uses the
execution-owner rule above. Foundation routes generic reads to owner views.
Identity deletes only tenant records. For project deletion, composition
supplies same-revision usage facts from Environment, Storage and Cluster.
Reject nonempty projects with `ParentNotEmpty`. Only composition can
coordinate cleanup intents and each affected owner deletes its own rows.

| Handler | Mutations | Queries |
| --- | --- | --- |
| Cluster | Initialise, ReportInventory, EditInstallation, EditNode, ConfigureNode, SetNodeDefaults, CreateJoinToken, RevokeJoinToken, EnrolNode, ActivateNode, PublishControlCa, RemoveNode, RotateNodeIdentity, Assign, Unassign, SetPlacementHold, ReplaceNodeEnrolmentKey, PermitPermanentReport, FencePermanentExecution, AssignPermanent, ConfirmControlSet, ObserveHost, AdmitProtectedExecution, RenewProtectedExecution, RetireProtectedExecution | LocalNode, LocalInstallationStatus, NodeDefaults, CapacityLedger, ExplainPlacement, PlanPlacement, AssignmentNode, LocalCluster, NodeUsage, JoinMaterial, HostContact, LeaseAdmission, ContainerFenceFloor |
| Identity | RefreshOperatorSetup, IssueFirstOwnerSetup, CreateOrganisation, EditOrganisation, CreateOrganisationMember, EditOrganisationMember, IssueSetup, CreateProject, EditProject, CreateProjectMember, EditProjectMember, CreateProjectKey, Delete, EditMe, RedeemSetup, AcceptSetup, SignIn, SignOut, IssueLeaseKey | CheckSetup, Login, Session, GrantCandidates, Me, LeaseKeyPrevious |
| Foundation | RelativeTime | WatchCheckpoint, Get, List, Replay |
| Environment | SubmitEphemeral, SetEphemeralPolicy, CancelEphemeral, ReadyEphemeral, RenewEphemeral, ExpireEphemeral, AdmitEphemeral, NoticeEphemeralPreemption, FinishEphemeralPreemption, ReleaseEphemeral, DestroyEphemeral, AdvanceClock, SetEphemeralCeiling, FailEphemeral, CancelEphemeralPreemption | EphemeralPolicy, EphemeralQueue, ExplainEphemeral, PlanEphemeralAdmission, Clock, EphemeralCeiling, LeaseTarget, LifecycleLeaseTarget, BulkLease |
| By kind | CreatePermanent, EditPermanent, DeletePermanent, ManagePermanent, ReportPermanent, ConfirmPermanentRemoval, SetPermanentProtection, UpdatePermanentRun | PermanentReconcile, PermanentExecution, PermanentRunScan, PermanentCleanupRun, PermanentScanAfter |
| Storage | CreateVolume, GrowVolume, DeleteVolume, AllocateVolume, GrantVolumeAttachments, BeginVolumeOperation, ReportVolume, ClearVolumeHold, RefreshPermanentVolumes, DiscardVolumeCopy | PlanVolume, VolumeCopy, VolumeEngineFloor, VolumeEngineFloors, VolumeRecovery |
| Container | FinishServiceScaleDown, ReportServiceProbe, RefreshServiceReadiness, RemotePlacement | ServiceEndpoints, ServicePlacement, RemoteDispatch |
| Network | IssueIngressProjection, SetIngressLimits, SetIngressAddresses, SetIngressDelegation, SetIngressPermission, PublishIngress, WithdrawIngress, ConfirmIngressWithdrawal, CheckHostnameWrappingKey, UpdateHostnameAcmeAccount, SetHostnameLimits, SetSharedWebListeners, ClaimHostname, VerifyHostname, RefreshHostnameProof, WithdrawHostname, AuthorizeHostnameServing, ObserveHostnameNode, BeginHostnameOrder, UpdateHostnameOrder, FinishHostnameOrder | ProjectEndpoints, Ingress, Hostname |

## Workspace and daemon

All 26 [workspace](../../Cargo.toml) directories below are relative to
`crates/`. The owner publishes the adapter interface to composition. Reuse
applies to the implementation, even where callers need narrower interfaces.

| Owner | Member directories | Disposition |
| --- | --- | --- |
| Foundation | canaveral-domain (split above), canaveral-store (SQLite with Raft and snapshots), canaverald (composition below) | Refactor |
| Clients | canaveral-cli (CLI and MCP) | Refactor onto generated client |
| Lifecycle | canaveral-install | Reuse service, layout, state format and rollback |
| Compute | canaveral-vm, canaveral-supervisor | Reuse drivers and supervisor behind permits |
| Container | canaveral-container | Reuse containerd, registry transport, unpack, task recovery and output |
| Storage | canaveral-storage, canaveral-image-cache | Reuse disk and image custody |
| Network | canaveral-mesh, canaveral-network | Reuse mesh, attachment and resolver adapters |
| Access | canaveral-capability, canaveral-agent, canaveral-agent-protocol | Reuse capability bounds, guest and wire implementation |
| Access | guest-agent, guest-protocol | Refactor proven guest behaviour into the single agent, then retire older entry points |
| Storage | boot-bundle | Reuse image construction and bootstrap inputs |
| Compute | apple-native | Refactor ownership helper into the Apple driver |
| Environment | mobile-native | Refactor into mobile drivers when Environment adds mobile execution |
| Compute | libvirt-native | Retire after extracting relevant guardian behaviour for direct QEMU |
| Host | apple-satellite, runner-client, execution-core | Retire runner path in favour of local host execution |
| Lifecycle | host-installer | Retire after comparing pins and repair behaviour |
| Models | model-execution | Retire executor, retain supervision lessons for roadmap engines |

### Daemon modules

Under [canaverald/src](../../crates/canaverald/src) names omit `.rs`.
A module owns its subtree except the explicit carve-outs. Local commands
serve, provision, inspect or recover a node. Under D50, running-installation
commands, MCP and dashboard assets stay outside the daemon.

| Owner | Module or responsibility |
| --- | --- |
| Foundation | main, lib, config, limits, private_file, transport, diagnostics, cursor, watch, api envelope, api/input decoding. Split operation handlers per [API map](api-ownership.md) |
| Lifecycle | local_cli, local_status, install_cli, version and format probes |
| Identity | auth, request actor and scope validation |
| Cluster | control_features, control_membership, control_proof, control_renewal, host bootstrap and inventory, node_enrolment root, control, member, replica, renewal, first_placement and placement authority |
| Host | workload_host driver port, reconcile dispatch, remote_placement scan and retry, node_enrolment/host_executor_native and executor queue, liveness, threads, recovery, fence_floor, worker and worker/driver |
| Compute | VM decisions in reconcile and workload_host |
| Container | Service decisions in reconcile, remote_placement and node_enrolment/placement, api/output, container_output, node_enrolment/output, executor/output and executor/probes |
| Network | ingress, acme, api/hostname, node_enrolment/{mesh,ingress,control/ingress_control}, executor/{endpoints,project_endpoints,worker/ingress,worker/routed} |
| Access | api/{capabilities,capability_display,capability_network}, capability_host including lifecycle delegation, network channels, providers, remote relay, RFB and SSH |

### Local durability

The named adapter alone writes its journal and publishes recovery results to
the consumers shown. A worker reports evidence through composition. No
consumer opens another adapter's journal to infer authority.

| Writer | Local record or implementation | Result consumers |
| --- | --- | --- |
| Foundation store | database, records, schema versions, raft log, snapshot, replication persistence, archive, loss history and leader-command replay | Coordinator, Cluster recovery |
| Cluster node adapter | Enrolment identity, membership proof and renewal state | Local recovery, Host |
| Host reconciler | reconcile pending operation and dispatch identity | Compute or Container by kind |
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
See [existing code](../architecture.md#existing-code) for D19 and D33.

| Owner | Sources and responsibilities | Disposition |
| --- | --- | --- |
| Compute | VirtualMachines/ and coordination/src/providers/apple-native.rs | Reuse Swift helper and ownership checks |
| Storage | tools/{linux-guest-builder,browser-image,desktop-image,macos-image}, script/build_guest_bundle.mjs, script/verify_linux_boot_inputs.mjs | Refactor builders behind verified image inputs |
| Lifecycle | tools/canaveral-os, dual-slot image and rollback | Roadmap |
| Lifecycle | coordination/src/updates, control/updates, protocol update definitions, script/build_runtime_release.mjs and script/publish_release.mjs | Retire old delivery path after extracting signed verification, drain, health and rollback behaviour for node and engine updates |
| Access | coordination/src/protocol/capabilities and guest/windows | Refactor contracts, use Windows behaviour as reference only |
| Access | Node guest worker and seven-agent service | Retire |
| Environment | Android and iOS providers | Refactor proven lease logic into future mobile adapters |
| Environment | Browser automation | Roadmap adapter for the browser workload kind |
| Environment | Legacy warm pools | Roadmap under D33 |
| Clients | dashboard/, sdk/typescript/ | Refactor onto the public API |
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

Use [core testing](testing.md) and [coverage.yaml](../../script/core/coverage.yaml).
Each family has one inventory maintainer below. That maintainer checks
completeness, including job-to-test mappings. The owner of a behaviour
supplies the tests. For feature and trait IDs, use the implementing module
above. For cross-boundary traits use the publisher. Foundation owns the
inventory mechanism and integration checks. Prefixes include
all suffixes. Keep existing uncovered and unhosted cases visible.

| Maintainer | Coverage families | Inventory under script/core (omit .coverage.mjs) |
| --- | --- | --- |
| Foundation | api, command, query, state, trait, error, feature, config-limit, limit, watch-refusal | check-coverage.mjs, lab |
| Clients | cli, mcp-tool, sdk-method | mcp, foundation-web |
| Lifecycle | daemon, installer-* | installer |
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
lease features. Clients own the remaining SDK method gaps.

For review, compare Cargo workspace members, domain and daemon modules,
`RecordKey`, `Record`, `Subject`, `Collection`, `Resource`, `Mutation` and
`QueryKind` with these tables. Check the API inventory in both directions
and run `node script/core/check-coverage.mjs` with the testing guide's
dependencies. A new family needs a writer, disposition and consumers before
extraction. Fixture and coverage checks cannot establish hardware support.
