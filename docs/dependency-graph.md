# Crate dependency graph

The crates of this repository and the dependencies between them, generated
from `cargo metadata --locked` for the root workspace and for the separate
workspace of [Canaveral Console](../src/apps/console/README.md) in `src/apps/console/`. Only the
repository's own crates appear; registry and Git dependencies do not.

A solid arrow is a normal or build dependency. A dotted arrow is a dependency
of tests, examples or benchmarks only. A crate that two workspaces read is
listed under the workspace that has it as a member.

Do not edit between the markers. After a change to a `Cargo.toml` or a
lockfile, run `node tools/ci/dependency-graph.mjs` and commit the result.
The `validate` job runs it with `--check` and fails when this page no longer
matches the Cargo graph.

<!-- BEGIN GENERATED: dependency-graph. Run node tools/ci/dependency-graph.mjs -->

```mermaid
flowchart LR
  subgraph ws_root["root workspace"]
    canaveral_cli["canaveral-cli"]
    canaverald["canaverald"]
    canaveral_install["canaveral-install"]
    canaveral_domain_access["canaveral-domain-access"]
    canaveral_capability["canaveral-capability"]
    canaveral_domain_identity["canaveral-domain-identity"]
    canaveral_api["canaveral-api"]
    canaveral_contract_probe["canaveral-contract-probe"]
    canaveral_mesh["canaveral-mesh"]
    canaveral_domain_cluster["canaveral-domain-cluster"]
    canaveral_store["canaveral-store"]
    canaveral_container["canaveral-container"]
    canaveral_domain_container["canaveral-domain-container"]
    canaveral_mobile["canaveral-mobile"]
    canaveral_mobile_native["canaveral-mobile-native"]
    canaveral_vm["canaveral-vm"]
    canaveral_boot_bundle["canaveral-boot-bundle"]
    canaveral_agent["canaveral-agent"]
    canaveral_agent_protocol["canaveral-agent-protocol"]
    canaveral_apple_native["canaveral-apple-native"]
    canaveral_domain_compute["canaveral-domain-compute"]
    canaveral_domain_environment["canaveral-domain-environment"]
    canaveral_image_cache["canaveral-image-cache"]
    canaveral_supervisor["canaveral-supervisor"]
    canaveral_domain["canaveral-domain"]
    canaveral_domain_foundation["canaveral-domain-foundation"]
    canaveral_domain_network["canaveral-domain-network"]
    canaveral_network["canaveral-network"]
    canaveral_domain_storage["canaveral-domain-storage"]
    canaveral_volume["canaveral-volume"]
    canaveral_sdk["canaveral-sdk"]
    canaveral_api_gen["canaveral-api-gen"]
    canaveral_sdk_codegen["canaveral-sdk-codegen"]
  end
  subgraph ws_src_apps_console["src/apps/console"]
    canaveral_console["canaveral-console"]
  end
  canaveral_cli -.-> canaveral_domain
  canaveral_cli --> canaveral_sdk
  canaveral_console --> canaveral_sdk
  canaverald --> canaveral_install
  canaverald --> canaveral_domain_access
  canaverald --> canaveral_capability
  canaverald --> canaveral_api
  canaverald --> canaveral_mesh
  canaverald --> canaveral_store
  canaverald --> canaveral_container
  canaverald --> canaveral_mobile
  canaverald --> canaveral_vm
  canaverald --> canaveral_agent_protocol
  canaverald --> canaveral_supervisor
  canaverald --> canaveral_domain
  canaverald --> canaveral_network
  canaverald --> canaveral_volume
  canaveral_install --> canaveral_store
  canaveral_domain_access --> canaveral_capability
  canaveral_domain_access --> canaveral_domain_identity
  canaveral_domain_access --> canaveral_domain_cluster
  canaveral_domain_access --> canaveral_agent_protocol
  canaveral_domain_access --> canaveral_domain_environment
  canaveral_domain_access --> canaveral_domain_foundation
  canaveral_domain_identity --> canaveral_domain_foundation
  canaveral_contract_probe --> canaveral_api
  canaveral_contract_probe --> canaveral_api_gen
  canaveral_domain_cluster --> canaveral_domain_foundation
  canaveral_store --> canaveral_domain
  canaveral_container --> canaveral_domain
  canaveral_domain_container --> canaveral_domain_cluster
  canaveral_domain_container --> canaveral_domain_foundation
  canaveral_mobile_native -.-> canaveral_mobile
  canaveral_boot_bundle --> canaveral_agent_protocol
  canaveral_agent --> canaveral_capability
  canaveral_agent --> canaveral_agent_protocol
  canaveral_agent_protocol --> canaveral_capability
  canaveral_domain_compute --> canaveral_domain_cluster
  canaveral_domain_compute --> canaveral_domain_foundation
  canaveral_domain_environment --> canaveral_domain_cluster
  canaveral_domain_environment --> canaveral_domain_foundation
  canaveral_supervisor --> canaveral_domain_cluster
  canaveral_supervisor --> canaveral_vm
  canaveral_domain --> canaveral_domain_identity
  canaveral_domain --> canaveral_api
  canaveral_domain --> canaveral_domain_cluster
  canaveral_domain --> canaveral_domain_container
  canaveral_domain --> canaveral_domain_compute
  canaveral_domain --> canaveral_domain_environment
  canaveral_domain --> canaveral_domain_foundation
  canaveral_domain --> canaveral_domain_network
  canaveral_domain --> canaveral_domain_storage
  canaveral_domain_network --> canaveral_domain_foundation
  canaveral_network -.-> canaveral_mesh
  canaveral_domain_storage --> canaveral_domain_cluster
  canaveral_domain_storage --> canaveral_domain_foundation
  canaveral_sdk -.-> canaveral_domain
```

