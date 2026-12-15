# Release 0.9 disposition ledger

This ledger says where every part of release 0.9 went. It is read from tag
[`v0.9.0`](https://github.com/seventwo-studio/canaveral/tree/v0.9.0) (commit
`567ee38b`), not from `main`. The [architecture](architecture.md#existing-code)
decides what is kept; D67 removed the rest from `main` on 14 December 2026.
Fixes made to the deleted code after the tag are in the history of `main` up
to commit `740d1e6d`.

Each row names one path of the tag, its disposition, where it went or which
decision replaced it, and the Linear issue that carried the change where one
exists. Commits are short SHAs on `main`.

| Disposition | Meaning |
| --- | --- |
| kept and ported | The path, or its logic, is on `main` in a changed form at the destination given. |
| kept unchanged | The path is on `main` with the same content, at the destination given. |
| retired under D67 | Deleted from `main`. Only the reference copy at the tag remains. A note names a second decision, such as D33, where one also applies. |
| replaced by Dnn | Deleted from `main`. New code built under decision Dnn takes over the responsibility, at the destination given, or it is not built yet. |

## Checking the ledger

Every path of the tag, cut to its first two components, has one row in the
sections before [added after the tag](#added-after-the-tag). Deeper rows
(workflows, Swift targets, modules) add detail and fall under one of those
paths. Run from the repository root:

```bash
export LC_ALL=C
two() { awk -F/ '{print $1"/"$2}' | sed 's:/$::' | sort -u; }
tag() { git ls-tree -r --name-only v0.9.0 | two; }
rows() { sed '/^## Added after the tag/,$d' docs/disposition.md | grep -oE '^\| `[^`]+`' | sed 's/^| `//; s/`$//'; }
comm -23 <(tag) <(rows | sort -u) # tag paths without a row of their own: prints nothing
comm -13 <(tag) <(rows | two)     # rows that fall under no tag path: prints nothing
```

## Repository root

| Path | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `.dockerignore` | retired under D67 | Deleted with the 0.9 container image in `703904fc` | CVRL-121 |
| `.gitattributes` | retired under D67 | It only marked `canaveral/web` as generated. Deleted in `a8e5c81c` after that tree had gone. The `.gitattributes` on `main` is new and marks the generated API contract | CVRL-130 |
| `.github/workflows` | kept and ported | `.github/workflows/`, rebuilt for the new core. See [workflows](#workflows) | CVRL-122 |
| `.gitignore` | kept and ported | `.gitignore`, rewritten for the new tree | CVRL-121 |
| `AGENTS.md` | kept and ported | `AGENTS.md`, rewritten for the new core | CVRL-121 |
| `Cargo.lock` | kept and ported | `Cargo.lock`, now the new core's workspace | |
| `Cargo.toml` | kept and ported | `Cargo.toml`, now the new core's workspace | |
| `Dockerfile` | retired under D67 | The 0.9 container image. Deleted in `703904fc` | CVRL-121 |
| `LICENSE` | kept unchanged | `LICENSE` | |
| `README.md` | kept and ported | `README.md`, rewritten for the new core in `703904fc` | CVRL-121 |
| `THIRD_PARTY_NOTICES.md` | kept and ported | `THIRD_PARTY_NOTICES.md`, updated as dependencies changed | |
| `compose.yaml` | retired under D67 | Deleted in `703904fc` | CVRL-121 |
| `package-lock.json` | kept and ported | `package-lock.json`. The root package is private repository tooling with no dependencies since `703904fc` | CVRL-121 |
| `package.json` | kept and ported | `package.json`, as above. Every `bin` entry and export was removed | CVRL-121 |
| `rust-toolchain.toml` | kept unchanged | `rust-toolchain.toml` | |

### Workflows

All twelve workflow files of the tag. Ten were deleted in `25976587` (#266)
when validation was suspended (D68); validation for the new core was rebuilt
in `.github/workflows/core.yaml` and its callers.

| Path | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `.github/workflows/browser-image.yaml` | retired under D67 | The builder stays in `tools/browser-image`. No workflow builds the image now | CVRL-122 |
| `.github/workflows/cluster-acceptance.yaml` | retired under D67 | Kubernetes acceptance of the 0.9 daemon. Kubernetes nodes are not a goal (D8) | CVRL-122 |
| `.github/workflows/coordination-shard.yaml` | replaced by D68 | Sharded tests of `coordination/`. The core jobs are in `.github/workflows/core.yaml` | CVRL-122 |
| `.github/workflows/daemon-acceptance.yaml` | replaced by D68 | 0.9 service acceptance. The `installer` jobs of `.github/workflows/core.yaml` test the new installer | CVRL-122 |
| `.github/workflows/desktop-image.yaml` | retired under D67 | The builder stays in `tools/desktop-image`. No workflow builds the image now | CVRL-122 |
| `.github/workflows/enterprise-pr-message.yml` | kept unchanged | `.github/workflows/enterprise-pr-message.yml` | |
| `.github/workflows/host-acceptance.yaml` | retired under D67 | Host runtime acceptance of the 0.9 runtimes | CVRL-122 |
| `.github/workflows/model-acceptance.yaml` | replaced by D20 | Native model acceptance of the 0.9 job paths. Managed model endpoints are phase 5 and not built | CVRL-122 |
| `.github/workflows/qualification.yaml` | retired under D67 | Runtime qualification records, set aside by D33 | CVRL-122 |
| `.github/workflows/release.yaml` | replaced by D69 | Publishing of 0.9 releases. `script/release/` packages and verifies the new core; no release workflow exists yet | CVRL-123 |
| `.github/workflows/validate.yaml` | kept and ported | `.github/workflows/validate.yaml`, now calling `core.yaml` for the new core only | CVRL-122 |
| `.github/workflows/vm-acceptance.yaml` | replaced by D27 | libvirt lease acceptance. The QEMU driver jobs (`vm-driver`, `vm-linux`) of `.github/workflows/core.yaml` replace it | CVRL-122 |

## VirtualMachines

The Swift package is kept (architecture: port). Its new helper targets
(`CanaveralVMHelper` and its libraries) were added after the tag and are not
0.9 parts. Which targets are bound to the `Driver` contract is in the
[Apple VM driver](../src/core/compute/backends/vm/providers/apple/README.md#parts). On 15 December 2026 the package moved to
`crates/canaveral-vm/apple-helper/`, beside the driver it serves, and its two
documents moved to `docs/`.

| Path | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `VirtualMachines/.gitignore` | kept and ported | The root `.gitignore`, which covers its rules. Deleted in the clean-up before the modular core | CVRL-113 |
| `VirtualMachines/Apps` | kept unchanged | `crates/canaveral-vm/apple-helper/Apps/`. See [targets](#swift-targets) | CVRL-113 |
| `VirtualMachines/Documentation` | kept and ported | [`docs/macos-guest-helper.md`](../src/core/compute/backends/vm/providers/apple/guest-helpers.md) and [`docs/macos-desktop-image.md`](../src/core/compute/backends/vm/providers/apple/desktop-image.md), moved out of the package on 15 December 2026. They are `MacGuestHelper.md` and `MacGuestImage.md`, which came from the deleted 0.9 macOS guest documents in `703904fc`. `DirectBoot.md`, which documented only the 0.9 runner, was deleted with it on 15 December 2026 | CVRL-121 |
| `VirtualMachines/GuestHelpers` | retired under D67 | The 0.9 Node desktop bridge. It tested no Canaveral code and was deleted, with the `linux-capabilities` job that ran its tests, in the clean-up before the modular core | CVRL-132 |
| `VirtualMachines/LinuxAgent` | replaced by D15 | The `seven-agent` service. Deleted in `406a609a`; the one guest agent is `crates/canaveral-agent` | CVRL-132 |
| `VirtualMachines/Package.swift` | kept and ported | `crates/canaveral-vm/apple-helper/Package.swift`, with the helper targets added | CVRL-113 |
| `VirtualMachines/README.md` | kept and ported | `crates/canaveral-vm/apple-helper/README.md` | CVRL-113 |
| `VirtualMachines/Sources` | kept and ported | `crates/canaveral-vm/apple-helper/Sources/`. `LinuxAgentVM.swift` left `CanaveralMachines` with the `seven-agent` service | CVRL-113 |
| `VirtualMachines/Tests` | kept and ported | `crates/canaveral-vm/apple-helper/Tests/`. The guest fixtures moved in from `fixtures/` in `a1514c6f` | CVRL-113 |
| `VirtualMachines/Virtualization.entitlements` | kept unchanged | `crates/canaveral-vm/apple-helper/Virtualization.entitlements` | CVRL-113 |
| `VirtualMachines/script` | retired under D67 | `build_and_run.sh` packaged the 0.9 manager apps. Deleted on 15 December 2026 by owner decision: the package keeps only the VM helper, `CanaveralVMCore` and the macOS guest helpers | CVRL-113 |

### Swift targets

The targets of `Package.swift` at the tag. The 0.9 products among them were deleted on 15 December 2026.

| Path | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `VirtualMachines/Sources/CanaveralGuestPTYSupport` | kept unchanged | `crates/canaveral-vm/apple-helper/Sources/CanaveralGuestPTYSupport`. Pseudo-terminal support for the macOS guest helpers | CVRL-113 |
| `VirtualMachines/Sources/CanaveralVMCore` | kept and ported | `crates/canaveral-vm/apple-helper/Sources/CanaveralVMCore`. Used by the macOS guest helpers. The lease guard and storage location of the 0.9 runner were removed with it | CVRL-113 |
| `VirtualMachines/Sources/CanaveralMachines` | retired under D67 | Library of the 0.9 runner, not bound to the `Driver` contract. Deleted on 15 December 2026 by owner decision: the package keeps only the VM helper, `CanaveralVMCore` and the macOS guest helpers | CVRL-113 |
| `VirtualMachines/Sources/CanaveralGuestDesktop` | kept unchanged | `crates/canaveral-vm/apple-helper/Sources/CanaveralGuestDesktop`. Used by the macOS guest helpers | CVRL-113 |
| `VirtualMachines/Apps/Manager` | retired under D67 | Target `CanaveralMachinesApp`. Deleted on 15 December 2026 by owner decision: the package keeps only the VM helper, `CanaveralVMCore` and the macOS guest helpers | CVRL-113 |
| `VirtualMachines/Apps/MachineHost` | retired under D67 | Target `CanaveralMachineHost`. Deleted on 15 December 2026 by owner decision: the package keeps only the VM helper, `CanaveralVMCore` and the macOS guest helpers | CVRL-113 |
| `VirtualMachines/Apps/AssignedGuest` | kept unchanged | `crates/canaveral-vm/apple-helper/Apps/AssignedGuest`, target `CanaveralAssignedGuest`. Not bound to the `Driver` contract | CVRL-113 |
| `VirtualMachines/Apps/GuestHelper` | kept unchanged | `crates/canaveral-vm/apple-helper/Apps/GuestHelper`, target `CanaveralGuest`. Not bound to the `Driver` contract | CVRL-113 |
| `VirtualMachines/Apps/VMRunner` | retired under D67 | Target `CanaveralVMRunner`. The 0.9 runner, whose trials are the only Apple hardware evidence ([Apple VM driver](../src/core/compute/backends/vm/providers/apple/README.md#evidence)). Deleted on 15 December 2026 by owner decision: the package keeps only the VM helper, `CanaveralVMCore` and the macOS guest helpers | CVRL-113 |
| `VirtualMachines/Tests/VMConfigurationCheck` | retired under D67 | Target `CanaveralVMCheck`. Deleted on 15 December 2026 by owner decision: the package keeps only the VM helper, `CanaveralVMCore` and the macOS guest helpers | CVRL-113 |
| `VirtualMachines/Tests/CanaveralMachineTests` | kept and ported | `crates/canaveral-vm/apple-helper/Tests/CanaveralVMCoreTests`, with the guest fixtures from `fixtures/`. The suites of the deleted 0.9 products were deleted with them on 15 December 2026 | CVRL-113 |

## canaveral

| Path | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `canaveral/native` | retired under D67 | The Android transfer helper. Deleted in `19d47a39` | CVRL-120 |
| `canaveral/schemas` | retired under D67 | The 0.9 consumer API and session schemas. The new contract is `api/openapi.yaml`, with no 0.x compatibility (D19). Deleted in `19d47a39` | CVRL-120 |
| `canaveral/web` | replaced by D73 | The built dashboard copy. Deleted in `19d47a39`; the Console in `apps/console` replaces the dashboard | CVRL-120 |

## coordination

The TypeScript controller, host, CLI and SDK. Deleted in `703904fc`; the Rust
core replaces it (D19). Read it at the tag for behaviour and edge cases.

| Path | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `coordination/native-acceptance` | retired under D67 | The 0.9 native trial records. Cited from the tag by the [Apple VM driver](../src/core/compute/backends/vm/providers/apple/README.md#evidence) and the [mobile drivers](../src/core/compute/backends/mobile/guide.md#what-is-proven) | CVRL-121 |
| `coordination/package-lock.json` | retired under D67 | Deleted in `703904fc` | CVRL-121 |
| `coordination/package.json` | retired under D67 | Deleted in `703904fc` | CVRL-121 |
| `coordination/src` | replaced by D19 | The Rust core: `crates/canaverald`, `crates/canaveral-domain`, `crates/canaveral-store` and the crates beside them. See [modules](#coordination-modules) | CVRL-121 |
| `coordination/test` | retired under D67 | The mobile lease tests were carried into `crates/canaveral-mobile` and `crates/canaveral-mobile-native` ([which ones](../src/core/compute/backends/mobile/guide.md#the-09-tests)) | CVRL-121, CVRL-133 |
| `coordination/tsconfig.json` | retired under D67 | Deleted in `703904fc` | CVRL-121 |

### Coordination modules

Each module directory under `coordination/src` at the tag.

| Path | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `coordination/src/cold-storage` | replaced by D5 | Parking machines in object storage. The architecture subsumes it into volume moves and backups (phase 4, not built) | CVRL-121 |
| `coordination/src/control` | replaced by D19 | The controller: accounts, leases, machines, templates, sessions, transfers, images, inference, warm pools, baselines, cold storage, live views, tunnels and updates. Leases, placement and identity are in `crates/canaveral-domain` and `crates/canaverald`. Warm pools, baselines, live views and tunnels were set aside by D33 | CVRL-121 |
| `coordination/src/guest` | replaced by D15 | The Node guest worker: files, shells, terminals, display and Linux services inside a guest. The one guest agent is `crates/canaveral-agent` ([what was ported](../src/core/compute/backends/vm/guest-agent/guide.md#release-09-agent)) | CVRL-115 |
| `coordination/src/guest/windows` | retired under D67 | The Windows guest worker. It had no recorded run on real hardware and informs the agent's Windows build | CVRL-121 |
| `coordination/src/host-runtimes` | retired under D67 | Runtime inventory and qualified pins of the 0.9 host, set aside with qualification by D33 | CVRL-121 |
| `coordination/src/providers` | kept and ported | Partly ported. See [providers](#providers) | CVRL-114 |
| `coordination/src/updates` | replaced by D22 | Signed host and guest updates of 0.9. Local upgrade and rollback are in `crates/canaveral-install`; cluster self-update follows in a later release (D69) | CVRL-121 |

### Providers

The 25 files of `coordination/src/providers` at the tag.

| Path | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `coordination/src/providers/android.ts`, `ios.ts`, `mobile.ts`, `mobile-native.ts`, `mobile-runtimes.ts`, `lease-supervision.ts` | kept and ported | The Android and iOS lease logic, in `crates/canaveral-mobile` beside the supervisor in `crates/canaveral-mobile-native` ([changes](../src/core/compute/backends/mobile/guide.md#changed-from-09)) | CVRL-114, CVRL-133 |
| `coordination/src/providers/android-baselines.ts` | retired under D67 | Device baselines. Subsumed by snapshots in the architecture | CVRL-121 |
| `coordination/src/providers/android-tunnels.ts`, `android-video.ts`, `ios-video.ts`, `simulator-display.ts` | retired under D67 | Recording, live view and tunnels, set aside by D33 | CVRL-121 |
| `coordination/src/providers/ios-apps.ts`, `ios-artifact.ts` | retired under D67 | App operations return as contract operations when the mobile drivers are bound (D70) | CVRL-121 |
| `coordination/src/providers/apple.ts`, `apple-binding.ts`, `apple-cold.ts`, `apple-nat.ts` | replaced by D27 | The Apple VM driver, `crates/canaveral-vm/src/apple.rs`, with the Swift helper | CVRL-113 |
| `coordination/src/providers/apple-native.rs` | kept and ported | `crates/canaveral-apple-native/src/native.rs` (`a1514c6f`) | CVRL-113 |
| `coordination/src/providers/guest-tls.ts` | retired under D67 | Launch TLS identities for macOS guests. The Swift side has no test until the new driver issues launch identities ([why](../src/core/compute/backends/vm/providers/apple/README.md#evidence)) | CVRL-121 |
| `coordination/src/providers/hyperv.ts` | retired under D67 | Windows machines are not hosts (D8) | CVRL-121 |
| `coordination/src/providers/libvirt.ts`, `libvirt-native.ts`, `libvirt-ownership.ts`, `libvirt-process.ts` | replaced by D27 | QEMU driven directly by the daemon, in `crates/canaveral-vm` | CVRL-121 |
| `coordination/src/providers/index.ts` | retired under D67 | Provider registry of the 0.9 host | CVRL-121 |

### Top-level modules

The 73 files directly under `coordination/src`, by responsibility.

| Path | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `coordination/src/canaverald.ts`, `main.ts`, `http.ts`, `local.ts`, `sse.ts`, `strict-json.ts`, `errors.ts`, `contracts.ts`, `sqlite.ts`, `tls-reload.ts`, `resource-domains.ts`, `physical-domains.ts` | replaced by D24 | The daemon, its HTTP surface and its storage. The Rust daemon `crates/canaverald` with openraft and SQLite in `crates/canaveral-store` | CVRL-121 |
| `coordination/src/accounts.ts`, `authorization.ts`, `identity-client.ts`, `identity-protocol.ts`, `identity-worker.ts`, `consumers.ts`, `consumer-client.ts` | replaced by D11 | Accounts, keys and authorization. Organisations, projects and keys in `crates/canaveral-domain` and `crates/canaverald` ([foundation](../src/core/foundation/guide.md)) | CVRL-121 |
| `coordination/src/cli.ts`, `account-cli.ts`, `agent-cli.ts`, `observability-cli.ts`, `tunnel-cli.ts` | replaced by D50 | The `canaveral` CLI in `apps/cli`. The observability and tunnel commands went with D33 | CVRL-121 |
| `coordination/src/mcp.ts`, `agent-instructions.ts` | replaced by D50 | The MCP server in `apps/cli/src/mcp` ([MCP](../src/apps/cli/src/mcp/README.md)) | CVRL-121 |
| `coordination/src/sdk.ts`, `sdk-files.ts`, `accessibility-sdk.ts`, `browser-sdk.ts`, `terminal-sdk.ts`, `linux-transfer-sdk.ts`, `video-sdk.ts`, `visual-sdk.ts`, `tunnel-sdk.ts` | replaced by D72 | The Rust SDK in `sdk/rust` ([SDK](../src/sdk/rust/guide.md)) | CVRL-131 |
| `coordination/src/requests.ts`, `capacity.ts`, `placement.ts`, `pressure.ts`, `linux-leases.ts`, `linux-operations.ts` | replaced by D13 | Requests, budgets and placement. The ephemeral queue and scheduler in `crates/canaveral-domain` ([ephemeral queue](../src/core/compute/environments/guide.md)) | CVRL-121 |
| `coordination/src/host.ts`, `host-bootstrap.ts`, `host-deployment.ts`, `enrollment.ts`, `runtime-process.ts`, `native-clock.ts` | replaced by D9 | The host role in `crates/canaverald`, node enrolment, and self-stop in `crates/canaveral-supervisor`. Runner enrolment is retired | CVRL-121 |
| `coordination/src/agent-session.ts`, `agent-device.ts`, `linux-transfers.ts` | replaced by D15 | Capability contracts in `api/openapi.yaml` and `crates/canaveral-capability`, served by `crates/canaverald` ([capability contracts](../src/core/access/capabilities/contracts.md#what-changed-from-release-09)) | CVRL-116 |
| `coordination/src/browser-playwright.ts`, `browser-runtime.ts` | retired under D67 | Browser sessions are an ephemeral kind (D4) with no driver yet. `tools/browser-image` installs the browsers | CVRL-121 |
| `coordination/src/app-artifact-client.ts`, `app-artifact-contract.ts`, `app-artifact-source.ts` | retired under D67 | `apps.install` takes a workspace path instead of an artifact | CVRL-121 |
| `coordination/src/model-job.ts`, `model-jobs.ts`, `model-requests.ts`, `model-settlement.ts`, `inference-runtime.ts` | replaced by D20 | Managed model endpoints, phase 5, not built | CVRL-121 |
| `coordination/src/events.ts`, `usage.ts`, `alerts.ts`, `observability.ts` | retired under D67 | Events, usage and alerts, set aside by D33 | CVRL-121 |
| `coordination/src/live-capture.ts`, `capture-journals.ts`, `mobile-live.ts`, `mobile-video.ts`, `tunnel-relay.ts` | retired under D67 | Recording, live view and tunnels, set aside by D33 | CVRL-121 |
| `coordination/src/private-preview.ts`, `dashboard-previews.ts`, `linux-preview.ts` | replaced by D16 | Private previews become routes ([ingress](../src/core/networking/ingress/README.md)) | CVRL-121 |
| `coordination/src/dashboard.ts` | replaced by D73 | The Node gateway of the dashboard. The Console in `apps/console` talks to the API through the SDK | CVRL-121 |

## crates

The eleven crates of the tag. The `canaveral-*` crates and `canaverald` were
added after it.

| Path | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `crates/apple-native` | kept and ported | `crates/canaveral-apple-native` (package `canaveral-apple-native`, binary `apple-native-helper`), standalone since `a1514c6f`. Not bound to the `Driver` contract | CVRL-113 |
| `crates/apple-satellite` | replaced by D9 | The runner's job merges into the host role of `crates/canaverald`. Deleted in `19d47a39` | CVRL-120 |
| `crates/boot-bundle` | kept and ported | `crates/canaveral-boot-bundle` (packages `canaveral-boot-bundle` and `canaveral-bootstrap`). Boot manifest and launch format version 3 in `406a609a` | CVRL-132 |
| `crates/execution-core` | replaced by D9 | As `crates/apple-satellite`. Deleted in `19d47a39` | CVRL-120 |
| `crates/guest-agent` | kept and ported | Its vsock channel, Linux boot and workspace disk checks moved into `crates/canaveral-agent`; the crate was deleted in `406a609a` ([what was ported and dropped](../src/core/compute/backends/vm/guest-agent/guide.md#release-09-agent)) | CVRL-115, CVRL-132 |
| `crates/guest-protocol` | kept and ported | `crates/canaveral-agent-protocol`; the crate and its wire document were deleted in `406a609a` | CVRL-115, CVRL-132 |
| `crates/host-installer` | replaced by D22 | The install command in `crates/canaveral-install`. Its container runtime pins moved to `crates/canaveral-container/runtime-pins.json` (`4b13042c`). Deleted in `703904fc` | CVRL-119, CVRL-121 |
| `crates/libvirt-native` | replaced by D27 | QEMU driven directly, in `crates/canaveral-vm`. Deleted in `19d47a39` | CVRL-120 |
| `crates/mobile-native` | kept and ported | `crates/canaveral-mobile-native` (package `canaveral-mobile-native`), with `crates/canaveral-mobile` beside it | CVRL-114, CVRL-133 |
| `crates/model-execution` | replaced by D20 | Managed model endpoints, not built. Its `socket_owner` sources moved into `crates/mobile-native` (now `crates/canaveral-mobile-native`) in `fdff4163`; the rest was deleted in `19d47a39` | CVRL-120, CVRL-133 |
| `crates/runner-client` | replaced by D9 | As `crates/apple-satellite`. Deleted in `19d47a39` | CVRL-120 |

## dashboard

The web dashboard. Kept at first as a client of the new API, then deleted in
`a8e5c81c` (#277) by D73. Canaveral Console in `apps/console` replaces it; the
last commit with the dashboard is `703904fc`.

| Path | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `dashboard/components.json` | replaced by D73 | `apps/console` | CVRL-130 |
| `dashboard/e2e` | replaced by D73 | `apps/console` | CVRL-130 |
| `dashboard/index.html` | replaced by D73 | `apps/console` | CVRL-130 |
| `dashboard/jsconfig.json` | replaced by D73 | `apps/console` | CVRL-130 |
| `dashboard/package-lock.json` | replaced by D73 | `apps/console` | CVRL-130 |
| `dashboard/package.json` | replaced by D73 | `apps/console` | CVRL-130 |
| `dashboard/playwright.accounts.config.js` | replaced by D73 | `apps/console` | CVRL-130 |
| `dashboard/playwright.config.js` | replaced by D73 | `apps/console` | CVRL-130 |
| `dashboard/public` | replaced by D73 | `apps/console` | CVRL-130 |
| `dashboard/src` | replaced by D73 | `apps/console` | CVRL-130 |
| `dashboard/tsconfig.json` | replaced by D73 | `apps/console` | CVRL-130 |
| `dashboard/vite.config.js` | replaced by D73 | `apps/console` | CVRL-130 |

## deploy

Deleted in `19d47a39` (#268).

| Path | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `deploy/dashboard` | replaced by D73 | Kubernetes manifests for the dashboard. No interface is deployed with the daemon (D50) | CVRL-120 |
| `deploy/kubernetes` | retired under D67 | Kubernetes nodes are not a goal (D8) | CVRL-120 |
| `deploy/launchd` | replaced by D22 | `crates/canaveral-install` writes the launchd definition | CVRL-120 |
| `deploy/orchestrator` | retired under D67 | Kubernetes deployment of the 0.9 controller | CVRL-120 |
| `deploy/systemd` | replaced by D22 | `crates/canaveral-install` writes the systemd unit. The Android and libvirt drop-ins went with their providers | CVRL-120 |

## docs

The 0.9 contract documents. All but two were deleted, most in `703904fc`
(#273). None of them constrains the new design. Where a document on `main`
now covers the same subject, the row names it; it is a new document, not a
port.

| Path | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `docs/access-transport.md` | retired under D67 | | CVRL-121 |
| `docs/accounts-and-tokens.md` | retired under D67 | Subject now in [foundation](../src/core/foundation/guide.md) | CVRL-121 |
| `docs/agent-surfaces.md` | retired under D67 | Subject now in [capabilities](../src/core/access/capabilities/guide.md) and [MCP](../src/apps/cli/src/mcp/README.md) | CVRL-121 |
| `docs/alerts.md` | retired under D67 | Set aside by D33 | CVRL-121 |
| `docs/android-runtime-ownership.md` | retired under D67 | Subject now in [mobile drivers](../src/core/compute/backends/mobile/guide.md) | CVRL-121 |
| `docs/android-transfer.md` | retired under D67 | | CVRL-121 |
| `docs/applications.md` | retired under D67 | | CVRL-121 |
| `docs/browser-api.md` | retired under D67 | | CVRL-121 |
| `docs/canaveral-completion-plan.md` | retired under D67 | The [build order](architecture.md#build-order) replaces the plan | CVRL-121 |
| `docs/client-recovery.md` | retired under D67 | | CVRL-121 |
| `docs/cluster-hosts.md` | retired under D67 | Subject now in [cluster](../src/core/cluster/README.md). Deleted in `19d47a39` | CVRL-120 |
| `docs/cold-storage.md` | retired under D67 | Subsumed into volume moves and backups | CVRL-121 |
| `docs/consumer-api.md` | retired under D67 | The new contract is `api/openapi.yaml` (D19) | CVRL-121 |
| `docs/consumer-operations.md` | retired under D67 | | CVRL-121 |
| `docs/consumer-sdk.md` | retired under D67 | Subject now in [SDK](../src/sdk/rust/guide.md) | CVRL-121 |
| `docs/dashboard-api-coverage.md` | retired under D67 | Replaced by D73: [Console](../src/apps/console/guide.md) | CVRL-121 |
| `docs/dashboard-design.md` | retired under D67 | Replaced by D73: [Console](../src/apps/console/guide.md) | CVRL-121 |
| `docs/dashboard.md` | retired under D67 | Replaced by D73: [Console](../src/apps/console/guide.md) | CVRL-121 |
| `docs/devices.md` | retired under D67 | Subject now in [mobile drivers](../src/core/compute/backends/mobile/guide.md) | CVRL-121 |
| `docs/doctor.md` | retired under D67 | | CVRL-121 |
| `docs/error-codes.md` | retired under D67 | The new error codes are in `api/openapi.yaml` | CVRL-121 |
| `docs/events.md` | retired under D67 | Set aside by D33 | CVRL-121 |
| `docs/getting-started.md` | retired under D67 | | CVRL-121 |
| `docs/guest-access.md` | retired under D67 | Subject now in [capabilities](../src/core/access/capabilities/guide.md) | CVRL-121 |
| `docs/guest-wire.md` | retired under D67 | Deleted with `crates/guest-protocol` in `406a609a`. Subject now in [guest agent](../src/core/compute/backends/vm/guest-agent/guide.md) | CVRL-132 |
| `docs/host-installation-paths.md` | retired under D67 | Subject now in `crates/canaveral-install/README.md` | CVRL-121 |
| `docs/host-runtimes.md` | retired under D67 | Runtime qualification set aside by D33 | CVRL-121 |
| `docs/image-registry.md` | retired under D67 | | CVRL-121 |
| `docs/images.md` | retired under D67 | | CVRL-121 |
| `docs/inference.md` | retired under D67 | Replaced by D20, not built | CVRL-121 |
| `docs/infrastructure.md` | retired under D67 | | CVRL-121 |
| `docs/lease-eligibility.md` | retired under D67 | Subject now in [ephemeral queue and leases](../src/core/compute/environments/guide.md) | CVRL-121 |
| `docs/leases.md` | retired under D67 | Subject now in [ephemeral queue and leases](../src/core/compute/environments/guide.md) | CVRL-121 |
| `docs/libvirt-resource-ownership.md` | retired under D67 | Replaced by D27 | CVRL-121 |
| `docs/libvirt-supervision.md` | retired under D67 | Replaced by D27. Deleted in `19d47a39` | CVRL-120 |
| `docs/linux-boot-bundle.md` | kept and ported | [`docs/linux-boot-bundle.md`](../src/core/compute/backends/vm/boot/guide.md) | CVRL-132 |
| `docs/linux-command-operations.md` | retired under D67 | | CVRL-121 |
| `docs/linux-egress-policy.md` | retired under D67 | | CVRL-121 |
| `docs/linux-lease-controller.md` | retired under D67 | | CVRL-121 |
| `docs/macos-desktop-image.md` | retired under D67 | Moved in substance to the package's `MacGuestImage.md`, which returned to this path on 15 December 2026: [`docs/macos-desktop-image.md`](../src/core/compute/backends/vm/providers/apple/desktop-image.md) | CVRL-121 |
| `docs/macos-display-input.md` | retired under D67 | Moved in substance to the package's `MacGuestHelper.md`, now [`docs/macos-guest-helper.md`](../src/core/compute/backends/vm/providers/apple/guest-helpers.md) | CVRL-121 |
| `docs/macos-guest-access.md` | retired under D67 | As above | CVRL-121 |
| `docs/macos-guest-accessibility.md` | retired under D67 | As above | CVRL-121 |
| `docs/macos-guest-files.md` | retired under D67 | As above | CVRL-121 |
| `docs/macos-guest-shells.md` | retired under D67 | As above | CVRL-121 |
| `docs/mobile-control.md` | retired under D67 | Subject now in [mobile drivers](../src/core/compute/backends/mobile/guide.md) | CVRL-121 |
| `docs/mobile-host-upkeep.md` | retired under D67 | | CVRL-121 |
| `docs/model-controller.md` | retired under D67 | Replaced by D20, not built | CVRL-121 |
| `docs/model-job-contract.md` | retired under D67 | Replaced by D20, not built | CVRL-121 |
| `docs/model-runtimes.md` | retired under D67 | Replaced by D20, not built. Deleted in `19d47a39` | CVRL-120 |
| `docs/orchestration.md` | retired under D67 | | CVRL-121 |
| `docs/power-and-recovery.md` | retired under D67 | | CVRL-121 |
| `docs/private-preview-routing.md` | retired under D67 | Subsumed into routes ([ingress](../src/core/networking/ingress/README.md)) | CVRL-121 |
| `docs/project-guidance.md` | kept and ported | [`docs/project-guidance.md`](project-guidance.md), rewritten for the new core | CVRL-121 |
| `docs/requests.md` | retired under D67 | Subject now in [ephemeral queue and leases](../src/core/compute/environments/guide.md) | CVRL-121 |
| `docs/runner-enrollment.md` | retired under D67 | Runner enrolment is retired (D9) | CVRL-121 |
| `docs/running.md` | retired under D67 | | CVRL-121 |
| `docs/runtime-qualification.md` | retired under D67 | Set aside by D33 | CVRL-121 |
| `docs/runtime-updates.md` | retired under D67 | | CVRL-121 |
| `docs/rust-model-execution.md` | retired under D67 | Replaced by D20, not built. Deleted in `19d47a39` | CVRL-120 |
| `docs/scoped-accessibility.md` | retired under D67 | | CVRL-121 |
| `docs/self-hosting.md` | retired under D67 | | CVRL-121 |
| `docs/session-protocol.md` | retired under D67 | Subject now in [capabilities](../src/core/access/capabilities/guide.md) | CVRL-121 |
| `docs/simlock-parity.md` | retired under D67 | | CVRL-121 |
| `docs/templates.md` | retired under D67 | | CVRL-121 |
| `docs/terminal-sdk.md` | retired under D67 | Subject now in [SDK](../src/sdk/rust/guide.md) | CVRL-121 |
| `docs/tls-clients.md` | retired under D67 | | CVRL-121 |
| `docs/usage.md` | retired under D67 | Set aside by D33 | CVRL-121 |
| `docs/visual-sdk.md` | retired under D67 | Subject now in [SDK](../src/sdk/rust/guide.md) | CVRL-121 |
| `docs/warm-pool-and-baselines.md` | retired under D67 | Set aside by D33 | CVRL-121 |
| `docs/windows-guest-accessibility.md` | retired under D67 | Went with the Windows guest worker | CVRL-121 |
| `docs/windows-guest-display.md` | retired under D67 | Went with the Windows guest worker | CVRL-121 |
| `docs/windows-guest-files.md` | retired under D67 | Went with the Windows guest worker | CVRL-121 |
| `docs/windows-guest-terminals.md` | retired under D67 | Went with the Windows guest worker | CVRL-121 |
| `docs/windows-input-journal-preservation.md` | retired under D67 | Went with the Windows guest worker | CVRL-121 |

## examples

Examples for the 0.9 SDK and host configuration. All deleted in `19d47a39`.

| Path | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `examples/browser_agent.ts` | retired under D67 | | CVRL-120 |
| `examples/browser_runtime.ts` | retired under D67 | | CVRL-120 |
| `examples/host-android-leases.json` | retired under D67 | | CVRL-120 |
| `examples/host-android-warm-pool.json` | retired under D67 | Warm pools set aside by D33 | CVRL-120 |
| `examples/host-android.json` | retired under D67 | | CVRL-120 |
| `examples/host-apple.json` | retired under D67 | | CVRL-120 |
| `examples/host-hyperv.json` | retired under D67 | Windows machines are not hosts (D8) | CVRL-120 |
| `examples/host-inference.json` | retired under D67 | Replaced by D20, not built | CVRL-120 |
| `examples/host-ios.json` | retired under D67 | | CVRL-120 |
| `examples/host-libvirt.json` | retired under D67 | Replaced by D27 | CVRL-120 |
| `examples/host-with-templates.json` | retired under D67 | | CVRL-120 |
| `examples/lease_accessibility.ts` | retired under D67 | | CVRL-120 |
| `examples/lease_display.ts` | retired under D67 | | CVRL-120 |
| `examples/lease_download.ts` | retired under D67 | | CVRL-120 |
| `examples/lease_lifecycle.ts` | retired under D67 | | CVRL-120 |
| `examples/lease_operation.ts` | retired under D67 | | CVRL-120 |
| `examples/sdk-options.ts` | retired under D67 | | CVRL-120 |
| `examples/templates` | retired under D67 | | CVRL-120 |

## fixtures

| Path | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `fixtures/apple-satellite` | retired under D67 | Went with the runner path. Deleted in `19d47a39` | CVRL-120 |
| `fixtures/canaverald` | retired under D67 | 0.9 service acceptance. Deleted in `703904fc` | CVRL-121 |
| `fixtures/cluster` | retired under D67 | Kubernetes and libvirt cluster acceptance. Deleted in `19d47a39` | CVRL-120 |
| `fixtures/cold-storage` | retired under D67 | Deleted in `703904fc` | CVRL-121 |
| `fixtures/guest-agent` | retired under D67 | Deleted in `703904fc` | CVRL-121 |
| `fixtures/guest-binding-v1.json` | kept unchanged | `crates/canaveral-vm/apple-helper/Tests/CanaveralVMCoreTests/Fixtures/` (`a1514c6f`) | CVRL-113 |
| `fixtures/guest-binding-v2.json` | kept unchanged | As above | CVRL-113 |
| `fixtures/guest-bootstrap-v1.json` | kept unchanged | As above | CVRL-113 |
| `fixtures/guest-bootstrap-v2.json` | kept unchanged | As above | CVRL-113 |
| `fixtures/guest-mac.json` | kept unchanged | As above | CVRL-113 |
| `fixtures/host-runtimes` | retired under D67 | Runtime qualification evidence, set aside by D33. Deleted in `703904fc` | CVRL-121 |
| `fixtures/libvirt` | retired under D67 | Replaced by D27. Deleted in `19d47a39` | CVRL-120 |
| `fixtures/migration` | retired under D67 | Legacy migration fixtures; no 0.x compatibility (D19) | CVRL-120, CVRL-121 |
| `fixtures/model-execution` | retired under D67 | Replaced by D20. Deleted in `19d47a39` | CVRL-120 |

## qualification

The qualification-record system. D33 set it aside; deleted in `703904fc`.
Real-hardware trials as the bar for "supported" stand (principle 8); the
[evidence matrix](evidence.md) records them now.

| Path | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `qualification/README.md` | retired under D67 | Set aside by D33 | CVRL-121 |
| `qualification/promotions.json` | retired under D67 | Set aside by D33 | CVRL-121 |
| `qualification/records` | retired under D67 | Set aside by D33. The records describe 0.9 runtimes, not the new core | CVRL-121 |
| `qualification/schema` | retired under D67 | Set aside by D33 | CVRL-121 |

## script

| Path | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `script/README.md` | kept and ported | `script/README.md`, rewritten for the new tree | CVRL-121 |
| `script/build_and_run.sh` | retired under D67 | Deleted in `703904fc` | CVRL-121 |
| `script/build_android_transfer.mjs` | retired under D67 | Went with `canaveral/native`. Deleted in `19d47a39` | CVRL-120 |
| `script/build_apple_runner.sh` | retired under D67 | Built the 0.9 runner. Deleted in `703904fc` | CVRL-121 |
| `script/build_guest_bundle.mjs` | replaced by D15 | The images install `canaveral-agent`, built by `tools/linux-agent/build.sh`. Deleted in `16062282` | CVRL-129 |
| `script/build_runtime_release.mjs` | replaced by D69 | `script/release/` packages and verifies the new core ([releasing](releasing.md)) | CVRL-121, CVRL-128 |
| `script/check_assigned_tls_client.mjs` | retired under D67 | | CVRL-121 |
| `script/check_canaveral_acceptance.mjs` | retired under D67 | | CVRL-121 |
| `script/check_canaveral_acceptance.test.mjs` | retired under D67 | | CVRL-121 |
| `script/check_dashboard_audit.mjs` | retired under D67 | | CVRL-121 |
| `script/check_dashboard_audit.test.mjs` | retired under D67 | | CVRL-121 |
| `script/check_guest_bootstrap.mjs` | retired under D67 | | CVRL-121 |
| `script/check_no_python.mjs` | kept and ported | `script/check-no-python.mjs` | |
| `script/check_remote_tls.mjs` | retired under D67 | | CVRL-121 |
| `script/check_retention.mjs` | retired under D67 | | CVRL-121 |
| `script/coordination_test_durations.json` | retired under D67 | | CVRL-121 |
| `script/coordination_tests.mjs` | retired under D67 | | CVRL-121 |
| `script/json.mjs` | retired under D67 | | CVRL-121 |
| `script/package_checks.mjs` | retired under D67 | | CVRL-121 |
| `script/package_checks.test.mjs` | retired under D67 | | CVRL-121 |
| `script/package_model_runtime.mjs` | retired under D67 | Replaced by D20, not built | CVRL-121 |
| `script/package_model_runtime.test.mjs` | retired under D67 | Replaced by D20, not built | CVRL-121 |
| `script/prepare_cli.mjs` | retired under D67 | | CVRL-121 |
| `script/prepare_native.mjs` | retired under D67 | | CVRL-121 |
| `script/provision_cluster_node.sh` | retired under D67 | Deleted in `19d47a39` | CVRL-120 |
| `script/publish_release.mjs` | replaced by D69 | `script/release/` packages and writes notes; publishing is not built. Deleted in `19d47a39` | CVRL-120, CVRL-123 |
| `script/publish_release.test.mjs` | replaced by D69 | As above | CVRL-120, CVRL-123 |
| `script/qualification.mjs` | retired under D67 | Set aside by D33 | CVRL-121 |
| `script/qualification.test.mjs` | retired under D67 | Set aside by D33 | CVRL-121 |
| `script/smoke.mjs` | retired under D67 | | CVRL-121 |
| `script/tasks.mjs` | kept and ported | `npm run setup` in the root `package.json`, which replaced it in the clean-up before the modular core | CVRL-121 |
| `script/test.sh` | retired under D67 | | CVRL-121 |
| `script/tooling.test.mjs` | retired under D67 | | CVRL-121 |
| `script/verify_linux_boot_inputs.mjs` | kept unchanged | `script/verify-linux-boot-inputs.mjs` | |
| `script/verify_linux_boot_inputs.test.mjs` | kept unchanged | `script/verify-linux-boot-inputs.test.mjs` | |

## tests

| Path | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `tests/fixtures` | retired under D67 | One native guest stream fixture. Deleted in `19d47a39` | CVRL-120 |

## tools

The image builders are kept (architecture: port). Canaveral OS
(`tools/canaveral-os`), `tools/image-trial` and `tools/linux-agent` were added
after the tag.

| Path | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `tools/browser-image` | kept and ported | `tools/browser-image`. Installs `canaveral-agent` instead of the 0.9 guest bundle; install-only (`16062282`) | CVRL-129 |
| `tools/desktop-image` | kept and ported | `tools/desktop-image`. As above | CVRL-129 |
| `tools/linux-guest-builder` | kept and ported | `tools/linux-guest-builder`. Builds `canaveral-agent` and installs it at `/sbin/canaveral-agent` | CVRL-129 |
| `tools/macos-image` | kept unchanged | `tools/macos-image` | |

## Added after the tag

These 0.9-side paths were added on `main` after the tag and removed with the
rest of 0.9. Read them at commit `740d1e6d`. They are outside the check above.

| Path at `740d1e6d` | Disposition | Destination or decision | Issue |
| --- | --- | --- | --- |
| `coordination/src/protocol/capabilities` | kept and ported | The capability contracts, restated in `api/openapi.yaml` and `crates/canaveral-capability` ([what changed](../src/core/access/capabilities/contracts.md#what-changed-from-release-09)). The architecture's table names this path in the reference copy; it is not at the tag | CVRL-116 |
| `coordination/src/protocol` (the rest), `coordination/src/host`, `coordination/src/sdk` | replaced by D19 | As `coordination/src`. Deleted in `703904fc` | CVRL-121 |
| `dashboard/foundation` | replaced by D73 | The dashboard on the new API. Deleted in `a8e5c81c` | CVRL-130 |
| `sdk/typescript` | replaced by D72 | The Rust SDK in `sdk/rust`. Deleted in `a8e5c81c` | CVRL-130 |
| `docs/capability-contracts.md`, `docs/component-boundaries.md`, `docs/host-modules.md`, `docs/standalone-host.md` | retired under D67 | Deleted in `703904fc`. The new [capability contracts](../src/core/access/capabilities/contracts.md) document is separate | CVRL-121 |
| `script/boundary-allowlist.json`, `script/compare_package_exports.mjs`, `script/fixtures`, `script/smoke` | retired under D67 | Deleted in `703904fc` | CVRL-121 |
