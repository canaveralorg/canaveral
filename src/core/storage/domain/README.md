# Domain storage

The Storage owner's contract, above Cluster in the owner order of
[ownership](../../../../docs/ownership.md). The crate links only
`canaveral-domain-foundation` and `canaveral-domain-cluster`, and
`canaveral-domain` re-exports every public item at its crate root, so
`canaveral_domain::X` paths are unchanged. The records Storage keeps, and the
handlers and image pins that read them, stay in the domain's `apply::storage`.
The volume engine is the separate `canaveral-volume` crate. See
[volumes](../README.md).

| Item | Contract |
| --- | --- |
| `Database`, `DatabaseSpec`, `DatabaseEngine` | The project, name, engine, version and optional service binding of a database. |
| `Volume`, `VolumeSpec`, `VolumeRequirements` | A project volume, its desired size and placement, and what a workload asks of it. |
| `VolumeCopy`, `VolumeOperation`, `VolumeEvent`, `VolumeReport` | A placed copy, the operations on it and what its engine reports. |
| `VolumeRecovery`, `VolumeRecoveryAction`, `VolumeRecoveryAudit` | Operator recovery of a volume and its audit trail. |
| `VolumeEngineFloor` | The lowest engine version a node must run. |
| `MAX_VOLUME_BYTES`, `PROJECT_VOLUME_BYTES`, `ORGANISATION_VOLUME_BYTES`, `MAX_NODE_VOLUME_COPIES` | Volume size, quota and per-node copy limits. |
| `volume_object`, `volume_engine_id`, `volume_detach_proof_id`, `volume_consumer_id` | The stable identities of a volume, its engine copy, a detach proof and a consumer. |

The JSON of each value is part of the replay goldens frozen at `0.10.0-rc.1`;
the domain's replay tests pin it.
