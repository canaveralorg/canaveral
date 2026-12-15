# API contract

The public API is one OpenAPI 3.1 document. It is generated from sources
that people edit, and the generated files are checked in so that every
reader, test and client finds the contract without running anything.

| File | Role |
| --- | --- |
| [`api/root.yaml`](../../api/root.yaml) | Source. Version, server prefix, shared primitives and errors, and every route that no owner fragment holds yet. |
| `crates/canaverald/src/api/*/api.yaml` | Source. An owner's fragment: only `paths` and `components`. None exists yet; where fragments finally live is still open. |
| [`api/openapi.yaml`](../../api/openapi.yaml) | Generated. The contract in YAML, for people and for the tests that read it. |
| [`api/openapi.json`](../../api/openapi.json) | Generated. The same document in JSON: the canonical machine copy for clients and code generators. |

[`.gitattributes`](../../.gitattributes) marks both generated files as
generated, so reviews collapse them. Review the change to the sources.

## Change the contract

Edit `api/root.yaml` or the owner's fragment, then regenerate:

```sh
cargo run --locked -p canaveral-api-gen -- write
```

Commit the sources and both generated files together. Never edit
`api/openapi.yaml` or `api/openapi.json` by hand: the next `write` replaces
the edit, and `check` fails until then.

A new owner adds `crates/canaverald/src/api/<owner>/api.yaml`. The generator
finds it by that pattern, so no list needs an edit. `--fragments <pattern>`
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

## Related

- [Capability contract definitions](capability-contracts.md) maps the
  capability operations to their definitions in the contract.
- The contract tests in `canaveral-domain`, `canaveral-capability`,
  `canaveral-sdk` and `canaverald` read `api/openapi.yaml`.
