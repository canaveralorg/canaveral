# Extending the core

This guide shows where a change to the core goes. The first part traces one
real operation through every layer, with the file, the symbol and the test
that guards each step. The checklists after it link to the documents that own
each kind of change rather than repeating them. The
[architecture](architecture.md) wins over this guide, and the
[API contract guide](api-contract.md) is the reference for the contract.

## Walkthrough: one operation, `getVolume`

`getVolume` reads one volume:
`GET /organisations/{organisationId}/projects/{projectId}/volumes/{resourceId}`.
Storage owns it.

| Step | Where | What it is | Guarded by |
| --- | --- | --- | --- |
| 1. Definition | [`api/storage.yaml`](../api/storage.yaml) | The path and its `get` operation: `operationId: getVolume`, `x-domain-binding: "QueryKind::Get(Volumes)"`, `x-authorization` with the action `read_volume`, and the `Volume` response. This is the only place it is defined. | The generator's refusals ([what it enforces](api-contract.md#what-the-generator-enforces)), and `contract_lint` in [`contract_lint.rs`](../crates/canaveral-domain/tests/contract_lint.rs), which compares the binding and the authorisation with the domain |
| 2. Assembled contract | [`api/openapi.yaml`](../api/openapi.yaml) and [`api/openapi.json`](../api/openapi.json) | The fragment merged into the root by `canaveral-api-gen -- write` | `canaveral-api-gen -- check`, and [`tests/repository.rs`](../crates/canaveral-api-gen/tests/repository.rs) in `cargo test -p canaveral-api-gen` |
| 3. Server bindings | [`crates/canaveral-api/src/generated/`](../crates/canaveral-api/src/generated) | `OperationId::GetVolume` and its row of `OPERATIONS` (`operations.rs`), `GetVolumeParams` and `GetVolumeResponse` (`calls.rs`), and in `handlers.rs` the trait `GetVolume`, `register_get_volume` and the owner group `StorageApi` with `register_storage` | The same `check`, and `cargo test -p canaveral-api` |
| 4. Domain route | [`crates/canaveral-domain/src/operation.rs`](../crates/canaveral-domain/src/operation.rs) | `route(OperationId::GetVolume)` reads the method, path and actions from `OPERATIONS`; the domain keeps no route table. [`apply/storage.rs`](../crates/canaveral-domain/src/apply/storage.rs) uses it to build Storage's access checks. | `contract_lint` |
| 5. Daemon binding | [`crates/canaverald/src/api/storage.rs`](../crates/canaverald/src/api/storage.rs) | The entry `(OperationId::GetVolume, Endpoint::Volume)` in Storage's `BINDINGS`, and `storage::query`, which turns `Endpoint::Volume` into `QueryKind::Get(Subject::Object(..))`. The shared `get` in [`api.rs`](../crates/canaverald/src/api.rs) asks each owner's `query` in turn, then reads through the store. | At startup the daemon refuses an operation without exactly one binding. The unit tests `owner_groups_match_fragments` and `storage_compute_container_and_environment_bind_exactly_their_operations` in `api.rs`, and `openapi_conformance` in [`tests/http.rs`](../crates/canaverald/tests/http.rs), which compares the served routes with the contract |
| 6. Domain read | [`crates/canaveral-domain/src/apply.rs`](../crates/canaveral-domain/src/apply.rs) | `read_view` answers `QueryKind::Get(Subject::Object(..))` from the records, after the caller's `read_volume` authorisation | The domain's own tests, and `cargo test -p canaverald --test http` |
| 7. SDK | [`sdk/rust/src/generated/`](../sdk/rust/src/generated) | The route `GET_VOLUME` in `routes.rs` and the method `CanaveralClient::get_volume` in `operations.rs`, written by `canaveral-sdk-codegen` | `canaveral-sdk-codegen -- --check`, and `every_operation_matches_the_api_description` and `every_request_matches_the_api_description` in [`sdk/rust/tests/contract.rs`](../sdk/rust/tests/contract.rs) |
| 8. CLI | [`apps/cli/src/cli/volume.rs`](../apps/cli/src/cli/volume.rs) | `canaveral volume show <id>`: `Self::Show { id } => client.get_volume(org, project, id)` | No test runs `volume show` itself; the SDK contract test covers the request it sends |
| 9. Reference | [`docs/api-reference.md`](api-reference.md) | The `getVolume` entry, naming `CanaveralClient::get_volume`, written by `canaveral-sdk-codegen` | `the_reference_lists_the_operations_of_the_routes` in `sdk/rust/tests/contract.rs`, and `npm run check:generated` |

