# API ownership

This document assigns every public path, operation and API component to one
owner and names the fragment each owner edits. It describes the contract as
[`canaveral-api-gen`](../tools/build/api-gen) assembles it at commit
`54e9df33`, from `src/core/api/root.yaml` and one fragment per owner (see the
[API contract](api-contract.md)), and the refactor still to come. It settles
none of the [open decisions](architecture.md#open-decisions).

The [architecture](architecture.md) wins where this document disagrees with
it. Three decisions bound the inventory:

- **D19.** The new core keeps no 0.x compatibility. Nothing here preserves a
  0.x path, and the 0.9 consumer contract
  (`canaveral/schemas/consumer-api.openapi.json`, in tag `v0.9.0` since D67)
  is outside this inventory.
- **D33.** Events, usage and alerts, warm pools and the other set-aside 0.9
  features have no path in the current contract. There is nothing of them to
  assign.
- **D50.** Clients use only the public API. No client owns a path or a
  component.

## Rules

1. **One owner per path and per component.** An owner is the only editor of
   its operations, schemas, responses, parameters, headers and security
   schemes. A path never splits between owners: all methods on a path share
   its owner.
2. **The owner is decided by the record family or behavior the operation
   serves, not by the URL prefix.** `PUT .../leases/{leaseId}/key` sits under
   an ephemeral request but issues a credential, so Identity owns it.
3. **Each owner's contract is one fragment in its local `api/` directory**, at
   `api/<owner>.yaml` with the owner name in lowercase. The generator finds
   the fragments by that pattern. The HTTP adapters still sit in
   `src/apps/daemon/src/api.rs` and `api/`; moving each owner's arms beside
   its domain code, including the specialized capability, hostname, output
   and watch handlers under Access, Network, Container and Foundation, is
   CVRL-105. Domain policy stays behind typed ports.
4. **Foundation owns the API root.** Keep version, base URL, discovery
   and genuinely shared definitions in `src/core/api/root.yaml`. The Foundation
   fragment `src/core/foundation/api/foundation.yaml` owns just the watch operation and its six
   Watch schemas. No domain routes belong in the root.
5. The assembler resolves stable local component references. A wire
   reference never authorizes a Rust import. Follow the
   [ownership map](ownership.md) for private domain interfaces.
6. Host, Lifecycle and Clients publish no public paths. Clients consume
   the assembled API. Local workers use their internal ports.

## Owners

| Owner | Covers | Fragment | Paths | Operations | Components |
| --- | --- | --- | ---: | ---: | ---: |
| Identity | Accounts, sessions, setup credentials, organisations, projects, members, project keys, grant candidates, and the lease key credential | [`src/core/access/identity/api/identity.yaml`](../src/core/access/identity/api/identity.yaml) | 19 | 34 | 59 |
| Cluster | Installation, nodes, join tokens and material, control membership, defaults, placement and node usage | [`src/core/cluster/placement/api/cluster.yaml`](../src/core/cluster/placement/api/cluster.yaml) | 15 | 22 | 49 |
| Environment | Ephemeral requests, leases, policy, ceiling and queue | [`src/core/compute/environments/api/environment.yaml`](../src/core/compute/environments/api/environment.yaml) | 10 | 14 | 17 |
| Compute | VMs | [`src/core/compute/domain/api/compute.yaml`](../src/core/compute/domain/api/compute.yaml) | 3 | 6 | 6 |
| Container | Services, their readiness and output | [`src/core/compute/backends/container/domain/api/container.yaml`](../src/core/compute/backends/container/domain/api/container.yaml) | 3 | 6 | 13 |
| Network | All routes, hostnames, publication and ingress | [`src/core/networking/domain/api/network.yaml`](../src/core/networking/domain/api/network.yaml) | 12 | 25 | 19 |
| Storage | Databases, volumes and volume recovery | [`src/core/storage/domain/api/storage.yaml`](../src/core/storage/domain/api/storage.yaml) | 7 | 12 | 17 |
| Access | Target capabilities, their streams and the capability operation schemas | [`src/core/access/api/access.yaml`](../src/core/access/api/access.yaml) | 3 | 3 | 75 |
| Foundation | Watch (6), contract discovery, shared definitions (46) | [`src/core/foundation/api/foundation.yaml`](../src/core/foundation/api/foundation.yaml) and [`src/core/api/root.yaml`](../src/core/api/root.yaml) | 2 | 2 | 52 |
| **Total** | | | **74** | **124** | **307** |

Each owner edits only its fragment. `src/core/api/openapi.yaml` and
`src/core/api/openapi.json` are generated and never edited by hand.

## Current state

The generated `src/core/api/openapi.yaml` holds 74 paths, 124 operations and
307 components across 268 schemas, 20 responses, 12 parameters, 3 headers
and 4 security schemes.
It has no tags and no owner marking; the fragment a definition comes from is
its owner. The base path is `/api/v1`. `GET /api/v1/openapi.json`
(`getOpenApi`), for signed-in callers only, belongs to Foundation.

## Operations

Every operation below sits in its owner's fragment. No operation is retired,
and none is unowned. In the paths, `$O` is
`/organisations/{organisationId}` and `$P` is
`/organisations/{organisationId}/projects/{projectId}`.

Notes on boundaries that the URL does not show:

- Network owns every `routes` path, including route create, edit, delete and
  management, hostname claims and publication.
- `issueLeaseKey` is Identity's. `getCapabilities`, `invokeCapability` and
  `streamCapabilities` on the same lease are Access's.
- `explainEphemeral` (placement of one request) is Environment's.
  `explainPlacement` (a hypothetical request) is Cluster's.

### Identity

19 paths, 34 operations.

| Method | Path | Operation ID |
| --- | --- | --- |
| PUT | `$P/ephemeral-requests/{requestId}/leases/{leaseId}/key` | `issueLeaseKey` |
| GET | `/organisations` | `listOrganisations` |
| GET | `$O` | `getOrganisation` |
| PUT | `$O` | `createOrganisation` |
| PATCH | `$O` | `editOrganisation` |
| GET | `$O/members` | `listOrganisationMembers` |
| GET | `$O/members/{organisationMemberId}` | `getOrganisationMember` |
| PUT | `$O/members/{organisationMemberId}` | `createOrganisationMember` |
| PATCH | `$O/members/{organisationMemberId}` | `editOrganisationMember` |
| DELETE | `$O/members/{organisationMemberId}` | `deleteOrganisationMember` |
| GET | `$O/setup-credentials` | `listSetupAudit` |
| GET | `$O/setup-credentials/{setupId}` | `getSetupAudit` |
| PUT | `$O/setup-credentials/{setupId}` | `issueSetupCredential` |
| PUT | `$O/first-owner-setup` | `issueFirstOwnerSetup` |
| GET | `$O/projects` | `listProjects` |
| GET | `$P` | `getProject` |
| PUT | `$P` | `createProject` |
| PATCH | `$P` | `editProject` |
| DELETE | `$P` | `deleteProject` |
| GET | `$P/members` | `listProjectMembers` |
| GET | `$P/members/{projectMemberId}` | `getProjectMember` |
| PUT | `$P/members/{projectMemberId}` | `createProjectMember` |
| PATCH | `$P/members/{projectMemberId}` | `editProjectMember` |
| DELETE | `$P/members/{projectMemberId}` | `deleteProjectMember` |
| GET | `$P/keys` | `listProjectKeys` |
| GET | `$P/keys/{keyId}` | `getProjectKey` |
| PUT | `$P/keys/{keyId}` | `createProjectKey` |
| DELETE | `$P/keys/{keyId}` | `deleteProjectKey` |
| GET | `/projects/{projectId}/grant-candidates` | `listGrantCandidates` |
| GET | `/me` | `getMe` |
| PATCH | `/me` | `editMe` |
| PUT | `/auth/setup` | `redeemSetup` |
| PUT | `/auth/sessions/{sessionId}` | `signIn` |
| DELETE | `/auth/sessions/current` | `signOut` |

### Cluster

15 paths, 22 operations.

| Method | Path | Operation ID |
| --- | --- | --- |
| GET | `/installation` | `getInstallation` |
| PATCH | `/installation` | `editInstallation` |
| GET | `/installation/diagnostics` | `getInstallationDiagnostics` |
| GET | `/installation/control-set` | `getControlSet` |
| PUT | `/installation/control-membership` | `manageControlMembership` |
| GET | `/placement` | `explainPlacement` |
| GET | `/nodes` | `listNodes` |
| GET | `/nodes/{nodeId}/usage` | `getNodeUsage` |
| GET | `/installation/join-material` | `getJoinMaterial` |
| GET | `/nodes/{nodeId}` | `getNode` |
| PATCH | `/nodes/{nodeId}` | `editNode` |
| DELETE | `/nodes/{nodeId}` | `removeNode` |
| GET | `/installation/node-defaults` | `getNodeDefaults` |
| PATCH | `/installation/node-defaults` | `setNodeDefaults` |
| GET | `/installation/recovery-key` | `getRecoveryKey` |
| PUT | `/installation/recovery-key` | `registerRecoveryKey` |
| PATCH | `/installation/recovery-key` | `rotateRecoveryKey` |
| PATCH | `/nodes/{nodeId}/identity` | `rotateNodeIdentity` |
| PUT | `/nodes/{nodeId}/placement` | `setNodePlacement` |
| GET | `/join-tokens` | `listJoinTokens` |
| PUT | `/join-tokens/{joinTokenId}` | `createJoinToken` |
| DELETE | `/join-tokens/{joinTokenId}` | `revokeJoinToken` |

### Environment

10 paths, 14 operations.

| Method | Path | Operation ID |
| --- | --- | --- |
| GET | `$P/ephemeral-requests` | `listEphemeral` |
| GET | `$P/ephemeral-requests/{requestId}` | `getEphemeral` |
| PUT | `$P/ephemeral-requests/{requestId}` | `submitEphemeral` |
| PUT | `$P/ephemeral-requests/{requestId}/cancel` | `cancelEphemeral` |
| PUT | `$P/ephemeral-requests/{requestId}/renew` | `renewEphemeral` |
| PUT | `$P/ephemeral-requests/{requestId}/release` | `releaseEphemeral` |
| GET | `$P/ephemeral-requests/{requestId}/placement` | `explainEphemeral` |
| GET | `$O/ephemeral-policy` | `getOrganisationEphemeralPolicy` |
| PUT | `$O/ephemeral-policy` | `setOrganisationEphemeralPolicy` |
| GET | `$P/ephemeral-policy` | `getProjectEphemeralPolicy` |
| PUT | `$P/ephemeral-policy` | `setProjectEphemeralPolicy` |
| GET | `$O/ephemeral-ceiling` | `getOrganisationEphemeralCeiling` |
| PUT | `$O/ephemeral-ceiling` | `setOrganisationEphemeralCeiling` |
| GET | `/ephemeral-queue` | `getEphemeralQueue` |

### Compute

3 paths, 6 operations.

| Method | Path | Operation ID |
| --- | --- | --- |
| GET | `$P/vms` | `listVms` |
| GET | `$P/vms/{resourceId}` | `getVm` |
| PUT | `$P/vms/{resourceId}` | `createVm` |
| PATCH | `$P/vms/{resourceId}` | `editVm` |
| DELETE | `$P/vms/{resourceId}` | `deleteVm` |
| PUT | `$P/vms/{resourceId}/management` | `manageVm` |

### Container

3 paths, 6 operations.

| Method | Path | Operation ID |
| --- | --- | --- |
| GET | `$P/services` | `listServices` |
| GET | `$P/services/{resourceId}` | `getService` |
| PUT | `$P/services/{resourceId}` | `createService` |
| PATCH | `$P/services/{resourceId}` | `editService` |
| DELETE | `$P/services/{resourceId}` | `deleteService` |
| PUT | `$P/services/{resourceId}/management` | `manageService` |

### Network

12 paths, 25 operations.

| Method | Path | Operation ID |
| --- | --- | --- |
| GET | `$P/routes` | `listRoutes` |
| GET | `$P/routes/{resourceId}` | `getRoute` |
| PUT | `$P/routes/{resourceId}` | `createRoute` |
| PATCH | `$P/routes/{resourceId}` | `editRoute` |
| DELETE | `$P/routes/{resourceId}` | `deleteRoute` |
| PUT | `$P/routes/{resourceId}/management` | `manageRoute` |
| GET | `/installation/hostname-limits` | `getHostnameLimits` |
| PUT | `/installation/hostname-limits` | `setHostnameLimits` |
| GET | `/nodes/{nodeId}/shared-web-listeners` | `getSharedWebListeners` |
| PUT | `/nodes/{nodeId}/shared-web-listeners` | `setSharedWebListeners` |
| GET | `$P/routes/{resourceId}/hostname` | `getHostname` |
| PUT | `$P/routes/{resourceId}/hostname` | `claimHostname` |
| DELETE | `$P/routes/{resourceId}/hostname` | `withdrawHostname` |
| POST | `$P/routes/{resourceId}/hostname/verification` | `verifyHostname` |
| GET | `/installation/ingress-limits` | `getIngressLimits` |
| PUT | `/installation/ingress-limits` | `setIngressLimits` |
| GET | `/nodes/{nodeId}/ingress-addresses` | `getIngressAddresses` |
| PUT | `/nodes/{nodeId}/ingress-addresses` | `setIngressAddresses` |
| GET | `$P/ingress-delegation` | `getIngressDelegation` |
| PUT | `$P/ingress-delegation` | `setIngressDelegation` |
| GET | `$P/members/{projectMemberId}/ingress-permission` | `getIngressPermission` |
| PUT | `$P/members/{projectMemberId}/ingress-permission` | `setIngressPermission` |
| GET | `$P/routes/{resourceId}/publication` | `getIngressPublication` |
| PUT | `$P/routes/{resourceId}/publication` | `publishIngress` |
| DELETE | `$P/routes/{resourceId}/publication` | `withdrawIngress` |

### Storage

7 paths, 12 operations.

| Method | Path | Operation ID |
| --- | --- | --- |
| GET | `$P/databases` | `listDatabases` |
| GET | `$P/databases/{resourceId}` | `getDatabase` |
| PUT | `$P/databases/{resourceId}` | `createDatabase` |
| PATCH | `$P/databases/{resourceId}` | `bindDatabase` |
| GET | `$P/volumes` | `listVolumes` |
| GET | `$P/volumes/{resourceId}` | `getVolume` |
| PUT | `$P/volumes/{resourceId}` | `createVolume` |
| PATCH | `$P/volumes/{resourceId}` | `growVolume` |
| DELETE | `$P/volumes/{resourceId}` | `deleteVolume` |
| GET | `$P/volumes/{resourceId}/recovery` | `getVolumeRecovery` |
| PUT | `$P/volumes/{resourceId}/clear-hold` | `clearVolumeHold` |
| PUT | `$P/volumes/{resourceId}/discard-copy` | `discardVolumeCopy` |

### Access

3 paths, 3 operations.

| Method | Path | Operation ID |
| --- | --- | --- |
| GET | `$P/ephemeral-requests/{requestId}/leases/{leaseId}/capabilities` | `getCapabilities` |
| PUT | `$P/ephemeral-requests/{requestId}/leases/{leaseId}/capabilities/{capabilityOperation}` | `invokeCapability` |
| GET | `$P/ephemeral-requests/{requestId}/leases/{leaseId}/capability-stream` | `streamCapabilities` |

### Foundation

2 paths, 2 operations.

| Method | Path | Operation ID |
| --- | --- | --- |
| GET | `/openapi.json` | `getOpenApi` |
| GET | `/watch` | `watchResources` |

## Components

Every component sits in its owner's fragment. The table names its sole editor.

- Foundation publishes the common permanent wire envelopes and ErrorCode
  in the root. Sharing a schema conveys no right to write a resource.
  Compute, Container and Network publish their own configuration shapes.
- Access owns network capability frames. Network owns routes and ingress.
  Identity publishes all four security schemes.
- Watch is assembled at the outer API boundary from published schemas.
  Domain logic never imports the aggregate watch union. The shared
  Foundation primitives have no dependency on that assembly.

### Identity

59 components.

| Kind | Components |
| --- | --- |
| Schemas (48) | `Account`, `AccountPatch`, `BearerSession`, `BrowserSession`, `FirstOwnerSetupPut`, `GrantCandidate`, `GrantCandidatePage`, `IssuedLeaseKey`, `KeyAction`, `Me`, `Organisation`, `OrganisationListItem`, `OrganisationMember`, `OrganisationMemberPage`, `OrganisationMemberPatch`, `OrganisationMemberPut`, `OrganisationPage`, `OrganisationPatch`, `OrganisationPut`, `OrganisationRole`, `OrganisationState`, `OwnerSetup`, `Password`, `Project`, `ProjectKey`, `ProjectKeyPage`, `ProjectKeyPut`, `ProjectKeyToken`, `ProjectMember`, `ProjectMemberPage`, `ProjectMemberPatch`, `ProjectMemberPut`, `ProjectPage`, `ProjectPut`, `ProjectRole`, `ProjectScope`, `Session`, `SessionCreated`, `SessionPut`, `SessionToken`, `SetupAudit`, `SetupAuditPage`, `SetupGrant`, `SetupIssuePut`, `SetupRedeem`, `SetupRedeemExistingAccount`, `SetupRedeemNewAccount`, `SetupToken` |
| Parameters (7) | `keyId`, `organisationId`, `organisationMemberId`, `projectId`, `projectMemberId`, `sessionId`, `setupId` |
| Security schemes (4) | `leaseKey`, `projectKey`, `sessionBearer`, `sessionCookie` |

### Cluster

49 components.

| Kind | Components |
| --- | --- |
| Schemas (47) | `BucketUsage`, `CaFingerprint`, `ControlCaIssuer`, `ControlEndpoints`, `ControlLeafSpki`, `ControlLogPosition`, `ControlMembershipChange`, `ControlMembershipReceipt`, `ControlMembershipRequest`, `ControlPeerIdentity`, `ControlSetConfirmation`, `ControlSetReport`, `EnrolmentProblem`, `HostRoleV1`, `Installation`, `InstallationDiagnostics`, `JoinMaterial`, `JoinToken`, `JoinTokenPage`, `JoinTokenPut`, `JoinTokenState`, `Node`, `NodeBudgets`, `NodeCluster`, `NodeDefaults`, `NodeDefaultsPatch`, `NodeIdentityPatch`, `NodeInventory`, `NodePage`, `NodePatch`, `NodePlacementPut`, `NodeRoles`, `NodeState`, `NodeTenancy`, `NodeUsage`, `PlacementBlockReason`, `PlacementDecision`, `PlacementExplanation`, `PlacementNode`, `PlacementProblem`, `PublicControlCa`, `PublicNodeIdentity`, `RecoveryKeyRegistration`, `RecoveryKeyRotation`, `RecoveryKeyStatus`, `RecoveryPublicKey`, `RemotePlacementStep` |
| Responses (1) | `JoinMaterialUnavailable` |
| Parameters (1) | `nodeId` |

### Environment

17 components.

| Kind | Components |
| --- | --- |
| Schemas (17) | `EphemeralCapacity`, `EphemeralGeneration`, `EphemeralGenerationNumber`, `EphemeralImageSource`, `EphemeralKind`, `EphemeralLease`, `EphemeralNetworkAccess`, `EphemeralPage`, `EphemeralPlacement`, `EphemeralPolicy`, `EphemeralPolicyImpact`, `EphemeralQueue`, `EphemeralRenew`, `EphemeralRequest`, `EphemeralSpec`, `EphemeralState`, `EphemeralSubmit` |

### Compute

6 components.

| Kind | Components |
| --- | --- |
| Schemas (6) | `PermanentVmBoot`, `PermanentVmConfig`, `VmPage`, `VmResource`, `VmSpec`, `VmWrite` |

### Container

13 components.

| Kind | Components |
| --- | --- |
| Schemas (13) | `PermanentContainer`, `PermanentHealthCheck`, `PermanentRestartPolicy`, `PermanentServiceConfig`, `PermanentServicePort`, `ServiceMemberOutput`, `ServicePage`, `ServiceReplicaOutput`, `ServiceReplicaSteps`, `ServiceResource`, `ServiceSpec`, `ServiceStreamTail`, `ServiceWrite` |

### Network

19 components.

| Kind | Components |
| --- | --- |
| Schemas (19) | `ClaimHostname`, `HostnameCertificateStatus`, `HostnameLimits`, `HostnameState`, `HostnameStatus`, `HostnameVerification`, `IngressAddress`, `IngressAddresses`, `IngressDelegation`, `IngressLimits`, `IngressPermission`, `IngressPublish`, `IngressStatus`, `PermanentRouteConfig`, `RoutePage`, `RouteResource`, `RouteSpec`, `RouteWrite`, `SharedWebListeners` |

### Storage

17 components.

| Kind | Components |
| --- | --- |
| Schemas (17) | `DatabaseBinding`, `DatabaseEngine`, `DatabasePage`, `DatabaseResource`, `DatabaseSpec`, `VolumeBytes`, `VolumeCondition`, `VolumeGrow`, `VolumeObservation`, `VolumePage`, `VolumePlacement`, `VolumeRecovery`, `VolumeRecoveryInput`, `VolumeRef`, `VolumeResource`, `VolumeSpec`, `VolumeState` |

### Access

75 components. The 61 schemas of the capability operations (files,
transfers, commands, terminals, display, input, accessibility, apps, network
and lifecycle) joined the 11 stream and frame schemas with the
[capability contracts](../src/core/access/capabilities/contracts.md).

| Kind | Components |
| --- | --- |
| Schemas (72) | `AccessibilityAct`, `AccessibilityNode`, `AccessibilityPage`, `AccessibilityQuery`, `AccessibilityTree`, `AppId`, `AppInstall`, `AppList`, `AppPage`, `CapabilityByteRange`, `CapabilityBytes`, `CapabilityCall`, `CapabilityDirectory`, `CapabilityEmpty`, `CapabilityError`, `CapabilityFrame`, `CapabilityHandle`, `CapabilityNumberedRequest`, `CapabilityOffset`, `CapabilityOperation`, `CapabilityPageCursor`, `CapabilityPageLimit`, `CapabilityPath`, `CapabilityRequest`, `CapabilityUnnumberedRequest`, `CapabilityWritten`, `CommandId`, `CommandInspect`, `CommandProcess`, `CommandStatus`, `DisplayControl`, `DisplayEvent`, `DisplayFrame`, `DisplayFrames`, `DisplayOpen`, `DisplaySubscribe`, `DisplayViewId`, `FileDownload`, `FileDownloadRead`, `FileInfo`, `FileList`, `FileMkdir`, `FileMode`, `FilePage`, `FilePath`, `FileRead`, `FileUpload`, `FileUploadStatus`, `FileWrite`, `InputGestures`, `InputKeys`, `InputPointer`, `InputText`, `LifecycleSnapshot`, `LifecycleSnapshotId`, `NetworkControl`, `NetworkEvent`, `NetworkForward`, `NetworkLimits`, `NetworkOpen`, `NetworkTunnel`, `TargetCapabilities`, `TerminalId`, `TerminalOpen`, `TerminalOutput`, `TerminalRead`, `TerminalResize`, `TerminalWrite`, `TransferId`, `TransferManifest`, `TransferPosition`, `TransferReady` |
| Responses (3) | `Problem426`, `Problem502`, `Problem504` |

### Foundation

52 components.

| Kind | Components |
| --- | --- |
| Schemas (29) | `Cursor`, `ErrorCode`, `Id`, `ImageRef`, `Name`, `NamePatch`, `PermanentCondition`, `PermanentConditionType`, `PermanentManagement`, `PermanentManager`, `PermanentPatch`, `PermanentProjectScope`, `PermanentReplicaReport`, `PermanentReplicaState`, `PermanentResourceAmounts`, `PermanentState`, `PermanentWriteManager`, `PermanentWriteReceipt`, `Problem`, `ResourceAmounts`, `SecretRef`, `Timestamp`, `Version`, `WatchCheckpoint`, `WatchDelete`, `WatchMessage`, `WatchProblem`, `WatchSubject`, `WatchUpsert` |
| Responses (16) | `Problem400`, `Problem401`, `Problem403`, `Problem404`, `Problem405`, `Problem408`, `Problem409`, `Problem410`, `Problem412`, `Problem413`, `Problem415`, `Problem422`, `Problem428`, `Problem429`, `Problem500`, `Problem503` |
| Parameters (4) | `IfMatch`, `Limit`, `ListCursor`, `OperationId` |
| Headers (3) | `LogicalExpiry`, `LogicalTime`, `RemainingSeconds` |

## Generators

[`canaveral-api-gen`](../tools/build/api-gen) assembles the root and
the fragments into the contract. Every other tool below, the SDK generator
[`tools/build/sdk-codegen`](../tools/build/sdk-codegen) included, reads the assembled
`src/core/api/openapi.yaml` or `src/core/api/openapi.json`.

| Generator or reader | Reads | Writes | Disposition |
| --- | --- | --- | --- |
| `tools/build/api-gen` (`cargo run --locked -p canaveral-api-gen -- write`, `check`) | `src/core/api/root.yaml` and `src/core/**/api/*.yaml` fragments | `src/core/api/openapi.yaml`, `src/core/api/openapi.json` and `src/core/api/src/generated/types.rs` | Reuse. Extend it to generate operation IDs, handler interfaces and route metadata for the daemon. |
| `tools/build/sdk-codegen` (`cargo run --locked -p canaveral-sdk-codegen`, `-- --check`) | `src/core/api/openapi.yaml` | `src/sdk/rust/src/generated/`: the route of every operation, the `ErrorCode` list and one wire type per component schema and inline body; and the reference `docs/api-reference.md` | Reuse. |
| `src/sdk/rust/tests/contract.rs` | `src/core/api/openapi.yaml` | Nothing; it compares every SDK route with the contract | Reuse. |
| `canaverald --openapi` ([`openapi.rs`](../src/apps/daemon/src/openapi.rs)) | `src/core/api/openapi.json`, embedded at build time | The contract on standard output | Reuse. |
| `tools/ci/check-coverage.mjs` (`deriveCapabilities`) | `src/core/api/openapi.yaml` | Derives the `api:`, `error:` and `state:` capabilities for `tools/ci/coverage.yaml` | Reuse; it reads the assembled contract. |
| `tools/ci/ci-areas.json` | Names `src/core/api/openapi.json` and `src/core/api/openapi.yaml` as CI inputs | Selects the jobs a change runs | Reuse. |
| Rust tests: `canaveral-domain/tests/contract_lint.rs`, `canaverald/tests/http.rs`, `canaveral-domain/src/apply/cluster_tests.rs`, `canaveral-capability/tests/api/mod.rs` | `include_str!("…/api/openapi.yaml")` | Nothing | Reuse; they read the assembled contract. |

Foundation owns offline assembly, the server wire types and CI input
selection. Clients own SDK generation (`tools/build/sdk-codegen`). Foundation maintains
the coverage and Rust conformance readers. The TypeScript SDK and its
generators left `main` under D73.

## Duplicates to remove

The contract declares each operation once, but several more places repeat its
method, path or operation ID by hand.

| Duplicate declaration | What it repeats | Disposition |
| --- | --- | --- |
| `src/core/domain/src/routes.rs`: 116 `route!` entries behind `HTTP_ROUTES` | Method, path template, operation ID, domain binding and actions for each operation | Remove. The contract keeps `x-domain-binding` and `x-authorization` beside each operation, and the owner's handler binds to the operation ID. `contract_lint.rs` today checks the table against the contract only because both exist. |
| `src/apps/daemon/src/api.rs`: the `routes!` macro (116 entries, `API_ROUTES`), the `Endpoint` enum and the central `dispatch` | Method and path of each operation | Remove the path literals and the central list. Each owner registers its own handlers by operation ID. |
| `src/sdk/rust/src/operations.rs`: one hand-written method signature per operation | Which operations the SDK exposes and what each takes; the routes come from the generated table and the compiler checks each signature against it | Generate the methods too (CVRL-106) and keep the hand-written helpers. |
| `x-domain-binding` and `x-authorization` in the fragments against `routes.rs` | Binding and authorization of each operation | Keep the contract copy, remove the `routes.rs` copy (first row). |
| Rust wire shapes in `canaveral-domain/src/model.rs`, resource modules and `canaverald/src/api/input.rs` | Public fields, enum spellings, errors and request constraints | Generate public types and expressible validation into `canaveral-api`. Keep explicit conversions to private records, domain checks and persisted codecs. |
| Operation paths in `apply/mutation.rs` and action mappings in `policy.rs` of `canaveral-domain-identity` | Route binding and policy inputs | Consume generated operation metadata. Keep Identity policy decisions. |
| Path literals left in `src/apps/cli/src/cli/*.rs` | Paths of operations the CLI calls | Replace with SDK calls. |

Derived copies are not duplicates and stay: `src/core/api/openapi.yaml`,
`src/core/api/openapi.json`, the `canaveral-api` wire types and
`src/sdk/rust/src/generated/` are generated and checked for drift, and `tools/ci/coverage.yaml` maps each operation to the
tests that cover it. The coverage map still needs one entry per operation,
because each operation needs tests, but the operation IDs come from the
contract and not from a list.

## Adding an operation

Today a new operation touches the owner's fragment and the regenerated
contract, a `route!` entry in `routes.rs`, a `routes!` line and an `Endpoint`
arm in `api.rs`, a method in `src/sdk/rust/src/operations.rs` after
regenerating `src/sdk/rust/src/generated/`, and the coverage map.

After the refactor it takes one contract definition, one handler and its tests.

1. **Define it once.** Add the path and operation, with its `operationId`,
   authorization and any new schemas, to the owner's `api/<owner>.yaml`. Use
   Foundation components from `src/core/api/root.yaml` for shared parts. If no owner
   fits, do not add the operation: the owner is wrong or missing, and the
   ownership matrix needs the change first.
2. **Write the handler** in the same owner, bound to the operation ID.
3. **Add tests and coverage.** Extend the tests and the
   [coverage map](../tools/ci/coverage.yaml) as the
   [core testing guide](testing.md) requires. The `api:` capability is derived
   from the contract. Exercise success, denial, response validation and
   SDK calls. Test replay for mutations.
4. **Regenerate** with `cargo run --locked -p canaveral-api-gen -- write`
   and `cargo run --locked -p canaveral-sdk-codegen`, and run their drift
   checks.

No central route list, dispatch table, SDK list or root contract edit takes
part. The generator already fails if two sources define a path or component.

## Checking this inventory

The counts must match the contract:

```sh
yq '.paths | length' src/core/api/openapi.yaml                       # 70 paths
yq '[.paths[] | to_entries[] | select(.value | has("operationId"))] | length' src/core/api/openapi.yaml   # 116 operations
yq '[.components[][]] | length' src/core/api/openapi.yaml        # 297 components
```

Every `operationId` and every component name appears in exactly one table
above, the table of the owner whose fragment defines it. When a fragment
changes, update the tables in the same pull request.
