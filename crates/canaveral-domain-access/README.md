# Domain access

The Access owner, at the top of the owner order of
[ownership](../../docs/core/ownership.md): capability dispatch over authorised
targets, lifecycle delegation, network channels, host providers, the remote
relay, RFB and SSH. The crate links the Environment, Cluster, Identity and
Foundation owner crates and Access's own contract and wire crates,
`canaveral-capability` and `canaveral-agent-protocol`. It never links the
coordinator (`canaveral-domain`), the store or the daemon. It builds on Unix
only, as the daemon does. See
[target capabilities](../../docs/core/capabilities.md).

| Item | Contract |
| --- | --- |
| `CommittedState`, `TargetCheck`, `LocalCluster` | The committed reads Access needs: the clock, the target of a lease proof, the bulk-lease proof and the cluster's TLS material. The daemon answers them from its store in `capability_store`. |
| `TargetAuthority`, `ClockProgress`, `check_local`, `monitor` | Admission, revalidation and the lifecycle fence of a lease proof, gated on recent clock progress. |
| `LocalCapabilityHop`, `CapabilityHop`, `TargetConnector` | This node's session registry, shared by the API and the host listener, and the port to each target's agent. |
| `remote` | The mutually authenticated control and data relay between a control node and a host. |
| `HostCapabilityProvider`, `RfbProvider`, `SshProvider`, `LifecycleProvider` | Host-side providers behind the same capability contract. |
| `accept_resilient` | The listener accept loop that backs off on transient failures. |

The `testing` feature exports the scriptable target authority and the remote
relay's loopback lab, for the daemon's tests that put the control API in
front of the relay. The daemon enables it only for its tests.
