# Evidence matrix

This is the one place that says what is proven where. Rows are capability
families of the [coverage map](../tools/ci/coverage.yaml). Columns are
the three platforms of the first release (D69): Linux x86-64, Linux arm64 and
macOS on Apple silicon.

Support requires a recorded run on real hardware, except for Phase 0
single-node installer trials in clean VMs ([principle 8](architecture.md#principles),
D107 and D108). **Nothing in this matrix is marked supported.** A `trial record`
cell identifies the run, its environment and what it showed. RC1 records cover
[Linux x86-64](rc1-linux-installer.md), [Linux arm64](rc1-linux-arm64-installer.md)
and [macOS on Apple silicon](rc1-macos-installer.md).
The [mandatory proof](#mandatory-proof) list defines what support requires for
0.10.0, which covers single-node installs only.

## How it is checked

[`check-evidence.mjs`](../tools/ci/check-evidence.mjs) reads this page and
the coverage map in the `validate` job. It fails when a coverage capability
matches no family, a family matches no capability, a hosted job has no owning
family, a cell uses a word outside the vocabulary, or a `trial record` cell
links no tracked record file or gives no revision of 7 to 40 hexadecimal
digits. Each installer trial detail must also include exactly one environment
label in a code span. Use `physical` for a physical machine, `linux-x86_64-vm` or
`linux-arm64-vm` for the corresponding Linux guest and `macos-vm` for macOS
arm64. VM records give the two guest boot times in seconds as
`boot-before=N` and `boot-after=N`. The latter must be later. Check the
observations against the linked record during review.

The D106 [Phase 1 move rehearsal](../tools/lab/cluster.md#move-the-stateless-vm-between-workers)
records each guest's boot ID, clock settings and pre-run and post-run
clock brackets under `evidence.cross_guest_ordering.calibrations`. It also
records the destination's permit bracket when available. A `pass` requires strictly
separated Mac-timeline intervals for the source stop and the earliest
possible destination launch. An `inconclusive` report supplies the intervals
and gap for review and cannot substantiate the ordering.

The [19–20 December fault and placement rehearsal](../tools/lab/cluster-results.md#fault-and-placement-rehearsal-at-18541b1b)
records both guests' timestamps for each fault, the KVM watchdog results,
the move probe's clock bounds and a separate four-voter deployment. The
deployed VM received grants while its CLI observation remained pending.
Independent-machine failover and release support remain unverified.

The [awake Apple-host trials](../tools/lab/cluster-results.md#supervised-apple-host-on-21-december-2026)
record native guest progress and framework stops on the Mac, including
renewal across two elections and maintenance. They also cover supervised
moves in both directions between the Mac and a nested KVM host.
The test controllers share one machine. Host sleep, deployed Mac admission
and production clock qualification remain unverified.

A [mandatory proof](#mandatory-proof) row whose cell has neither a
`trial record` nor the alternative the row names is a release blocker: the
checker lists it, also in the job summary, and passes. With
`--release <version>` it refuses a final version while any blocker is left; for
a candidate (`-rc.N`) it only reports, because candidates produce the trial
evidence. The [release workflow](releasing.md#promote-and-publish-a-candidate)
runs it that way before it signs or publishes anything. Keep
the tables in the form they have: one family per row, terms in code spans and
each detail in parentheses.

## Vocabulary

Each cell holds one or more of these terms, each followed by its detail in
parentheses. No other words appear as terms.

| Term | Meaning |
| --- | --- |
| `hosted CI job` | The family's coverage rows run in a required job of [`core.yaml`](../.github/workflows/core.yaml) on a hosted runner of this platform. The detail names the jobs. These jobs use fixtures, stand-ins and the runner's own kernel; they prove contracts, not hardware behaviour. |
| `fixture only` | Tests, fixtures or single-machine rehearsals for this platform exist, but no required job runs them on it and no run on real hardware of this platform is recorded. The detail says where they run; for a rehearsal it links the record and gives the revision it ran. |
| `trial record` | A recorded run on physical hardware of this platform, with separate physical machines for multi-host trials. The 0.10.0 single-node installer also accepts clean [Linux x86-64 and arm64](lab.md#phase-0-linux-installer-trial) and [macOS arm64](lab.md#phase-0-macos-installer-trial) VMs. The detail links the record, identifies the environment and gives the revision it ran. |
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
that a later CI clean-up removed. The [Linux lab](lab.md) runs cited below used
three Lima guests running Ubuntu 24.04 for arm64 on one Mac. Each record
describes a single-machine rehearsal and appears as `fixture only` in the
`linux-arm64` column.

| Family | linux-x86_64 | linux-arm64 | macos-arm64 |
| --- | --- | --- | --- |
| `daemon` | `hosted CI job` (`core/foundation`, `core/foundation-store`) | `fixture only` (single-machine rehearsal: [result at 8d4053b0](../tools/lab/cluster-results.md#result-at-8d4053b0-single-machine-rehearsal), `8d4053b0`: a new installation formed and two hosts joined it) | `hosted CI job` (`core/foundation`, `core/foundation-store`) |
| `installer` | `trial record` ([RC1 installer](rc1-linux-installer.md), `620fd775`, `linux-x86_64-vm`, `boot-before=1797437218`, `boot-after=1797437341`) | `trial record` ([RC1 installer](rc1-linux-arm64-installer.md), `620fd775`, `linux-arm64-vm`, `boot-before=1797437850`, `boot-after=1797437935`) | `trial record` ([RC1 installer](rc1-macos-installer.md), `620fd775`, `macos-vm`, `boot-before=1797427384`, `boot-after=1797427446`) |
| `cluster` | `hosted CI job` (`core/foundation-store`, `core/foundation`) | `fixture only` (single-machine rehearsal: [result at 8d4053b0](../tools/lab/cluster-results.md#result-at-8d4053b0-single-machine-rehearsal), `8d4053b0`: two hosts left and joined again; [result at e9c6a447](../tools/lab/cluster-results.md#result-at-e9c6a447-single-machine-rehearsal), `e9c6a447`: the store of an earlier binary opened unchanged after an upgrade) | `hosted CI job` (`core/foundation-store`, `core/foundation`) |
| `lease` | `hosted CI job` (`core/host-supervisor`; the TLA+ model in `core/lease-proofs`, `core/lease-loss-composition`, `core/lease-joint-composition`, `core/lease-joint-signing`, `core/lease-projection`, `core/lease-mutations`, `core/lease-witnesses`) | `fixture only` (single-machine rehearsal: [control cut at ce1c50a2](../tools/lab/cluster-results.md#control-cut-and-journal-volume-at-ce1c50a2-single-machine-rehearsal), `ce1c50a2`: a host cut off from control for 100 seconds stopped its tasks at the lease expiry) | `hosted CI job` (`core/host-supervisor`) |
| `ephemeral` | `hosted CI job` (`core/foundation-store`, `core/foundation`) | `not claimed` | `hosted CI job` (`core/foundation-store`, `core/foundation`) |
| `permanent` | `hosted CI job` (`core/foundation-store`, `core/foundation`) | `not claimed` | `hosted CI job` (`core/foundation-store`, `core/foundation`) |
| `mesh` | `hosted CI job` (`core/mesh-control`) | `fixture only` (single-machine rehearsal: [mesh and container rehearsal at 28c086b9](../tools/lab/cluster-results.md#historical-mesh-and-container-rehearsal-at-28c086b9), `28c086b9`: mesh paths verified between three members, a lost underlay route reported and restored) | `hosted CI job` (`core/mesh-control`) |
| `linux-mesh` | `hosted CI job` (`core/linux-mesh-wire`, `core/mesh-control`) | `fixture only` (single-machine rehearsal: [mesh and container rehearsal at 28c086b9](../tools/lab/cluster-results.md#historical-mesh-and-container-rehearsal-at-28c086b9), `28c086b9`: the Linux mesh wire fixture and the daemon mesh script passed in a guest) | `not claimed` (Linux only) |
| `macos-mesh` | `not claimed` (macOS only) | `not claimed` (macOS only) | `hosted CI job` (`core/macos-mesh-wire`, `core/mesh-control`) |
| `project-network` | `hosted CI job` (`core/project-network`, `core/project-network-native`) | `fixture only` (single-machine rehearsal: [result at 8d4053b0](../tools/lab/cluster-results.md#result-at-8d4053b0-single-machine-rehearsal), `8d4053b0`: routed project networks with a slice per host; [local names at 7fed6382](../tools/lab/cluster-results.md#local-names-at-7fed6382-single-machine-rehearsal), `7fed6382`: local names held through a mesh worker freeze, and one control-cut check failed) | `hosted CI job` (`core/project-network`; the packet fixture is Linux only) |
| `ingress` | `hosted CI job` (`core/host-executor-native`, `core/foundation`, `core/foundation-store`) | `fixture only` (single-machine rehearsal: [ingress native case at 993d5a48](../tools/lab/cluster-results.md#ingress-native-case-at-993d5a48-single-machine-rehearsal), `993d5a48`: five passes in a row; earlier revisions failed one run in three) | `hosted CI job` (`core/foundation`, `core/foundation-store`; the native case is Linux only) |
| `hostname` | `hosted CI job` (`core/foundation-store`, `core/foundation`) | `not claimed` | `hosted CI job` (`core/foundation-store`, `core/foundation`) |
| `container` | `hosted CI job` (`core/container`, `core/container-native`, `core/host-executor-native`) | `fixture only` (single-machine rehearsal: [result at e48b202e](../tools/lab/cluster-results.md#result-at-e48b202e-single-machine-rehearsal), `e48b202e`: the first control voter became a third container host, and control placed the lost replica again, Ready 45 seconds after the mesh routes returned. The [Jellyfin and storage](../tools/lab/cluster-results.md#jellyfin-and-storage-on-21-december-2026) trial at `d260cfb15` also checked playback after a planned change of storage node) | `hosted CI job` (`core/container`; containers on a Mac need the Linux execution VM, which has no record) |
| `vm-qemu` | `hosted CI job` (`core/vm-driver`, `core/vm-linux`, with a stand-in QEMU) | `not claimed` | `hosted CI job` (`core/vm-driver`, the driver contract only; QEMU is Linux only) |
| `firecracker` | `hosted CI job` (`core/vm-firecracker`) | `not claimed` (the suite can run in the nested KVM lab; no run is recorded) | `not claimed` (Linux only) |
| `windows` | `hosted CI job` (`core/vm-linux`, with a stand-in QEMU, synthetic media and both a fixture TPM and swtpm) | `not claimed` | `not claimed` (Windows VMs run under QEMU on Linux only) |
| `apple` | `not claimed` (macOS only) | `not claimed` (macOS only) | `hosted CI job` (`core/apple-helper`, `core/swift-package`, `core/vm-driver`, `core/apple-native`); `fixture only` (fifteen Swift suites run by hand on a Mac, listed in [core testing](testing.md#full-validation-jobs)) |
| `capability` | `hosted CI job` (`core/capability-agent`) | `hosted CI job` (`core/linux-agent`: the agent's tests and a start check of the shipped binary, with no image boot) | `hosted CI job` (`core/capability-agent`) |
| `mobile` | `hosted CI job` (`core/mobile-native`) | `not claimed` | `hosted CI job` (`core/mobile-native`, with the real supervisor and stand-in tools) |
| `volume` | `hosted CI job` (`core/storage-local`) | `fixture only` ([Jellyfin and storage](../tools/lab/cluster-results.md#jellyfin-and-storage-on-21-december-2026) at `d260cfb15` checked NVMe/TCP withdrawal, DRBD quorum loss and a planned handover on Linux guests sharing one Mac) | `hosted CI job` (`core/storage-local`) |
| `image` | `hosted CI job` (`core/storage-image`) | `not claimed` | `hosted CI job` (`core/storage-image`) |
| `boot` | `hosted CI job` (`core/boot-bundle`) | `not claimed` (no built image has been booted from `main`) | `hosted CI job` (`core/boot-bundle`) |
| `sdk` | `hosted CI job` (`core/sdk`) | `not claimed` | `hosted CI job` (`core/sdk`) |
| `cli` | `hosted CI job` (`core/foundation`, `core/mcp`) | `not claimed` | `hosted CI job` (`core/foundation`, `core/mcp`) |
| `console` | `not claimed` (the Linux build is unverified) | `not claimed` | `hosted CI job` (`core/console`) |
| `release` | `hosted CI job` (`core/tools`) | `not claimed` | `fixture only` (local package and directory publication tests with fixture data. See the separate [hosted rehearsal](releasing.md#hosted-rehearsal) at `5ea4e998`) |
| `lab` | `hosted CI job` (`core/lab-linux`, with a stubbed `limactl`) | `not claimed` | `hosted CI job` (`core/lab-macos`, with a stubbed `limactl`) |
| `repository` | `hosted CI job` (`validate`) | `not claimed` | `not claimed` |

## Rehearsal records

The matrix cites the following single-machine rehearsals as `fixture only`.
They appear in the
[three-guest cluster rehearsal results](../tools/lab/cluster-results.md).
A record keeps what was observed, failures included. Other results in that
file are on revisions the matrix does not cite; the
[rehearsal map](lab.md#rehearsal-map) lists them all.

| Record | Revision | Families |
| --- | --- | --- |
| [Jellyfin and storage](../tools/lab/cluster-results.md#jellyfin-and-storage-on-21-december-2026) | `da9d88c63`, `920971249`, `046af31de`, `cb10a4974`, `d260cfb15` | `container`, `volume` |
| [Result at e9c6a447](../tools/lab/cluster-results.md#result-at-e9c6a447-single-machine-rehearsal) | `e9c6a447` | `cluster` |
| [Result at e48b202e](../tools/lab/cluster-results.md#result-at-e48b202e-single-machine-rehearsal) | `e48b202e` | `container` |
| [Result at 8d4053b0](../tools/lab/cluster-results.md#result-at-8d4053b0-single-machine-rehearsal) | `8d4053b0` | `daemon`, `cluster`, `project-network` |
| [Mesh and container rehearsal at 28c086b9](../tools/lab/cluster-results.md#historical-mesh-and-container-rehearsal-at-28c086b9) | `28c086b9` | `mesh`, `linux-mesh` |
| [Local names at 7fed6382](../tools/lab/cluster-results.md#local-names-at-7fed6382-single-machine-rehearsal) | `7fed6382` | `project-network` |
| [Ingress native case at 993d5a48](../tools/lab/cluster-results.md#ingress-native-case-at-993d5a48-single-machine-rehearsal) | `993d5a48` | `ingress` |
| [Control cut at ce1c50a2](../tools/lab/cluster-results.md#control-cut-and-journal-volume-at-ce1c50a2-single-machine-rehearsal) | `ce1c50a2` | `lease` |

These revisions were on pull request branches; the squashed commits on `main`
carry other SHAs. No record in this repository shows a run of the new core on
real Linux x86-64 or macOS hardware.

### Records of release 0.9

Release 0.9 has its own native records at tag `v0.9.0`: Apple guests under the
0.9 runner ([Apple VM driver](../src/core/compute/backends/vm/providers/apple/README.md#seen-on-real-hardware-in-09)) and
Android and iOS leases under the 0.9 providers
([mobile drivers](../src/core/compute/backends/mobile/guide.md#what-is-proven)). They show that an
approach works, not that the port does, so no cell cites them. Canaveral OS
has a lab run recorded by date without a revision ([Canaveral
OS](../src/os/README.md#evidence)); it has no coverage family and no cell.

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
trialled" (owner decision of 15 December 2026, in the
[decision log](architecture.md#decision-log)). Each row names one family,
one platform, the proof required and, where the decision allows one, the term
that also meets it. Every other family, and every other platform of these
families, ships as `preview: fixture evidence only`.

Only a `trial record` cell, or the alternative its row names, meets a required
proof. A fixture, hosted smoke test or guest boot alone cannot meet it.
All three Phase 0 installer trials can use clean VMs.
An unmet row blocks a final release. See [how it is checked](#how-it-is-checked).

| Family | Platform | Required proof | Also met by |
| --- | --- | --- | --- |
| `installer` | `linux-x86_64` | The single-node [installer trial](../src/apps/daemon/install/TRIAL.md) on a physical machine or a [clean Linux x86-64 VM](lab.md#phase-0-linux-installer-trial) with a guest reboot (D108) | |
| `installer` | `macos-arm64` | The same single-node trial on Apple silicon, including a [clean macOS 15+ VM](lab.md#phase-0-macos-installer-trial) with a guest reboot (D107) | |
| `installer` | `linux-arm64` | The same single-node trial on Linux arm64, including a [clean VM](lab.md#phase-0-linux-installer-trial) with a guest reboot (D108) | `builds, not trialled` |

## First-release acceptance

The table maps each acceptance item to the check that exercises it. The
[merge queue for #285](https://github.com/seventwo-studio/canaveral/actions/runs/49568691933)
ran the full suite on 15 December 2026. Job names below refer to that run
unless a row links a later trial. Hosted fixtures establish the behavior
they exercise. Native trials remain separate under [mandatory proof](#mandatory-proof).

The original local evidence was collected on 15 December 2026 on base
`6d1538b5`. The [local verification](#local-verification) section records
the later pass on base `241a12b8`. Updating the hosted results did not
repeat every command marked “Met locally”.

| Status | Items |
| --- | --- |
| Met by document | 12 |
| Met locally | 80 |
| Met on GitHub | 24 |
| Deferred by decision | 7 |
| Total | 123 |

Storage driver substitution is deferred to phase 4 (CVRL-108, D100).

The MCP fixture, the `core/tools` scope and the missing ownership row that
the final local pass reported were fixed after it, and the rows above were
rechecked at that fix. The [local verification](#local-verification) pass
fixed the drift this record also named: the moved `MAX_LEASE_CLAIM_ATTEMPTS` source, the
undeclared inputs and release-test declarations of the area map, and the old
crate paths in ownership.

| Issue | Acceptance item (shortened) | Status | Evidence |
| --- | --- | --- | --- |
| CVRL-89 | Cross-check against manifests, records, coverage and D19/D33/D50 | Met by document | [ownership](ownership.md) has a row for every crate, `src/core/api/tests/contract-probe` included |
| CVRL-89 | Every entry has one owner; no dual writers, cycles or duplicate paths | Met locally | `node tools/ci/check-boundaries.mjs`; `node --test tools/ci/check-boundaries.test.mjs` |
| CVRL-89 | One editable source; a new operation needs one definition, one handler and tests | Met locally | `cargo test -p canaveral-contract-probe`; `npm run check:generated`; [extending the core](extending.md) |
| CVRL-90 | First-release state reopens after restart with identical results | Met locally | `cargo test -p canaverald --test durable` (`nested_runtime_first_boot_and_restart`, `acknowledged_cli_writes_survive_sigkill`); `cargo test -p canaveral-store` |
| CVRL-90 | Malformed or unsupported formats are rejected | Met locally | `cargo test -p canaveral-store`; `cargo test -p canaveral-domain` (`command_roundtrip`) |
| CVRL-90 | Status, headers, errors, watch order and retries match the contract | Met locally | `cargo test -p canaverald --test http` (`exchanges::`); `cargo test -p canaveral-sdk --test exchanges` |
| CVRL-90 | Divergent receipts or replay results fail the test | Met locally | `node tools/release/goldens.mjs check`; the `*_golden` tests in `cargo test -p canaveral-domain` and `-p canaveral-store` |
| CVRL-90 | Operation IDs, encoding, nullability, permissions, retry IDs, ETags, streams | Met locally | `cargo test -p canaveral-sdk` (`contract`, `exchanges`); `contract_lint` in `cargo test -p canaveral-domain` |
| CVRL-91 | Decision: fragments live under `api/` | Met by document | [API contract](api-contract.md#owners-and-fragments); D85 |
| CVRL-91 | Decision: `canaverald --openapi` is a daemon probe | Met locally | `cargo test -p canaverald --test openapi`; D86 |
| CVRL-91 | Decision: `GET /api/v1/openapi.json` for signed-in callers, 401 otherwise | Met locally | `discovery_serves_the_contract_to_signed_in_callers` in `cargo test -p canaverald --test http`; D87 |
| CVRL-91 | Byte-identical builds with shuffled fragments; YAML and JSON agree | Met locally | `cargo test -p canaveral-api-gen` |
| CVRL-91 | Duplicates, conflicts, collisions and unresolved references refused with location | Met locally | `cargo test -p canaveral-api-gen` (fixtures `duplicate-*`, `unresolved-ref`, `orphan-*`, `unknown-extension`) |
| CVRL-91 | Generated bindings match the first-release contract; discovery added | Met locally | `cargo run --locked -p canaveral-api-gen -- check`; `cargo test -p canaveral-api --features server` |
| CVRL-91 | A generated operation compiles against a real handler; a wrong signature fails | Met locally | `cargo test -p canaverald --test generated_handler`; the `compile_fail` doctests in `cargo test -p canaveral-api --features server` |
| CVRL-92 | Command corpus replays across backends with equal state and receipts | Met locally | `cargo test -p canaveral-store`; `cargo test -p canaveral-domain` (`command_roundtrip`); `goldens.mjs check` |
| CVRL-92 | A rejection after an early staged change commits nothing | Met locally | `memory_proposal_rolls_back_after_writes` in `cargo test -p canaveral-domain` |
| CVRL-92 | Foreign record access fails to compile | Met locally | the `boundary_fixtures.rs` doctests in `cargo test -p canaveral-domain` |
| CVRL-92 | Leader loss and duplicate commands never apply twice | Met locally | `cargo test -p canaveral-store`; `three_daemons_grow_and_fence_lost_quorum` in `cargo test -p canaverald --test durable` |
| CVRL-93 | CI accepts the permitted graph and rejects seeded violations | Met locally | `node --test tools/ci/check-boundaries.test.mjs` (the seeded cases, with `cargo` on `PATH`) |
| CVRL-93 | A boundary input change selects enforcement on a scoped pull request | Met locally | "a change to a boundary input always runs boundary enforcement" in `node --test tools/ci/workflow-startup.test.mjs` |
| CVRL-93 | A fragment change selects contract, Rust, SDK and docs checks; stale output fails | Met locally | "a contract change selects the contract, Rust, SDK and documentation checks" in `node --test tools/ci/*.test.mjs`; `npm run check:generated` |
| CVRL-94 | Full actor matrix and replay after revocation | Met locally | `contract_lint` and `receipts_replay_after_their_target_is_revoked_but_not_after_the_actor_is` in `cargo test -p canaveral-domain` |
| CVRL-94 | Foreign and missing resources stay indistinguishable | Met locally | `foreign_and_missing_tenants_are_indistinguishable` in `cargo test -p canaveral-domain` |
| CVRL-94 | Expired, wrong-project and stale lease grants fail; no secret in diagnostics | Met locally | `cargo test -p canaveral-domain`; `cargo test -p canaveral-domain-identity` |
| CVRL-94 | Slice validated against the contract; no duplicate lists; denial and recovery | Met locally | `npm run check:generated` (single-source guard); `cargo test -p canaverald --test http` `openapi_conformance` |
| CVRL-95 | Placement, exhaustion, reservations, partition, restart and lease model suites | Met on GitHub | the TLA+ jobs `core/lease-proofs`, `core/lease-projection`, `core/lease-mutations`, `core/lease-witnesses` (the Rust parts pass in `cargo test -p canaveral-domain` and `-p canaveral-domain-cluster`) |
| CVRL-95 | No double spend, stale renewal or replacement without exclusion evidence | Met locally | `remote_reserve_with_a_lost_reply_never_charges_twice` and the cluster tests in `cargo test -p canaveral-domain` |
| CVRL-95 | Slice validated against the contract | Met locally | `npm run check:generated` (single-source guard); `cargo test -p canaverald --test http` `openapi_conformance` |
| CVRL-96 | Grow while attached, stale ledger, restart cleanup, digest mismatch with fake ports | Met locally | `cargo test -p canaveral-domain` (storage apply tests); `cargo test -p canaveral-image-cache` |
| CVRL-96 | No premature charge release or second writer | Met locally | `cargo test -p canaveral-domain`; `cargo test -p canaveral-volume` |
| CVRL-96 | Storage and cache inventories run independently | Met locally | `cargo test -p canaveral-volume` (44 passed); `cargo test -p canaveral-image-cache` (50 passed) |
| CVRL-96 | Slice validated against the contract | Met locally | `npm run check:generated` (single-source guard); `cargo test -p canaverald --test http` `openapi_conformance` |
| CVRL-97 | Fake and driver suites: uncertain start, stale permit, watchdog, restart, stop | Met on GitHub | `core/vm-driver`, `core/host-supervisor` |
| CVRL-97 | No unowned kill or duplicate boot | Met on GitHub | `core/vm-driver`, `core/host-supervisor` |
| CVRL-97 | Guest and sandbox fixtures verify isolation and lifecycle | Met on GitHub | `core/vm-firecracker`, `core/capability-agent` |
| CVRL-97 | Slice validated against the contract | Met locally | `npm run check:generated` (single-source guard); `cargo test -p canaverald --test http` `openapi_conformance`; `compute_vm` in the same suite |
| CVRL-98 | Partial start, lost reply, failed health check, exit, stale stop proof, tail expiry | Met locally | `remote_service_tests::lane_failures` in `cargo test -p canaveral-domain` |
| CVRL-98 | Failed readiness withdraws traffic without restart | Met locally | `remote_probe_failures_withdraw_endpoints_without_a_new_offer` in `cargo test -p canaveral-domain` |
| CVRL-98 | No replacement before exclusion; no tail bytes in state, snapshots or logs | Met on GitHub | `core/container`, `core/foundation` (the output tail tests are in the daemon library suite) |
| CVRL-98 | Slice validated against the contract | Met locally | `npm run check:generated` (single-source guard); `cargo test -p canaverald --test http` `openapi_conformance` |
| CVRL-99 | Cross-project denial, reordered revisions, expiry, address reuse, crash recovery | Met on GitHub | `core/project-network`, `core/mesh-control` |
| CVRL-99 | Mesh and project-network suites pass | Met on GitHub | `core/mesh-control`, `core/project-network`, `core/linux-mesh-wire`, `core/macos-mesh-wire` |
| CVRL-99 | Stale endpoint data never restores a withdrawn binding | Met locally | `remote_resumed_evidence_advances_the_endpoint_revision_at_the_same_clock` in `cargo test -p canaveral-domain` |
| CVRL-99 | Slice validated against the contract | Met locally | `npm run check:generated` (single-source guard); `cargo test -p canaverald --test http` `openapi_conformance` |
| CVRL-100 | Fake clocks and authority fixtures | Met locally | `hostname::` and `ingress::` in `cargo test -p canaverald --test http` |
| CVRL-100 | Unauthorised publication, stale generations and late acknowledgements refused | Met locally | `publication_rechecks_permission_before_replay` and `ingress::` in `cargo test -p canaverald --test http` |
| CVRL-100 | Restart after an uncertain order preserves budgets | Met locally | `hostname_claim_verifies_replays_hides_and_withdraws_via_http` in the same suite; the hostname tests in `cargo test -p canaveral-domain` |
| CVRL-100 | Listeners stop on expiry; plaintext never enters replicated records | Met on GitHub | `core/host-executor-native`, `core/foundation` |
| CVRL-100 | Slice validated against the contract | Met locally | `npm run check:generated` (single-source guard); `cargo test -p canaverald --test http` `openapi_conformance` |
| CVRL-101 | Decision: Environment keeps the shared quota | Met by document | D89 in the [decision log](architecture.md#decision-log) |
| CVRL-101 | Fairness, ID reuse, cancel versus grant, late heartbeat, restart during cleanup | Met locally | `ephemeral_lifecycle_commands_bind_one_generation_and_replay_after_eviction` and the ephemeral tests in `cargo test -p canaveral-domain`; `ephemeral::` in `cargo test -p canaverald --test http` |
| CVRL-101 | Stale generations never affect successors | Met locally | the same tests |
| CVRL-101 | Capacity releases once after evidence; unsupported configurations refuse | Met locally | `cargo test -p canaveral-domain` |
| CVRL-101 | Slice validated against the contract | Met locally | `npm run check:generated` (single-source guard); `cargo test -p canaverald --test http` `openapi_conformance` |
| CVRL-102 | Negotiation, file, terminal, display and fallback fixtures | Met on GitHub | `core/capability-agent`, `core/linux-agent` |
| CVRL-102 | Unsupported operations fail before dispatch; revoked targets fail closed | Met locally | `cargo test -p canaveral-domain-access` (89 passed); `capability_routes::` in `cargo test -p canaverald --test http` |
| CVRL-102 | Contract coverage kept apart from actual guest support | Met by document | [capabilities](../src/core/access/capabilities/guide.md), [evidence matrix](evidence.md#matrix) |
| CVRL-102 | Slice validated against the contract | Met locally | `cargo test -p canaverald --test http` passes, `mcp_protocol_negotiation_and_framing` included; the MCP tool fixture caps pointer `buttons` at 127, the RFB adapter limit |
| CVRL-103 | Decision: services run in one lane, remote placement | Met by document | D88; [permanent resources](../src/core/compute/README.md) |
| CVRL-103 | Decision: virtual machines keep local self-placement | Deferred by decision | lead default, D100 |
| CVRL-103 | Local and remote failures: stale grants, partial reservations, lost replies | Met locally | `remote_service_tests::lane_failures` in `cargo test -p canaveral-domain` |
| CVRL-103 | Atomic rollback, no second writer, no duplicate execution | Met locally | the same tests; `memory_proposal_rolls_back_after_writes` |
| CVRL-103 | Tests and coverage map updated; coverage check green | Met locally | `node tools/ci/check-coverage.mjs` and `--sources` pass; `core/tools` declares the `foundation` area its compile seed reads |
| CVRL-104 | Decision: ingress permission keeps D46 | Deferred by decision | lead default, D100 |
| CVRL-104 | Decision: service DNS across several voters deferred | Deferred by decision | lead default, D100 |
| CVRL-104 | Ready, unready, replaced and partitioned replicas through resolver and listener | Met on GitHub | `core/project-network`, `core/host-executor-native` |
| CVRL-104 | No stale listener reuse or traffic after deadline | Met on GitHub | `core/host-executor-native` |
| CVRL-104 | Wrong-project claims fail | Met locally | `ingress::` and `hostname::` in `cargo test -p canaverald --test http` |
| CVRL-104 | Replaying a committed observation gives identical projection and withdrawal | Met locally | `remote_scale_down_retires_from_the_highest_ordinal_after_replayed_commands` and the endpoint tests in `cargo test -p canaveral-domain` |
| CVRL-105 | Decision: Identity slice S11 moves into this issue | Deferred by decision | lead default, D101 |
| CVRL-105 | Decision: capability targets lease-only for 0.10 | Deferred by decision | D102 |
| CVRL-105 | Startup fixtures plus restart, CLI, watch, SDK, Console and MCP contracts | Met locally | `cargo test -p canaverald --test durable`; `cargo test -p canaverald --test http` passes, `mcp_protocol_negotiation_and_framing` included |
| CVRL-105 | One node daemon serves the first-release API | Met locally | `cargo test -p canaverald --test durable`; `cargo test -p canaverald --test http` passes, `mcp_protocol_negotiation_and_framing` included |
| CVRL-105 | No embedded client and no policy branches in startup or transport | Met locally | "a seeded daemon link to a client and an HTTP client fails" in `node --test tools/ci/check-boundaries.test.mjs` |
| CVRL-105 | Offline probe and HTTP route return the build bytes, once, as JSON | Met locally | `cargo test -p canaverald --test openapi`; `offline_and_http_discovery_match_on_loopback` in `--test durable` |
| CVRL-105 | A missing or duplicate handler fails; independent HTTP fixtures | Met locally | `owner_groups_match_fragments`; `cargo test -p canaverald --test http` passes, `mcp_protocol_negotiation_and_framing` included |
| CVRL-106 | Decision: SDK routes and methods generated from the contract | Met locally | `cargo run --locked -p canaveral-sdk-codegen -- --check`; D98 |
| CVRL-106 | Decision: the SDK owns its types; `canaveral-api` is server-only | Met by document | D98; [API contract](api-contract.md#one-rust-sdk) |
| CVRL-106 | Decision: no Windows client in the first release | Deferred by decision | lead default, D103 |
| CVRL-106 | Every operation has a typed entry point; CI compares surfaces | Met locally | `an_operation_without_an_sdk_method_is_reported` in `cargo test -p canaveral-sdk --test contract` (one SDK, D72) |
| CVRL-106 | SDK method gaps covered; missing operations fail; reference has the same IDs | Met locally | `cargo test -p canaveral-sdk --test contract` (`the_reference_lists_the_operations_of_the_routes`) |
| CVRL-106 | Shared fixtures across clients; real CLI and MCP against the daemon | Met locally | the CLI exchanges (`cargo test -p canaveral-cli`) and `cargo test -p canaverald --test http` passes, `mcp_protocol_negotiation_and_framing` included. Browser and Node consumers went with D72 and D73 |
| CVRL-106 | CLI and MCP have no store, driver or apply dependency; no client in the daemon | Met locally | `node tools/ci/check-boundaries.mjs` |
| CVRL-108 | Decision: owners are modules first, crates last | Met by document | D83 |
| CVRL-108 | Decision: owner order enforced in CI | Met locally | `npm run check:boundaries` passes. `--complete` still reports 22 module exceptions (down from 25), two persistence exceptions, five record-layout entries and the incomplete module conversions. |
| CVRL-108 | Decision: `canaveral-storage` renamed `canaveral-volume` | Met by document | D80; `src/core/storage/volumes` |
| CVRL-108 | All eight owner suites pass independently | Met locally | Separate `cargo test -p canaveral-domain-<owner> --locked` runs passed for Access, Cluster, Compute, Container, Environment, Identity, Network and Storage. |
| CVRL-108 | Compute substitution through composition | Met locally | `cargo test -p canaverald --lib composition_can_substitute_the_vm_driver --locked` registers the fake through the same composition function as the VM adapter tests, proves the first dispatch committed, and compares peer-owner records. Storage substitution is deferred to phase 4 (D100). |
| CVRL-108 | Forbidden import, cycle, client embed and removed capability mapping fail CI | Met locally | `node --test tools/ci/check-boundaries.test.mjs`; `node --test tools/ci/check-coverage.test.mjs` |
| CVRL-108 | Coverage and affected platform jobs remain required | Met locally | `node tools/ci/check-coverage.mjs --sources` passes |
| CVRL-108 | The test operation needs no registry edit; stale or manual edits fail | Met locally | `cargo test -p canaveral-contract-probe`; `npm run check:generated` |
| CVRL-108 | No unused duplicate paths; installer and test-only consumers build | Met on GitHub | [Linux installer](https://github.com/seventwo-studio/canaveral/actions/runs/49568691933/job/152628024697), [macOS installer](https://github.com/seventwo-studio/canaveral/actions/runs/49568691933/job/152628024729) and [repository tools](https://github.com/seventwo-studio/canaveral/actions/runs/49568691933/job/152628025052) passed alongside the local workspace tests. |
| CVRL-109 | Decision: the quarantine list is empty | Met locally | `quarantine: []` in `tools/ci/quarantine.yaml`, read by `node tools/ci/check-coverage.mjs` |
| CVRL-109 | Decision: mandatory evidence is the single-node install | Met by document | [mandatory proof](evidence.md#mandatory-proof); D91 |
| CVRL-109 | Decision: the validation timing medians move here | Met on GitHub | [Five-run medians](testing.md#hosted-timing-samples) met all targets. Draft 0:56, ready 2:56, queue 13:35 and verified main 0:22. |
| CVRL-109 | Required CI and coverage pass | Met on GitHub | [Coverage and validation](https://github.com/seventwo-studio/canaveral/actions/runs/49568691933/job/152627926742) and [ci-required](https://github.com/seventwo-studio/canaveral/actions/runs/49568691933/job/152638448175) passed. |
| CVRL-109 | Restart, loss, fencing and isolation regressions pass | Met locally | `cargo test -p canaverald --test durable` (26 passed); `cargo test -p canaveral-store` (226 passed) |
| CVRL-109 | Every responsibility, trial, unsupported capability and retired path accounted for | Met by document | [disposition](disposition.md) has no unmatched row; [ownership](ownership.md) has a row for every crate |
| CVRL-109 | Missing mandatory proof blocks acceptance | Met locally | `node tools/ci/check-evidence.mjs --release 0.10.0` exits 1 with three blockers; `node --test tools/ci/check-evidence.test.mjs` |
| CVRL-109 | Clean builds, matching offline and HTTP discovery, SDK operations versus contract | Met locally | `offline_and_http_discovery_match_on_loopback`; `cargo test -p canaveral-sdk --test contract`; [extending the core](extending.md) demonstrates one operation |
| CVRL-117 | Each builder runs without `coordination/` | Met locally | `git grep coordination/ -- tools` finds nothing |
| CVRL-117 | A built Linux image boots and the agent answers | Met on GitHub | [Desktop and browser boot](https://github.com/seventwo-studio/canaveral/actions/runs/49614162163) on main at `4873fb7c`. Both guests passed the [session probe](../src/core/compute/backends/vm/guest-agent/tests/support/session_probe.rs), which requires a successful `files.stat` reply. Chromium, Firefox and WebKit each rendered all 6,144 expected pixels. |
| CVRL-117 | `src/os/README.md` and `docs/images.md` describe the new inputs | Met by document | [Canaveral OS](../src/os/README.md), [images](images.md) |
| CVRL-122 | Median targets over five real runs | Met on GitHub | [Five-run medians](testing.md#hosted-timing-samples) met all targets. Draft 0:56, ready 2:56, queue 13:35 and verified main 0:22. |
| CVRL-122 | No `schedule` trigger and no deleted path | Met locally | `git grep schedule: -- .github/workflows` finds nothing; `node --test tools/ci/workflow-startup.test.mjs` |
| CVRL-122 | Planner, gate, coverage, workflow-startup tests and actionlint pass | Met on GitHub | [Draft validation](https://github.com/seventwo-studio/canaveral/actions/runs/49590936165) ran the combined Node suite, source coverage and workflow lint. The queue checks compiled inventories. |
| CVRL-122 | Docs-only, single-crate and shared-input pull requests select the right jobs | Met on GitHub | [Planner output and job lists](testing.md#hosted-planner-results) for [#288](https://github.com/seventwo-studio/canaveral/actions/runs/49578033733), [#287](https://github.com/seventwo-studio/canaveral/actions/runs/49577879886) and [#286](https://github.com/seventwo-studio/canaveral/actions/runs/49577665036) |
| CVRL-123 | Decision: forward migration from 0.10.0; goldens frozen at `0.10.0-rc.1` | Met locally | `node tools/release/goldens.mjs check` (frozen at [v0.10.0-rc.1](https://github.com/seventwo-studio/canaveral/releases/tag/v0.10.0-rc.1)) |
| CVRL-123 | Decision: single-node support bar | Met by document | [releasing](releasing.md#what-a-release-contains); `tools/release/support.json`; D91 |
| CVRL-123 | Decision: ad-hoc signed candidates; a final release refused | Met locally | `node --test tools/release/*.test.mjs`; the local `describe` recorded `adhoc` |
| CVRL-123 | Decision: an administrator's tag is enough | Met locally | "release workflows keep write access in the publish job" in `workflow-startup.test.mjs`; `candidate.test.mjs` |
| CVRL-123 | Decision: one shared workspace version | Met locally | `node tools/release/cli.mjs version --workspace` prints `0.10.0-rc.1` |
| CVRL-123 | A dry run produces and verifies every artifact, signature, attestation and SBOM | Met on GitHub | [Dry run 49637704521](https://github.com/seventwo-studio/canaveral/actions/runs/49637704521) verified the candidate provenance, checked the notes, signed and verified `SHA256SUMS` and uploaded the [release files as a workflow artifact](releasing.md#hosted-rehearsal). All eight file checksums passed, including three SBOMs. Publication and postcheck stayed off. |
| CVRL-123 | Interrupting at each stage and rerunning converges or refuses | Met locally | `node --test tools/release/publish.test.mjs`; the local publish rerun reported the release unchanged |
| CVRL-123 | Every artifact was started and health-checked before a stable name | Met on GitHub | [Candidate 49635020083](https://github.com/seventwo-studio/canaveral/actions/runs/49635020083) at `5ea4e998` passed installation, version checks, sign-in, restart and uninstall on all three native runners. No earlier core version was available for an upgrade trial. The run attested the artifacts and recorded the candidate. |
| CVRL-124 | actionlint with ShellCheck passes on every workflow | Met locally | `actionlint -shellcheck=shellcheck` |
| CVRL-124 | Every action pin carries its version; the Renovate config validates | Met locally | `node --test tools/ci/workflow-startup.test.mjs tools/ci/renovate.test.mjs` |
| CVRL-124 | A queue run after a lockfile change restores a warm cache | Met on GitHub | After #286 changed `Cargo.lock`, [main at `bc421a56`](https://github.com/seventwo-studio/canaveral/actions/runs/49582407154/job/152677435928) saved the Linux domain and store build cache. [The next candidate after the refresh](https://github.com/seventwo-studio/canaveral/actions/runs/49610058905/job/152776657328) restored 250,577,325 bytes with an exact key match, including the lockfile hash beginning `b7c1bf77`. |
| CVRL-124 | A manual core soak completes both platform legs | Met on GitHub | [Manual soak](https://github.com/seventwo-studio/canaveral/actions/runs/49595349488) at `11158dbd`. Linux passed in 32:41, macOS in 35:32 and the lease protocol in 1:03. |
| CVRL-125 | The workflow token reads `read` and `false` | Met on GitHub | The repository Actions API returned `default_workflow_permissions: read` and `can_approve_pull_request_reviews: false` on 15 December 2026. |
| CVRL-125 | A workflow change cannot merge without code-owner review | Deferred by decision | D95: code-owner review stays advisory |
| CVRL-125 | A deliberately failed run produces the chosen notification | Met on GitHub | The [expected failure](https://github.com/seventwo-studio/canaveral/actions/runs/49595668274) at 16:55:56 UTC produced a matching GitHub notification at 16:56:18 UTC. The test branch was removed. |

On 15 December 2026 the owner deferred the organization Actions allowlist and enterprise secret scanning and push protection to CVRL-145. These settings require owner action and do not block CVRL-125.

Done in Linear, with no open item: CVRL-113, CVRL-114, CVRL-115, CVRL-116, CVRL-118, CVRL-119, CVRL-120, CVRL-121, CVRL-126, CVRL-127, CVRL-128, CVRL-129, CVRL-130, CVRL-131, CVRL-132, CVRL-133.

Outside the project's acceptance: the Console plan in [the Console](../src/apps/console/guide.md).

## Delayed quorum renewal (CVRL-142)

On 16 December 2026, [one GitHub-hosted Ubuntu 24.04 job](https://github.com/seventwo-studio/canaveral/actions/runs/49773253359/job/153337133771)
passed **200 of 200** repetitions of the daemon test
`delayed_quorum_does_not_drop_mtls_renewals_or_release_the_active_writer`
at `2dfbee23c4956315e28ab47901575100d86c90ac` (attempt 1, seed 9077).
The job built the test binary once and ran 100 pairs of independent processes
on four CPUs. Each process had to exit successfully and report exactly one
passing test with the expected name. The step took 24 min 47 s including
compilation. For repetitions 191–200 an extra worker consumed 98.7–99.0% of
one CPU, sampled before and after each pair.

The hosted failure did not recur. In a separate local experiment, delaying a
recovery timer wake by 60 ms made the check before `5f5801a3` refuse renewal
with `ClockUnavailable`. The current check sampled the advancing clock again
and signed the renewal. This reproduces a possible cause. The original queue
logs lacked the failure detail needed to confirm it.

## Local verification

The product-area move at `9238d2db` passed 2,520 workspace tests including
doctests, 198 tooling tests and 358 CI tests in a clean checkout. Compiled
coverage verified 1,925 capabilities and retained six declared lease gaps.
Both lockfiles and the OpenAPI JSON matched `5ea4e998`. All 113 generated
SDK method signatures matched. The [image run](https://github.com/seventwo-studio/canaveral/actions/runs/49635229158)
booted both guests and confirmed the handshake and `files.stat` in each.
Chromium, Firefox and WebKit each rendered 6,144 expected pixels.

### Historical pass

This historical pass predates the fixes in #285. The [daemon suite](https://github.com/seventwo-studio/canaveral/actions/runs/49568691933/job/152628024191) and [repository checks](https://github.com/seventwo-studio/canaveral/actions/runs/49568691933/job/152628025052) subsequently passed. See [first-release acceptance](#first-release-acceptance) for current results.

The local pass ran on 15 December 2026 on base
`241a12b8` with the drift fixes of the commit that adds this section. That
commit changes no crate source, test, golden or contract, so the record holds
for its tree. It ran on one Apple M4 Max (14 cores, 36 GiB) under macOS
27.2.1, with Rust 1.99.1 for the workspace and 1.100.1 for the Console, Node
26.13.0, Swift 6.4.2, ShellCheck 0.12.0 and actionlint 1.7.12. Cargo ran with
`--locked -j 3` on a warm build folder, so compile times are not cold-build
times. These local checks supplied no installer trial record.

| Command | Result | Duration |
| --- | --- | --- |
| `node tools/release/goldens.mjs check`, first and last | pass: 18 goldens match the manifest frozen at `v0.10.0-rc.1` | under 1 s |
| `cargo fmt --all --check` | pass | 2 s |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | pass | 33 s |
| `cargo check --workspace --all-targets --locked` | pass | 23 s |
| `cargo check --workspace --all-targets --locked --target x86_64-unknown-linux-gnu` | not run: `ring` needs `x86_64-linux-gnu-gcc`, so it needs Linux | 3 s |
| `cargo test --workspace --locked --no-fail-fast` | fail: 2,511 passed, 1 failed, 10 ignored; the failure is `capability_routes::rfb::mcp::mcp_protocol_negotiation_and_framing` (below) | 10 min |
| `cargo test -p canaveral-domain --doc --locked` | pass | 15 s |
| CVRL-90 corpus: `memory_store_matches_the_first_release_transcript`; store `replay` (9 tests); http `exchange`; SDK and CLI `exchanges`; durable `first_release_exchanges_survive_sigkill_and_restart` | pass | 51 s |
| Goldens: `current_frame_golden`, `raft_log_entry_golden`, `first_release_snapshot_is_byte_stable`, `first_release_records_are_stable` | pass | 1 s |
| Node journal goldens (supervisor, container, mesh, volume and image cache) | pass, in the crate runs below and the workspace run | in those runs |
| `cargo test -p canaverald --test durable` (restart, loss, fencing, `three_daemons_grow_and_fence_lost_quorum`, `offline_and_http_discovery_match_on_loopback`) | pass: 26 passed, 1 ignored | 19 s |
| `cargo test -p canaverald --test http` (`tenant_matrix`, `revoke_during_watch`, `capability_routes`, `discovery`, `openapi_conformance`) | fail: 217 passed, 1 failed (the MCP test); every other named family passes | 44 s |
| Store `tls_processes` | pass: 16 passed, 1 ignored | 8 s |
| Daemon `renewal` tests (`-p canaverald --bins renewal`) | pass: 25 passed | 33 s |
| Store `loss_` and `renewal_` families | pass: 32 passed | 12 s |
| `forgetting_never_touches_what_the_next_holder_made` (`canaveral-mobile`), 20 runs | pass 20 of 20 | 10 s |
| `delayed_quorum_does_not_drop_mtls_renewals_or_release_the_active_writer` (daemon binary), 20 runs | pass 20 of 20 | 4 min |
| `loss_commit_frontier_survives_sigkill_before_local_apply`, 50 runs | pass 50 of 50 | 6 min |
| `seeded_crash_soak` with `--ignored` | pass | 17 s |
| `kill_during_snapshot_publication_and_purge` and `ephemeral_admission_skips_blocked_head_and_scales` (which runs `measure_admission_at_scale`) | pass; neither is ignored, both ran in the workspace run too | 5 s |
| `cargo test -p canaveral-vm --features testing --lib --test contract --test apple_driver` | pass: 56 passed | 3 s |
| `cargo test` of `canaveral-supervisor` (`--all-targets`), `canaveral-container`, `canaveral-agent`, `canaveral-capability`, `canaveral-image-cache`, `canaveral-volume` and `canaveral-contract-probe` | pass: 80, 104, 92, 13, 50, 44 and 11 passed | 2 min 41 s |
| `cargo test -p canaverald --test generated_handler` | pass | 1 s |
| `cargo test -p canaverald --lib composition_can_substitute_the_vm_driver --locked` | pass: the shared VM composition seam dispatches the committed VM without changing its peer owners’ records | |
| `cargo test -p canaveral-api --doc --features server` | pass | 7 s |
| `cargo test -p canaveral-sdk --test contract` (the SDK contract and reference test) | pass | 17 s |
| `cargo run -p canaveral-api-gen -- check`; `cargo run -p canaveral-sdk-codegen -- --check`; `npm run check:generated`; `node tools/ci/dependency-graph.mjs --check`; then `git status --porcelain` | pass: nothing regenerated | 4 s |
| `npm --prefix tools/ci ci --offline`, then `node --test tools/ci/*.test.mjs` | fail: 274 passed, 1 failed ("checked-in validation separates draft feedback and cannot skip the required gate") | 12 s |
| `node tools/ci/check-coverage.mjs` | fail: its JavaScript inventory stops on the same test. With that one failure counted as a pass, the map reports no unmapped capability, no stale test and no stale command, and the quarantine is empty | 45 s |
| `node tools/ci/check-coverage.mjs --sources` | fail: the `core/tools` scope (above) | 1 s |
| `npm run test:tools` | pass | 19 s |
| `npm run check:no-python` | pass | under 1 s |
| `npm run check:boundaries` and `-- --report` | pass | 3 s |
| `npm run check:boundaries -- --complete` | fail, as expected while CVRL-92 and CVRL-108 keep their listed exceptions: 22 module, two persistence and five record-layout exceptions remain after the owner lifts | 2 s |
| `node tools/ci/check-evidence.mjs` | pass; it prints three release blockers: the installer proofs on Linux x86-64, macOS arm64 and Linux arm64 have no trial record | under 1 s |
| `node tools/ci/check-links.mjs` | pass | under 1 s |
| `node --test tools/lab/lab.test.mjs` | pass | 38 s |
| `node --test tools/build/linux-guest-builder/*.test.mjs` | pass | under 1 s |
| `node --test tools/release/*.test.mjs` and `node --test tools/release/sign-macos.test.mjs` | pass | 1 s |
| `shellcheck tools/release/install.sh`; `actionlint -shellcheck=shellcheck` | pass | 1 s |
| `swift build` and `swift test` in `src/core/compute/backends/vm/providers/apple/helper` (no signing, no VM boot) | pass: 183 tests (69 helper, 114 core) | 29 s |
| Console: `cargo fmt --check`; `cargo clippy --all-targets --locked -- -D warnings`; `cargo test --all-targets --locked` | pass: 215 passed, not launched | 43 s |
| `cargo deny --locked check`, root and Console | not run: `cargo-deny` is not installed here | |
| `src/core/cluster/models/lease/check.sh fast` (and full, mutations, witnesses) | not run: TLC is not cached and its build needs Apache Ant and a download | |
| Release package dry run for macos-arm64 with the ad-hoc signature | not run: `cli.mjs package` needs release builds of a clean checkout of the commit it packages; the ledger above records the run at `6d1538b5` | |
| `CANAVERAL_TEST_SEED=1729 bash tools/ci/repeat-tests.sh` | not run: about 50 minutes; the soak it ends with and the store and daemon suites it repeats ran above | |

The planner, `node tools/ci/ci-plan.mjs <sha>^ <sha>`, on three commits of
this branch:

| Commit | Kind | Selected |
| --- | --- | --- |
| `37d3f29a` | documents only | no core job; `validate` and `workflow-lint` |
| `3e5abb80` | one crate (`canaverald`) | `foundation`, `foundation-store`, `host-executor-native`, `linux-mesh-wire`, `lab-linux`, `lab-macos`, `installer`, `installer-no-default`, `installer-windows`, `mcp` and `tools` |
| `46a7800e` | shared inputs (`Cargo.lock`, `validate.yaml`) | the full suite: `validate.yaml` is a global input |

Failures observed in this pass and subsequently fixed in #285:

- `capability_routes::rfb::mcp::mcp_protocol_negotiation_and_framing`
  (`src/apps/daemon/tests/http/capability_routes/mcp.rs:654`): the MCP
  tool list differs from `src/apps/daemon/tests/fixtures/mcp-tools.json`.
  It is deterministic, with no seed.
- The scope check: `core/tools` runs `node --test
  tools/ci/check-boundaries.test.mjs`, which runs the compile seed of
  `tools/ci/check-boundaries.mjs`, a `cargo check -p canaveral-domain`, and no
  area of `core/tools` holds that crate. Both remedies at hand change job
  selection: a `tooling` Cargo selector makes `core/tools` a Rust job, and
  the `foundation` area widens when it runs.

Outside this historical local pass:

- the Linux runtime suites and the Linux cross-check;
- the privileged Linux fixtures (container, project network, host executor,
  Firecracker and KVM);
- the Linux mesh wire suites;
- the hosted checklist items: merge queue runs, the release-candidate
  dispatch, the core soak workflow and timing medians;
- real-hardware trials of every platform;
- the image boot.
