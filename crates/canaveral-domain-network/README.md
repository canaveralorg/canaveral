# Domain network

The Network owner's contract, above Cluster in the owner order of
[ownership](../../docs/core/ownership.md). The crate links only
`canaveral-domain-foundation`. `canaveral-domain` re-exports the ingress and
hostname items at its crate root and the project network items at
`canaveral_domain::network`, so their paths are unchanged. The records Network
keeps, the endpoint snapshot, mesh admission and route values, and the
handlers that read the records stay in the domain's `network` module and
`apply::network`. See [ingress](../../docs/core/ingress.md) and
[project networks](../../docs/core/workload-networks.md).

| Module | Contract |
| --- | --- |
| `ingress` | Ingress limits, claims, binds, publications and their projections and observations on nodes. |
| `hostname` | Hostname claims, canonical names, proof tokens, verification and limits. |
| `hostname_keys` | ACME accounts, wrapped hostname keys, certificate material and the wrapping key status. |
| `hostname_order` | Hostname orders, challenges, receipts and certificates. |
| `project` | A project's private network: the cluster pool, host slices, members and retired addresses. |

The JSON of each value is part of the replay goldens frozen at `0.10.0-rc.1`;
the domain's replay tests pin it.
