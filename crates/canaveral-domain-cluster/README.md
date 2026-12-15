# Domain cluster

The Cluster owner's contract, above Identity in the owner order of
[ownership](../../docs/core/ownership.md). The crate links only
`canaveral-domain-foundation`, and `canaveral-domain` re-exports every public
item at its crate root, so `canaveral_domain::X` paths are unchanged. The
records Cluster keeps, and the checks that read them, stay in the domain's
`cluster_records` adapter and `apply/mutation/cluster`. See
[the Cluster contract](../../docs/core/cluster.md).

| Item | Contract |
| --- | --- |
| `Installation`, `Node`, `NodeInventory`, `HostPlatform` | The installation and its nodes, with the inventory each node reports. |
| `NodeCluster`, `NodeRoles`, `HostRole`, `NodeState`, `PublicControlCa` | A node's membership, roles, incarnation and enrolled identity. |
| `CapacityLedger`, `Resources`, `NodeBudgets`, `ReservationRequest` | A node's capacity ledger and the reservations held on it. |
| `PlacementRequest`, `place`, `admit_assignment` | The scheduler: where a request may run and whether a reservation is admitted. |
| `LeaseAdmission`, `LeaseRenewal`, `LeaseLedger` | The protected-execution lease a host presents and the ledger kept for it. |
| `PermanentWork`, `ReportPermit`, `PermanentProtection`, `permanent_assignment` | The execution permit a node holds for one replica, and its stable slot identity. |
| `HostContact`, `NodeExclusion` | The last applied host contact and a fenced node's exclusion. |
| `eligible_control_learner`, `control_authority_lost` | The control role's rules over node rows. |

The JSON of each value is part of the replay goldens frozen at `0.10.0-rc.1`;
the domain's replay tests pin it.
