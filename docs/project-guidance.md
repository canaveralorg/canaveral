# Technical guide

The [architecture](architecture.md) defines what Canaveral is and its target
design. It wins where another document disagrees. The documents below are the
contracts of the Rust core under construction. Each one says what is implemented
and what has no native acceptance yet.

Release 0.9 is no longer in this repository's `main`. Its code and documents are
at tag [`v0.9.0`](https://github.com/seventwo-studio/canaveral/tree/v0.9.0), with
later fixes in the history up to commit `740d1e6d`.

## Core

| Document | Covers |
| --- | --- |
| [Foundation](foundation.md) | API, identity, tenancy and sign-in |
| [Daemon](../crates/canaverald/README.md) and [service installer](../crates/canaveral-install/README.md) | Running and configuring `canaverald`, and installing it as a system service |
| [Cluster](cluster.md) and [store and replication](../crates/canaveral-store/README.md) | Cluster domain, placement and recovery, and the replicated store beneath it |
| [Host supervisor](host-supervisor.md) and [its crate](../crates/canaveral-supervisor/README.md) | Self-stop on the host |
| [Mesh](mesh.md) and [its crate](../crates/canaveral-mesh/README.md) | Mesh control and its Linux and macOS adapters |
| [Workload networks](workload-networks.md), the [project network crate](../crates/canaveral-network/README.md) and [ingress](ingress.md) | Project networks and published ports |
| [Permanent resources](permanent.md), [containers](containers.md) and the [container runtime](../crates/canaveral-container/README.md) | Declared resources and container replicas |
| [Ephemeral queue and leases](ephemeral.md) | Requests, quotas and leases |
| [Capabilities](capabilities.md), [capability contracts](capability-contracts.md), the [capability crate](../crates/canaveral-capability/README.md) and [MCP](mcp.md) | Reaching into a target, where each operation is defined, and the MCP server |
| [Volumes](storage.md) and [local volumes](../crates/canaveral-volume/README.md) | Volume storage and the host engine that keeps each copy |
| [Image cache](../crates/canaveral-image-cache/README.md) | Staging and verifying image revisions on a host |
| [API contract](api-contract.md), [API reference](api-reference.md), the [contract assembler](../crates/canaveral-api-gen/README.md) and [extending the core](extending.md) | How the OpenAPI contract is built from its sources and checked, every operation with its SDK method, and one operation traced from its fragment to the CLI |
| [SDK](sdk.md) and the [Rust SDK](../sdk/rust/README.md) | The one client of the API: errors, retries, watches, streams and every operation |
| [Core testing](testing.md), the [Linux lab](lab.md) and the [cluster rehearsal](../script/lab/cluster.md) | Checks, coverage and rehearsals |
| [Evidence matrix](evidence.md) | What is proven on which platform, and the rehearsal records |
| [Release 0.9 disposition ledger](disposition.md) | Where every part of release 0.9 went |
| [Core ownership](ownership.md) and [API ownership](api-ownership.md) | Which owner may change each record, module, crate, operation and coverage family |
| Domain owner crates: [Access](../crates/canaveral-domain-access/README.md), [Environment](../crates/canaveral-domain-environment/README.md), [Cluster](../crates/canaveral-domain-cluster/README.md), [Network](../crates/canaveral-domain-network/README.md), [Storage](../crates/canaveral-domain-storage/README.md), [Identity](../crates/canaveral-domain-identity/README.md) and [Foundation](../crates/canaveral-domain-foundation/README.md) | What each owner crate holds and links, in the owner order |
| [Crate dependency graph](dependency-graph.md) | The crates and the dependencies between them, generated from Cargo metadata |

## Clients

| Document | Covers |
| --- | --- |
| [Canaveral Console](console.md) and [its crate](../apps/console/README.md) | The native desktop application: rules, checks and plan |
| [CLI](../apps/cli/README.md) | The `canaveral` command and its MCP server |

## Virtual machines and guests

| Document | Covers |
| --- | --- |
| [VM driver](../crates/canaveral-vm/README.md) | Driver contract and helper protocol |
| [Linux sandboxes](sandbox.md) | Firecracker |
| [Windows guests](windows-guests.md) | Windows under QEMU |
| [Apple VM driver](apple-vms.md), its [ownership helper](../crates/canaveral-apple-native/README.md) and [macOS install and slots](macos-guests.md) | Virtualization framework guests |
| [Mobile drivers](mobile-drivers.md), their [lease logic](../crates/canaveral-mobile/README.md) and [native helper](../crates/canaveral-mobile-native/README.md) | Android emulator and iOS simulator leases |
| [Swift package](../crates/canaveral-vm/apple-helper/README.md) | Its helpers: [macOS guest helpers](macos-guest-helper.md) and [macOS desktop image](macos-desktop-image.md) |
| [Guest agent](guest-agent.md), [Linux boot bundle](linux-boot-bundle.md) and the [boot bundle crate](../crates/canaveral-boot-bundle/README.md) | How the agent starts, boots a Linux guest and is reached, and the bundle it boots from |
| [Guest agent crate](../crates/canaveral-agent/README.md) and [agent protocol](../crates/canaveral-agent-protocol/README.md) | The Linux and macOS guest adapter and the framed protocol between node and guest |
| [Canaveral OS](canaveral-os.md) | The node image |
| [Linux images](images.md), with the [desktop image](../tools/desktop-image/README.md), [browser image](../tools/browser-image/README.md) and [Linux guest builder](../tools/linux-guest-builder/README.md) | Building the Linux guest images |

## Working on the repository

[CONTRIBUTING](../CONTRIBUTING.md) has the checks and the pull request rules.
[Releasing](releasing.md) covers release contents, versions, notes and the
compatibility gate. The lease model is in
[`models/lease`](../models/lease/README.md).
