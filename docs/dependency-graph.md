# Crate dependency graph

The crates of this repository and the dependencies between them, generated
from `cargo metadata --locked` for the root workspace and for the separate
workspace of [Canaveral Console](console.md) in `apps/console/`. Only the
repository's own crates appear; registry and Git dependencies do not.

A solid arrow is a normal or build dependency. A dotted arrow is a dependency
of tests, examples or benchmarks only. A crate that two workspaces read is
listed under the workspace that has it as a member.

Do not edit between the markers. After a change to a `Cargo.toml` or a
lockfile, run `node script/ci/dependency-graph.mjs` and commit the result.
The `validate` job runs it with `--check` and fails when this page no longer
matches the Cargo graph.

<!-- BEGIN GENERATED: dependency-graph. Run node script/ci/dependency-graph.mjs -->

```mermaid
flowchart LR
  subgraph ws_root["root workspace"]
    canaveral_cli["canaveral-cli"]
    canaveral_agent["canaveral-agent"]
    canaveral_agent_protocol["canaveral-agent-protocol"]
    canaveral_api["canaveral-api"]
    canaveral_api_gen["canaveral-api-gen"]
    canaveral_apple_native["canaveral-apple-native"]
    canaveral_boot_bundle["canaveral-boot-bundle"]
    canaveral_capability["canaveral-capability"]
    canaveral_container["canaveral-container"]
    canaveral_contract_probe["canaveral-contract-probe"]
    canaveral_domain["canaveral-domain"]
    canaveral_domain_access["canaveral-domain-access"]
    canaveral_domain_cluster["canaveral-domain-cluster"]
    canaveral_domain_compute["canaveral-domain-compute"]
    canaveral_domain_container["canaveral-domain-container"]
    canaveral_domain_environment["canaveral-domain-environment"]
    canaveral_domain_foundation["canaveral-domain-foundation"]
    canaveral_domain_identity["canaveral-domain-identity"]
    canaveral_domain_network["canaveral-domain-network"]
    canaveral_domain_storage["canaveral-domain-storage"]
    canaveral_image_cache["canaveral-image-cache"]
    canaveral_install["canaveral-install"]
    canaveral_mesh["canaveral-mesh"]
    canaveral_mobile["canaveral-mobile"]
    canaveral_mobile_native["canaveral-mobile-native"]
    canaveral_network["canaveral-network"]
    canaveral_store["canaveral-store"]
    canaveral_supervisor["canaveral-supervisor"]
    canaveral_vm["canaveral-vm"]
    canaveral_volume["canaveral-volume"]
    canaverald["canaverald"]
    canaveral_sdk_codegen["canaveral-sdk-codegen"]
    canaveral_sdk["canaveral-sdk"]
  end
  subgraph ws_apps_console["apps/console"]
    canaveral_console["canaveral-console"]
  end
  canaveral_cli -.-> canaveral_domain
  canaveral_cli --> canaveral_sdk
  canaveral_console --> canaveral_sdk
  canaveral_agent --> canaveral_agent_protocol
  canaveral_agent --> canaveral_capability
  canaveral_agent_protocol --> canaveral_capability
  canaveral_boot_bundle --> canaveral_agent_protocol
  canaveral_container --> canaveral_domain
  canaveral_contract_probe --> canaveral_api
  canaveral_contract_probe --> canaveral_api_gen
  canaveral_domain --> canaveral_api
  canaveral_domain --> canaveral_domain_cluster
  canaveral_domain --> canaveral_domain_compute
  canaveral_domain --> canaveral_domain_container
  canaveral_domain --> canaveral_domain_environment
  canaveral_domain --> canaveral_domain_foundation
  canaveral_domain --> canaveral_domain_identity
  canaveral_domain --> canaveral_domain_network
  canaveral_domain --> canaveral_domain_storage
  canaveral_domain_access --> canaveral_agent_protocol
  canaveral_domain_access --> canaveral_capability
  canaveral_domain_access --> canaveral_domain_cluster
  canaveral_domain_access --> canaveral_domain_environment
  canaveral_domain_access --> canaveral_domain_foundation
  canaveral_domain_access --> canaveral_domain_identity
  canaveral_domain_cluster --> canaveral_domain_foundation
  canaveral_domain_compute --> canaveral_domain_cluster
  canaveral_domain_compute --> canaveral_domain_foundation
  canaveral_domain_container --> canaveral_domain_cluster
  canaveral_domain_container --> canaveral_domain_foundation
  canaveral_domain_environment --> canaveral_domain_cluster
  canaveral_domain_environment --> canaveral_domain_foundation
  canaveral_domain_identity --> canaveral_domain_foundation
  canaveral_domain_network --> canaveral_domain_foundation
  canaveral_domain_storage --> canaveral_domain_cluster
  canaveral_domain_storage --> canaveral_domain_foundation
  canaveral_install --> canaveral_store
  canaveral_mobile_native -.-> canaveral_mobile
  canaveral_network -.-> canaveral_mesh
  canaveral_store --> canaveral_domain
  canaveral_supervisor --> canaveral_vm
  canaverald --> canaveral_agent_protocol
  canaverald --> canaveral_api
  canaverald --> canaveral_capability
  canaverald --> canaveral_container
  canaverald --> canaveral_domain
  canaverald --> canaveral_domain_access
  canaverald --> canaveral_install
  canaverald --> canaveral_mesh
  canaverald --> canaveral_network
  canaverald --> canaveral_store
  canaverald --> canaveral_supervisor
  canaverald --> canaveral_vm
  canaveral_sdk -.-> canaveral_domain
```

