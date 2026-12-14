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
| [Foundation](core/foundation.md) | API, identity, tenancy and sign-in |
| [Cluster](core/cluster.md) | Cluster domain, placement and recovery |
| [Host supervisor](core/host-supervisor.md) | Self-stop on the host |
| [Mesh](core/mesh.md) | Mesh control and its Linux and macOS adapters |
| [Workload networks](core/workload-networks.md) and [ingress](core/ingress.md) | Project networks and published ports |
| [Permanent resources](core/permanent.md) and [containers](core/containers.md) | Declared resources and container replicas |
| [Ephemeral queue and leases](core/ephemeral.md) | Requests, quotas and leases |
| [Capabilities](core/capabilities.md) and [MCP](core/mcp.md) | Reaching into a target, and the MCP server |
| [Volumes](core/storage.md) | Volume storage |
| [SDK](core/sdk.md) | The one client of the API: errors, retries, watches, streams and every operation |
| [Core testing](core/testing.md) and the [Linux lab](core/lab.md) | Checks, coverage and rehearsals |

## Clients

| Document | Covers |
| --- | --- |
| [Canaveral Console](core/console.md) | The native desktop application: rules, checks and plan |

## Virtual machines and guests

| Document | Covers |
| --- | --- |
| [VM driver](../crates/canaveral-vm/README.md) | Driver contract and helper protocol |
| [Linux sandboxes](core/sandbox.md) | Firecracker |
| [Windows guests](core/windows-guests.md) | Windows under QEMU |
| [Apple VM driver](core/apple-vms.md) and [macOS install and slots](core/macos-guests.md) | Virtualization framework guests |
| [Swift package](../VirtualMachines/README.md) | Its helpers: [direct Linux boot](../VirtualMachines/Documentation/DirectBoot.md), [macOS guest helpers](../VirtualMachines/Documentation/MacGuestHelper.md) and [macOS desktop image](../VirtualMachines/Documentation/MacGuestImage.md) |
| [Guest agent](core/guest-agent.md) and [Linux boot bundle](linux-boot-bundle.md) | How the agent starts, boots a Linux guest and is reached, and the bundle it boots from |
| [Canaveral OS](canaveral-os.md) | The node image |
| [Desktop image](../tools/desktop-image/README.md), [browser image](../tools/browser-image/README.md) and [Linux guest builder](../tools/linux-guest-builder/README.md) | Building the Linux guest images |

## Working on the repository

[CONTRIBUTING](../CONTRIBUTING.md) has the checks and the pull request rules.
[Landing the draft stack](landing-the-draft-stack.md) records how the core's draft
pull requests were merged. The lease model is in
[`models/lease`](../models/lease/README.md).
