# Domain environment

The Environment owner's contract, above Compute and Container in the owner
order of [ownership](../../docs/core/ownership.md). The crate links only
`canaveral-domain-foundation` and `canaveral-domain-cluster`, and
`canaveral-domain` re-exports every public item at its crate root, so
`canaveral_domain::X` paths are unchanged. The records Environment keeps, and
the queue, preemption, expiry and cleanup handlers that read them, stay in the
domain's `apply::environment`. See
[the ephemeral queue and leases](../../docs/core/ephemeral.md).

| Item | Contract |
| --- | --- |
| `EphemeralSpec`, `EphemeralPolicy`, `EphemeralScope` | What a request asks for and the policy that bounds it per scope. |
| `EphemeralCapacity`, `EphemeralUsage` | The shared quota and what a project holds of it. |
| `EphemeralRequest`, `EphemeralAdmission`, `EphemeralPlacement`, `EphemeralPreemption`, `EphemeralHoldGrant`, `EphemeralQueueSummary` | A request through the queue: admission, placement, preemption and holds. |
| `MAX_EPHEMERAL_LIFETIME`, `PREEMPTION_NOTICE_SECONDS` | Lifetime and notice bounds. |
| `LeaseScope`, `LeaseTarget`, `BulkLeaseRefusal` | The lease scope and target published to Access, and the bulk capability hop's refusals. |

The JSON of each value is part of the replay goldens frozen at `0.10.0-rc.1`;
the domain's replay tests pin it.