| Crate | Directory | Workspace | Depends on | Used by |
| --- | --- | --- | --- | --- |
| `canaveral-cli` | `apps/cli/` | root | `canaveral-domain (dev)`, `canaveral-sdk` |  |
| `canaveral-console` | `apps/console/` | `apps/console/` | `canaveral-sdk` |  |
| `canaveral-agent` | `crates/canaveral-agent/` | root | `canaveral-agent-protocol`, `canaveral-capability` |  |
| `canaveral-agent-protocol` | `crates/canaveral-agent-protocol/` | root | `canaveral-capability` | `canaveral-agent`, `canaveral-boot-bundle`, `canaveral-domain-access`, `canaverald` |
| `canaveral-api` | `crates/canaveral-api/` | root |  | `canaveral-contract-probe`, `canaveral-domain`, `canaverald` |
| `canaveral-api-gen` | `crates/canaveral-api-gen/` | root |  | `canaveral-contract-probe` |
| `canaveral-apple-native` | `crates/canaveral-apple-native/` | root |  |  |
| `canaveral-boot-bundle` | `crates/canaveral-boot-bundle/` | root | `canaveral-agent-protocol` |  |
| `canaveral-capability` | `crates/canaveral-capability/` | root |  | `canaveral-agent`, `canaveral-agent-protocol`, `canaveral-domain-access`, `canaverald` |
| `canaveral-container` | `crates/canaveral-container/` | root | `canaveral-domain` | `canaverald` |
| `canaveral-contract-probe` | `crates/canaveral-contract-probe/` | root | `canaveral-api`, `canaveral-api-gen` |  |
| `canaveral-domain` | `crates/canaveral-domain/` | root | `canaveral-api`, `canaveral-domain-cluster`, `canaveral-domain-compute`, `canaveral-domain-container`, `canaveral-domain-environment`, `canaveral-domain-foundation`, `canaveral-domain-identity`, `canaveral-domain-network`, `canaveral-domain-storage` | `canaveral-cli (dev)`, `canaveral-container`, `canaveral-store`, `canaverald`, `canaveral-sdk (dev)` |
| `canaveral-domain-access` | `crates/canaveral-domain-access/` | root | `canaveral-agent-protocol`, `canaveral-capability`, `canaveral-domain-cluster`, `canaveral-domain-environment`, `canaveral-domain-foundation`, `canaveral-domain-identity` | `canaverald` |
| `canaveral-domain-cluster` | `crates/canaveral-domain-cluster/` | root | `canaveral-domain-foundation` | `canaveral-domain`, `canaveral-domain-access`, `canaveral-domain-compute`, `canaveral-domain-container`, `canaveral-domain-environment`, `canaveral-domain-storage` |
| `canaveral-domain-compute` | `crates/canaveral-domain-compute/` | root | `canaveral-domain-cluster`, `canaveral-domain-foundation` | `canaveral-domain` |
| `canaveral-domain-container` | `crates/canaveral-domain-container/` | root | `canaveral-domain-cluster`, `canaveral-domain-foundation` | `canaveral-domain` |
| `canaveral-domain-environment` | `crates/canaveral-domain-environment/` | root | `canaveral-domain-cluster`, `canaveral-domain-foundation` | `canaveral-domain`, `canaveral-domain-access` |
| `canaveral-domain-foundation` | `crates/canaveral-domain-foundation/` | root |  | `canaveral-domain`, `canaveral-domain-access`, `canaveral-domain-cluster`, `canaveral-domain-compute`, `canaveral-domain-container`, `canaveral-domain-environment`, `canaveral-domain-identity`, `canaveral-domain-network`, `canaveral-domain-storage` |
| `canaveral-domain-identity` | `crates/canaveral-domain-identity/` | root | `canaveral-domain-foundation` | `canaveral-domain`, `canaveral-domain-access` |
| `canaveral-domain-network` | `crates/canaveral-domain-network/` | root | `canaveral-domain-foundation` | `canaveral-domain` |
| `canaveral-domain-storage` | `crates/canaveral-domain-storage/` | root | `canaveral-domain-cluster`, `canaveral-domain-foundation` | `canaveral-domain` |
| `canaveral-image-cache` | `crates/canaveral-image-cache/` | root |  |  |
| `canaveral-install` | `crates/canaveral-install/` | root | `canaveral-store` | `canaverald` |
| `canaveral-mesh` | `crates/canaveral-mesh/` | root |  | `canaveral-network (dev)`, `canaverald` |
| `canaveral-mobile` | `crates/canaveral-mobile/` | root |  | `canaveral-mobile-native (dev)` |
| `canaveral-mobile-native` | `crates/canaveral-mobile-native/` | root | `canaveral-mobile (dev)` |  |
| `canaveral-network` | `crates/canaveral-network/` | root | `canaveral-mesh (dev)` | `canaverald` |
| `canaveral-store` | `crates/canaveral-store/` | root | `canaveral-domain` | `canaveral-install`, `canaverald` |
| `canaveral-supervisor` | `crates/canaveral-supervisor/` | root | `canaveral-vm` | `canaverald` |
| `canaveral-vm` | `crates/canaveral-vm/` | root |  | `canaveral-supervisor`, `canaverald` |
| `canaveral-volume` | `crates/canaveral-volume/` | root |  |  |
| `canaverald` | `crates/canaverald/` | root | `canaveral-agent-protocol`, `canaveral-api`, `canaveral-capability`, `canaveral-container`, `canaveral-domain`, `canaveral-domain-access`, `canaveral-install`, `canaveral-mesh`, `canaveral-network`, `canaveral-store`, `canaveral-supervisor`, `canaveral-vm` |  |
| `canaveral-sdk-codegen` | `sdk/codegen/` | root |  |  |
| `canaveral-sdk` | `sdk/rust/` | root | `canaveral-domain (dev)` | `canaveral-cli`, `canaveral-console` |

<!-- END GENERATED: dependency-graph -->
