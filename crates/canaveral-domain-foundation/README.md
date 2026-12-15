# Domain foundation

The Foundation owner's primitives, at the bottom of the owner order in
[ownership](../../docs/core/ownership.md): the values every other owner names
and that no owner decides. The crate links no other workspace crate, and
`canaveral-domain` re-exports every item at its crate root, so
`canaveral_domain::X` paths are unchanged.

| Item | Contract |
| --- | --- |
| `Timestamp`, `Version`, `CLOCK_TICK_CAP`, `issuer_deadline` | Committed clock seconds, record versions and the deadline allowance for a relative expiry. |
| `ProjectScope`, `Collection`, `Object` | The address of every record. `Collection::organisation` and `project` give its tenant scope. |
| `NodeActor`, `PermanentKind` | The node incarnation and permanent workload kind a collection names. |
| `Fingerprint` | SHA-256 of canonical, validated intent. Never of a password or raw token. |
| `Cursor`, `StoreError`, `StorageResult`, `ReadResult` | The change-stream position and the store's transport and admission failures. |
| `ErrorCode`, `Problem` | Every stable error code with its HTTP status and title, and the RFC 9457 body adapters return. |

The JSON of each value is part of the replay goldens frozen at `0.10.0-rc.1`;
the unit tests pin it.
