# Core ownership

`npm run check:boundaries` reads the consumer table below and compares it with
[`tools/ci/boundaries.json`](../tools/ci/boundaries.json), which also gives every
crate and module its owner. Print that map with
`npm run check:boundaries -- --report`.

## Permitted dependencies

Each writer publishes its own typed contract and test fake. Read the last
column as the complete list of domain consumers of that contract. A consumer
imports only the contract. Composition can bind all ports. Clients see only the
public contract, [`openapi.yaml`](../src/core/api/openapi.yaml).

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
the validate job; a test fails when the two differ.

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
