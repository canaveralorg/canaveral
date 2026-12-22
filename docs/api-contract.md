# API contract

The public API is one OpenAPI 3.1 document. It is generated from sources
that people edit, and the generated files are checked in so that every
reader, test and client finds the contract without running anything. The
contract is written by hand in the fragments and never inferred from Rust
types: the Rust types are generated from it. [Extending the core](extending.md)
walks one operation from its fragment to its handler, the SDK and the CLI.

| File | Role | Written by |
| --- | --- | --- |
| [`src/core/api/root.yaml`](../src/core/api/root.yaml) | Source. Foundation's root: the version, the server prefix and the shared definitions (identifiers, versions, timestamps, cursors, `ErrorCode`, `Problem` and the shared problem responses, the shared parameters and headers, and the `Permanent*` envelopes). It holds no path. | People |
| `src/core/<area>/…/api/<owner>.yaml` | Source. An owner's fragment, with only `paths` and `components`; see [the fragment layout](#owners-and-fragments). | People |
| [`src/core/api/openapi.yaml`](../src/core/api/openapi.yaml) | Generated. The contract in YAML, for people and for the tests that read it. | [`canaveral-api-gen`](../tools/build/api-gen) |
| [`src/core/api/openapi.json`](../src/core/api/openapi.json) | Generated. The same document in JSON: the canonical machine copy for clients and code generators, and the bytes both [discovery interfaces](#discovery) return. | `canaveral-api-gen` |
| [`src/core/api/src/generated/`](../src/core/api/src/generated) | Generated. The server's wire types (`types.rs`), the operation table `OPERATIONS` (`operations.rs`), the per-operation parameters, requests and responses (`calls.rs`) and the handler traits with their `register_<operation>` and `register_<owner>` functions (`handlers.rs`). | `canaveral-api-gen` |
| [`src/sdk/rust/src/generated/`](../src/sdk/rust/src/generated) | Generated. The SDK’s route table, query options, error codes and wire types. Its methods are generated into each product area’s `operations.rs`; see [the SDK guide](../src/sdk/rust/guide.md#generated-code). | [`canaveral-sdk-codegen`](../tools/build/sdk-codegen) |
| [`docs/api-reference.md`](api-reference.md) | Generated. Every operation with its SDK entry point, parameters, bodies, responses and error codes. | `canaveral-sdk-codegen` |

[`.gitattributes`](../.gitattributes) marks the generated files as
generated, so reviews collapse them. Review the change to the sources.

## Change the contract

Edit the owner's fragment, or `src/core/api/root.yaml` for a shared definition, then
regenerate everything in one pass and check it:

```sh
npm run generate          # node tools/build/generate.mjs: every generated file above
npm run check:generated   # writes nothing; fails on a stale, hand-edited or unmarked output
```

Commit the sources and every generated file together. Never edit a generated
file by hand: the next `generate` replaces the edit, and the check fails until
then. [`tools/build/generate.mjs`](../tools/build/generate.mjs) runs two steps in
order, and each can run alone:

| Step | Write | Check |
| --- | --- | --- |
| Contract and server bindings | `cargo run --locked -p canaveral-api-gen -- write` | `cargo run --locked -p canaveral-api-gen -- check` |
| SDK and API reference | `cargo run --locked -p canaveral-sdk-codegen` | `cargo run --locked -p canaveral-sdk-codegen -- --check` |

`npm run check:generated` also fails on an output without its generator's
marker and on a handwritten operationId or path template outside tests (the
single-source guard). CI runs it. The test-only crate
[`src/core/api/tests/contract-probe`](../src/core/api/tests/contract-probe) proves
the one source: its operation, `getContractProbe`, is defined once in its own
`api.yaml`, generated into its bindings at build time and served by one
handler, with no route, operation or SDK list to edit. The real contract never
holds its path.

## Owners and fragments

Every path and every component has exactly one owner, and the owner's
fragment is the only place that defines it. The owner tables of the API
ownership map (`docs/api-ownership.md`) assign them; the capability
schemas belong to Access. A path never splits between owners: every method
on it sits in the one fragment.

| Owner | Fragment | Operations |
| --- | --- | --- |
| Access | [`src/core/access/api/access.yaml`](../src/core/access/api/access.yaml) | 3 |
| Cluster | [`src/core/cluster/placement/api/cluster.yaml`](../src/core/cluster/placement/api/cluster.yaml) | 22 |
| Compute | [`src/core/compute/domain/api/compute.yaml`](../src/core/compute/domain/api/compute.yaml) | 6 |
| Container | [`src/core/compute/backends/container/domain/api/container.yaml`](../src/core/compute/backends/container/domain/api/container.yaml) | 6 |
| Environment | [`src/core/compute/environments/api/environment.yaml`](../src/core/compute/environments/api/environment.yaml) | 14 |
| Foundation | [`src/core/foundation/api/foundation.yaml`](../src/core/foundation/api/foundation.yaml) (`GET /watch`, `GET /openapi.json` and the `Watch*` schemas) | 2 |
| Identity | [`src/core/access/identity/api/identity.yaml`](../src/core/access/identity/api/identity.yaml) | 34 |
| Network | [`src/core/networking/domain/api/network.yaml`](../src/core/networking/domain/api/network.yaml) | 25 |
| Storage | [`src/core/storage/domain/api/storage.yaml`](../src/core/storage/domain/api/storage.yaml) | 12 |
| | Total in [`src/core/api/openapi.yaml`](../src/core/api/openapi.yaml) | 124 |

The generated `OPERATIONS` table is the live count. `src/core/api/root.yaml` keeps
what no single owner holds: the version, the server prefix, the security
schemes and the shared definitions listed above.

Adding an operation edits exactly one fragment: the path, the operation with
its `operationId`, and any new components the operation alone uses. Reference
the shared definitions in the root instead of copying them. Edit the root only
to add a definition that several owners share, and never add a path to it. If
no owner fits an operation, do not add it: the owner is wrong or missing, and
the ownership tables change first. The generator refuses a path or component
that two sources define, so a definition can never sit in two fragments.

A new owner adds `src/core/<area>/…/api/<owner>.yaml`. The generator finds the fragments by the
pattern `src/core/**/api/*.yaml`, which never counts the root or the generated
`src/core/api/openapi.yaml`, so no list needs an edit. `--fragments <pattern>`
and `--root <file>` point it elsewhere, and repeated `--reader <section/name>`
options replace the list of reader components described below.

## What the generator enforces

[`canaveral-api-gen`](../tools/build/api-gen) reads only local files.
It merges the fragments into the root in path order and refuses the
contract, naming the file and the JSON Pointer of each offending node, when:

- a fragment has a top-level key other than `paths` and `components`;
- two sources define the same path, or the same component in one section.
  Paths that differ only in the names of their template parameters, such as
  `/projects/{project}` and `/projects/{projectId}`, are the same path, even
  within one source;
- two operations share an `operationId`;
- a `$ref` points to nothing in the document, or outside it;
- a component, in the root or in a fragment, is an orphan: no path, security
  requirement or other reached component references it. The exceptions are
  the few components that only readers of the contract name, listed in
  `DEFAULT_READERS` in the generator: the internal `EnrolmentProblem` and
  `PlacementProblem` bodies and `TransferId`. Add a component there only when
  a reader names it and no route can; a listed name that the contract does
  not define is refused too;
- a key is not canonical: a YAML key that is not a string (quote response
  codes, such as `"200"`), a path that does not start with `/`, or a
  component name outside `[A-Za-z0-9._-]`.

Both outputs sort every mapping by key, so their bytes depend only on the
contract, not on how the sources order it or the order in which fragments
are found. The YAML starts with a generated-file header; the JSON uses a
two-space indent and ends with a newline. Both parse to the same document.

`cargo run --locked -p canaveral-api-gen -- check` assembles the contract,
writes nothing and exits non-zero when either generated file differs from
what `write` would produce. The crate's `tests/repository.rs` runs it on the
repository, so `cargo test -p canaveral-api-gen` fails on a hand edit or on
stale output. The same file checks that the generated document is the root
plus its fragments and nothing else.

## Extension keys

An operation may carry these `x-` keys. Each has a consumer, and the
generator refuses any other `x-` key on an operation, naming its file and
JSON Pointer (`CARRIED_EXTENSIONS` and the empty `IGNORED_EXTENSIONS` in
[`src/rust/operations.rs`](../tools/build/api-gen/src/rust/operations.rs);
the `unknown-extension` fixture of `tests/operation_emitter.rs` proves the
refusal).

| Key | Means | Read by |
| --- | --- | --- |
| `x-authorization` | The actions a caller must hold, as the domain names them | The operation table (`Operation` in `canaveral-api`), the domain's route lookup in `src/core/domain/src/operation.rs`, and `contract_lint` in `src/core/domain/tests/contract_lint.rs`, which checks it against the domain's authorisation |
| `x-domain-binding` | The domain command or query that serves the operation | The operation table and `contract_lint` |
| `x-capability-results` | Per capability, the result schema of `invokeCapability` | The operation table and the capability crate's contract test (`src/core/access/capabilities/tests/api`) |
| `x-websocket-subprotocols`, `x-websocket-message`, `x-websocket-request`, `x-websocket-response`, `x-websocket-refusals` | The subprotocols, frames and refusals of an operation answered over WebSocket (`watchResources`, `streamCapabilities`) | The operation table, `contract_lint` and the API reference writer in `tools/build/sdk-codegen/src/reference.rs` |

The rules:

- a new `x-` key needs a consumer and a lint rule in the same change: add it
  to `CARRIED_EXTENSIONS` with what reads it, and to a test that fails when
  it is wrong;
- an operation is added by editing exactly one owner fragment;
- the contract is never inferred from Rust structs: types are generated from
  the contract, never the other way round.

## Server wire types

[`canaveral-api`](../src/core/api) holds the server's wire types,
generated from the assembled contract by the same `write` and checked by the
same `check`. It depends on no workspace crate, and the boundary registry
keeps it a `contract`. Each component schema becomes one type in a flat
namespace: an object a struct with camelCase fields that refuses unknown
fields unless the schema allows them, a string enum an enum, a `oneOf` or
`anyOf` an enum of its variants (the first variant that decodes and
validates wins), `allOf` one merged object, and a constrained primitive a
newtype that validates when it is built or decoded. Every other constraint is
checked by `Validate`; `canaveral_api::from_value` and `from_str` decode
and validate in one step. An optional nullable field keeps absent and null
apart, and a required nullable field must be present.

The emitter refuses a pattern the `regex` crate cannot compile unless the
crate's validator implements it by name, as it does for the capability path
patterns. The daemon takes its route table from the crate's `OPERATIONS`.
`canaveral-api` is server-only: the SDK owns its own generated, tolerant
types and does not depend on it.

## One Rust SDK

[`canaveral-sdk`](../src/sdk/rust/guide.md) in `src/sdk/rust` is the only SDK (D72 and D73 in the
[decision log](architecture.md#decision-log)). Its route table and methods are
generated from `src/core/api/openapi.yaml`; the helpers for watches, capability
sessions and pages stay handwritten. Another language binds the Rust SDK
rather than getting a generator of its own, and the CLI, the MCP server and
the Console reach the API through it.

## Project databases

The database operations in the [API reference](api-reference.md) record a project's
desired database settings. A database has a lowercase DNS label of 1–63
characters and an engine of `postgresql` or `sqlite`. The resource describes
the desired settings and binding. Runtime readiness and credentials are
outside this representation.

| Action | Project roles | Request |
| --- | --- | --- |
| List or read | Owner, member, viewer | Use `listDatabases` with the usual list cursor and limit, or `getDatabase` for one ID. |
| Create | Owner, member | Use `createDatabase` with a client-chosen ID, `Operation-Id` and a `DatabaseSpec`. |
| Connect or disconnect | Owner, member | Use `bindDatabase` with `Operation-Id`, the current version in `If-Match` and `{"serviceId": "<uuid>"}` or `{"serviceId": null}`. The service must belong to the same project. |

These operations require a user session. Database upserts in a project watch
require `read_database` and use subject kind `database`. The SDK sends an
explicit JSON null when you pass `DatabaseBinding { service_id: None }`.
Create and bind use the same resource or version-only receipt responses as
volume mutations. Preserve `Operation-Id` when retrying the same intent.

A binding prevents deletion of its service. Disconnect first. Database
deletion is unavailable, so a project with even one database cannot yet be
deleted. Keep experimental declarations in a disposable project. Update watch
consumers to handle the `database` subject before creating one.

## One operation, definition to handler

`src/apps/daemon/tests/generated_handler.rs` implements the generated
`GetInstallation` trait over the real read path (the domain store), registers
it with `register_get_installation` through a test `Registrar` and checks that
its JSON equals what the daemon's router answers to a signed-in caller. The
doctests in `src/core/api/src/compile_fail.rs` (run with
`cargo test -p canaveral-api --doc --features server`) show that a handler
with a wrong signature does not implement its trait and that
`register_foundation` refuses a type without `GetOpenApi`, each beside a twin
that compiles. `canaveral-api` has no workspace dependency, so its public types
carry no store, driver or apply code (`cargo tree -p canaveral-api --edges
normal`). The boundary registry keeps it so: the `contract` kind may depend
only on contracts, and the SDK and the clients may not depend on it. The
daemon and the domain library may.

## Temporary duplicates and re-exports

These remain until the unit named in the last column removes them. The
domain's route table and the daemon's router wrappers are gone: the domain
reads each route from `OPERATIONS` (`src/core/domain/src/operation.rs`),
and the daemon is built from `ApiPorts` alone.

| Item | Location | Why it remains | Removed by |
| --- | --- | --- | --- |
| `ErrorCode` generated beside the domain `ErrorCode` macro | `src/core/api/src/generated/types.rs`, `src/core/foundation/src/model.rs` (`errors!`) | The daemon answers with the domain code; the contract's enum is the public form. | domain-routes-from-contract |
| Handwritten capability types | `src/core/access/capabilities/src/types.rs` | The capability crate predates the generated types and the SDK reads them. | A later unit; no owner yet |
| The `input!` request structs | `src/apps/daemon/src/api.rs` (macro) and `src/apps/daemon/src/api/input.rs` | Request bodies are still decoded by hand, not by the generated request types. | The owners' adapters, as each takes its generated request type |
| The CLI's import of domain wire types | `src/apps/cli/src/cli/output.rs` (test module only) | Done: the CLI's runtime code imports no domain type. One test compares the CLI's output escape with the domain's copy, which is why `canaveral-domain` is still a development dependency of the CLI. | The test goes when the escape has one home |

### Kept: coordinator surface

The domain crate is the transaction coordinator and the record encoding, so it
stays. Its crate root no longer re-exports whole owner modules: the globs in
`src/core/domain/src/lib.rs` are crate-private, and only the items
that code outside the crate names as `canaveral_domain::X` are public, by
name. An item that no outside caller uses is not exported. Callers kept their
paths, so no import and no serialized byte changed. The inventory below lists
each kept item by the module or owner crate it comes from.

| Source | Public at the crate root |
| --- | --- |
| `canaveral_domain_cluster` | `control_authority_lost`, `eligible_control_learner`, `member_write_needs_membership`, `permanent_assignment`, `valid_mesh_endpoint`, `Bucket`, `CapacityLedger`, `ControlCaIssuer`, `ControlSetConfirmation`, `DiskInventory`, `HostPlatform`, `HostRole`, `Installation`, `JoinMaterial`, `JoinToken`, `JoinTokenState`, `LeaseAdmission`, `LeaseBinding`, `LeasePosition`, `LeaseRenewal`, `Node`, `NodeActor`, `NodeBudgets`, `NodeCluster`, `NodeDefaults`, `NodeHealth`, `NodeInventory`, `NodeRoles`, `NodeState`, `NodeTenancy`, `PermanentProtection`, `PermanentWork`, `PlacementDecision`, `PlacementHold`, `PlacementRequest`, `ProtectedExecution`, `PublicControlCa`, `PublicNodeIdentity`, `ReportPermit`, `ReservationRequest`, `Resources`, `VirtualisationInventory`, `WorkloadKind`, `CONTROL_ROLE_EFFECT_VERSION`, `LEASE_DURATION_NS`, `LEASE_EPOCH`, `MAX_API_INTEGER`, `MAX_MAINTENANCE_DURATION_NS`, `MAX_NODE_RESERVATIONS`, `MESH_ENDPOINT_PREFIX` |
| `canaveral_domain_environment` | `BulkLeaseRefusal`, `EphemeralAdmission`, `EphemeralHoldGrant`, `EphemeralKind`, `EphemeralLease`, `EphemeralNotice`, `EphemeralPolicy`, `EphemeralPreemption`, `EphemeralScope`, `EphemeralSpec`, `EphemeralState`, `ImageSource`, `LeaseScope`, `LeaseTarget`, `NetworkAccess` |
| `canaveral_domain_identity` | `authorise`, `operator_decision`, `Account`, `Action`, `Actor`, `CredentialKind`, `KeyAction`, `Organisation`, `OrganisationMember`, `OrganisationProjection`, `OrganisationRole`, `OrganisationState`, `OwnerSetup`, `PasswordHash`, `Principal`, `Project`, `ProjectKey`, `ProjectMember`, `ProjectRole`, `Session`, `SetupAudit`, `SetupGrant`, `Verifier`, `Visibility`, `MAX_PASSWORD_BYTES`, `MAX_SESSION_LIFETIME`, `MAX_SETUP_LIFETIME`, `OPERATOR_ORGANISATION_FIELDS` |
| `canaveral_domain_network` | `canonical_hostname`, `AcmeEnvironment`, `HostnameAcmeAccount`, `HostnameAcmeAccountUpdate`, `HostnameCertificate`, `HostnameCertificateLifetime`, `HostnameCertificateMaterial`, `HostnameCertificateState`, `HostnameCertificateStatus`, `HostnameChallengeGrant`, `HostnameChallengeResponse`, `HostnameClaim`, `HostnameHttpGrant`, `HostnameHttpsGrant`, `HostnameLimits`, `HostnameOrder`, `HostnameOrderFailure`, `HostnameOrderState`, `HostnameOrderUpdate`, `HostnameProofResult`, `HostnameQuery`, `HostnameState`, `HostnameStatus`, `HostnameVerification`, `HostnameWrappingKeyCheck`, `HostnameWrappingKeyIssue`, `HostnameWrappingKeyStatus`, `IngressBackend`, `IngressBind`, `IngressLimits`, `IngressObservations`, `IngressPortRange`, `IngressPreparation`, `IngressProjection`, `IngressPublication`, `IngressQuery`, `IngressReason`, `IngressRetirement`, `IngressRuntimeState`, `IngressState`, `IngressStatus`, `SharedWebListeners`, `WrappedHostnameKey`, `HOSTNAME_CHALLENGE_FRESH_SECONDS`, `HOSTNAME_FAILED_PROOF_INTERVAL`, `HOSTNAME_ORDER_RETRY_SECONDS`, `HOSTNAME_PROOF_MAX_AGE`, `INGRESS_ACK_BUDGET_MILLIS`, `INGRESS_ACTIVATION_MARGIN_SECONDS`, `INGRESS_FASTEST_REFRESH_MILLIS`, `INGRESS_GRANT_SECONDS`, `INGRESS_PROJECTION_VERSION`, `INGRESS_REFRESH_WINDOW_MILLIS`, `MAX_HOSTNAME_CHAIN_BYTES`, `MAX_HOSTNAME_ORDERS_PER_DAY`, `MAX_HOSTNAME_PRIVATE_KEY_BYTES`, `MAX_INGRESS_BINDS`, `MAX_INGRESS_LISTENERS_PER_NODE` |
| `canaveral_domain_storage` | `volume_engine_id`, `volume_object`, `Volume`, `VolumeAccess`, `VolumeCondition`, `VolumeDispatch`, `VolumeEngineFloor`, `VolumeEngineState`, `VolumeEvent`, `VolumeExposure`, `VolumeObservation`, `VolumeOperation`, `VolumePlacement`, `VolumeRecoveryAction`, `VolumeRefusal`, `VolumeReport`, `VolumeRequirements`, `VolumeSpec`, `VolumeState` |
| `cluster_records` | `check_lease_renewal`, `control_relay_allows`, `relay_authority`, `remove_control_authority`, `retired_container_execution`, `terminal_remote_work`, `RelayAuthority` |
| `container` | `absolute_guest_path`, `container_launch_digest`, `plan_visit`, `process_arguments_valid`, `process_items_valid`, `slot_withdrawing`, `HealthCheck`, `RegistryBlob`, `RegistryImageDescriptor`, `RegistryPlatform`, `RegistryRepository`, `RestartPolicy`, `ServiceContainer`, `ServiceEndpoint`, `ServiceEndpointCursor`, `ServiceEndpointPage`, `ServiceImages`, `ServicePort`, `ServiceProbeReport`, `ServiceSpec`, `VisitAction`, `VisitPlacement`, `MAX_SERVICE_CONTAINERS`, `MAX_SERVICE_REPLICAS`, `SERVICE_ENDPOINT_CONSUMER_MARGIN_SECONDS`, `SERVICE_OBSERVATION_STALE_SECONDS` |
| `model` | `issuer_deadline`, `Applied`, `Collection`, `Command`, `CommandV2`, `ErrorCode`, `Fingerprint`, `Mutation`, `Object`, `Operation`, `Outcome`, `Problem`, `ProjectScope`, `Resource`, `Timestamp`, `Version`, `CLOCK_TICK_CAP` |
| `permanent` | `ImageRef`, `PermanentCondition`, `PermanentConditionType`, `PermanentConfig`, `PermanentExecution`, `PermanentExit`, `PermanentHold`, `PermanentKind`, `PermanentManager`, `PermanentObservation`, `PermanentObservationState`, `PermanentReconcileItem`, `PermanentReservation`, `PermanentResolution`, `PermanentResource`, `PermanentRun`, `PermanentRunUpdate`, `PermanentSlot`, `PermanentSpec`, `PermanentState`, `PlacementBlockReason`, `RemotePlacementStep`, `ReplicaReport`, `ReplicaState`, `ReplicaSteps`, `RouteAudience`, `RouteBackend`, `RouteListener`, `RouteSpec`, `SecretRef`, `StopEvidence`, `VolumeRef` |
| `remote_service` | `PlacementTime`, `RemoteDispatch`, `RemotePlacement`, `RemoteProgress`, `RemoteRefusal`, `RemoteResult` |
| `store` | `Batch`, `Change`, `ChangeRecord`, `Cursor`, `GrantCandidate`, `Me`, `MemoryStore`, `Query`, `QueryKind`, `ReadResult`, `Scope`, `StorageResult`, `Store`, `StoreError`, `Subject`, `Versioned`, `View`, `WatchGrant`, `WatchScope`, `DEFAULT_PAGE_SIZE`, `PHASE_ZERO_CHANGE_RETENTION` |

## Internal contracts

CVRL-91 slice 8 asked for a `canaveral-ports` crate. It is superseded and not
built. The contracts between owners are crate-internal ports inside the owner
modules (modules now, crates last). The persistence-side facts, grants and
reservations are in `src/core/domain/src/apply/ports.rs`. The Access
target ports come from the Access target units and later the Access host
ports. Each port has an in-memory fake under the `testing` feature. The
crate lift moves a port with its owner. These ports are separate from the
public API, and no public type refers to them.

## Daemon bindings

The daemon serves each operation by its `operationId`. `BINDINGS` in
`src/apps/daemon/src/api.rs` holds one group per owner, named after the
owner's fragment: an owner with an HTTP adapter keeps its group in its own
module (`api/identity.rs`, `api/cluster.rs`, `api/network/mod.rs` and the
`Access` group in `api/capabilities.rs`), together with the code that
decodes its reads and commands. At startup the daemon pairs every operation of
the generated `canaveral_api::OPERATIONS` with exactly one binding, and the
router takes each operation's method and path template from that table. An
operation without a binding, a binding listed twice, a binding that names no
operation and a binding in the group of an owner that does not define its
operation (`Operation::owner`) stop the daemon from starting, so it never
serves a partial API. The unit test `owner_groups_match_fragments` also checks
that each group names exactly the operations of its fragment.

The API is built from one explicit `ApiPorts` value (the store, the optional
local diagnostics and `CapabilityPorts`) through `build`, and `serve_ports`
serves it. `CapabilityPorts::Refusing` is named where no connector exists, as
the composition root does until a production connector is bound.

Adding an operation therefore edits one fragment and adds one binding to that
owner's group. The request handling that the owners share (the order of the
Origin and credential checks, paging, timing headers and response shaping)
stays in `api.rs`.

## Discovery

A running daemon serves the contract it was built with at
`GET /api/v1/openapi.json` (operation `getOpenApi`): the bytes of the
`src/core/api/openapi.json` embedded in the build, as `canaverald --openapi` prints
them, with `Content-Type: application/json`. The document describes the
build, not the node: every node that runs the same build answers with the
same bytes, whatever its configuration, roles or state.

The first two interfaces return the bytes of `src/core/api/openapi.json`; the CLI
prints the document the route returns:

| Interface | Needs | Proved by |
| --- | --- | --- |
| `canaverald --openapi` | The daemon binary only, without configuration, credentials or state | `src/apps/daemon/tests/openapi.rs`, and `offline_and_http_discovery_match_on_loopback` in `src/apps/daemon/tests/durable.rs`, which compares it with the route of a running daemon |
| `GET /api/v1/openapi.json` | A signed-in caller | `discovery_serves_the_contract_to_signed_in_callers` in `src/apps/daemon/tests/http.rs` |
| `canaveral openapi` | A CLI profile with a session; it calls the route above through `get_open_api` | `the_daemon_contract_is_read_with_get_open_api` in `src/sdk/rust/tests/client.rs` (the SDK call; no test runs the CLI command) |

Only a signed-in caller may read the route. The daemon checks the request as it
checks `getMe` (action `read_me`): a valid session of any role passes, a
request without one gets 401 `unauthenticated`, and a project or lease key
gets 403 `forbidden`. The route sits behind the same request timeouts and
connection limits as every other route. A client that must know the contract
before it signs in uses the copy shipped with it, or `canaverald --openapi`
on the host. The SDK calls it with `get_open_api`; see
[the SDK guide](../src/sdk/rust/guide.md#reading-the-contract-from-a-daemon).

## Related

- [Extending the core](extending.md) walks one operation through every layer
  and lists the checklists for a new record, crate or capability.

- [Capability contract definitions](../src/core/access/capabilities/contracts.md) maps the
  capability operations to their definitions in the contract.
- The contract tests in `canaveral-domain`, `canaveral-capability`,
  `canaveral-sdk` and `canaverald` read `src/core/api/openapi.yaml`.