| Crate | Directory | Workspace | Depends on | Used by |
| --- | --- | --- | --- | --- |
| `canaveral-cli` | `src/apps/cli/` | root | `canaveral-domain (dev)`, `canaveral-sdk` |  |
| `canaveral-console` | `src/apps/console/` | `src/apps/console/` | `canaveral-sdk` |  |
| `canaverald` | `src/apps/daemon/` | root | `canaveral-install`, `canaveral-domain-access`, `canaveral-capability`, `canaveral-api`, `canaveral-mesh`, `canaveral-store`, `canaveral-container`, `canaveral-mobile`, `canaveral-vm`, `canaveral-agent-protocol`, `canaveral-supervisor`, `canaveral-domain`, `canaveral-network`, `canaveral-volume` |  |
| `canaveral-install` | `src/apps/daemon/install/` | root | `canaveral-store` | `canaverald` |
| `canaveral-domain-access` | `src/core/access/` | root | `canaveral-capability`, `canaveral-domain-identity`, `canaveral-domain-cluster`, `canaveral-agent-protocol`, `canaveral-domain-environment`, `canaveral-domain-foundation` | `canaverald` |
| `canaveral-capability` | `src/core/access/capabilities/` | root |  | `canaverald`, `canaveral-domain-access`, `canaveral-agent`, `canaveral-agent-protocol` |
| `canaveral-domain-identity` | `src/core/access/identity/` | root | `canaveral-domain-foundation` | `canaveral-domain-access`, `canaveral-domain` |
| `canaveral-api` | `src/core/api/` | root |  | `canaverald`, `canaveral-contract-probe`, `canaveral-domain` |
| `canaveral-contract-probe` | `src/core/api/tests/contract-probe/` | root | `canaveral-api`, `canaveral-api-gen` |  |
| `canaveral-mesh` | `src/core/cluster/mesh/` | root |  | `canaverald`, `canaveral-network (dev)` |
| `canaveral-domain-cluster` | `src/core/cluster/placement/` | root | `canaveral-domain-foundation` | `canaveral-domain-access`, `canaveral-domain-container`, `canaveral-domain-compute`, `canaveral-domain-environment`, `canaveral-supervisor`, `canaveral-domain`, `canaveral-domain-storage` |
| `canaveral-store` | `src/core/cluster/store/` | root | `canaveral-domain` | `canaverald`, `canaveral-install` |
| `canaveral-container` | `src/core/compute/backends/container/` | root | `canaveral-domain` | `canaverald` |
| `canaveral-domain-container` | `src/core/compute/backends/container/domain/` | root | `canaveral-domain-cluster`, `canaveral-domain-foundation` | `canaveral-domain` |
| `canaveral-mobile` | `src/core/compute/backends/mobile/` | root |  | `canaverald`, `canaveral-mobile-native (dev)` |
| `canaveral-mobile-native` | `src/core/compute/backends/mobile/native/` | root | `canaveral-mobile (dev)` |  |
| `canaveral-vm` | `src/core/compute/backends/vm/` | root |  | `canaverald`, `canaveral-supervisor` |
| `canaveral-boot-bundle` | `src/core/compute/backends/vm/boot/` | root | `canaveral-agent-protocol` |  |
| `canaveral-agent` | `src/core/compute/backends/vm/guest-agent/` | root | `canaveral-capability`, `canaveral-agent-protocol` |  |
| `canaveral-agent-protocol` | `src/core/compute/backends/vm/guest-agent/protocol/` | root | `canaveral-capability` | `canaverald`, `canaveral-domain-access`, `canaveral-boot-bundle`, `canaveral-agent` |
| `canaveral-apple-native` | `src/core/compute/backends/vm/providers/apple/ownership/` | root |  |  |
| `canaveral-domain-compute` | `src/core/compute/domain/` | root | `canaveral-domain-cluster`, `canaveral-domain-foundation` | `canaveral-domain` |
| `canaveral-domain-environment` | `src/core/compute/environments/` | root | `canaveral-domain-cluster`, `canaveral-domain-foundation` | `canaveral-domain-access`, `canaveral-domain` |
| `canaveral-image-cache` | `src/core/compute/images/` | root |  |  |
| `canaveral-supervisor` | `src/core/compute/supervisor/` | root | `canaveral-domain-cluster`, `canaveral-vm` | `canaverald` |
| `canaveral-domain` | `src/core/domain/` | root | `canaveral-domain-identity`, `canaveral-api`, `canaveral-domain-cluster`, `canaveral-domain-container`, `canaveral-domain-compute`, `canaveral-domain-environment`, `canaveral-domain-foundation`, `canaveral-domain-network`, `canaveral-domain-storage` | `canaveral-cli (dev)`, `canaverald`, `canaveral-store`, `canaveral-container`, `canaveral-sdk (dev)` |
| `canaveral-domain-foundation` | `src/core/foundation/` | root |  | `canaveral-domain-access`, `canaveral-domain-identity`, `canaveral-domain-cluster`, `canaveral-domain-container`, `canaveral-domain-compute`, `canaveral-domain-environment`, `canaveral-domain`, `canaveral-domain-network`, `canaveral-domain-storage` |
| `canaveral-domain-network` | `src/core/networking/domain/` | root | `canaveral-domain-foundation` | `canaveral-domain` |
| `canaveral-network` | `src/core/networking/workloads/` | root | `canaveral-mesh (dev)` | `canaverald` |
| `canaveral-domain-storage` | `src/core/storage/domain/` | root | `canaveral-domain-cluster`, `canaveral-domain-foundation` | `canaveral-domain` |
| `canaveral-volume` | `src/core/storage/volumes/` | root |  | `canaverald` |
| `canaveral-sdk` | `src/sdk/rust/` | root | `canaveral-domain (dev)` | `canaveral-cli`, `canaveral-console` |
| `canaveral-api-gen` | `tools/build/api-gen/` | root |  | `canaveral-contract-probe` |
| `canaveral-sdk-codegen` | `tools/build/sdk-codegen/` | root |  |  |

<!-- END GENERATED: dependency-graph -->
