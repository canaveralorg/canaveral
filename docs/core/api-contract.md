# API contract

The public API is one OpenAPI 3.1 document. It is generated from sources
that people edit, and the generated files are checked in so that every
reader, test and client finds the contract without running anything.

| File | Role |
| --- | --- |
| [`api/root.yaml`](../../api/root.yaml) | Source. Foundation's root: the version, the server prefix and the shared definitions (identifiers, versions, timestamps, cursors, `ErrorCode`, `Problem` and the shared problem responses, the shared parameters and headers, and the `Permanent*` envelopes). It holds no path. |
| `api/<owner>.yaml` | Source. An owner's fragment, with only `paths` and `components`: `access`, `cluster`, `compute`, `container`, `environment`, `foundation` (`GET /watch`, `GET /openapi.json` and the `Watch*` schemas), `identity`, `network` and `storage`. |
| [`api/openapi.yaml`](../../api/openapi.yaml) | Generated. The contract in YAML, for people and for the tests that read it. |
| [`api/openapi.json`](../../api/openapi.json) | Generated. The same document in JSON: the canonical machine copy for clients and code generators. `canaverald --openapi` prints it. |
| `crates/canaveral-api/src/generated/types.rs` | Generated. The server's wire types, one per component schema, and their checks. |

[`.gitattributes`](../../.gitattributes) marks both generated files as
generated, so reviews collapse them. Review the change to the sources.

## Change the contract

Edit the owner's fragment, or `api/root.yaml` for a shared definition, then
regenerate:

```sh
cargo run --locked -p canaveral-api-gen -- write
```

Commit the sources and both generated files together. Never edit
`api/openapi.yaml` or `api/openapi.json` by hand: the next `write` replaces
the edit, and `check` fails until then.

## Owners and fragments

Every path and every component has exactly one owner, and the owner's
fragment is the only place that defines it. The owner tables of the API
ownership map (`docs/core/api-ownership.md`) assign them; the capability
schemas belong to Access. A path never splits between owners: every method
on it sits in the one fragment.

Adding an operation edits exactly one fragment: the path, the operation with
its `operationId`, and any new components the operation alone uses. Reference
the shared definitions in the root instead of copying them. Edit the root only
to add a definition that several owners share, and never add a path to it. If
no owner fits an operation, do not add it: the owner is wrong or missing, and
the ownership tables change first. The generator refuses a path or component
that two sources define, so a definition can never sit in two fragments.

A new owner adds `api/<owner>.yaml`. The generator finds the fragments by the
pattern `api/*.yaml`, which never counts the root or the generated
`api/openapi.yaml`, so no list needs an edit. `--fragments <pattern>`
and `--root <file>` point it elsewhere, and repeated `--reader <section/name>`
options replace the list of reader components described below.

## What the generator enforces

[`canaveral-api-gen`](../../crates/canaveral-api-gen) reads only local files.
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

## Server wire types

[`canaveral-api`](../../crates/canaveral-api) holds the server's wire types,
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
patterns. The daemon does not use the crate yet, and the SDK keeps its own
tolerant types.

## Daemon bindings

The daemon serves each operation by its `operationId`. `BINDINGS` in
`crates/canaverald/src/api.rs` holds one group per owner, named after the
owner's fragment: an owner with an HTTP adapter keeps its group in its own
module (`api/identity.rs`, `api/cluster.rs`, `api/network/mod.rs` and the
`Access` group in `api/capabilities.rs`), together with the code that
decodes its reads and commands. At startup the daemon pairs every operation of
the contract's route table with exactly one binding. An operation without a
binding, a binding listed twice or a binding that names no operation stops
the daemon from starting, so it never serves a partial API, and the unit test
`owner_groups_match_fragments` checks that each group names exactly the
operations of its fragment.

Adding an operation therefore edits one fragment and adds one binding to that
owner's group. The request handling that the owners share (the order of the
Origin and credential checks, paging, timing headers and response shaping)
stays in `api.rs`.

## Discovery

A running daemon serves the contract it was built with at
`GET /api/v1/openapi.json` (operation `getOpenApi`): the bytes of the
`api/openapi.json` embedded in the build, as `canaverald --openapi` prints
them, with `Content-Type: application/json`. The document describes the
build, not the node: every node that runs the same build answers with the
same bytes, whatever its configuration, roles or state.

Only a signed-in caller may read it. The daemon checks the request as it
checks `getMe` (action `read_me`): a valid session of any role passes, a
request without one gets 401 `unauthenticated`, and a project or lease key
gets 403 `forbidden`. The route sits behind the same request timeouts and
connection limits as every other route. A client that must know the contract
before it signs in uses the copy shipped with it, or `canaverald --openapi`
on the host. The SDK calls it with `get_open_api`; see
[the SDK guide](sdk.md#reading-the-contract-from-a-daemon).

## Related

- [Capability contract definitions](capability-contracts.md) maps the
  capability operations to their definitions in the contract.
- The contract tests in `canaveral-domain`, `canaveral-capability`,
  `canaveral-sdk` and `canaverald` read `api/openapi.yaml`.