The daemon serves `getVolume` through its `BINDINGS` table and the shared read
path, not through the generated `GetVolume` trait: no daemon type implements
`StorageApi` yet. That the generated traits carry a definition to a real
handler is proved for `getInstallation` by
[`crates/canaverald/tests/generated_handler.rs`](../crates/canaverald/tests/generated_handler.rs).
It implements `GetInstallation` over the real read path, registers it with
`register_get_installation` and checks that its answer equals the daemon's.
The doctests in
[`crates/canaveral-api/src/compile_fail.rs`](../crates/canaveral-api/src/compile_fail.rs)
show that a handler with a wrong signature, or a group without one of its
handlers, does not compile.

The test-only crate
[`crates/canaveral-contract-probe`](../crates/canaveral-contract-probe) shows
the cost of a new operation in full. Its operation `getContractProbe` is
defined once in its own `api.yaml`, generated into its bindings at build time
and served by one handler, with its tests in `tests/probe.rs` and
`tests/single_source.rs`. Nothing else is edited: no central route table,
operation list or SDK list.

### Add an operation

1. Add the path and operation to the one owner fragment under `api/`, with
   its `operationId`, `x-domain-binding` and `x-authorization`, and any
   component only it uses. If no owner fits, the
   [API ownership map](api-ownership.md) changes first.
2. Run `npm run generate`, which rewrites the contract, the server bindings,
   the SDK and the API reference.
3. Add the entry to the owner's `BINDINGS` in `crates/canaverald/src/api/`,
   and the owner's read or command decoding beside it. The daemon refuses to
   start until every operation has exactly one binding.
4. Add the tests: the domain behaviour, the HTTP exchange in
   `crates/canaverald/tests/http.rs`, and a CLI command and its test where
   the CLI exposes it.
5. Run `npm run check:generated` and the focused tests, and extend the
   coverage map ([core testing](testing.md)).

## Checklists

### A record or an owner module

- Records reach a storage backend only through the persistence facade,
  [`crates/canaveral-domain/src/persistence.rs`](../crates/canaveral-domain/src/persistence.rs).
- Add the record to its owner in the [ownership tables](ownership.md), which
  `key_owner` and `handler_owner` in
  [`apply/scope.rs`](../crates/canaveral-domain/src/apply/scope.rs) encode.
- Add a new owner module to the `modules` map in
  [`script/boundaries.json`](../script/boundaries.json), and a module that
  names the record layout to its `recordAccess` list.
- Add a `compile_fail` fixture and its compiling twin in
  [`boundary_fixtures.rs`](../crates/canaveral-domain/src/boundary_fixtures.rs)
  for each private path the new module must not reach.

### A crate or an app in validation

Follow [adding a crate or an app to validation](testing.md#adding-a-crate-or-an-app-to-validation):
its rows in `script/ci/`, its CI job and its coverage entries.

### A capability or a VM driver

- A capability operation: [capability contracts](capability-contracts.md)
  and the [capability crate](../crates/canaveral-capability/README.md).
- A VM driver: the [driver contract and helper protocol](../crates/canaveral-vm/README.md),
  and the [Apple VM driver](apple-vms.md) as an example of one driver.
