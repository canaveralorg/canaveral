# Technical guide

The [architecture](architecture.md) defines what Canaveral is and its target
design. It wins where another document disagrees. The documents below link to project-wide guides and contracts beside the
product areas that implement them. Each one says what is implemented
and what has no native acceptance yet.

Release 0.9 is no longer in this repository's `main`. Its code and documents are
at tag [`v0.9.0`](https://github.com/seventwo-studio/canaveral/tree/v0.9.0), with
later fixes in the history up to commit `740d1e6d`.

## Core

| Document | Covers |
| --- | --- |
| [Foundation](../src/core/foundation/guide.md) | API, identity, tenancy and sign-in |
| [Daemon](../src/apps/daemon/README.md) and [service installer](../src/apps/daemon/install/README.md) | Running and configuring `canaverald`, and installing it as a system service |
| [Cluster](../src/core/cluster/README.md) and [store and replication](../src/core/cluster/store/README.md) | Cluster domain, placement and recovery, and the replicated store beneath it |
| [Host supervisor](../src/core/compute/supervisor/guide.md) and [its crate](../src/core/compute/supervisor/README.md) | Self-stop on the host |
| [Mesh](../src/core/cluster/mesh/guide.md) and [its crate](../src/core/cluster/mesh/README.md) | Mesh control and its Linux and macOS adapters |
| [Workload networks](../src/core/networking/workloads/guide.md), the [project network crate](../src/core/networking/workloads/README.md) and [ingress](../src/core/networking/ingress/README.md) | Project networks and published ports |
| [Permanent resources](../src/core/compute/README.md), [containers](../src/core/compute/backends/container/guide.md) and the [container runtime](../src/core/compute/backends/container/README.md) | Declared resources and container replicas |
| [Ephemeral queue and leases](../src/core/compute/environments/guide.md) | Requests, quotas and leases |
| [Capabilities](../src/core/access/capabilities/guide.md), [capability contracts](../src/core/access/capabilities/contracts.md), the [capability crate](../src/core/access/capabilities/README.md) and [MCP](../src/apps/cli/src/mcp/README.md) | Reaching into a target, where each operation is defined, and the MCP server |
| [Volumes](../src/core/storage/README.md) and [local volumes](../src/core/storage/volumes/README.md) | Volume storage and the host engine that keeps each copy |
| [Image cache](../src/core/compute/images/README.md) | Staging and verifying image revisions on a host |
| [API contract](api-contract.md), [API reference](api-reference.md), the [contract assembler](../tools/build/api-gen/README.md) and [extending the core](extending.md) | How the OpenAPI contract is built from its sources and checked, every operation with its SDK method, and one operation traced from its fragment to the CLI |
| [SDK](../src/sdk/rust/guide.md) and the [Rust SDK](../src/sdk/rust/README.md) | The one client of the API: errors, retries, watches, streams and every operation |
| [Core testing](testing.md), the [Linux lab](lab.md) and the [cluster rehearsal](../tools/lab/cluster.md) | Checks, coverage and rehearsals |
| [Evidence matrix](evidence.md) | What is proven on which platform, and the rehearsal records |
| [Release 0.9 disposition ledger](disposition.md) | Where every part of release 0.9 went |
| [Core ownership](ownership.md) and [API ownership](api-ownership.md) | Which owner may change each record, module, crate, operation and coverage family |
| Domain owner crates: [Access](../src/core/access/README.md), [Environment](../src/core/compute/environments/README.md), [Cluster](../src/core/cluster/placement/README.md), [Network](../src/core/networking/domain/README.md), [Storage](../src/core/storage/domain/README.md), [Identity](../src/core/access/identity/README.md) and [Foundation](../src/core/foundation/README.md) | What each owner crate holds and links, in the owner order |
| [Crate dependency graph](dependency-graph.md) | The crates and the dependencies between them, generated from Cargo metadata |

## Clients

| Document | Covers |
| --- | --- |
| [Canaveral Console](../src/apps/console/guide.md) and [its crate](../src/apps/console/README.md) | The native desktop application: rules, checks and plan |
| [CLI](../src/apps/cli/README.md) | The `canaveral` command and its MCP server |

## Virtual machines and guests

| Document | Covers |
| --- | --- |
| [VM driver](../src/core/compute/backends/vm/README.md) | Driver contract and helper protocol |
| [Linux sandboxes](../src/core/compute/backends/vm/providers/kvm/README.md) | Firecracker |
| [Windows guests](../src/core/compute/backends/vm/providers/kvm/windows-guests.md) | Windows under QEMU |
| [Apple VM driver](../src/core/compute/backends/vm/providers/apple/README.md), its [ownership helper](../src/core/compute/backends/vm/providers/apple/ownership/README.md) and [macOS install and slots](../src/core/compute/backends/vm/providers/apple/macos-guests.md) | Virtualization framework guests |
| [Mobile drivers](../src/core/compute/backends/mobile/guide.md), their [lease logic](../src/core/compute/backends/mobile/README.md) and [native helper](../src/core/compute/backends/mobile/native/README.md) | Android emulator and iOS simulator leases |
| [Swift package](../src/core/compute/backends/vm/providers/apple/helper/README.md) | Its helpers: [macOS guest helpers](../src/core/compute/backends/vm/providers/apple/guest-helpers.md) and [macOS desktop image](../src/core/compute/backends/vm/providers/apple/desktop-image.md) |
| [Guest agent](../src/core/compute/backends/vm/guest-agent/guide.md), [Linux boot bundle](../src/core/compute/backends/vm/boot/guide.md) and the [boot bundle crate](../src/core/compute/backends/vm/boot/README.md) | How the agent starts, boots a Linux guest and is reached, and the bundle it boots from |
| [Guest agent crate](../src/core/compute/backends/vm/guest-agent/README.md) and [agent protocol](../src/core/compute/backends/vm/guest-agent/protocol/README.md) | The Linux and macOS guest adapter and the framed protocol between node and guest |
| [Canaveral OS](../src/os/README.md) | The node image |
| [Linux images](images.md), with the [desktop image](../tools/build/desktop-image/README.md), [browser image](../tools/build/browser-image/README.md) and [Linux guest builder](../tools/build/linux-guest-builder/README.md) | Building the Linux guest images |

## Working on the repository

[CONTRIBUTING](../.github/CONTRIBUTING.md) has the checks and the pull request rules.
[Releasing](releasing.md) covers release contents, versions, notes and the
compatibility gate. The lease model is in
[`src/core/cluster/models/lease`](../src/core/cluster/models/lease/README.md).
