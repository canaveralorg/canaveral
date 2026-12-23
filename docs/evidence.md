# Evidence matrix

This page says what is proven where. [`check-evidence.mjs`](../tools/ci/check-evidence.mjs)
reads its tables in CI and compares them with the
[coverage map](../tools/ci/coverage.yaml), and release notes link here. Rows are
capability families. Columns are the three release platforms.

Support requires a recorded run on real hardware, except for single-node
installer trials in clean VMs. **Nothing in this matrix is marked supported.**

Rules for an edit:

- Keep one family per row, terms in code spans and each detail in parentheses.
- A `trial record` cell links its record and gives the revision that ran. New
  records are on a Linear issue. Older ones are files in this repository's
  history, linked at a full commit SHA that the check reads. No check can read
  Linear, so a mandatory proof also links the trial's result as a tracked data
  file, such as JSON.
- An installer trial names one environment in a code span: `physical`,
  `linux-x86_64-vm`, `linux-arm64-vm` or `macos-vm`. A VM record adds
  `boot-before=N` and `boot-after=N`, the guest's boot times in seconds.
- An unmet [mandatory proof](#mandatory-proof) is reported, and refuses a final
  release.

## Vocabulary

Each cell holds one or more of these terms, each followed by its detail in
parentheses. No other words appear as terms.

| Term | Meaning |
| --- | --- |
| `hosted CI job` | The family's coverage rows run in a required job of [`core.yaml`](../.github/workflows/core.yaml) on a hosted runner of this platform. The detail names the jobs. These jobs use fixtures, stand-ins and the runner's own kernel; they prove contracts, not hardware behaviour. |
| `fixture only` | Tests, fixtures or single-machine rehearsals for this platform exist, but no required job runs them on it and no run on real hardware of this platform is recorded. The detail says where they run; for a rehearsal it links the record and gives the revision it ran. |
| `trial record` | A recorded run on physical hardware of this platform, with separate physical machines for multi-host trials. The 0.10.0 single-node installer also accepts clean [Linux x86-64 and arm64](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/docs/lab.md#phase-0-linux-installer-trial) and [macOS arm64](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/docs/lab.md#phase-0-macos-installer-trial) VMs. The detail links the record, identifies the environment and gives the revision it ran. |
| `not claimed` | Nothing on this platform shows the family works. The detail gives the reason when there is one, such as a family that applies to another platform only. |
| `builds, not trialled` | The release builds and packages the family for this platform, and no qualifying trial is recorded. It meets a [mandatory proof](#mandatory-proof) only where that row names it as the alternative. The detail names the build. |
| `preview: fixture evidence only` | A release calls the family a preview on this platform: whatever else the cell says, no support is claimed. Every family without a mandatory proof row ships as this. |

## Runners

| Runner label in `core.yaml` | Platform |
| --- | --- |
| `ubuntu-24.04` | linux-x86_64 |
| `ubuntu-24.04-arm` | linux-arm64 |
| `macos-15`, `macos-26` | macos-arm64 |
| `windows-2025` | None of the three. `installer-windows` and `capability-windows`, and the Windows legs of `mesh-control`, `project-network` and `vm-driver`, check builds and refusals there; the matrix does not list them. |

## Families

A coverage capability belongs to the family whose prefix in this table is the
longest that its ID starts with. An ID that matches no prefix, such as the
shared `error:`, `state:`, `trait:`, `command:`, `query:`, `limit:` and
`config-limit:` IDs, belongs to the family that owns the first job of its
check. Each job has one owning family.

| Family | Name | Coverage ID prefixes | Owned jobs |
| --- | --- | --- | --- |
| `daemon` | Daemon, store, API and identity | `daemon:`, `api:`, `watch-refusal:`, `feature:daemon-`, `feature:api-`, `feature:enrolment-`, `feature:credential-`, `feature:password-`, `feature:signin-`, `feature:invitation-`, `feature:member-`, `feature:operator-`, `feature:setup-`, `feature:first-`, `feature:authenticated-`, `feature:tls-`, `feature:standalone-`, `feature:installation-`, `feature:watch-` | `core/foundation`, `core/foundation-store` |
| `installer` | Installer | `installer-change:`, `installer-cli:`, `installer-error:`, `installer-operation:`, `installer-phase:`, `installer-platform:`, `installer-removal:`, `feature:installer-` | `core/installer`, `core/installer-no-default`, `core/installer-windows` |
| `cluster` | Cluster replication, membership and renewal | `replication-limit:`, `membership-op:`, `membership-error:`, `renewal-op:`, `renewal-error:`, `leader-command-op:`, `leader-command-error:`, `loss-history-op:`, `gate-change:`, `feature:replication-`, `feature:replicated-`, `feature:raft-`, `feature:snapshot-`, `feature:membership-`, `feature:renewal-`, `feature:leader-`, `feature:learner-`, `feature:failover-`, `feature:loss-`, `feature:join-`, `feature:node-`, `feature:cluster-`, `feature:scheduler-`, `feature:placement-`, `feature:capacity-`, `feature:reservation-`, `feature:control-`, `feature:committed-clock-`, `feature:deposed-`, `feature:promotion-`, `feature:enrolled-` | |
| `lease` | Lease wire, model and fencing | `lease-wire-message:`, `lease-wire-error:`, `lease-wire-refusal:`, `supervisor-command:`, `supervisor-completion:`, `supervisor-condition:`, `supervisor-emergency-stop:`, `supervisor-event:`, `supervisor-outcome:`, `supervisor-record-error:`, `supervisor-timing-limit:`, `supervisor-unsupported-authority:`, `feature:lease-`, `feature:supervisor-` | `core/host-supervisor`, `core/lease-proofs`, `core/lease-loss-composition`, `core/lease-joint-composition`, `core/lease-joint-signing`, `core/lease-projection`, `core/lease-mutations`, `core/lease-witnesses` |
| `ephemeral` | Ephemeral queue and leases | `feature:ephemeral-` | |
| `permanent` | Permanent resources | `feature:permanent-`, `feature:local-reconcile-` | |
| `mesh` | Mesh control | `mesh-operation:`, `feature:mesh-` | `core/mesh-control` |
| `linux-mesh` | Linux mesh | `mesh-linux-operation:`, `feature:linux-mesh-` | `core/linux-mesh-wire` |
| `macos-mesh` | macOS mesh | `mesh-macos-operation:`, `feature:macos-mesh-` | `core/macos-mesh-wire` |
| `project-network` | Project networks | `network-command:`, `network-effect:`, `network-egress:`, `network-endpoint:`, `network-error:`, `network-outcome:`, `network-refusal:`, `feature:project-network-`, `feature:committed-project-`, `feature:cross-` | `core/project-network`, `core/project-network-native` |
| `ingress` | Ingress (published TCP ports) | `feature:ingress-` | |
| `hostname` | Hostnames and ACME certificates | `feature:hostname-`, `feature:ingress-acme-`, `feature:ingress-certificate-`, `feature:committed-leaf-` | |
| `container` | Containers, services and registry | `container-effect:`, `container-error:`, `container-lifecycle:`, `container-limit:`, `container-operation:`, `container-outcome:`, `container-readiness:`, `container-refusal:`, `registry-error:`, `registry-limit:`, `registry-operation:`, `feature:container-`, `feature:containerd-`, `feature:registry-`, `feature:service-`, `feature:remote-service-`, `feature:host-executor-` | `core/container`, `core/container-native`, `core/host-executor-native` |
| `vm-qemu` | VM driver contract and QEMU | `feature:vm-`, `feature:vm-linux-` | `core/vm-driver`, `core/vm-linux` |
| `firecracker` | Firecracker sandboxes | `feature:firecracker-` | `core/vm-firecracker` |
| `windows` | Windows guests | `feature:vm-windows-`, `feature:permanent-windows-` | |
| `apple` | Apple VMs | `apple-message:`, `apple-refusal:`, `apple-state:`, `feature:vm-apple-`, `feature:apple-`, `feature:swift-`, `feature:permanent-macos-` | `core/apple-helper`, `core/swift-package`, `core/apple-native` |
| `capability` | Capabilities and guest agent | `capability-contract-version:`, `capability-error:`, `capability-limit:`, `capability-operation:`, `agent-message:`, `agent-protocol-limit:`, `stream-conformance:`, `node-deadline:`, `feature:agent-`, `feature:guest-`, `feature:capability-`, `feature:capabilities-`, `feature:ssh-`, `feature:bulk-`, `feature:network-`, `feature:host-rfb-` | `core/capability-agent`, `core/capability-windows`, `core/linux-agent` |
| `mobile` | Mobile drivers | `feature:mobile-` | `core/mobile-native` |
| `volume` | Volumes | `volume-attachment:`, `volume-confinement:`, `volume-error:`, `volume-exposure:`, `volume-floor:`, `volume-limit:`, `volume-operation:`, `volume-outcome:`, `volume-refusal:`, `volume-state:`, `feature:volume-`, `feature:local-volume-` | `core/storage-local` |
| `image` | Image cache | `image-error:`, `image-exposure:`, `image-limit:`, `image-operation:`, `image-pin:`, `image-project-limit:`, `image-state:`, `feature:image-` | `core/storage-image` |
| `boot` | Boot bundle | `feature:boot-` | `core/boot-bundle` |
| `sdk` | Rust SDK | `feature:sdk-` | `core/sdk` |
| `cli` | CLI and MCP server | `cli:`, `mcp-tool:`, `feature:mcp-` | `core/mcp` |
| `console` | Canaveral Console | `feature:console-` | `core/console` |
| `release` | Release tooling | `feature:release-`, `feature:repository-` | `core/tools` |
| `lab` | Rehearsal lab harness | `feature:lab_` | `core/lab-linux`, `core/lab-macos` |
| `repository` | Repository checks | `feature:ci-`, `feature:coverage-`, `feature:interpreter-`, `feature:clients-` | `validate` |

## Matrix

Read from the tree at `4bb7915f`: the jobs of `core.yaml` and the capabilities
of `coverage.yaml` at that revision, less the `core/linux-capabilities` job
that a later CI clean-up removed. The [Linux lab](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/docs/lab.md) runs cited below used
three Lima guests running Ubuntu 24.04 for arm64 on one Mac. Each record
describes a single-machine rehearsal and appears as `fixture only` in the
`linux-arm64` column.

| Family | linux-x86_64 | linux-arm64 | macos-arm64 |
| --- | --- | --- | --- |
| `daemon` | `hosted CI job` (`core/foundation`, `core/foundation-store`) | `fixture only` (single-machine rehearsal: [result at 8d4053b0](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/tools/lab/cluster-results.md#result-at-8d4053b0-single-machine-rehearsal), `8d4053b0`: a new installation formed and two hosts joined it) | `hosted CI job` (`core/foundation`, `core/foundation-store`) |
| `installer` | `trial record` ([RC1 installer](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/docs/rc1-linux-installer.md), `620fd775`, `linux-x86_64-vm`, `boot-before=1797437218`, `boot-after=1797437341`) | `trial record` ([RC1 installer](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/docs/rc1-linux-arm64-installer.md), `620fd775`, `linux-arm64-vm`, `boot-before=1797437850`, `boot-after=1797437935`) | `trial record` ([RC1 installer](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/docs/rc1-macos-installer.md), `620fd775`, `macos-vm`, `boot-before=1797427384`, `boot-after=1797427446`) |
| `cluster` | `hosted CI job` (`core/foundation-store`, `core/foundation`) | `fixture only` (single-machine rehearsal: [result at 8d4053b0](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/tools/lab/cluster-results.md#result-at-8d4053b0-single-machine-rehearsal), `8d4053b0`: two hosts left and joined again; [result at e9c6a447](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/tools/lab/cluster-results.md#result-at-e9c6a447-single-machine-rehearsal), `e9c6a447`: the store of an earlier binary opened unchanged after an upgrade) | `hosted CI job` (`core/foundation-store`, `core/foundation`) |
| `lease` | `hosted CI job` (`core/host-supervisor`; the TLA+ model in `core/lease-proofs`, `core/lease-loss-composition`, `core/lease-joint-composition`, `core/lease-joint-signing`, `core/lease-projection`, `core/lease-mutations`, `core/lease-witnesses`) | `fixture only` (single-machine rehearsal: [control cut at ce1c50a2](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/tools/lab/cluster-results.md#control-cut-and-journal-volume-at-ce1c50a2-single-machine-rehearsal), `ce1c50a2`: a host cut off from control for 100 seconds stopped its tasks at the lease expiry) | `hosted CI job` (`core/host-supervisor`) |
| `ephemeral` | `hosted CI job` (`core/foundation-store`, `core/foundation`) | `not claimed` | `hosted CI job` (`core/foundation-store`, `core/foundation`) |
| `permanent` | `hosted CI job` (`core/foundation-store`, `core/foundation`) | `not claimed` | `hosted CI job` (`core/foundation-store`, `core/foundation`) |
| `mesh` | `hosted CI job` (`core/mesh-control`) | `fixture only` (single-machine rehearsal: [mesh and container rehearsal at 28c086b9](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/tools/lab/cluster-results.md#historical-mesh-and-container-rehearsal-at-28c086b9), `28c086b9`: mesh paths verified between three members, a lost underlay route reported and restored) | `hosted CI job` (`core/mesh-control`) |
| `linux-mesh` | `hosted CI job` (`core/linux-mesh-wire`, `core/mesh-control`) | `fixture only` (single-machine rehearsal: [mesh and container rehearsal at 28c086b9](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/tools/lab/cluster-results.md#historical-mesh-and-container-rehearsal-at-28c086b9), `28c086b9`: the Linux mesh wire fixture and the daemon mesh script passed in a guest) | `not claimed` (Linux only) |
| `macos-mesh` | `not claimed` (macOS only) | `not claimed` (macOS only) | `hosted CI job` (`core/macos-mesh-wire`, `core/mesh-control`) |
| `project-network` | `hosted CI job` (`core/project-network`, `core/project-network-native`) | `fixture only` (single-machine rehearsal: [result at 8d4053b0](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/tools/lab/cluster-results.md#result-at-8d4053b0-single-machine-rehearsal), `8d4053b0`: routed project networks with a slice per host; [local names at 7fed6382](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/tools/lab/cluster-results.md#local-names-at-7fed6382-single-machine-rehearsal), `7fed6382`: local names held through a mesh worker freeze, and one control-cut check failed) | `hosted CI job` (`core/project-network`; the packet fixture is Linux only) |
| `ingress` | `hosted CI job` (`core/host-executor-native`, `core/foundation`, `core/foundation-store`) | `fixture only` (single-machine rehearsal: [ingress native case at 993d5a48](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/tools/lab/cluster-results.md#ingress-native-case-at-993d5a48-single-machine-rehearsal), `993d5a48`: five passes in a row; earlier revisions failed one run in three) | `hosted CI job` (`core/foundation`, `core/foundation-store`; the native case is Linux only) |
| `hostname` | `hosted CI job` (`core/foundation-store`, `core/foundation`) | `not claimed` | `hosted CI job` (`core/foundation-store`, `core/foundation`) |
| `container` | `hosted CI job` (`core/container`, `core/container-native`, `core/host-executor-native`) | `fixture only` (single-machine rehearsal: [result at e48b202e](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/tools/lab/cluster-results.md#result-at-e48b202e-single-machine-rehearsal), `e48b202e`: the first control voter became a third container host, and control placed the lost replica again, Ready 45 seconds after the mesh routes returned. The [Jellyfin and storage](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/tools/lab/cluster-results.md#jellyfin-and-storage-on-21-december-2026) trials at `cb10a4974`, `d260cfb15` and `842658362` also verified playback after a planned change of storage node) | `hosted CI job` (`core/container`; containers on a Mac need the Linux execution VM, which has no record) |
| `vm-qemu` | `hosted CI job` (`core/vm-driver`, `core/vm-linux`, with a stand-in QEMU) | `not claimed` | `hosted CI job` (`core/vm-driver`, the driver contract only; QEMU is Linux only) |
| `firecracker` | `hosted CI job` (`core/vm-firecracker`) | `not claimed` (the suite can run in the nested KVM lab; no run is recorded) | `not claimed` (Linux only) |
| `windows` | `hosted CI job` (`core/vm-linux`, with a stand-in QEMU, synthetic media and both a fixture TPM and swtpm) | `not claimed` | `not claimed` (Windows VMs run under QEMU on Linux only) |
| `apple` | `not claimed` (macOS only) | `not claimed` (macOS only) | `hosted CI job` (`core/apple-helper`, `core/swift-package`, `core/vm-driver`, `core/apple-native`); `fixture only` (fifteen Swift suites run by hand on a Mac, listed in [core testing](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/docs/testing.md#full-validation-jobs)) |
| `capability` | `hosted CI job` (`core/capability-agent`) | `hosted CI job` (`core/linux-agent`: the agent's tests and a start check of the shipped binary, with no image boot) | `hosted CI job` (`core/capability-agent`) |
| `mobile` | `hosted CI job` (`core/mobile-native`) | `not claimed` | `hosted CI job` (`core/mobile-native`, with the real supervisor and stand-in tools) |
| `volume` | `hosted CI job` (`core/storage-local`) | `not claimed` | `hosted CI job` (`core/storage-local`) |
| `image` | `hosted CI job` (`core/storage-image`) | `not claimed` | `hosted CI job` (`core/storage-image`) |
| `boot` | `hosted CI job` (`core/boot-bundle`) | `not claimed` (no built image has been booted from `main`) | `hosted CI job` (`core/boot-bundle`) |
| `sdk` | `hosted CI job` (`core/sdk`) | `not claimed` | `hosted CI job` (`core/sdk`) |
| `cli` | `hosted CI job` (`core/foundation`, `core/mcp`) | `not claimed` | `hosted CI job` (`core/foundation`, `core/mcp`) |
| `console` | `not claimed` (the Linux build is unverified) | `not claimed` | `hosted CI job` (`core/console`) |
| `release` | `hosted CI job` (`core/tools`) | `not claimed` | `fixture only` (local package and directory publication tests with fixture data. See the separate [hosted rehearsal](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/docs/releasing.md#hosted-rehearsal) at `5ea4e998`) |
| `lab` | `hosted CI job` (`core/lab-linux`, with a stubbed `limactl`) | `not claimed` | `hosted CI job` (`core/lab-macos`, with a stubbed `limactl`) |
| `repository` | `hosted CI job` (`validate`) | `not claimed` | `not claimed` |

## Not claimed on purpose

The coverage map lists capabilities that need a native trial under `unhosted`
and gated ones under `uncovered`. Hosted checks do not prove these capabilities.
Separate lab records describe the subset observed on each machine.

| Family | `unhosted` and `uncovered` capabilities |
| --- | --- |
| `cluster` | `bootstrap-host-native-dual-role-lifecycle`, `linux-recovery-installed-voter-return` |
| `lease` | `supervisor-native-suspend-and-physical-stop`, `supervisor-native-replacement-worker-containment`, `supervisor-native-service-scope-freeze`, `feature:lease-promises`, `feature:lease-maintenance-authority`, `feature:lease-control-membership`, `feature:lease-failover-execution`, `feature:lease-recovery-and-return` |
| `installer` | `installer-native-service-lifecycle`, `installer-native-read-only-usr` |
| `mesh` | `mesh-physical-nat-and-durability` |
| `linux-mesh` | `linux-mesh-physical-suspend`, `linux-mesh-downstream-nic-buffering`, `linux-mesh-integrated-trials`, `linux-mesh-ingress-revocation-voter` |
| `macos-mesh` | `macos-mesh-physical-suspend`, `macos-mesh-downstream-buffering`, `macos-mesh-cross-host-interoperability-and-integrated-trials`, `macos-mesh-packet-filter-boot-provisioning`, `macos-mesh-packet-filter-real-interfaces-and-third-party-filters` |
| `container` | `container-shared-host-and-macos-native` |
| `vm-qemu` | `vm-native-kvm-boot`, `vm-native-kvm-supervised-move`, `vm-native-kvm-supervised-renewal`, `vm-native-kvm-ingress-revocation`, `vm-native-kvm-maintenance-pre-acknowledgement-crash`, `vm-native-kvm-maintenance-installed-extension`, `vm-native-kvm-maintenance-restart`, `vm-native-kvm-maintenance-live-session-gate`, `vm-native-kvm-maintenance-planned`, `vm-native-firmware-tap-cgroup` |
| `firecracker` | `firecracker-native-arm64`, `firecracker-physical-host-reboot` |
| `windows` | `vm-windows-native-install-and-reboot` |
| `apple` | `vm-apple-native-macos-restore-and-fencing`, `vm-apple-native-protected-renewal`, `vm-apple-native-election`, `vm-apple-native-maintenance`, `vm-apple-native-supervised-move`, `vm-apple-native-boot-and-guest-relay`, `vm-apple-native-fencing-sleep-and-failover` |
| `capability` | `agent-workspace-own-mount` |
| `volume` | `local-volume-native-writer-handoff` |

## Mandatory proof

"Supported" in 0.10.0 means a single-node install only, on Linux x86-64 and
macOS on Apple silicon; Linux arm64 needs one run or is listed as "builds, not
trialled" (owner decision of 15 December 2026). Each row names one family,
one platform, the proof required and, where the decision allows one, the term
that also meets it. Every other family, and every other platform of these
families, ships as `preview: fixture evidence only`.

Only a `trial record` cell, or the alternative its row names, meets a required
proof. A fixture, hosted smoke test or guest boot alone cannot meet it.
All three Phase 0 installer trials can use clean VMs.
An unmet row blocks a final release.

| Family | Platform | Required proof | Also met by |
| --- | --- | --- | --- |
| `installer` | `linux-x86_64` | The single-node [installer trial](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/src/apps/daemon/install/TRIAL.md) on a physical machine or a [clean Linux x86-64 VM](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/docs/lab.md#phase-0-linux-installer-trial) with a guest reboot (D108) | |
| `installer` | `macos-arm64` | The same single-node trial on Apple silicon, including a [clean macOS 15+ VM](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/docs/lab.md#phase-0-macos-installer-trial) with a guest reboot (D107) | |
| `installer` | `linux-arm64` | The same single-node trial on Linux arm64, including a [clean VM](https://github.com/seventwo-studio/canaveral/blob/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/docs/lab.md#phase-0-linux-installer-trial) with a guest reboot (D108) | `builds, not trialled` |
