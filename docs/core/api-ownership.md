# API ownership

This document assigns every public path, operation and API component to one
owner and names the place each owner's contract will live. It describes the
state of `api/openapi.yaml` at the time of writing and the refactor that moves
it. It changes no code and settles none of the
[open decisions](../architecture.md#open-decisions).

The [architecture](../architecture.md) wins where this document disagrees with
it. Three decisions bound the inventory:

- **D19.** The new core keeps no 0.x compatibility. Nothing here preserves a
  0.x path, and the 0.9 consumer contract
  (`canaveral/schemas/consumer-api.openapi.json`) is outside this inventory.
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
3. **Each owner's contract sits beside its implementation** at
   `crates/canaverald/src/api/<owner>/api.yaml`, with the owner name in
   lowercase. Each directory contains its HTTP adapter in `mod.rs`. Move the
   corresponding `api.rs` arms there, including the specialized capability,
   hostname, output and watch handlers under Access, Network, Container
   and Foundation respectively. Domain policy stays behind typed ports.
4. **Foundation owns the API root.** Keep version, base URL, discovery
   and genuinely shared definitions in `api/root.yaml`. The Foundation
   fragment beside the watch implementation owns just the watch operation
   and its six Watch schemas. No domain routes belong in the root.
5. The assembler resolves stable local component references. A wire
   reference never authorizes a Rust import. Follow the
   [ownership map](ownership.md) for private domain interfaces.
6. Host, Lifecycle and Clients publish no public paths. Clients consume
   the assembled API. Local workers use their internal ports.

## Owners

| Owner | Covers | Target file | Paths | Operations | Components |
| --- | --- | --- | ---: | ---: | ---: |
| Identity | Accounts, sessions, setup credentials, organisations, projects, members, project keys, grant candidates, and the lease key credential | `crates/canaverald/src/api/identity/api.yaml` | 19 | 34 | 59 |
| Cluster | Installation, nodes, join tokens and material, control membership, defaults, placement and node usage | `crates/canaverald/src/api/cluster/api.yaml` | 13 | 18 | 44 |
| Environment | Ephemeral requests, leases, policy, ceiling and queue | `crates/canaverald/src/api/environment/api.yaml` | 10 | 14 | 17 |
| Compute | VMs | `crates/canaverald/src/api/compute/api.yaml` | 3 | 6 | 6 |
| Container | Services, their readiness and output | `crates/canaverald/src/api/container/api.yaml` | 3 | 6 | 13 |
| Network | All routes, hostnames, publication and ingress | `crates/canaverald/src/api/network/api.yaml` | 12 | 25 | 19 |
| Storage | Volumes and volume recovery | `crates/canaverald/src/api/storage/api.yaml` | 5 | 8 | 12 |
| Access | Target capabilities and their streams | `crates/canaverald/src/api/access/api.yaml` | 3 | 3 | 14 |
| Foundation | Watch (6), shared definitions (46) | `crates/canaverald/src/api/foundation/api.yaml` and `api/root.yaml` | 1 | 1 | 52 |
| **Total** | | | **69** | **115** | **236** |

These are target locations. Today only the monolithic contract is editable.

## Current state

`api/openapi.yaml` is one 7,698-line document. It holds 69 paths and 115
operations (each with an `operationId`), and 236 components: 197 schemas, 20
responses, 12 parameters, 3 headers and 4 security schemes. It has no tags
and no owner marking. The base path is `/api/v1`.

## Operations

Every operation below is **refactor**: it moves unchanged into its owner's
`api.yaml`. No operation is retired, and none is unowned. In the paths, `$O` is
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

13 paths, 18 operations.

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
| PATCH | `/nodes/{nodeId}/identity` | `rotateNodeIdentity` |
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

5 paths, 8 operations.

| Method | Path | Operation ID |
| --- | --- | --- |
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

1 path, 1 operation.

| Method | Path | Operation ID |
| --- | --- | --- |
| GET | `/watch` | `watchResources` |

## Components

Every component is **refactor**. The table names its sole editor.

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

44 components.

| Kind | Components |
| --- | --- |
| Schemas (42) | `BucketUsage`, `CaFingerprint`, `ControlCaIssuer`, `ControlEndpoints`, `ControlLeafSpki`, `ControlLogPosition`, `ControlMembershipChange`, `ControlMembershipReceipt`, `ControlMembershipRequest`, `ControlPeerIdentity`, `ControlSetConfirmation`, `ControlSetReport`, `EnrolmentProblem`, `HostRoleV1`, `Installation`, `InstallationDiagnostics`, `JoinMaterial`, `JoinToken`, `JoinTokenPage`, `JoinTokenPut`, `JoinTokenState`, `Node`, `NodeBudgets`, `NodeCluster`, `NodeDefaults`, `NodeDefaultsPatch`, `NodeIdentityPatch`, `NodeInventory`, `NodePage`, `NodePatch`, `NodeRoles`, `NodeState`, `NodeTenancy`, `NodeUsage`, `PlacementBlockReason`, `PlacementDecision`, `PlacementExplanation`, `PlacementNode`, `PlacementProblem`, `PublicControlCa`, `PublicNodeIdentity`, `RemotePlacementStep` |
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

12 components.

| Kind | Components |
| --- | --- |
| Schemas (12) | `VolumeBytes`, `VolumeCondition`, `VolumeGrow`, `VolumeObservation`, `VolumePage`, `VolumePlacement`, `VolumeRecovery`, `VolumeRecoveryInput`, `VolumeRef`, `VolumeResource`, `VolumeSpec`, `VolumeState` |

### Access

14 components.

| Kind | Components |
| --- | --- |
| Schemas (11) | `CapabilityCall`, `CapabilityFrame`, `CapabilityOperation`, `DisplayControl`, `DisplayEvent`, `DisplaySubscribe`, `NetworkControl`, `NetworkEvent`, `NetworkLimits`, `NetworkOpen`, `TargetCapabilities` |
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

Nothing generates the API from code. `api/openapi.yaml` is hand-edited, and
every tool below reads it.

| Generator or reader | Reads | Writes | Disposition |
| --- | --- | --- | --- |
| `sdk/typescript/scripts/contract.mjs` (`npm run generate`, `check:generated`) | `api/openapi.yaml`, and the `this.bind("<operationId>")` calls in `sdk/typescript/src/client.ts` | `src/schema.ts` (openapi-typescript), `src/routes.ts` and `src/response-rules.ts` | Refactor to read the bundled contract. Generate the client methods too, so the `bind` list goes away. |
| `sdk/typescript/scripts/response-rules.mjs` | The document passed in by `contract.mjs` | Response rules for the wrapped operations | Reuse; it takes the bundled document. |
| `sdk/typescript/scripts/docs.mjs` (`npm run docs:api`) | `api/openapi.yaml` | `build/api/` reference site (Swagger UI) | Refactor to read the bundled contract. |
| `script/core/check-coverage.mjs` (`deriveCapabilities`) | `api/openapi.yaml` | Derives the `api:`, `error:` and `state:` capabilities for `script/core/coverage.yaml` | Refactor to read the bundled contract. |
| `script/core/foundation-web.coverage.mjs` | `api/openapi.yaml` | Derives the `sdk-method:` capabilities | Refactor to read the bundled contract. |
| `script/core/ci-areas.json` | Names `api/openapi.yaml` as a CI input | Selects the jobs a change runs | Refactor: match `api/` and every `crates/canaverald/src/api/*/api.yaml`. |
| Rust tests: `canaveral-domain/tests/contract_lint.rs`, `canaverald/tests/http.rs`, `canaveral-domain/src/apply/cluster_tests.rs` | `include_str!("…/api/openapi.yaml")` | Nothing | Refactor to read the bundled contract. |

Foundation owns offline assembly and CI input selection. Clients own SDK and reference generation. Foundation maintains the coverage and Rust conformance readers.

The refactor adds one bundling step. It merges the root header with every
owner file into one document for the generators above. It finds the owner
files by globbing `crates/canaverald/src/api/*/api.yaml`, so adding an owner
file needs no list edit. Emit api/openapi.yaml and equivalent JSON
deterministically. Generate Rust wire types, validation, operation IDs,
handler interfaces and route metadata, then both Rust and TypeScript SDKs
and the reference. Preserve authorization, domain bindings and WebSocket
extensions. Reject duplicate method/path pairs, IDs, component keys and
unresolved references. Check regeneration for drift without rewriting files.

## Duplicates to remove

The contract declares each operation once, but several more places repeat its
method, path or operation ID by hand.

| Duplicate declaration | What it repeats | Disposition |
| --- | --- | --- |
| `crates/canaveral-domain/src/routes.rs`: 115 `route!` entries behind `HTTP_ROUTES` | Method, path template, operation ID, domain binding and actions for each operation | Remove. The contract keeps `x-domain-binding` and `x-authorization` beside each operation, and the owner's handler binds to the operation ID. `contract_lint.rs` today checks the table against the contract only because both exist. |
| `crates/canaverald/src/api.rs`: the `routes!` macro (115 entries, `API_ROUTES`), the `Endpoint` enum and the central `dispatch` | Method and path of each operation | Remove the path literals and the central list. Each owner registers its own handlers by operation ID. |
| `sdk/typescript/src/client.ts`: 50 `this.bind("<operationId>")` properties | Which operations the SDK exposes | Remove. Generate a method per operation. The other 64 operations (the SDK wraps watch separately) are tracked as `sdk-method` gaps in `script/core/coverage.yaml` until then. |
| `x-domain-binding` and `x-authorization` in `api/openapi.yaml` against `routes.rs` | Binding and authorization of each operation | Keep the contract copy, remove the `routes.rs` copy (first row). |
| Rust wire shapes in `canaveral-domain/src/model.rs`, resource modules and `canaverald/src/api/input.rs` | Public fields, enum spellings, errors and request constraints | Generate public types and expressible validation. Keep explicit conversions to private records, domain checks and persisted codecs. |
| Operation paths in `apply/mutation.rs` and action mappings in `authorization.rs` | Route binding and policy inputs | Consume generated operation metadata. Keep Identity policy decisions. |
| Path literals in `crates/canaveral-cli/src/cli/*.rs` (for example `/installation/control-set`) | Paths of operations the CLI calls | Replace manual CLI and MCP requests with the generated Rust client. |

Derived copies are not duplicates and stay: `sdk/typescript/src/schema.ts`,
`routes.ts` and `response-rules.ts` are generated and checked for drift, and
`script/core/coverage.yaml` maps each operation to the tests that cover it.
The coverage map still needs one entry per operation, because each operation
needs tests, but the operation IDs come from the contract and not from a list.

## Adding an operation

Today a new operation touches `api/openapi.yaml`, a `route!` entry in
`routes.rs`, a `routes!` line and an `Endpoint` arm in `api.rs`, a `bind` line
in `client.ts` when the SDK wraps it, and the coverage map.

After the refactor it takes one contract definition, one handler and its tests.

1. **Define it once.** Add the path and operation, with its `operationId`,
   authorization and any new schemas, to the owner's `api.yaml`. Use Foundation
   components for shared parts. If no owner fits, do not add the operation:
   the owner is wrong or missing, and the ownership matrix needs the change
   first.
2. **Write the handler** in the same owner, bound to the operation ID.
3. **Add tests and coverage.** Extend the tests and the
   [coverage map](../../script/core/coverage.yaml) as the
   [core testing guide](testing.md) requires. The `api:` capability is derived
   from the contract. Exercise success, denial, response validation and
   generated client calls. Test replay for mutations.
4. **Regenerate** the assembled contract, bindings, SDKs and reference.
   Run the read-only drift check. The current TypeScript command alone
   only covers its own outputs.

No central route list, dispatch table, SDK list or root contract edit takes
part. The bundling step fails if a path or component has two
owners or none.

## Checking this inventory

The counts must match the contract:

```sh
yq '.paths | length' api/openapi.yaml                       # 69 paths
yq '[.paths[] | to_entries[] | select(.value | has("operationId"))] | length' api/openapi.yaml   # 115 operations
yq '[.components[][]] | length' api/openapi.yaml        # 236 components
```

Every `operationId` and every component name appears in exactly one table
above. When the contract changes before the refactor lands, update the tables
in the same pull request. After the refactor, the bundling step reports a path
or component declared by two owner files or declared by none.
