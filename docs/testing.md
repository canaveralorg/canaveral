# Core testing

Every functional pull request adds or extends tests and the
[coverage map](../tools/ci/coverage.yaml). Add the smallest test that
exercises the changed behavior and test across a boundary when the contract
crosses one. Include authorization denials, retry and recovery paths where
they apply. The test must run on each supported platform in full validation,
which every merge queue candidate passes (see [the pipeline](#the-pipeline)).
The foundation daemon and store currently target Linux and macOS.

## The pipeline

Validation covers the new core only. It was suspended on 2026-12-14 while
release 0.9 was removed, then rebuilt without the 0.9 jobs. Release 0.9 and
its workflows stay readable at tag `v0.9.0`. No workflow runs on a schedule
or deploys. Only the [Release](../.github/workflows/release.yaml) workflow
publishes, when an administrator pushes an annotated `v*` tag; it is outside
validation and `ci-required` never waits for it.

| Stage | What runs | Reports |
| --- | --- | --- |
| Draft pull request | Lint, boundaries, the planner, gate and checker tests, and source coverage | `ci-draft` |
| Ready pull request | The same checks, then a smoke test of the built CLI when a crate is affected | `ci-required`, which admits it to the queue |
| Merge queue candidate | Every job, once for each candidate | `ci-required`, which merges it |
| Push to `main` | A lookup of the queue result for the exact SHA. The jobs that save a shared cache also run when one of its keys changed. | Verification summary |
| Manual | [Validate Canaveral](../.github/workflows/validate.yaml) for a full run, [Canaveral core soak](../.github/workflows/core-soak.yaml) for a full run with repeated and extended suites, [Linux images](../.github/workflows/linux-images.yaml) to build and boot the desktop and browser images (not gating) | The dispatched run |
| Manual and tag, release | [Release candidate](../.github/workflows/release-candidate.yaml), dispatched by hand, builds each target, packages, verifies, runs the install trial and attests the candidate. Pushing an administrator's annotated `v*` tag runs [Release](../.github/workflows/release.yaml), which verifies, signs and publishes that candidate and installs it again; a dispatch of it is a dry run. Neither is part of validation and the gate reads neither. See [releasing](releasing.md#promote-and-publish-a-candidate). | The dispatched or tag run, its artifacts and the published release |

A missing, renamed, skipped or failed job fails the gate. See
[required CI](#required-ci-and-draft-feedback) for the rules of each stage.

`PR message policy` checks the title and commit subjects, and `pr-description`
checks the description. Both metadata checks run on opening, editing,
reopening, pushing to or marking a pull request ready, including for drafts.
They run separately from validation and are outside `ci-required`. The ruleset
requires `pr-description` next to `ci-required`, so a pull request with an
incomplete description cannot enter the queue.
`pr-description` reads the description from the event that started it, so a
re-run of an older run checks the older text. Edit the description to check
it again.

## Evidence by layer

| Layer | What it proves | Where it runs |
| --- | --- | --- |
| Unit | Pure domain invariants, parsing and validation, credential handling, and adapter limits. Use prepared IDs, inputs and timestamps. | Core foundation, Linux and macOS |
| HTTP contract | The daemon's methods and paths match OpenAPI. Every operation has live response checks for status, headers and schema. Exercise every stable error code, including injected store failures and handshake refusals. The domain contract test also checks every documented problem and event schema with representative values. | Core foundation |
| Tenant and authorization matrix | Drive the OpenAPI actor scopes through domain policy and the running router. Exercise the operator, organisation and project owners, members, viewers, keys, unrelated tenants, anonymous callers and expired or revoked credentials. Compare missing and hidden responses byte for byte. | Core foundation |
| Deterministic simulation | Run the same prepared commands against memory and SQLite with the same logical clock. Assert receipts, changes, retention, role transitions and restart invariants. Extend this layer for mesh and cluster partitions, delayed and reordered messages, and loss of a leader. | Core foundation and future package jobs |
| Multi-process integration | Start the real `canaverald` executable on loopback with an ephemeral port and isolated state. Drive it with the real CLI and prove that acknowledged writes survive kill and restart. Wait for structured readiness and verify the restarted state independently. | Core foundation |
| Installer | Use a fake root and service manager to verify install, repair, upgrade and rollback, permissions, bootstrap credential delivery and removal. Run the daemon separately to check the contract at the service boundary. | Core installer on Linux and macOS. Windows runs CLI feature gating and unsupported-platform checks. |
| Model checking | Run bounded TLA+ configurations for node and lease protocols. Check invariants for fencing and forced recovery, and keep counterexamples as replayable regressions. | Core lease protocol model, Linux. Seven jobs run proofs, loss composition, joint lease composition and signing, projections, mutations and witnesses. |
| Privileged Linux | Exercise container and ingress paths in disposable network namespaces. Run the installed supervisor lifecycle and two-voter split with KVM. | Hosted Linux host executor and foundation jobs. See the [Linux rehearsal lab](lab.md) for multi-guest trials. |
| Hardware trials | Record real boot, guest isolation, host loss, suspend and resume, partition, failover timing and storage writer exclusion as specified in the architecture. | Explicit trials on real Linux and Apple hardware, recorded separately from CI coverage |

Standard fully virtualized `ubuntu-24.04` runners provide passwordless
`sudo` and the namespace tooling. Nested virtualization on GitHub-hosted
runners is experimental and GitHub provides no availability or stability
guarantee. The [installed supervisor fixture](../tools/ci/check-protected-vm-lifecycle.sh)
reports a missing `/dev/kvm` and fails the required split step in that case.
See [GitHub-hosted runner support](https://docs.github.com/en/actions/concepts/runners/github-hosted-runners)
and [Ubuntu 24.04 runner image](https://github.com/actions/runner-images/blob/main/images/ubuntu/Ubuntu2404-Readme.md).

The installed split first requires both original guests to outlive their
ordinary leases. Before reconnecting the two voters, the test closes their
renewal listeners and waits for pending renewals to finish. The leader must
establish the start of its loss wait before the test advances its simulated
clock. The follower defers the confirmation. Only the leader may hold a pin,
and neither voter may record a committed loss. The second split restores the
listeners and checks that only the pinned guest stops. Both supervisors and
their watchdogs use real clocks throughout. The portable pair test exercises
the same pin step after a voter restart and a final ordinary renewal.

The [Linux rehearsal lab](lab.md) runs privileged Linux suites in disposable
Lima guests on Apple silicon, including nested KVM when available.

## Full validation jobs

[Validate Canaveral](../.github/workflows/validate.yaml) calls the
[core workflow](../.github/workflows/core.yaml) during full validation.
`ci-required` requires every job below on every listed runner. A full run
uses 62 runners: 57 for the core jobs, one smoke test and four for
`detect`, `validate`, `workflow-lint` and the gate.

| Area | Jobs in `core.yaml` | Runners |
| --- | --- | --- |
| Domain, store, daemon and CLI | `foundation`, `foundation-store`, `mcp` | Linux, macOS |
| Installer | `installer`, `installer-no-default` | Linux, macOS |
| | `installer-windows` | Windows |
| Capabilities and agent | `capability-agent` | Linux, macOS |
| | `capability-windows` | Windows |
| | `linux-agent` | ARM64 Linux |
| Containers | `container` | Linux, macOS |
| | `container-native`, `host-executor-native` | Linux |
| Project network | `project-network` | Linux, macOS, Windows |
| | `project-network-native` | Linux |
| Storage and images | `storage-local`, `storage-image` | Linux, macOS |
| Virtual machines | `vm-driver` | Linux, macOS, Windows |
| | `vm-linux`, `vm-firecracker` | Linux |
| | `apple-helper`, `swift-package` | macOS 26 |
| | `host-supervisor`, `boot-bundle`, `apple-native` | Linux, macOS |
| Rust SDK | `sdk` | Linux, macOS |
| Mobile drivers | `mobile-native` | Linux, macOS |
| Canaveral Console | `console` | macOS 26 |
| Mesh | `mesh-control` | Linux, macOS, Windows |
| | `linux-mesh-wire` | Linux |
| | `macos-mesh-wire` | macOS |
| Lease protocol | `lease-proofs`, `lease-loss-composition`, `lease-joint-composition`, `lease-joint-signing`, `lease-projection`, `lease-mutations`, `lease-witnesses` | Linux |
| Lab and tools | `lab-linux`, `tools` | Linux |
| | `lab-macos` | macOS |

Each crate's job runs Clippy with warnings denied and the crate's tests. The
`validate` job checks the formatting of the whole workspace.

On Linux and macOS, `core/foundation-store` tests the domain and store and
checks advisories, licenses, sources and bans. The owner crates live in the
foundation area: `foundation-store` tests every `canaveral-domain-<owner>`
crate below Access, and `core/foundation` tests
`canaveral-domain-access` with the daemon that composes it. Each owner crate
links only lower owners in the order of
[ownership](ownership.md#permitted-dependencies), and `npm run
check:boundaries` in `validate` fails on an upward, sibling or coordinator
edge. The same check holds every component to its kind in
`tools/ci/boundaries.json`: a `contract` component depends only on contracts,
and a `test` component only on contracts and tools. The daemon's integration
tests reach its local reconciler and workload driver through the daemon's
`testing` feature, which a self development dependency turns on for every
test build, so `cargo test -p canaverald` needs no feature flag.
`core/foundation` tests the default daemon and standalone CLI, and runs
Clippy and the tests of `canaveral-api-gen`, which fail when
`src/core/api/openapi.yaml` no longer matches its fragments. It builds the test agent
and CLI before the HTTP tests run. The `validate` job has 15 minutes,
including compilation of test binaries to list their names. The jobs run in
parallel.

To run the eight owner suites separately on Linux or macOS, build the test
guest agent first. Two Access relay tests launch it from the debug output
directory. A clean checkout has no such binary until the first command runs.

```sh
cargo build --locked -p canaveral-agent --features unverified-workspace --bin canaveral-agent-unverified-test
for owner in access cluster compute container environment identity network storage; do
  cargo test --locked -p "canaveral-domain-$owner" || exit 1
done
```

Every generated output comes from one command. `npm run generate` runs
`tools/build/generate.mjs`, which writes the bundle and the Rust server bindings
with `canaveral-api-gen`, then the SDK's generated code and the API reference
with `canaveral-sdk-codegen`. `core/foundation` runs the read-only
`npm run check:generated`: it runs each generator's check mode, so a stale or
hand-edited output fails with its path; it checks that each output carries its
`generated by <generator>` marker (a JSON output is listed in
`generatedOutputs` of `tools/ci/ci-areas.json` instead); and it runs the
single-source guard. The guard, also on its own as
`node tools/build/generate.mjs --guard`, fails with the file and line of any string
literal in a non-generated source under `src/core/` or `src/apps/` that equals an
operationId or a path template of `src/core/api/openapi.json`. Tests, examples,
`tests.rs` and `*_tests.rs` files and `#[cfg(test)]` items may name routes,
because they send real requests; production code binds operations through the
generated `canaveral_api::OperationId`. The `generated` area selects the check
for a change to the contract, a generator or a generated file.

On every event, `validate` also runs two checks that keep documents true to the
code. `node tools/ci/check-evidence.mjs` compares the
[evidence matrix](evidence.md) with the coverage map: every capability has a
family, every family has a capability and an owned job, every cell uses the
matrix vocabulary and every `trial record` links a tracked record and a
revision. Installer trials declare their environment. Linux x86-64, Linux arm64
and macOS arm64 VM records require the matching platform label and two
increasing guest boot times. The checker reports unmet
[mandatory proofs](evidence.md#mandatory-proof) and blocks final releases
until each has a trial record or the alternative listed for its platform.
`node tools/ci/dependency-graph.mjs --check` regenerates the
[crate dependency graph](dependency-graph.md) from `cargo metadata --locked`
for the root workspace and `src/apps/console/` and fails when the page differs. Run
it without `--check` after a change to a manifest or lockfile and commit the
page. Both scripts and their tests sit in the `tooling` area. The documents and
manifests they read need no area of their own, because `validate` runs on every
event.

`swift-package` builds the whole `src/core/compute/backends/vm/providers/apple/helper/` package
and packages the guest app with an ad-hoc signature, which uses no identity or
entitlement and proves packaging only. No hosted job boots a macOS guest or
signs with a real identity. Swift tests run in CI only where they have already
passed on hosted runners:

| Swift suites | Hosted job |
| --- | --- |
| `ProtocolTests`, `SupervisorTests`, `WatchdogProcessTests` | `apple-helper` |
| `GuestAssignmentTests`, `GuestBootstrapTests`, `GuestTLSTests` | `swift-package` |
| `GuestAccessibilityTests`, `GuestDisplayInputTests`, `GuestDisplayStreamTests`, `GuestFilesTests`, `GuestInputStateJournalTests`, `GuestServiceLockTests`, `GuestShellsTests` | Not run in CI. Run `swift test --package-path src/core/compute/backends/vm/providers/apple/helper` on a Mac and say so in the pull request. |

`tools` runs `npm run test:tools`, which includes the
[release tooling](releasing.md) tests, then `node tools/release/goldens.mjs check`,
which fails when a [state golden](releasing.md#state-compatibility-from-0100)
changed or moved without its manifest, then the guest builder tests.

`lab-linux` and `lab-macos` run the lab suite once per platform. Their
final coverage step runs each test with Node's test runner and checks the
results against the map. A failure, an undeclared skip or a missing mapped
test fails the job. The macOS job also runs the CLI installer tests because
the staging directory check needs real macOS access control lists. Changes
to the installer script or its tests select both `tools` and `lab-macos`.

`linux-agent` runs the tests of the guest agent and its protocol on an ARM64
runner, the architecture of the guests, then builds the shipped agent with
`tools/build/linux-agent/build.sh` and runs the agent check of `tools/lab/image-trial` on
it. The check proves that the binary starts as an unprivileged user on its
own mount, writes its generation and serves one protocol session: a session
probe, built with the agent, takes its advertisement, asks one `files.stat` of
the workspace and sees the agent exit cleanly. The job also builds the static
musl agent and boot bundle binary that the guest builder ships, and checks that
both are fully static. It builds and boots no image: an image build
downloads a Debian disk and packages, and these runners have no KVM, so the
boot would run under software emulation. Run `tools/lab/image-trial/boot.sh` on a
built image for that, or dispatch the [linux-images workflow](../.github/workflows/linux-images.yaml),
which has not run yet. `capability-agent` runs the same agent tests on x86-64
Linux and macOS.

| Image builder | How it is checked |
| --- | --- |
| Desktop and browser images | `linux-images.yaml`: manual dispatch, not gating |
| Guest builder, Rust step | `core/linux-agent` builds the same static binaries and checks them |
| Guest builder, kernel, root file system and erofs | Operator run in Lima |
| Canaveral OS lab and dev loop | Operator run; needs nested KVM, deferred with Canaveral OS from 0.10.0 |
| macOS image | The Swift package job |

`console` checks formatting, runs Clippy and runs the tests of
[Canaveral Console](../src/apps/console/guide.md) in its own workspace and on its own toolchain.
The tests open no window. A change under `src/apps/console/` or `src/sdk/rust/` selects
this job. It checks the Console's own licence and advisory policy with the same
pinned `cargo-deny` as `foundation-store`. Linux and Windows builds are
unverified; a Linux leg first needs the system packages named in the job.

The lease protocol model runs proofs, loss composition, projections,
mutations and witnesses in five required Linux jobs, each with a
15-minute bound. Each job
uses a commit-keyed TLC cache. On a cache miss the runner verifies the
pinned source archive checksum and builds TLC before running its suite.
The coverage checker lists the model checks using the same shell
dispatch as the hosted job, without starting TLC. It rejects missing
configuration files, removed checks, and checks without a coverage
mapping. The runner also rejects a configuration whose specification,
invariants or properties differ from the list pinned in `check.sh`. Mutation and witness runs assert their expected TLC result in
the runner.

### Adding a crate or an app to validation

Four files decide whether a crate is tested. The planner uses the Cargo
graph to identify workspace members and the nearest manifest to locate
a source file’s package. A crate change also selects jobs for consumers.

| File | Edit |
| --- | --- |
| [`ci-areas.json`](../tools/ci/ci-areas.json) | Put the package name in the `cargo` selector of an area, or add an area with its own selector. An existing prefix may already match: `canaveral-mobile`, `canaveral-mesh-` and `canaveral-vm-`. A new area also needs a row under `paths`, which may be empty, and each new job needs a row under `jobs` with the areas it reads. |
| [`core.yaml`](../.github/workflows/core.yaml) | Add `-p <package>` to the Clippy and test steps of the area's job, or add a job. |
| A `*.coverage.mjs` file in `tools/ci/` | List the exact runners of a new job. Register its test command and targets if coverage rows name its tests. |
| [`coverage.yaml`](../tools/ci/coverage.yaml) | Map each capability to its tests, or to the `commands` a job must run. |

Then follow the case that applies:

- **A library.** The steps above are enough. When the directory is not the
  package name, with or without `canaveral-`, also list the directory under
  `paths`, as the `sdk` area does for `src/sdk/rust/`.
- **A crate that moves.** Selectors use package names, so only literal paths
  change: `sharedInputs` and `opaqueScripts` in the area map, paths in
  `tools/ci/`, and the manifest globs in the next point.
- **A root workspace member outside the workspace manifest patterns in the cache action.**
  Add its manifest to the two lists that form the compiled cache key:
  `hashFiles` in [the cache action](../.github/actions/cargo-cache/action.yaml)
  and the `git diff` in [`main.yaml`](../.github/workflows/main.yaml). A
  test keeps them equal. Do not add `src/apps/console/`, which has its own key.
- **An app with its own Cargo workspace.** Give it an area whose `paths` row is
  its directory, such as `apps/<name>/`, and no `cargo` selector: the planner
  reads only the root workspace graph. Add the areas of the root crates it
  uses to its job. For the Console, that is one entry: `core/console`
  carries the `sdk` area, because the Console builds against `src/sdk/rust/`. The
  scope check reads the app's `Cargo.toml` and fails when a `path` dependency
  lies outside the job's areas, by directory or by package selector. Its
  job runs Cargo from that directory, where it may omit `-p`, and must run its own format
  check, because `validate` formats only the root workspace. `cargo deny` in
  `foundation-store` does not read its lockfile either. A cache for it needs
  its own key and its own refresh job in `main.yaml`. The `console` job is the
  example.
- **A crate that is removed.** Delete its rows. Until a `cargo` selector without a
  package is gone, the planner selects every job, and the coverage checker
  fails on a job row without a job.

A test in `ci-integration.test.mjs` fails when `paths`, `sharedInputs` or
`opaqueScripts` names a path that is not in the tracked tree, so a move or an
extraction must update the area map in the same change.

A job's only condition is the planner flag,
`inputs.jobs == '' || fromJSON(inputs.jobs)['JOB'] == true`. Use pinned action
commits, a `timeout-minutes`, read-only permissions, no secrets, and cache keys
scoped to the job, runner and lockfiles. The gate takes its list of required
core jobs from the area map, and the coverage checker rejects a job without a
row and a row without a job. `ci-required` needs no change. Tests fail when a
workspace member has no selector. A test that names the expected jobs of an
area, in `ci-integration.test.mjs`, changes with a new job in that area.

## Coverage map

A group assigns one or more capability IDs to one or more hosted proofs.
Qualified test names have the form `target::test_name`. A Rust library
target uses its crate name, and a binary target uses a `-bin` suffix.
Daemon command IDs use `daemon:`, and API client command IDs use `cli:`. The job
`core/foundation` is the foundation job inside the required `core` caller.

| Capability ID | Hosted job | Example evidence |
| --- | --- | --- |
| `api:issueFirstOwnerSetup` | `core/foundation` | `http::tenant_matrix` |
| `command:RefreshOperatorSetup` | `core/foundation-store` | `canaveral_store::tests::operator_setup_rotation_is_durable_and_single_use` |
| `config-limit:watch_ping_seconds` | `core/foundation` | `durable::daemon_configuration_applies_transport_limits` |

The checker derives API operations and error codes from OpenAPI and lifecycle
states from its state schemas. It reads command and query variants, adapter
trait methods and limit fields from Rust declarations. CLI paths come from
the compiled Clap command tree. Register each new driver's or adapter's
trait declaration and each state model's canonical state source when adding
that interface. Use `feature:` for behavior that has no enumerable source.

For a contract route whose server belongs to a later package, add an
`uncovered` entry with its `api:` capability, owning `package` and `reason`.
The checker reports these entries separately from covered capabilities.
HTTP route parity checks that each one remains absent from the daemon.
When the server lands, replace the entry with checks that drive the route.

The checker builds the Rust test targets using the job's package and feature
arguments and reads their libtest inventories. It runs the registered
JavaScript tests and collects their names from Node's test events.

A build or check without a test inventory provides evidence through a check's
`commands`, which must run unconditionally in a mandatory job.

Rust tests skipped by their registered command and
skipped or TODO JavaScript tests cannot supply coverage. A
missing capability, missing test, missing or conditional job, or missing
required dependency fails validation. An entry establishes that the named
test runs. Reviewers check that its assertions prove the capability.

Record a gated feature under `uncovered` with its `capability` ID and
a `reason` explaining the missing evidence. These entries are reported
separately and do not count as hosted coverage.

Run locally from the repository root.

```sh
npm --prefix tools/ci ci --ignore-scripts --no-audit --no-fund
node --test tools/ci/check-coverage.test.mjs tools/ci/workflow-startup.test.mjs tools/ci/renovate.test.mjs tools/ci/check-links.test.mjs
node tools/ci/check-links.mjs   # every relative Markdown link and heading anchor resolves
node tools/ci/check-coverage.mjs
```

## Jellyfin and storage

The [storage runbook](../tools/lab/storage.md) separates the private
media pilot from the destructive tests on generated data. The latter run
only on the three named storage guests. The [results](../tools/lab/cluster-results.md#jellyfin-and-storage-on-21-december-2026)
distinguish the running workload from tests of the storage driver port.

| Scope | Repeatable check | Evidence |
| --- | --- | --- |
| Detached copies | `cargo test --locked -p canaverald --lib storage` and `cargo test --locked -p canaveral-volume` | Substitute and local drivers receive the same committed operations. Check replay, retirement, an interrupted allocation, a stale root and uncertain deletion. |
| Container sandbox | `core/container` and `core/container-native` | The Linux job starts the pinned runtime and checks live mounts inside the staged task. It replaces a backing, refuses startup and checks that containment still requires the exact recorded container. |
| Lab procedures | `node --test tools/lab/lab.test.mjs` | Both lab jobs exercise the guards and the evidence checks with substitutes, including interrupted cleanup, clock changes, stale writes and a mismatch between the cold copies. No CI job loads DRBD, mounts private media or starts Jellyfin. |

On an opted-in Linux test machine, the native runner accepts
`--directories-only` after the test executable's `--` separator.
Use the same [fixture setup](../tools/ci/container-fixture.sh) and final
cleanup check as the [container job](../.github/workflows/core.yaml).
A native directory test does not grant the scheduler permission to attach
a service volume. The workload and the kernel handovers remain separate
operator-run checks.

## Maintenance lease evidence

| Model property | Runtime evidence |
| --- | --- |
| `LeaseUnchanged` through `NoCrashBeforeCommit` | A leader appends an offer without a quorum, then stops. Its successor retains the same ordinary grants and cut-off, and the original leader truncates the offer when it rejoins. |
| `LeaseUnchanged` before `NoCrashBeforeAck` | A committed offer for two hosts survives restart and snapshot installation with the same ordinary grants. A supervisor persists and replays its preparation while the ordinary watchdog still stops the VM at its original bound. One of two acknowledgements appends nothing. An activation the leader appended without a quorum disappears when it stops, and the successor activates the inherited offer with the same set. The authenticated acknowledgement transport is still open. |
| `ExactInstallation` in the store | An acknowledgement for a replaced offer, another position, sender or incarnation, or a different challenge set does not count, and a repeat counts once. Apply refuses a stale roster, term or leader, a changed host, a staged loss intent and a second activation. Activations survive a successor offer, restart and snapshot installation, and snapshot validation rejects a mismatched set. |
| `ExactInstallation` on a host | The [supervisor tests](../src/core/compute/supervisor/tests/supervision/maintenance.rs) apply an activation to a running fixture. A missing or insufficient clock bound, a replaced offer, a different challenge list or a changed execution cannot extend the arm. A successful retry returns a fresh sample of the same installed deadline. |
| `NoCrashBeforeAck` on a host | [`one_acknowledgement_follows_every_pinned_execution_preparing_the_same_offer`](../src/apps/daemon/src/node_enrolment/supervisor/sessions/live/tests/maintenance/coordinator.rs) runs the host coordinator over the real session socket for two live sessions on one host and a real committed offer. A stale pin, an offer that misses or adds a challenge or names another incarnation, a bound that does not cover the duration and the missing bound produce nothing. Forged, lost and delayed preparation replies, a session that turns uncertain and a duplicated list entry yield no acknowledgement while the durable preparations stay; the retry returns exactly one acknowledgement, which the store counts once and activates, and each execution installs on its own solicitation. [`concurrent_rounds_and_a_session_lost_midway_yield_no_acknowledgement`](../src/apps/daemon/src/node_enrolment/supervisor/sessions/live/tests/maintenance/coordinator.rs) covers a replacing second round, extra and other-incarnation sessions, a lost reply and a session stopped before the retry. [`a_pin_derived_from_the_applied_snapshot_names_exactly_the_committed_execution`](../src/apps/daemon/src/node_enrolment/supervisor/sessions/live/tests/maintenance/coordinator.rs) derives the pin from one applied maintenance snapshot of a real replicated store and the live session list: a placement still in flight, another host incarnation or epoch, and listings that drop, stop, reboot, rekey or add to the committed execution pin nothing, and the derived pin carries a round to an acknowledgement whose activation covers the applied inventory at the planned shutdown gate. [`a_derived_pin_maps_every_committed_execution_of_the_host_exactly`](../src/apps/daemon/src/node_enrolment/supervisor/sessions/coordinator/tests.rs) checks each refusal of the mapping on its own. [`a_vm_pin_requires_the_admitted_permit_and_a_vm_binding`](../src/apps/daemon/src/node_enrolment/supervisor/sessions/coordinator/tests.rs) rejects a different permit or a container binding even when every execution field matches. The socket test also changes the permit alone. A pin permits nothing. The default gate collects nothing. [`two_hosts_activate_only_after_both_acknowledge_and_clear_only_when_both_confirm`](../src/apps/daemon/src/node_enrolment/supervisor/sessions/live/tests/maintenance/coordinator/hosts.rs) names two distinct enrolled hosts in one committed offer, each with its own live session, session worker and socket, and both protected executions applied in the same store. Each host pins only its own execution. Host B's supervisor prepares durably but its reply is lost; the retry's acknowledgement is then lost in the relay, and the controller restarts its collection. Until both acknowledgements count, nothing activates, no gate collection begins, and both hosts keep their ordinary deadline and arm. The same rounds then repeat their acknowledgements without sending, the store activates, and each host installs for its own execution on its own solicitation. The gate refuses a reply relayed under the other host's identity and a solicitation or answer for the other host's request, reports host B missing while only A has confirmed, still refuses without a qualified timing, and clears with a synthetic unit-rate timing only once both executions have confirmed. The test relays every message in place of the authenticated channel, which does not exist yet. |
| Crash during installation | Interrupt the supervisor after it saves the record, with and without the new arm in effect. Neither case produces a confirmation. Restart fences the run and rejects the old activation. An arm failure or a late reply also stops the run. |
| `Guarantee` with maintenance at the loss gate | `loss_waits_through_the_activated_hold_despite_renewals_and_a_successor` keeps fresh loss of an activated host refused after later short renewals and a successor offer until the whole hold passes, and without a bound qualified over the interval. `maintenance_hold_starts_again_without_a_sample_or_after_a_break_restart_or_new_leader` restarts the whole hold from a new installation. Apply refuses an activation after a committed loss closed a named incarnation. Recovery keeps every retained offer's hold and refuses one without a certified stop allowance unless every holder is powered off. |
| `SafePlannedShutdown` | The model covers missing and expired installation confirmations. The supervisor fixture confirms one execution after it reads back the armed deadline, sampled after the solicitation whose ID it binds. [`the_store_gate_counts_a_live_confirmation_only_for_its_own_solicitation`](../src/apps/daemon/src/node_enrolment/supervisor/sessions/live/tests/maintenance/planned_shutdown.rs) carries a live session's confirmation into the store's planned shutdown gate on a replicated store that applied the same protected execution, offer and activation: the gate counts it and refuses stale, unsolicited, cached, wrong-sender and wrong-execution replies. (../src/apps/daemon/src/node_enrolment/supervisor/sessions/live/tests/maintenance/socket.rs) takes the request, preparation and confirmation over the real private session socket through lost replies, refuses every mismatch before the record or arm moves, and the gate counts that reply; [`a_closed_gate_answers_every_socket_phase_with_closed`](../src/apps/daemon/src/node_enrolment/supervisor/sessions/live/tests/maintenance/socket.rs) shows the default gate refusing all three. An honest, authenticated relay between host daemon and controller and qualified shutdown timing are still needed, so no shutdown clears. |

The [installed-pair trial](lab.md#planned-outage-on-an-installed-pair)
runs the controller, companion and supervisor worker on separate control
and KVM guests. The voter checks the sender's enrolled certificate,
the complete applied inventory and the acknowledgement and confirmation
before its test gate can clear the outage. The operator checks both the
return from serving and the exit of the process. A successful restart
also requires the original execution to renew under the installed voter.

These fixtures supply a synthetic bound for time lost during maintenance.
No deployed clock profile qualifies an extended interval. The tests grant
no authority to shut down a production voter.

The [Apple-host cases](lab.md#maintenance-and-elections-on-an-awake-apple-host)
run the same supervisor in a separate process with the native Apple driver.
Its stop bound is three seconds. The portable and KVM cases retain their
two-second bound. All three add 200 ms to initiate a stop. The ordinary
lease stays at 90 seconds. Hosted tests cover the reserved launch, the
portable election and the offline grading of maintenance and move receipts.
The election test waits for exclusive use of the shared cluster fixture
before spawning the supervisor. Its 45-second setup window starts in the
child, so it only covers the test's own setup.
Only a signed native run exercises the helper, guest echo and framework
stop. Record it [separately](../tools/lab/cluster-results.md#supervised-apple-host-on-21-december-2026)
from the Linux VM trials.

## Ingress revocation catch-up evidence

The [Linux trial with a directly attached VM](../tools/lab/cluster-results.md#direct-ingress-to-a-protected-vm-on-21-december-2026)
records the live interruption and recovery. The stream client tests
check the frame format, the guest and retained replies, and the choice
of one persistent connection per backend. A reply on a different
connection after a timeout still counts towards that backend's total.

[Proof 9](../tools/lab/cluster.md#phase-1-proof-9-ingress-expiry-and-catch-up)
needs a message-level fixture beside the live cut. The
[catch-up fixture](../src/apps/daemon/src/node_enrolment/ingress/catch_up_tests.rs)
composes the mesh worker's revision state machine and in-memory data plane
with the production ingress driver and forwarding reactor. Loopback TCP
clients and backends carry tagged traffic. The test holds back, drops or
delivers control and mesh replies and moves both boot clocks by hand.

| Proof 9 assertion | Fixture evidence |
| --- | --- |
| A worker that misses a revocation stops at its own deadline | With control cut, established streams to both hosts still relay 1 ms before the mesh deadline. New admissions have already stopped at the snapshot age. At the deadline every stream closes at both ends and the mesh drops both peers. No message arrives. The late mesh renewal is refused. |
| A stale snapshot cannot reopen forwarding | The mesh accepts revision 12 on a fresh challenge. Then the ingress snapshot committed at index 11 arrives. The driver probes the new grant but prepares no gate and binds no listener. Neither backend receives a connection. |
| Only complete catch-up reopens retained routes | The snapshot at index 12 gates only the retained host's permit. New connections reach only the retained backend. The route whose only backend sits on the revoked host stays closed. |

Every snapshot in the fixture still lists the revoked host's permits.
The fixture platform gates a remote backend only while the live mesh
plan names its host. This copies the Linux adapter's prefix check, which
runs only in the Linux executor fixture job. The fixture does not replace
the live trial. It has no real packet gate, WireGuard peer, partition or
second machine.

The [Linux executor fixture](../src/apps/daemon/src/node_enrolment/executor/worker/ingress/native.rs)
repeats the sequence on the real adapter, in real time. The
production driver runs on the host boot clock against `LinuxPlatform`,
which installs nftables gates in isolated namespaces and dials a remote
backend across a veth link standing in for the mesh. The same mesh state
machine supplies the grant. The refresh thread reads the delivered plan's
prefixes, which change only when a plan arrives. A stalled refresh clears
them within one second. With control cut, new admissions stop at the
snapshot age in the reactor and the kernel. The fixture checks established
reactor and kernel-only streams five seconds before the earliest installed
gate cutoff, which can precede the final mesh deadline by about a second.
The project bridge reserves two seconds for dispatch and rounds its
remaining timeout down to whole seconds. A port can therefore close up to
three seconds before its own attachment deadline. The fixture checks the
remaining timeout of both listener ports before probing. It samples them
again 1.5 seconds before the mesh deadline and checks that the public
client connections are still open. It checks that all streams have
stopped by the deadline.
This checks the combined path and cannot isolate which filter stopped a
packet. The
snapshot at index 11 prepares no gate after the mesh catches up. At index 12
only the local retained backend is gated. The host keys are fixtures,
not enrolment. The revocation is a plan the test delivers. There is no
WireGuard, VM network or second machine.

The [nested KVM variant](../tools/lab/cluster.md#a-protected-vm-behind-the-linux-ingress-gate)
adds a third listener whose only backend is a supervised stateless guest
on the revoked host's project slice. The guest owns the address and MAC
behind a TAP. A second connection on the backend host's own slice reads
the guest's counters before, during and after exclusion. Checks require
the same boot, an advancing guest clock, exactly one ingress connection
and no additional deliveries. Three successful connections to the
retained backend show that forwarding resumed. The separate VM supervisor
also checks that the original generation outlives its first execution
deadline and stops on its renewed watchdog. The harness supplies both
the ingress publication and the mesh plans. The live partition trial
still needs an enrolled ingress node and a revocation committed on control.

The [single-voter trial](../src/apps/daemon/src/config/compose/ingress_trial.rs)
lets the lab exercise that last step. Only the ignored Linux
`native-host-fixture` test starts this voter. It uses the daemon's normal
serve path on an existing, disposable c1 and accepts one local request
for its two named, enrolled hosts. It requires the installation, epoch,
roles, incarnations and separate mesh keys to match before committing
one administrative revocation through the store. A second observation
requires the ingress host's committed mesh read-back. The timestamps
record when control observed each fact. Separate packet observations
are necessary to judge the deadline and the order of resumption.
The installed daemon reads no trial request.


## Local ingress backend evidence

The host executor never issues `Command::Ready`, so a local replica's
attachment stays `Attached`. Ingress admits it only when control lists it
as a backend, this host's own probes pass for that exact network generation
and permit, and the network layer finds the live routed attachment at that
address with its port up.

Portable [network tests](../src/core/networking/workloads/src/tests.rs) check
the attachment half. An `Attached` routed attachment qualifies. A wrong
handle, address holder or network generation, an expired deadline, a fence or
a local bridge does not. They use a fake engine, so they inspect no port.

A local backend's observation carries its exact cutoff. The packet gate and
the reactor admit no new connection to that backend after it, while open
streams and remote backends keep their own cutoffs. Every refresh rechecks
the evidence, including for a publication outside the update batch or whose
update fails, and deletes the kernel tuple it no longer covers without
renewing anything. If the same attachment's observation now ends before the
installed admission, that refresh replaces the backend's admission member
with one that expires at the new cutoff and leaves its flow member alone.

New connections also require a live member of an admission set. The
kernel timeout bounds admission if the wall clock moves backwards. It
starts when the change commits, so its expiry can lag the requested boot
deadline by the time taken to apply the change. The reactor uses the
earlier of the boot deadline and the rounded wall deadline. Withdrawal
checks the requested timer even if that reactor window has already ended.
The native test probes both sides of a narrowed deadline and keeps an
established stream open across it.

A gate update that fails before it changes anything keeps the cached gate,
which still describes the kernel. A failure from the change onwards may
follow a commit. The daemon then drops every cached tuple, remote ones
included, and its dial targets, and the network layer replaces the gate with
one that admits nothing, or empties its sets, and reads it back. Until a read
back confirms the closure, the attachment stays marked, nothing is installed
in it, and each pass tries again. The fixture also denies access to the
network controller during revocation and detach. A pinned namespace must
remain tracked through that failure and be closed after access returns.
A conflicting source address during replacement must leave no cached
local or remote target, even when the network controller refuses detach.
The unconfirmed gate admits at most what
its earlier installations allowed, up to their own cutoffs. A foreign table
of the same name is never touched.

The [Linux executor fixture](../src/apps/daemon/src/node_enrolment/executor/worker/ingress/native.rs)
never marks an attachment ready. With control still listing the local
backend, it starts from a healthy local gate and then removes the host's
observation, replaces it with one that is expired, refused or for another
permit, generation or attachment, or relabels the attachment's port. It
tries the next update normally, skips it and injects a failure before any
change. With a foreign port alias, renewal can fail before nft runs, so
the fixture fails the first controller access. A skipped or failed update
must preserve the remote backend's exact previous window.
Each time the remote backend still accepts a connection and the local backend
accepts none. It also gives the local observation a short cutoff, with the
update running and with it skipped, and checks that the kernel itself then
refuses new local connections while an open local stream and the remote
backend continue. Its nft wrapper lives in a root-only directory under
`/var/lib`. It injects failures before a valid update, after the replacement
commits and on readback. After a possible commit the fixture checks that
neither backend is reported or reachable. While readback keeps failing,
nothing is reported or installed until closure is confirmed.
The fixture supplies the observations. It runs no executor loop or probes,
and no observation expires between the daemon's read and installation.

The missed-revocation test checks all three backend listeners for silence
concurrently. After catch-up it also checks the admission deadline at the
next request. An earlier listening report alone cannot show that the
retained listener is still open.

A portable [reactor test](../src/apps/daemon/src/ingress/tests.rs) checks
that one backend's earlier admission cutoff closes neither its flows nor its
sibling's admission.

## Route removal evidence

The control scan confirms the removal of a deleted route. Two
`remote_placement::routes` tests drive the scan itself: one on a local store,
and one on a one-voter replicated store with ordinary renewal enabled and no
host role. The second exists because the confirmation is an ordinary
replicated write; sent down the leader-proof path it was refused on every pass
and the route stayed `removal_unconfirmed`. Neither test publishes the route
or withdraws claims first, and neither is a lab result.

## Mesh read-back timing evidence

A daemon sends its enforced mesh position with its next plan fetch, normally
five seconds after the last. When a newer plan opens a replicated grant that
drops a host, the daemon starts that next round at once. One regular round
can bring forward only one round.

The [mesh tests](../src/apps/daemon/src/node_enrolment/mesh/tests.rs) run the
daemon's contact rounds on a paused clock against the worker's revision state
machine over its local socket protocol. They check that the early fetch
carries the read-back only after enforcement, that a late plan or a failed
fetch keeps the five-second cadence, and that consecutive exclusions cannot
chain fetches. Control, TLS and the Linux worker are not in the fixture, so
it measures no live replacement time.

## Time, seeds and flakes

The fixed-roster renewal fixtures use directed in-memory Raft links and real
loopback enrolment TLS. They check supervisor expiry and replacement across
elections and directed cuts. The store fixtures cover a forward clock jump
in the same origin, loss of a quorum responder during signing, and three
cut-and-recover cycles with a voter already stopped. The TLS process fixture
kills one voter and checks ten successive signatures. The durable daemon
fixture checks cold-start pin reports on promoted voters. The native Phase 1
timing and replacement trials remain in
the [cluster rehearsal](../tools/lab/cluster.md).

### Recovery by approval

The [offline recovery tests](../src/core/cluster/store/src/recovery/tests.rs)
map competing approvals to `SingleRecovery`, an abrupt exit after the
SQLite commit to `SurrenderFences`, and preservation of an unapplied
command and refusal of a moved roster to the local input of
`AcknowledgedWriteSurvives`. The selector tests
`recovery_selects_the_complete_frozen_source_by_full_log_id` and
`recovery_refuses_mismatched_or_incomplete_surrenders` cover complete-log
selection and require the exact valid survivor set.
`recovery_conversion_guards` and
`recovery_replays_conversion_after_crash_before_reply` exercise D120.
The [conversion crash test](../src/core/cluster/store/src/recovery/conversion_crash_tests.rs)
covers the proof 8 process boundary on two survivors of four. Both survivors
take in their own signed approval and self-pledge. The higher survivor then
converts in a child process. The parent reads that child's durable reply and
kills only that child, through its `Child` handle, before the candidate
records the reply. The child takes no path: it opens a fixed store file in
its working directory, a temporary directory holding a fresh token for that
one child. The request and reply travel over pipes, not in arguments or the
environment. Both old voters' ordinary entry then refuses with
`RecoverySurrendered` and leaves the store unchanged. The competing intent is
refused on both survivors. The restarted survivor replays the same receipt,
and the lower candidate collects, seeds, publishes once and restarts as sole
voter. The child enters recovery only through the test-only `Enabled` entry,
with in-memory transports in one process tree. Real machines, the daemon and the TLS transport are not part of
this test.
That test and the other recovery fixtures plant the frozen roster, the old
node rows and the recovery key. The
[two-store approval test](../src/core/cluster/store/src/replication/tests/two_store_approval.rs)
plants none of them. Four replicated stores grow from one bootstrap in the
daemon's order. The bootstrap control node publishes its control CA, and
each joining control node enrols with a join token and is activated with its
own CA. Only then does the managed learner admission accept it, under a
control-eligibility effect that refuses a node not yet activated. One managed
transition makes four voters. The operator registers the recovery key through
an ordinary command forwarded by a follower, and each store mirrors it.
Raft stops cleanly on the four separate store files. Each of the four reads
its own committed configuration, node rows and key, all identical. The
approval manifests come from the two survivors' committed configurations,
and each of the four mirrored keys verifies both signed approvals offline
and refuses an altered one. Each survivor takes in its own approval, and the
higher survivor converts to the lower candidate and replays the reply. Both
old voters refuse the ordinary entry. The competing intent is refused, and
the candidate collects once, seeds from its own equal log and publishes once.
The published marker, seed and restarted store all carry the approved
candidate's node ID. Only the candidate keeps a control role and CA, both
lost voters' enrolled mesh keys are revoked at the one cut, and the sole
voter restarts twice with the key intact. The fixture signing key, control
CAs, leaf pins, mesh keys, the seed's clock samples and caller-asserted
survivor authentication remain stand-ins, with the in-memory network and
test gate, in one process. Without the CA publication and enrolment, the
managed admission alone records a CA that no node row carries, and
publication refuses with `CandidateAuthorityInconsistent`.
The ignored `two_of_four_stores_approve_one_candidate_signed_by_the_cli`
runs the same proof on Unix with the approvals signed by
`canaveral recovery-key approve` from an explicitly provided CLI build,
with a disposable key generated for the run and the survivors' wall clock.
It never looks the CLI up on `PATH`: it refuses unless `CANAVERAL_TEST_CLI`
is an absolute path to an executable that reports this checkout's version.
The key file, manifests and CLI output stay in a private temporary
directory, the key file is removed once both approvals are signed, each run
has an empty environment and a 30-second limit, and a failing test kills
and reaps only its own child. Test output contains no key material or
approval signatures. Run it with
`cargo build --locked -p canaveral-cli`, then
`CANAVERAL_TEST_CLI="$PWD/target/debug/canaveral" cargo test --locked -p canaveral-store --lib two_store_approval -- --ignored`.
`recovery_records_authenticated_receipts_idempotently` verifies that the
candidate retains one immutable receipt per peer.

The [peer exchange tests](../src/core/cluster/store/src/recovery/peer_exchange_tests.rs)
run competing claims over two loopback TLS listeners. Each endpoint trusts
one test issuer and enrols the other survivor's exact identity and public
key. The channel identifies the candidate when it presents a claim and
the survivor when it returns a receipt. Both sides pledge before sending.
Only the lower candidate collects both receipts and publishes. A second
test drops the reply after conversion and checks identical replay on a
fresh connection. The suite also tries a different issuer, key, incarnation,
epoch or installation in both directions and checks mismatched claims and
receipts. The fixture supplies the keys, approvals, clock and stores.
This exchange runs only in the store test binary. The daemon still refuses
recovery entry.

The [two-guest rehearsal](../tools/lab/cluster.md#race-two-recovery-claims-proof-8)
uses the same transport in two independent processes. A self-pledge must
be durable before the peer can connect. The higher candidate converts,
loses its reply and dies before the lower candidate collects it. A cold
process exports the selected image. On restart both stores refuse an
ordinary open in the old epoch. Two authenticated replays must agree.
The lower candidate reads the recorded receipt back from disk and sends
it to its issuer. Only a match with the issuer's own receipt permits the
second crash marker. The runner then kills that worker again. Fresh
processes reopen both stores. The surrendered voter must still refuse
the old epoch and publication, and the winner must restart as the sole
voter. A wrong receipt must never produce the marker.
The default regression runs these process boundaries on
loopback. The two ignored entries run them across guests. Both use a
test roster, a test clock for seeding and an in-memory Raft transport
for the final start. Neither drives a running cluster through recovery.

The [return phase](../src/core/cluster/store/src/recovery/peer_exchange_return_tests.rs)
reopens the published image on the winner. It pins the other worker's
public key from the committed node row. It refuses the old epoch, an
unenrolled key and an early attempt to use the next incarnation. The
returning worker joins, then supplies a cleanup report. The store rejects
mismatched evidence and requires a drain on the test clock. Quarantine
and promotion must each survive a restart. The worker must report under
its new incarnation while the earlier identity is refused. The winner
also checks stale commands against the store directly. The returning
worker's original image stays surrendered. The cleanup report is a
fixture and the returned node gains no control role or vote.

The [offline rehearsal driver](../src/core/cluster/store/src/recovery/deployed_copy_tests.rs)
is the ignored test `offline_rehearsal_on_detached_copies`. It serves a
disposable Linux rehearsal on detached copies of one survivor of two or two
of four stopped phase 1 stores, and it is not an end-to-end pass. Stop each
daemon cleanly, then place the copies in `canaveral-offline-rehearsal`,
directly inside a fresh, private `TMPDIR` on a disposable guest. Export
`TMPDIR` before running the test. The input directory must be mode 0700 and
owned by the test's user. Use mode 0600 for each file. The driver requires
single-link regular files with the same owner and no group or other access.

- `REHEARSAL`, holding exactly `canaveral disposable offline rehearsal copies v1`
  and a newline;
- `survivor-0.identity.json` and `survivor-0.state.sqlite3`, copies of a
  survivor's `identity.json` and `store/state.sqlite3`, and the same pair
  numbered 1 for a second survivor. The daemon marker must include the
  installation, node, epoch and `replicated: true`. The identity must match
  the stored marker.
- `approval-0.json` and, for two survivors, `approval-1.json`, the output of
  `canaveral recovery-key approve` for the manifest with the same number, for
  the intake, publish, restart, compete, crash, rejoin, return-lost,
  held-return and held-grant stages;
- `SHA256SUMS`, in `sha256sum` text format, for every other file.

Any other file, link or SQLite sidecar is refused. Run one stage per
invocation. Set `CANAVERAL_OFFLINE_REHEARSAL_STAGE` to `derive`, `intake`,
`publish`, `restart`, `compete`, `crash`, `rejoin`, `return-lost`,
`held-return` or `held-grant`:

```sh
CANAVERAL_OFFLINE_REHEARSAL=disposable-copies-only \
CANAVERAL_OFFLINE_REHEARSAL_STAGE=derive \
CANAVERAL_OFFLINE_REHEARSAL_SUMS_SHA256="$(sha256sum "$TMPDIR/canaveral-offline-rehearsal/SHA256SUMS" | cut -d' ' -f1)" \
cargo test --locked --offline -p canaveral-store --lib -- --exact --ignored --nocapture \
  recovery::tests::publish::deployed_copy::offline_rehearsal_on_detached_copies
```

Without the opt-in the test does nothing and says so. Each invocation
verifies the marker, the allowlist and every digest. It then copies the
inputs, without opening them for writing, into a fresh private work
directory (mode 0700, copies mode 0600), works only on those copies and
removes them before it reports. It rechecks the input names, file identities,
sizes and modification times at the end. Seeding also uses a temporary SQLite
image under `TMPDIR` that a killed process may leave behind. Remove this
private temporary directory after the run, including any interrupted run.
It prints `REHEARSAL key=value` counters and outcomes only, never an ID,
key, signature, receipt, record body or hash.

`derive` runs the store's recovery open on each copy and requires exactly
this build's schema and Raft format. It requires one installation and the
initial epoch in every identity, installation record and committed epoch,
and one stable, non-joint, activated roster on every survivor. When the
roster trusts a survivor's CA, the survivor's own node row must carry that
control role, CA and incarnation, as publication requires.
Each survivor needs a mirrored recovery key equal to its applied record,
the same on every survivor, and must have no recovery state, bootstrap,
membership change, seal, leader command or learner admission in flight.
Each survivor's frozen state must admit the manifest for each candidate,
as intake checks it. `derive` reports, per survivor, whether its log tail
is applied, its unapplied entries, its snapshot base, its key revision, its
trusted voters, other members' rows that no longer match the roster,
learners, node rows and host-only nodes, and its maintenance offers and
activations, active renewal confirmations, loss pins and promise reservations.
It also reports which survivor's log the selection rule would choose.
It writes `manifest-<i>.json` per candidate in the format of
[`recovery_approval.rs`](../src/apps/cli/src/cluster/recovery_approval.rs),
with an empty `lostHosts`, into a new `canaveral-offline-rehearsal-manifests`
directory beside the input directory, and refuses if that directory exists.

`intake` takes in the candidate's approval twice and requires the same
receipt. With two survivors, the lower node ID is the candidate. The higher
survivor takes in its own approval and then converts to the candidate's
(D120). The driver requires the same frozen frontier and the same receipt
on a repeat, and requires that its own approval is now refused as a replay.
The candidate then records the converted receipt twice, collects the
complete set and selects the predicted source. Every copy's ordinary open
must refuse with `RecoverySurrendered`. Intake checks the approval window
against this machine's wall clock. `publish` runs `intake` and then seeds
and publishes only when the selected log has no unapplied entry and no
survivor has an outstanding offer, activation, active renewal confirmation,
loss pin or promise reservation. It reports retained renewal history, the
local renewal floor and the initial dispatch capability separately. These
can outlive an active grant. Their presence alone does not block the
attempt. Publication still checks the inherited history. If the driver
finds a pending hold or an unapplied tail it reports
`seed=skipped:<reason>` and stops after intake. A second publication must
confirm the same receipt.

After a confirmed publication the driver reads the published store back
read-only, without starting it, and refuses unless every check below holds.
It compares the store with the derived cut, the confirmed receipt and the
selected survivor's frozen state, never with the store itself:

- the candidate's identity, installation record and committed epoch on the
  next epoch, with no surrender, approval, refusal, seed or old snapshot
  left and the confirmed receipt recorded;
- exactly one log entry, the sole-voter membership, applied and durable,
  one index past the selected log in a fresh term the candidate leads, with
  the selected log purged;
- the candidate as the only voter and member, with no learner. Its roster
  member is the frozen one, including its CA. The trust is that CA alone,
  and the candidate's node row carries the control role, that CA and
  incarnation. No other row keeps the role or a CA;
- the frozen recovery key, applied and mirrored;
- one revocation per lost voter row at the publication entry, in node ID
  order, under the key and incarnation the frozen row records. Every frozen
  revocation and read-back stays as it was. The complete node ID set and
  each node's incarnation and mesh key must match the selected survivor.
  Every node outside the lost set keeps its mesh authority;
- the epoch's one recovery base and no change in flight. No offer,
  activation, active renewal confirmation, loss pin or promise reservation.
  The initial dispatch capability is unchanged and certifies only old-epoch
  identities. No dispatch capability of the new epoch exists. The control
  state passes the store's own snapshot validity check;
- the retained renewal history and local renewal floor unchanged. Every
  grant names the old epoch, and the history passes the store's own validity
  and restore checks for the new epoch.

It then reports `readback=verified` and counters: `readback_voters`,
`readback_learners`, `readback_epoch_step`, lost voter revocations that are
new, already present or without a row, retained renewals, whether the floor
and the dispatch capability were carried, and `readback_new_epoch_dispatch`,
`readback_new_epoch_claims` and `readback_active_holds`, which are always 0
because any other value refuses.

The counters fall into three groups. The publish gate permits seeding only
when `unapplied_entries` and every hold counter are zero. Retained renewals,
the renewal floor and the dispatch capability do not block, but they permit
no claim on their own: the readback grants only what it verifies, that
they were carried unchanged and pass the store's own checks for the new
epoch. The rest are information only. `snapshot_base` does not permit
anything, because publication drops the old snapshot and the readback
requires it gone. The readback never builds or installs a snapshot of the
new epoch. Its control state and history check is the one a joining
member's snapshot validation uses, run on the published state.

The opt-in `restart` stage starts from fresh copies and runs the same
publication and independent read-only readback. When publication is skipped,
it reports `restart=skipped:publication-skipped` and starts nothing. After
`readback=verified`, it opens only the newly published work image, shuts
it down, then opens and shuts down that same image again. Each open uses a
fresh in-process `MemoryNetwork` with only the candidate attached. Open,
checks and shutdown have bounded timeouts. `first_start=verified` and
`restart=verified` each require a clean shutdown and a running store that
showed the candidate's installation, node and next epoch as sole voter,
with its carried CA as sole issuer and its mirrored recovery key intact.
`copied_renewal_samples` counts the cutoff and watermark present at readback.
Both starts check that the renewal floor and any old roster pin are unchanged,
and that both samples are absent without a qualified renewal clock.
The `survivor_N_renewal_roster_pinned` field reports the pin before intake.
The driver uses the store grant tests' renewal gate for durable admission.
That gate cannot sign for a host. Preserving an old pin does not qualify it
for granting leases in the new epoch.

With two of four, `restart`, `compete`, `crash` and `rejoin` check the other
survivor on both starts of the winning candidate. That survivor must be a
voter of the selected frozen roster. Its copy, opened replicated under its
original marker, must refuse with exactly `RecoverySurrendered`. A higher-term
vote and an append from its old-epoch identity, with its frozen incarnation,
must each be refused as old and leave the leader's vote unchanged.
`fenced_open_refusals`, `fenced_vote_refusals` and `fenced_append_refusals`
count the starts that showed this. One of two, a skipped publication and the
`publish` stage report none. The requests go straight to the leader's request
handler without a transport. At this point the recovered group has only
its sole voter, so there is no second accepted peer for comparison.

The opt-in `rejoin` stage takes the same inputs and runs as `restart`. Then,
with two of four, it starts the published work image again under a test clock
and tries to take the other survivor back as its next incarnation, through
the store's `Join`, promotion and membership paths. It takes the enrolment key
from the committed node row only, and reports `rejoin=skipped:<reason>` and no
rejoin counter when there is nothing to try: `publication-skipped`,
`no-other-survivor`, `no-committed-enrolment`,
`enrolment-is-not-a-leaf-key`, `stale-incarnation`, `incarnation-exhausted`,
`node-not-active` or `node-has-volume-copies` (the driver cannot report what
a real node holds).
`node-has-demands`, when the store refuses `Join` for reservations or host
network slices, and `test-timing-profile-refused` follow the counters already
reported.

The store refuses a wrong enrolment key (`rejoin_wrong_enrolment`) and learner
admission before `Join` (`rejoin_early_admission`). Both leave the domain
records unchanged. Refused admissions also preserve the roster revision. `Join`
leaves the node `Joining`, without the control role or mesh admission, across
a restart (`rejoin_join`, `rejoin_quarantine_restart`,
`rejoin_quarantine_admission`). The missing control role
described below would refuse those admissions by itself, so they do not isolate
the quarantine. A report from another sender, a stale
revocation watermark and a wrong enrolment key leave the domain records unchanged
(`rejoin_wrong_cleanup_refusals=3`). An exact, empty report and the full mesh
drain then promote it, closing only its own revocation (`rejoin_promotion`,
`rejoin_other_revocations`).

After promotion the stage checks that the membership request actually reaches
the domain's learner rule for this incarnation (`rejoin_admission_rule=refused`).
It uses the lease-aware membership mode of a deployment running ordinary
renewal. Otherwise a retained roster pin can block the request before that
rule runs. The test repeats the predicate on an in-memory copy of the row
with only its control role restored. Only that copy qualifies. Publication
removed the role and neither `Join` nor promotion restores it.

The stage ends at `rejoin=incomplete:control-role-not-restored`. It grants
no role, adds no learner and shows no snapshot install or catch-up. The
detached copy of the surrendered survivor still refuses its old epoch
(`rejoin_original_image`).

A separate synthetic test,
`operator_configured_control_admits_the_rejoined_survivor_as_a_learner_across_restart`,
carries on from that refusal on a private published fixture image. The
fixture operator grants the control role with the ordinary `ConfigureNode`
mutation at the node's current version and incarnation, keeping its host
roles. The domain's learner rule then admits the enrolled key with a fresh CA,
and an empty learner installs a snapshot. The test edits the installation
using its current version and checks the committed name and version on the
learner's disk. It restarts both stores, checks that the first edit survived
and repeats the check with a second edit. The learner stays a learner and
the surrendered copy stays refused. This shows what an operator's
configuration allows on in-memory transport and a test clock.
Recovery does not restore the role by itself, the rehearsal on copied data
never grants it, and the test claims no runtime authority.

The stage's stand-ins are an in-memory network, the test clock, a synthetic
timing profile committed to the work image, a synthetic mesh key, certificate
fingerprint and disposable P-256 CA, the empty cleanup report and
caller-asserted authentication of the returning node.

For one survivor of two, [`return-lost`](../src/core/cluster/store/src/recovery/return_lost_tests.rs)
runs the same publication and restart checks, then tests the return of
the voter named as lost in the approved cut. It uses that voter's frozen
node row on the survivor. No image or private key from the lost voter is
an input. The same test network, clock, profile and identity stand-ins
as in `rejoin` apply. An unsupported source, including a node with volume
copies, a missing enrolment key or a skipped publication, yields
`return_lost=skipped:<reason>`. A skip gives no credit for a return.

The driver checks old-epoch vote and append refusals, rejects a current
or future epoch offer, the wrong enrolment key and the revoked mesh key,
then verifies quarantine across a restart. Four invalid cleanup reports
must fail before the exact empty report and the drain can promote the
new incarnation. On both sides of another restart the driver sends an
inventory report from the returning node and a placement hold from the
leader. Each command must return `StaleIncarnation` for the earlier
incarnation and apply for the current one. Require
`return_lost_commands=inventory,placement`, four refusals and four
successful controls on deployed copies. The synthetic tests also have
an operator session and exercise `ConfigureNode`, giving six of each.
The offline entry uses no operator session. An authentication failure
cannot count as a stale-incarnation refusal.

A sender can already have a receipt queue. A changed queue must retain
its head, stay listed and advance its tail by two. Each appended entry
must point to the matching successful command receipt for that sender.
Removing or overwriting an earlier receipt or prune entry fails the check.
The end marker is `return_lost=returned:control-role-not-restored`.
The original survivor remains the sole voter. This checks store decisions.
It cannot establish that a returning daemon authenticates, cleans up real
workloads or resumes its control role automatically.

For one survivor of two with a confirmed protected renewal, use the
separate [`held-return` stage](../src/core/cluster/store/src/recovery/held_return_tests.rs).
This stage binds each old-epoch confirmation to its stored execution
admission before intake. An unapplied tail, another kind of hold, a
missing grant or an unreadable or unbound execution gives no credit.
The ordinary stages still skip publication on active holds.

After publication and two isolated starts, the driver checks the same
lost voter as `return-lost`. It reads the confirmation, admission and
permit records before joining, after restarting in quarantine, after
promotion, after restarting again and at the end. The confirmation
keys, positions and content must agree with the source. Admission and
permit rows must match byte for byte, with no extras. Require all five
checkpoints, `held_return_new_executions=0`, `held_return=verified` and
`return_lost=returned:control-role-not-restored`. A skipped return also
skips the combined result. The same receipt checks as in `return-lost`
apply. These checks cover assignment records in a private store.
They cannot count running VMs on either host.

The [two-guest return check](../src/core/cluster/store/src/recovery/guest_return_tests.rs)
has a separate, ignored test entry. The offline driver never connects to
another process for a return. This check requires one survivor of two,
a held protected execution and a measured lab profile with mesh bounds
already committed in a lab installation. It takes the same private
inputs and verifies the CLI approval and the unchanged original files.
Before intake it checks that the committed profile covers each held
execution and that the installation opted in at bootstrap. The reopened
store must carry the same profile. Seeding requires at least 125 s on the
survivor's boot clock. The timer allows two extra 10 ms ticks for rounding.
That interval is a trial choice for an ordinary lease. It certifies no
maintenance hold or release timing.

For two survivors of four, the [competing worker check](../src/core/cluster/store/src/recovery/competing_guest_tests.rs)
requires both original images, both CLI approvals and the two cold worker
exports from the same cut. Give the lower candidate index zero. Stage the
exports with the same identity files in
`$TMPDIR/workers/canaveral-offline-rehearsal/`, without the approvals.
Use mode 0700 for both directories. Pin its sums file separately
with `CANAVERAL_OFFLINE_WORKERS_SUMS_SHA256`. Both original images must
carry the same measured profile. Use the ignored
`installed_survivor_returns_after_the_two_worker_crashes` entry.

The check independently replays the approvals on throwaway reference
copies and compares both exported databases with them as logical rows.
It excludes the refusal audit table because retry counts and times can
differ. The approved nonces, surrender journals and complete receipt set
must agree. Only copies of the cold exports can seed and publish. The
higher survivor must still refuse publication. Its old store, vote and
append must stay refused on all three starts during the return. The returning
survivor's former mesh key is checked at Join. The two listed losses keep
their revocations. The trial reports `return_survivor` for this path.
Only the separate worker logs and exit observations establish network
exchange and process deaths.

The private store sends the frozen node identity and the recovered
leader's issuer to a same-user companion on c1. The socket identifies a
user. The store trusts that user's account of the network exchange and
certificate issuance. It checks the incoming
join against that frozen row. Only after a restart in quarantine does
it challenge the next incarnation for the current ledger and revocation
revisions. The report must come from that incarnation, match those
revisions, cover the fresh mesh key and report no resources. Each report
gets a fresh observation, reused while the store's mesh drain is pending.
External boot samples bracket the promotion calls. They do not measure
the store's internal drain. Missing samples, a reboot, a backwards step or
a window longer than 75 s fail the trial. The companion must confirm
promotion after the store checks
the second restart and the stale and current commands. The five execution
comparisons are repeated with a final read after shutdown.

The portable regression supplies a peer on a local socket. It rejects a
different enrolment key, earlier sender, stale watermark and foreign issuer.
The installed trial uses a separate guest. Raft still runs in isolation,
the original cluster never opens the recovered image, and a promoted node
has no vote. Neither test starts workloads in the new epoch.

The [two Linux companion entries](../src/apps/daemon/src/node_enrolment/control/lab_return.rs)
require a test binary with `native-host-fixture`. Check their message,
identity, clock and file preconditions on Linux before a guest run.

```sh
cargo test --locked -p canaverald --features native-host-fixture --bin canaverald -- \
  node_enrolment::control::lab_return:: --test-threads=1
```

In the opt-in trial, c2 checks c1 against its admitted voter checkpoint.
That stable checkpoint can name only c1 as a voter if c2 was a learner
when admitted. It must name c2 as a peer. The store separately checks
that the approved lost node was a voter in the frozen roster.
The returning node proves its recorded enrolment key on that TLS session. A one-use
X25519 exchange and confirmation on the same stream check possession
of the fresh mesh key at both Join and cleanup. The guest has no active
mesh. The revocation revision in its report is the trial watermark
received from c1. A boot-specific inspection covers the empty resource
sets. The companion on c1 signs a short-lived lab-only leaf naming the
recovered epoch, returning incarnation and fresh mesh key. The regular
node certificate decoder must refuse it. The store receives only the
issuer and fingerprint, and c2 receives no certificate. This covers the
test exchange. It grants no membership or runtime authority.
Both crates check the [same two example frames](../src/core/cluster/store/src/recovery/guest_return_wire.json).
The daemon serializes them, and the store decodes them into the domain
types and checks the round trip. The store alone uses the persistence API.

The opt-in `compete` stage requires two survivors of four and uses the two
existing CLI-signed approvals, one naming each survivor. Two tasks in the
same test process wait at a bounded rendezvous and then independently take in
their own approvals on separate private copies. Both durable self-pledges
must finish before either claim is delivered. The rendezvous makes both
intakes eligible to run concurrently, with no requirement that their SQLite
transactions overlap or commit in any particular order. Collection and
publication on both copies must first refuse because each has only its own
receipt. The driver then supplies the higher candidate's approval and
self-pledge to the lower survivor, which must refuse it. It delivers the
lower candidate's approval and self-pledge to the higher survivor, which must
convert. Those deliveries run in that order. The driver asserts the sending
peer's identity from the copy that returned each durable receipt.

`competing_self_pledges=2` and `competing_incomplete_sets=2` record the
self-pledges and their collection and publication refusals. The driver
reports `competing_higher_claim=refused`, requires the lower candidate to
collect both receipts, and verifies `competing_loser_publish=refused` after
the converted survivor fails both collection and publication and leaves no
published store. The lower candidate then follows the same eligibility
checks, readback and two isolated starts as `restart`. Fresh approvals are
checked against the invocation's real wall clock, as in `intake`.

The opt-in `crash` stage rehearses proof 8's acknowledger crash. It takes the
same inputs and the same path as `compete`, except for the higher survivor's
conversion. That runs in a child of the test executable, the one the
conversion crash test uses, on the driver's own work copy. The child is
authorized by a fresh token in that private copy's directory and receives the
approval, the candidate's receipt and the invocation's time over a pipe. The
driver allows ten seconds in total to send the request and receive the
reply. The envelope allows for both copies of the signed lists. Either end
refuses an oversized request. Even on a timeout the driver kills and
reaps that one child through its `Child` handle before the candidate records
the reply. It checks that the converted survivor's journal already holds
the receipt and that both copies refuse collection and publication.
Only then does it replay the same claim against the reopened copy, which must
return the identical receipt. The reply read before the kill is used for
these comparisons and is never recorded.

`competing_self_pledges` counts the self-pledges, `crash_child_deaths=1` the
process killed before the receipt was recorded,
`crash_conversion_durable=1` the journal check,
`crash_blocked_publications=2` the two refusals to publish,
`crash_replay_identical=1` the replay and `crash_winner_restart=verified` the
published candidate's two isolated starts. A replay tail or hold still skips
publication, and then there is no `crash_winner_restart`. Only the
acknowledging process dies, and only after its transaction committed and it
replied. A kill during the transaction, loss of the candidate, power or disk
failure and a relaunched daemon are not covered. The replay reopens the store
in the driver's own process.

The opt-in `held-grant` stage is a separate stage for two of four survivors
whose only holds are keyed protected renewal confirmations (D123). Every
other stage keeps skipping publication for any hold, including these. Before
intake, it reads both survivors' confirmations through the store's own
codecs. Each must be a protected renewal keyed by the execution
it renews, filed at its own confirmation position, with its leader and
execution in the old epoch. For the other survivor, any confirmations must
pass the store's validity and restore checks before intake. For the selected
source, the driver records those checks and publication enforces them. It reports
`held_grant_scope=store-mechanics-test-clock-memory-transport-only`,
`held_grant_source_confirmations`, `held_grant_source_valid`,
`held_grant_source_restorable` and
`held_grant_other_survivor_confirmations`. The other survivor's
confirmations are not carried, because only the selected image is
published. The stage then runs the `crash` flow: competition, the lost reply
and its replay. It reports `seed=skipped:<reason>` and
`held_grant=skipped:<reason>` and starts nothing when the selected log has an
unapplied entry (`replay-tail-not-empty`), when any survivor has any other
hold (`other-holds-present`) or when the selected source has no confirmation
(`no-held-grant`). Otherwise it seeds under the grant tests' renewal policy
with the same stand-in timing, because a confirmation does not lengthen the
drain. The store's own publication then decides. The readback runs every
check above, except that it requires the selected source's confirmations
instead of none. Each must have the same key, position and content and still
name the old epoch, there must be no other confirmation, and the store's
checks must give the same results. It reports
`readback_carried_confirmations`,
`readback_carried_confirmations_unchanged=true`,
`readback_new_epoch_confirmations=0` and `readback_other_active_holds=0`
in place of `readback_active_holds`. Both isolated starts repeat that
comparison on the running store
(`held_grant_starts_carried_unchanged=2`,
`held_grant_starts_new_epoch_confirmations=0`). They check the nonwinner as
`restart` does, and then the stage reports `held_grant=verified`. A missing,
changed, refiled, retagged or added confirmation is a refusal with a fixed
reason. This exercises store mechanics only, under a test clock and a memory
transport. It qualifies no timing, grants nothing in the new epoch and does
not make any store eligible to run.

The rehearsal uses the test-only `Enabled` entry, the default replay policy,
the seed timing and two test clock samples, caller-asserted survivor
authentication and a domain effect that applies the domain's own
`remove_control_authority` under the version the frozen log records (or a
placeholder when no retained entry records one). The restart evidence is
local store startup only. Production recovery, daemon startup, real
transports and TLS, replication, a completed rejoin, signing or dispatch authority,
host fencing, replaying a tail, draining holds, and wait timing on a
qualified clock remain untested here. The regular tests use fixture stores.
The competition fixture puts the higher-ID survivor first and gives it the
selected log. The lower candidate still publishes and starts twice. With
an unapplied tail on the selected log, the same competition converges and
skips seeding, publication and both starts. Another runs `crash` on both of
those fixtures.
One gives the selected survivor a fully applied log
with two offers and an activation. Intake succeeds and the driver reports
`seed=skipped:holds-present` and `publish=skipped`. The restart stage
also stops on that fixture and on a fixture with an unapplied tail. A
positive restart fixture carries a sampled renewal cutoff into publication
and checks that it is absent after both opens. A separate fixture pins a
roster through the running store before a membership change. Opening its
published image without durable admission is refused. The driver starts
and restarts a fresh publication with the test gate. Another gives the survivor a
retained renewal grant with no active confirmation, the initial dispatch
capability and a renewal floor, but no hold. The driver publishes, and the
readback reports them carried. A further test runs the same pipeline on a
private copy. It then alters copies of the published store: an extra log
entry, an extra voter, a lost voter's control role, a changed host mesh key,
a missing host row, the recovery key, a missing revocation, dispatch of the
new epoch, a dropped dispatch capability,
an active renewal confirmation, a retagged renewal and a dropped floor. The
readback refuses each with its own reason.

[Five held-grant tests](../src/core/cluster/store/src/recovery/held_grant_tests.rs)
use two real stores whose leaders admitted a protected execution and
confirmed its renewal, as the store grant tests do. On those inputs,
`publish`, `compete` and `crash` still report `seed=skipped:holds-present`.
`held-grant` carries the confirmation through publication and both starts.
On a private copy of the published store, the held readback refuses a
deleted, retagged, changed, refiled or rekeyed confirmation, a second
confirmation and one that is not a protected renewal. The ordinary readback
refuses the untouched copy as holding an active hold. Forging the source's
committing term leaves the stage to the store's publication, which refuses
it as `inherited-state-invalid`. A forged execution epoch or key is refused
before intake. With the selected source intact, the driver also refuses a
refiled confirmation, a non-renewal command or a wrong committing term on
the other survivor. The stage refuses one survivor of two. It skips
publication when the source has no confirmation, when there is also a loss
pin, or when the selected log has an unapplied tail.

The
[signed intake tests](../src/core/cluster/store/src/recovery/intake_tests.rs)
cover D124 on each survivor. They refuse a forged, altered,
other-key, rotated-out-key or other-context signature without recording
anything. They refuse an approval that is expired, misdated, bound to
another installation, epoch, roster, candidate or lost list, or that loses
two of three, and record each refusal. Taking in the exact approval again
returns the same receipt, even after a restart or expiry. Another approval
with a taken nonce, or the original approval after a D120 conversion, is
refused and recorded as a replay. A schema 54 store upgrades with its key and
pledge intact. The disabled entry point refuses before opening the store.
Replay and re-enrolment remain to be tested across control nodes.
The [publication tests](../src/core/cluster/store/src/recovery/publish_tests.rs)
also publish an image carrying old-epoch renewal confirmations, maintenance
offers and an activation, start the recovery epoch and install its snapshot
on a member of that epoch, which then holds the same obligations. They
refuse forged images with a missing, extra or misplaced recovery base, an
old claim retagged as one of the new epoch or bound to the new roster, and
an initial-epoch image carrying a base. Publication refuses replayed holds
that no new member could install and leaves no store.
`an_empty_learner_takes_the_recovery_epoch_only_from_its_snapshot`
provisions a genuinely empty learner of the recovery epoch and refuses,
before writing anything, the disabled entry point, the ordinary empty-member
path, the initial epoch, a missing, stale or foreign seed and a transport of
another epoch. The pending learner refuses a start without a seed,
standalone, under another installation, node or epoch, as a bootstrap or
for recovery, and a tampered marker, identity or log. It stores and applies
no epoch-1 entry, and refuses an older, newer or foreign image and one that
lacks the epoch record, staying pending. The epoch's hold-carrying snapshot
then gives it the epoch and every inherited hold, it applies the log that
follows and refuses an older image, and after a restart it is a learner
that refuses old-epoch votes and appends, reads nothing locally, never
campaigns and cannot bootstrap or publish an epoch.
`an_empty_learner_joins_the_recovery_epoch_through_raft_and_restarts` adds
such a learner to a running recovery epoch, which sends it the snapshot and
log through Raft; it restarts, catches up again and does not campaign once
the leader stops. That join uses the hold-carrying image, whose inherited
dispatch capability names only an old-epoch identity: the sole voter
negotiates and commits support of its own epoch before adding the learner,
which then holds every inherited hold exactly.
`a_recovery_epoch_certifies_a_learner_again_before_promoting_it` refuses to
promote a learner that cannot carry dispatch on a fresh channel and then
promotes it into the epoch's own capability.
The [dispatch tests](../src/core/cluster/store/src/recovery/dispatch_tests.rs)
publish a lone survivor's own log carrying a real keyed protected grant and
a real dispatch activation. Publication compacts that log, so the gated
sole voter, which cannot use the inherited capability and is refused while
its own transport cannot carry dispatch, commits support for its own
identity and adds a genuinely empty, gated learner through Raft. The learner
restores the keyed grant, keeps the renewal history and the inherited
capability exactly, and restarts. Images that relabel the grant or either
capability, file one under the wrong epoch or place the epoch's own before
its base are refused.

The first [store integration test](../src/core/cluster/store/src/recovery/store_integration_tests.rs)
uses a publication without VM dispatch history. Two survivors of four
revoke both lost voters at one cut. The lost voter in slot 1
returns through `Join` and stays quarantined across a leader restart. The
managed membership path refuses it as a learner both before the join and
while it is quarantined. Before the join, a promotion is stale. A cleanup
report older than the cut, and a proof for slot 0's revocation, are
refused and write nothing. It is promoted only after exact cleanup, under a
qualified profile committed as an ordinary Raft entry, with a full drain on
the leader's clock. Then `create_learner` provisions an empty store under
the same node ID, which the leader admits. That store installs the epoch's
snapshot, applies the log and catches up across a restart of both nodes.
Slot 0's revocation stays open throughout. It uses the test-only
`Enabled` gate and the fixture key, rows, domain effect, in-memory network
and clock gate as stand-ins.
A second test runs the same cut from a selected image that is the other
survivor's own installation, with a real keyed protected grant and a real
dispatch activation for that survivor's exact voter. The candidate replays
it under the renewal policy, and leads under that policy with lease-aware
membership. Slot 1 rejoins and is promoted. The inherited capability
certifies no voter. If the sole voter's transport cannot carry dispatch,
the prepared intent stays pending and the refused apply commits no
membership or capability. Retrying the same operation first certifies
exactly the voter of the new epoch.
The gated, empty learner restores the grant and holds both capabilities and
both cut slots exactly, across a restart of both nodes.
Once that learner holds the snapshot, and again after the restart, the test
covers proof 8's command to the earlier incarnation. It compares the same
commands for incarnation 2 and incarnation 3, with leader, epoch, roster and
learner role unchanged. The leader's receive path refuses the node's own
inventory report, forwarded as incarnation 2 at the current epoch, and the
rejoined learner cannot forward it as its predecessor. Committed as leader
entries, the report, the scheduler's `SetPlacementHold` and an operator's
`ConfigureNode` for incarnation 2 apply as `StaleIncarnation`. None of them
writes a record. The same commands for incarnation 3 apply on both
replicas. The report also succeeds through the learner's own forwarding.
The sender
identity handed to the receive path stands in for TLS authentication; the
old machine itself, its epoch-1 store and the daemon's routing of a late
command are not part of the test.

The [keyed grant tests](../src/core/cluster/store/src/recovery/grant_tests.rs)
confirm a real protected renewal through the leader-command path, publish
it, and install the recovery epoch's snapshot on a gated member, which
restores the keyed grant against the inventory and ledger at the old
epoch. Publication refuses a keyed grant whose old leader renews an
execution of the new epoch, whose committing term the ledger never
recorded, or that is filed under another execution, and leaves no store;
snapshot validation refuses the first.

The [old-reader tests](../src/core/cluster/store/src/tests/old_readers.rs)
pin the gate for managed database records and bindings. Schema 57,
`CNVSNP45` and `canaveral-store/33` change together. A binary with schema 56
refuses the current store at open, refuses its snapshot marker and cannot
negotiate either current ALPN.
`schema_upgrade_reseals_the_first_release_snapshot` upgrades the 0.10.0-rc.1
image at schema 52, `CNVSNP43` at schema 55 and `CNVSNP44` at schema 56 to the
same current image. `database_binding_and_receipts_survive_restart_and_snapshot`
checks database records, name uniqueness, service deletion and the original
operation outcomes after reopen or snapshot install.

The [clock tests](../src/core/cluster/store/src/recovery/clock_tests.rs)
cover gate 3 of recovery. They publish another survivor's image and a lone
survivor's own image, each carrying a renewal floor, a promise reservation
and a loss anchor measured on the source's clock, and start the result on a
controlled clock. Under another origin, and under a reused origin ahead of
or behind the copied reading, the first sample stamps a fresh cutoff and
restarts the reservation's full hold, a restart on the same clock keeps the
fresh cutoff and a reboot restarts it. The copied loss anchor names the old
epoch and is gone after start.

Use logical or injected clocks for expiry, backoff and retries. For
multi-process tests, wait for a readiness line, acknowledgement, socket
frame or other observable transition. If no event is available, poll the
specific condition with a monotonic deadline and a diagnostic on failure.
Keep retry loops, subprocess waits and network reads bounded. Use temporary
roots and OS-assigned ports. Do not retry a failed assertion to get green CI.

Paused Tokio time advances only while the runtime is idle. Poll under paused
time with a sleep, never a `yield_now` loop: the loop keeps the runtime busy,
so no timer fires, including the timeout meant to bound it. A long seeded
simulation on paused time also needs a wall-clock bound that reports the seed
and its last progress, as the replication membership liveness test has.

Print every simulation seed before running it and add a small, fixed
regression reproducing a failed seed. A seed reproduces the inputs. A
process crash scheduled relative to a real timer can still land in a
different instruction, so PR tests also park the child at explicit write
boundaries before killing it.

The [core soak](../.github/workflows/core-soak.yaml) runs only when
dispatched. Its repeat job has a 50-minute limit per Linux or macOS runner. It
repeats every store and daemon test binary three times, runs the extended
crash and replication schedules, and runs the two ignored store measurements. The summary records each run's result and
seed. A measurement is diagnostic and has no shared-runner throughput gate.
Reproduce with `CANAVERAL_TEST_SEED=1729 bash tools/ci/repeat-tests.sh`.

The soak's Linux lease job checks the repeated-carry safety invariant
with every independent per-tick clock-rate choice of 1 or 2, within that
model's bounds of two voters and one target. The required pull-request
suite checks the same invariant with the host fixed at the slower rate
and the controller and voters at the faster rate.
Run the soak check locally with `src/core/cluster/models/lease/check.sh soak`.

Fix a flaky test by finding the missing synchronization or product defect.
If a temporary quarantine is necessary, list the qualified test ID, owner,
issue and expiry date in [quarantine.yaml](../tools/ci/quarantine.yaml)
and keep another passing proof for the capability. Validation prints the
inventory and rejects undeclared skips, stale entries and expired quarantines. Track investigation and restoration on the
existing issue. Measurements and intentionally longer soaks are listed under
`extended` in that file and provide additional evidence.

### Foundation timing inventory

| Location | Current dependency | Event-driven or clock-controlled form |
| --- | --- | --- |
| HTTP connection cap | Checkpoints confirm that two accepted sockets hold their permits before a third connects. | Kept separate from header deadlines to avoid relying on idle sockets or a fixed permit-drain sleep. |
| HTTP unanswered pings and close | Bounded polling waits for stream-slot release, then reads buffered Ping and Close frames. The client stays silent until release. | Expose a slot-release event from the test listener and drive heartbeat deadlines with an injected clock. |
| HTTP idle watch budget | A 400 ms observation checks that idle streams cause no store reads. The process CPU sample is informational. | Advance a test clock past several heartbeat ticks while a transport barrier confirms each tick ran, then inspect read counts. |
| HTTP partial headers and bodies | A real incomplete request waits on EOF or 408. The two-second observer timeout bounds the test. | Keep the socket test with a generous observer deadline. Test request, body and header timer policy with paused time separately. |
| HTTP fixture clocks and authentication pacing | API expiry and rate limits read wall time. The sign-in unit test expects the fixture to stay in one window and verifies a monotonic minimum delay. | Inject time for account and source windows, use a manual pacing permit, and advance wall-time fixtures through prepared commands. |
| HTTP and daemon latency measurements | Ignored measurements use monotonic elapsed time. | Keep in benchmarks. Assert ordering and outcomes in portable tests. |
| Durable daemon readiness and cleanup | Structured listener readiness, process exit and bounded polling of status, health and credential-file removal. | Preserve explicit lifecycle events. Use a status update notification for the polling assertions if the daemon exposes one. |
| SQLite failed apply recovery | Bounded polling waits for OpenRaft to report the core stopped. | Await an OpenRaft metrics change or shutdown completion once the test observes that signal. |
| SQLite crash window sampling | Seed-derived delay follows the child's `GO` marker. Fixed crash points already park on explicit events. | Keep seeded sampling for scheduler interleavings. Convert any reproducible failure to a parked boundary test. |
| Listener accept backoff | The unit test verifies a monotonic minimum delay inside a two-second outer timeout. | Drive the retry timer with paused Tokio time and assert the retry sequence. |

### Package-specific inventories

Register package-specific sources and suites in a file ending in
`.coverage.mjs` next to the checker. A registration that sets
`platformJob: true` must run `node tools/ci/check-coverage.mjs --job core/JOB`
after its tests. The central check verifies that the required job has both
commands. The job inventories its own tests on each runner in its matrix.
Register a command's checkout-relative `cwd` if it runs below the root.
The per-job check is the only source of credit for such a suite, so a skipped
or cancelled job earns no coverage and a test skipped on one platform is never
credited there from another. The central check reports these capabilities
separately. List a job's exact runners in the file's `runners` export.
Custom Rust harnesses list their executed cases with `--list --format terse`
and a `: test` suffix on each name.
On macOS, the Apple helper job inventories the built XCTest package with
`swift test list --skip-build` and uses the same filter as its test step.
Swift coverage IDs use `Target::Suite.testMethod`.
For a privileged libtest harness, gate its entry points behind a dedicated
Cargo feature and explicitly launch them in the hosted script. Register the
script as the job command, the feature build as `inventoryCommand`, and the
exact launched test names as `explicitIgnored`. Only those names count
toward that job's coverage.

Record hardware evidence outside CI in the map's `unhosted` list with a
`capability` and `reason`. These entries are excluded from coverage totals.
An ignored libtest native trial also belongs in the quarantine file's
`extended` list, with its platform job if the central inventory cannot see it.

Installer errors, platforms, operations, phases, result variants and the
`Host` and `FixtureDaemon` trait methods are derived from the Rust
declarations in [installer.coverage.mjs](../tools/ci/installer.coverage.mjs).
Installer flags come from the compiled Clap tree that the foundation run
reports. On Linux and macOS, `core/installer` checks the installer with the
default daemon and `core/installer-no-default` checks the daemon with default
features disabled. `core/installer-windows` checks feature gating and
unsupported-platform errors. Each ends with its own `--job` inventory, so
every test mapped to it must run on each runner in its matrix. Real
service-manager changes are listed under `unhosted`.

## Required CI and draft feedback

[Validate Canaveral](../.github/workflows/validate.yaml) uses a single
required GitHub Actions check and GitHub's merge queue.

| Event | Checks | Result |
| --- | --- | --- |
| Draft push | Workflow and config lint, boundaries, the planner, gate and checker tests, source coverage | `ci-draft` |
| Mark ready or update a ready PR | Repeat fast checks, then smoke-test the built CLI when a crate is affected | `ci-required` for queue admission |
| Merge group | Full job set and compiled coverage inventory on the batch SHA | `ci-required` for this batch |
| Push to main with a verified queue result in enforce mode | Verify the landed SHA, link to the queue run and [refresh changed caches](#queue-timing-and-caches) | Verification summary |
| Push to main without reusable queue evidence, or in shadow mode | Report the verdict and run full validation | Full validation result |
| Forced | Full validation through a manual dispatch, the core soak, or `ci:full` on a PR | The gate for the triggering event |

### Ready pull requests

Detection compares the checkout of GitHub's proposed merge with its first
parent on every active PR event. It uses the [area map](../tools/ci/ci-areas.json),
document readers, changes to coverage entries and Cargo dependencies.
Unknown inputs, forks, missing dependency graphs and CI policy changes
select all targets **in the current stage**. A document without readers
can skip all builds. Superseded pushes cancel earlier PR runs. Draft
results cannot satisfy the ready gate.

The [stage selector](../tools/ci/ci-gate.mjs) supplies literal
matrix entries. Core jobs run on a pull request only with the `ci:full`
label. The gate checks the plan against the tested SHA, matrix
outputs, job results and coverage mode. Empty matrices must be skipped.
The workflow summary lists selected checks and deferred suites. The
`ci:full` label requests full validation, including on a draft. A draft
still reports only `ci-draft`.

The only smoke target, `rust`, builds the Canaveral client and asserts its
version and exit status on a Linux runner.

Title, body and ordinary label edits on a ready PR carry the outcome of
the corresponding validation for that head and base. A separate concurrency
group lets the original finish. Retargeting the base starts fresh validation.
The gate reads live PR and branch data. If it cannot confirm the queue,
a staged ready run fails. Use full validation and strict up-to-date branch
protection before considering a serialized merge.

For a GitHub stack, Actions can name the stack target while the pull
request API names the branch directly below. The gate checks the open
layers in GitHub’s stack record against the tested merge commits.
GitHub still counts merged PRs in the stack size and position. The
gate locates the PR by that position, then checks each open lower
layer’s live branch tip against the corresponding second parent. The
first-parent chain must end at the live stack target. A missing layer,
moved branch or incomplete chain requires a fresh run. The ready gate
still checks the queue rule on that target.

While the PR depends on another open layer, a metadata edit can reuse
the proof only for the same stack, position, target and immediate base
branch and commit. Once the PR targets the trunk directly, a metadata
edit can reuse a validation against the exact trunk commit even if the
PR retains its original position. Proofs against the preceding branch
or a different trunk commit no longer count. Only the original validation
checks ancestry and the queue rule to allow a base advance.

### The merge queue

GitHub creates a new merge group when the base or batch changes. Every
required job must pass on that candidate. A failed batch must be split or
fixed and validated again. The full audit compiles and enumerates tests
and CLI surfaces that the fast `--sources` audit defers.

Keep job dependencies, cancellation, matrices and cleanup in GitHub Actions.
Use package commands, Git, Cargo and Node's test runner directly.
Keep custom code for Canaveral's dependency graph, gate rules and product
assertions. To rerun the smoke test, run
`cargo test --locked -p canaveral-cli --test client_binary`.

### Queue timing and caches

The full gate requires every leg. The split runs independent suites concurrently
on the same Linux and macOS matrix, with a final inventory check on each runner.
The top-level compiled coverage audit still enumerates the domain, store, daemon
and CLI tests and the public CLI surfaces.

| Jobs | Work and cache |
| --- | --- |
| Foundation daemon and CLI (`foundation`), Foundation domain and store (`foundation-store`) | The daemon leg keeps the agent and CLI fixture builds, HTTP, seed, OpenSSH and Linux QEMU tests. The store leg runs domain/store with all features, formatting and the pinned dependency policy checks. Each writes its own compiled cache on main. |
| Installer default daemon (`installer`), Installer feature-disabled daemon (`installer-no-default`) | Default installer fixtures use the daemon cache. The feature-disabled job builds its fixtures and saves a separate cache. Windows compatibility keeps both feature checks in its existing job and restores downloads. |
| Linux mesh wire | Retains a compiled cache for its native feature set. |
| MCP, `validate` and soak repeat | Restore the default daemon cache. Cargo checks which artifacts match the current build. |
| VM driver/Linux VM/Firecracker/Apple helper, mesh control/macOS mesh wire, host supervisor, capability agent/Windows contracts, storage local/image, boot bundle, Apple ownership helper, mobile drivers, Rust SDK | Restore shared Cargo downloads by runner OS and architecture. On a main cache miss, the VM driver job fetches the full lockfile before saving, on all three systems. |
| All five lease jobs and lease soak | Use one TLC key for the pinned upstream revision and the checksum-verifying script. Lease proofs writes the cache on main. |
| Canaveral Console | Uses a cache of its own, keyed on the lockfile, manifest and toolchain in `src/apps/console/`. It holds the Console's Cargo downloads and compiled dependencies, about 0.6 GB compressed. |
| Container runtime, project network and the ARM64 guest agent | Use no cache. |

Budget up to 3 GB for macOS compiled outputs, 3.5 GB for Linux compiled
outputs, and 0.5 GB for Cargo downloads and TLC, with 3 GB of headroom under
the 10 GB repository limit. These are working-set targets for the current keys.
The Cargo download cache keeps registry archives and Git object databases.
The full-lockfile fetch fills it without compiling crates or archiving a build directory.
Use Actions cache usage to check the totals after priming and during lockfile
rotations, when GitHub can retain prior generations. Compiled caches retain
dependency libraries, fingerprints and build-script outputs. Incremental state,
standalone binaries and test executables stay local.

Compiled compatibility keys include the runner image label and architecture,
the Cargo profile and debuginfo settings, the build's feature group,
`rust-toolchain.toml`, the root workspace manifest, the manifests of the workspace
members under `src/` and `tools/build/`, `.cargo/config` and `.cargo/config.toml`.
A compatible older lockfile cache can seed the new exact `Cargo.lock` key. Cargo always validates and rebuilds
artifacts as needed. Build or cache layout changes also require updating the
feature group or cache version when they make prior outputs incompatible.

Candidates and pull requests only restore. Writer jobs save misses on
`refs/heads/main` after their tests pass, because GitHub shares a cache with
every branch only when the default branch saved it. A verified push builds
nothing on main, so the `refresh-caches` job in
[Verify main validation](../.github/workflows/main.yaml) fills that gap:

- It runs when the push changed a file that forms a shared key: the Cargo
  or toolchain manifests and lockfiles, `src/core/cluster/models/lease/check.sh`, the cache
  action or `main.yaml` itself.
- It calls `core.yaml` for exactly the jobs that save a cache. They run their
  ordinary commands, so a refreshed cache always matches what those jobs
  build, and no second list of build commands can drift. A test keeps the
  selection equal to the jobs with a save step.
- A push that needs full validation skips it, because that run contains the
  same jobs.
- `refresh-console-cache` does the same for the Console alone, when a file that
  forms its key changed. A core lockfile change does not rebuild it, and a
  Console lockfile change does not rebuild the core caches.

A core refresh uses 11 runners and about 80 runner minutes, and a Console
refresh uses one runner. GitHub evicts entries
after seven days without access or to stay within the repository limit. After
an eviction, or after a build label or profile changes in `core.yaml`,
dispatch **Verify main validation** on `main`. Until then a candidate can run
cold; the sub-15-minute timing target was measured with cold caches. Cache
state never changes which checks run.

### What the required check establishes

On a pull request, GitHub runs `validate.yaml`, the reusable workflows it
calls, the planner, the gate (`tools/ci/ci-gate.mjs`) and the coverage
checker from the pull request's own merge commit. A pull request that edits
them therefore defines its own gate. It can drop a job, weaken a check or make
the gate exit successfully, and it still posts a green `ci-required`. That was
already true of the workflow file before draft scoping, and nothing a pull
request changes can alter it.

A green `ci-required` therefore establishes that the candidate passed the gate
as the candidate defines it. When the pull request leaves `.github/` and the
gate tooling in `tools/ci/` unchanged, that definition is the one on the
base branch. It does not establish that a pull request which edits them
passed the base branch's requirements, and the gate is not a trust boundary
on its own.

Inside the repository, these rules limit the exposure without making the gate
trusted:

- Merge queue groups always run every required job, whatever the change.
  CI policy changes select the broadest PR matrix.
  A candidate can still rewrite these rules for its own run.
- Such a change should receive review from a code owner who reads the
  workflow and gate diff, not only the check result. `.github/CODEOWNERS`
  lists these paths, but nothing enforces that review yet; see below.

Protecting the gate needs a repository or organization ruleset that requires
a workflow from the default branch (a protected source), so that a pull
request cannot replace the workflow or the gate it runs. That is an owner
action in repository settings. It is not configured here.

### Main after the queue

[Verify main validation](../.github/workflows/main.yaml) checks the
landed SHA against the same repository's `validate.yaml` workflow ID and
path. It requires a `merge_group` run on `gh-readonly-queue/main/…` for
that exact SHA, with a successful latest attempt, exactly one successful
`ci-required` job, one successful `validate` job and no unsuccessful
jobs in the latest job set. The aggregate gate accounts for the required
matrix and reusable-workflow jobs by ID. The verifier relies on that
accounting because the Actions API shows display names for those jobs.
On a partial re-run, the verifier accepts carried successful jobs.
The successful `ci-required` job must itself have started in the latest
attempt to account for those results.
An exact SHA match establishes that the queue tested the whole tree and
executed the workflow policy of the landed commit, including when a push
contains several commits. A verified push links to that result.

A push without a queue result for its exact SHA runs full validation.
This can happen on a direct push or when a squash or rebase lands a
different SHA. Conflicting, pending, superseded, unsuccessful or
unreadable evidence also triggers the full suite. The verifier
reads the latest jobs in pages of 30 and allows ten seconds per API
request and a minute overall, including retries. The verification job
summary records the fallback reason.

To force a full run, dispatch **Validate Canaveral** on `main`. Set
`MAIN_VALIDATION_MODE` to `shadow` in `main.yaml` to run the full suite
on every push and report what `enforce` mode would have done.
A newer push never cancels or replaces a run on `main`.

### Repository settings this depends on

State recorded on 15 December 2026.

| Setting | State | Who changes it |
| --- | --- | --- |
| Default workflow token read-only, and Actions cannot create or approve pull requests | Set. A workflow token cannot supply the required review or write a check named `ci-required` | Repository administrator |
| `ci-required` is the required check, pinned to GitHub Actions as its source | Set | Repository administrator |
| `pr-description` is a required check next to `ci-required`, pinned to GitHub Actions | Set on 19 December 2026. The job reports success on merge groups, so it also satisfies the queue check. | Repository administrator |
| `main` requires a pull request and squash merges through the merge queue (all-green grouping), and forbids force pushes and deletion | Set | Repository administrator |
| Immutable releases | On | Repository administrator |
| Code-owner review | Advisory. [`.github/CODEOWNERS`](../.github/CODEOWNERS) names owners, but no ruleset requires their review. The rule is switched on once agents open pull requests from their own GitHub App identity, so the owner's approval counts, and CODEOWNERS is narrowed to the CI trust boundary | Repository administrator, after that change |
| Allowed-actions list | Set at organisation level | Organisation administrator |
| Secret scanning and push protection | Blocked by an enterprise policy | Enterprise owner |

Keep `PR message policy` advisory while it lacks a `merge_group` trigger.
The organisation ruleset's commit message pattern enforces the squash
title at merge.

CODEOWNERS covers the workflows and local actions, `tools/ci/**`, the other
gate tooling (`tools/ci/check-no-python.mjs`, `tools/ci/check-boundaries.mjs`,
`tools/ci/githooks.mjs` and `src/core/cluster/models/lease/check.sh`), the root Cargo and npm
manifests and lockfiles, toolchain pins and license policy, the pinned
container runtime assets, the guest image signature policy and formatter pins,
the browser pins and the image build scripts under `tools/`. The file alone
enforces nothing: GitHub requires these reviews only when the target branch's
protection or ruleset turns on "Require review from Code Owners". When that
happens, also dismiss stale approvals when code changes and require approval of
the most recent reviewable push from someone other than its author.

- To make the gate a trust boundary, use an organization or repository
  ruleset that requires a full validation workflow from the default branch or
  another protected source outside the candidate branch. That workflow and its
  gate must come from the protected source and use the candidate tree only as
  test input. It must not import the candidate's planner, gate implementation
  or policy to decide what must pass. This is not configured. Until it is,
  require the exact `ci-required` check from GitHub Actions; code-owner
  review of the gate's own files stays advisory.
- Either require branches to be up to date before merging or require the merge
  queue with full validation on `merge_group`. An older green check must not
  satisfy a check for a new merge base. The gate re-reads the base only while
  it runs; this rule covers a base that moves after the gate has finished.

See [ruleset rules](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/available-rules-for-rulesets)
and [merge queue configuration](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/configuring-pull-request-merges/managing-a-merge-queue).

### Failure alerts

Failed runs on `main` and dispatched runs reach people through GitHub's
Actions notifications only: there is no notifier workflow and no secret.
GitHub notifies the user who triggered the run: the merger for a queue push to
`main`, the dispatcher for a manual run. Each maintainer sets "Actions: notify
on failed workflows only" in their own GitHub notification settings.

### Dependency updates

[Renovate](https://docs.renovatebot.com/) proposes updates to GitHub Actions,
npm and Cargo dependencies from `renovate.json` at the repository root, which
extends the organisation preset. Automerge is off: every update arrives as a
pull request that goes through the same checks and review as any other change.
The file sits in the `tooling` area, so a change to it runs `core/tools` and
the always-on checks rather than the full suite.

1. In the organisation's installed GitHub Apps, open Renovate → Configure.
   If access already covers all repositories or includes Canaveral, leave
   it in place. Otherwise grant access to Canaveral.
2. In the Renovate job log for this repository, check that the latest run
   loaded the shared preset and finished without configuration errors.
   A Dependency Dashboard issue requires GitHub Issues to be enabled.
3. Check the first update against the [hosted checklist](#hosted-checklist).
   Leave automerge off.

Some updates stay manual, because a bump needs more than the manifest
change. `actions/cache` is pinned by its commit in `workflow-startup.test.mjs`
and `check-coverage.mjs` as well as the workflows, so a bump is one deliberate
change to all three files. The organisation's PR-message workflow follows its
`main` branch on purpose. Runner labels and the `node-version` input are chosen
with the toolchain, not by a bot. `tools/build/browser-image` is excluded because
its Playwright version is tied to `browsers.lock`. A Cargo update changes only
the lockfiles, and every action pin keeps its version comment, which
`tools/ci/renovate.test.mjs` and `workflow-startup.test.mjs` check.

### Runner use

The first full run of the new core
([run 49426900932](https://github.com/seventwo-studio/canaveral/actions/runs/49426900932))
used 63 jobs and about 194 runner minutes, and took 13 min 56 s from start to
finish. The last full queue run before the rebuild, with every check of both
designs, used 257.9 runner minutes on 76 runners
([run 49378551677](https://github.com/seventwo-studio/canaveral/actions/runs/49378551677)).

| Full validation | Jobs | Runner minutes | Elapsed |
| --- | ---: | ---: | ---: |
| Last run with 0.9 | 76 | 257.9 | |
| New core, measured | 63 | about 194 | 13 min 56 s |

The longest jobs set the time to merge. In the measured run they were the
Linux mesh wire fixture (791 s), the macOS daemon job (661 s) and the macOS
feature-disabled installer (639 s).

### Hosted planner results

On 15 December 2026 the following ready pull requests ran exactly
`detect`, `validate`, `workflow-lint`, `smoke (rust)` and `ci-required`.
The links point to the planner logs. Each `impact.core` list matched
`node tools/ci/ci-plan.mjs <base> <head>` with full commit IDs. These
lists describe affected jobs. The ready stage deferred all core jobs
to the queue. To replay the comparison, use base `cdf223f1` and heads
`0730f567` (#288), `b9ac1bfd` (#287) and `a12edd63` (#286). Expand each
revision with `git rev-parse` first. Short IDs trigger the full-suite fallback.

All three lists include `foundation`, `foundation-store`, `host-executor-native`,
`linux-mesh-wire`, `lab-linux`, `lab-macos`, `installer`, `installer-no-default`,
`installer-windows`, `mcp` and `tools`.

| Input | Why Rust smoke ran | Additional affected jobs |
| --- | --- | --- |
| [Docs only, #288](https://github.com/seventwo-studio/canaveral/actions/runs/49578033733/job/152661387276) | The domain contract test embeds `docs/architecture.md`. | `container`, `container-native`, `sdk`, `console` |
| [One crate, #287](https://github.com/seventwo-studio/canaveral/actions/runs/49577879886/job/152660858473) | The Swift helper lives under `canaveral-vm`. | `vm-driver`, `vm-linux`, `apple-helper`, `host-supervisor`, `vm-firecracker`, `swift-package` |
| [Shared input, #286](https://github.com/seventwo-studio/canaveral/actions/runs/49577665036/job/152660069328) | The root `Cargo.lock` change accompanied the `canaveral-apple-native` manifest and source change. | `apple-native` |

### Draft validation time

The validation workflow pins Node 24.22.3, which the Ubuntu 24.04 runner
image cached during measurement. A cache miss downloads the same version.
The job resolves the pinned Rust toolchain once before the tests start.
Otherwise two Cargo processes can race to install the same components.

The boundary and dependency graph checks run in sequence while Node runs
up to four test files at a time. The step waits for both groups and fails
if either fails. Seeded boundary tests scan each distinct Rust source text
once while it remains cached. A changed overlay gets a fresh scan.

### Hosted timing samples

Measure successful first attempts from workflow creation to the final update
(`updatedAt - createdAt` in seconds). Use the first five qualifying runs per
stage after the rebuild, including the first queue candidate with the new
workflow. Sort each set and compare its middle value with the strict target.

Use `gh run list -w validate.yaml --event pull_request --json databaseId,createdAt,updatedAt,conclusion,attempt`
and inspect `gh run view <id> --json jobs`. Separate drafts (`ci-draft`) from
ready runs (`ci-required` with a ready plan). Exclude carry-forward and full
runs such as [#285](https://github.com/seventwo-studio/canaveral/actions/runs/49564623406).
For the queue use `--event merge_group`. For main use
`-w main.yaml --event push --branch main` and check that verification
accepted the queue result and skipped fallback validation. Include any
cache refresh in the elapsed time.

On 15 December 2026 the first [draft](https://github.com/seventwo-studio/canaveral/actions/runs/49580926912/job/152671796345)
took 1:48. The boundary check took 15 seconds and the combined boundary
and Python policy tests took 39 seconds, including 38.6 seconds for the
seeded boundary violations. Together they consumed 54 seconds
of the one-minute budget before the planner and gate tests ran.

| Stage | Target | Elapsed per run (min:sec) | Median |
| --- | ---: | --- | ---: |
| Draft before optimization | < 1:00 | [1:48](https://github.com/seventwo-studio/canaveral/actions/runs/49580926912), [1:30](https://github.com/seventwo-studio/canaveral/actions/runs/49581459124), [1:34](https://github.com/seventwo-studio/canaveral/actions/runs/49581897691), [1:53](https://github.com/seventwo-studio/canaveral/actions/runs/49582336788), [1:41](https://github.com/seventwo-studio/canaveral/actions/runs/49582890184) | 1:41, missed |
| Draft after optimization | < 1:00 | [1:02](https://github.com/seventwo-studio/canaveral/actions/runs/49590214270), [0:56](https://github.com/seventwo-studio/canaveral/actions/runs/49590633011), [0:55](https://github.com/seventwo-studio/canaveral/actions/runs/49590936165), [0:56](https://github.com/seventwo-studio/canaveral/actions/runs/49591234292), [1:07](https://github.com/seventwo-studio/canaveral/actions/runs/49591533958) | 0:56, met |
| Ready | < 5:00 | [3:02](https://github.com/seventwo-studio/canaveral/actions/runs/49577665036), [3:25](https://github.com/seventwo-studio/canaveral/actions/runs/49577879886), [2:56](https://github.com/seventwo-studio/canaveral/actions/runs/49578033733), [1:52](https://github.com/seventwo-studio/canaveral/actions/runs/49579105905), [2:27](https://github.com/seventwo-studio/canaveral/actions/runs/49595727119) | 2:56, met |
| Queue | < 15:00 | [13:35](https://github.com/seventwo-studio/canaveral/actions/runs/49568691933), [13:27](https://github.com/seventwo-studio/canaveral/actions/runs/49579373042), [15:05](https://github.com/seventwo-studio/canaveral/actions/runs/49579376215), [13:05](https://github.com/seventwo-studio/canaveral/actions/runs/49579383089), [14:14](https://github.com/seventwo-studio/canaveral/actions/runs/49579581422) | 13:35, met |
| Verified main | < 1:00 | [13:55](https://github.com/seventwo-studio/canaveral/actions/runs/49571766881), [15:00](https://github.com/seventwo-studio/canaveral/actions/runs/49582407154), [0:22](https://github.com/seventwo-studio/canaveral/actions/runs/49582805214), [0:22](https://github.com/seventwo-studio/canaveral/actions/runs/49612709900), [0:22](https://github.com/seventwo-studio/canaveral/actions/runs/49612843584) | 0:22, met |

The baseline uses the first five drafts of #290. The comparison uses
the first five successful draft runs starting at `797bcb76`, when the
[validation changes](#draft-validation-time) were all present. Count each
workflow run ID once, including fresh draft validation on PR edits.
The queue merged
#287–289 in a single push, so they contribute one main measurement.
The verification jobs for #285, #286 and #289 took 15, 17 and 16 seconds
respectively. The first two pushes also refreshed caches. The separate pushes for
#290 and #293 each verified the queue result and skipped full validation
and cache refreshes.

### Hosted checklist

- [x] [Time the draft checks](#hosted-timing-samples) against the one-minute target.
- [x] On 18 December 2026 the [draft run of #400](https://github.com/seventwo-studio/canaveral/actions/runs/50296083525)
  ran only the fast checks in 0:52 and skipped smoke. Marking it ready without
  pushing started [a ready run](https://github.com/seventwo-studio/canaveral/actions/runs/50296464119)
  in which `smoke (rust)` began after `validate` passed.
- [ ] Check that a failed smoke job blocks queue entry.
- [x] [A draft changing only this guide](https://github.com/seventwo-studio/canaveral/actions/runs/49580926912/job/152671796784)
  had no affected areas and skipped core builds. Drafts always defer smoke.
- [ ] Check that an ordinary label edit carries the current result.
- [x] GitHub removed [failed candidate `49c5a2fd`](https://github.com/seventwo-studio/canaveral/actions/runs/49618524480)
  from the queue. It rebuilt #291 from [`bbb68b2a`](https://github.com/seventwo-studio/canaveral/actions/runs/49618593539)
  on the shorter batch as [`7751d51a`](https://github.com/seventwo-studio/canaveral/actions/runs/49621203107).
  All 57 core jobs ran. The Console failure blocked that candidate too.
- [x] After #286 changed `Cargo.lock`, [the main refresh](https://github.com/seventwo-studio/canaveral/actions/runs/49582407154/job/152677435928)
  saved a new Ubuntu domain and store build cache. [The next queue candidate
  after the refresh](https://github.com/seventwo-studio/canaveral/actions/runs/49610058905/job/152776657328)
  restored the exact build key and the matching download cache.
- [x] [Draft and queue medians](#hosted-timing-samples) over five runs each fall below 1 and 15 minutes respectively.
- [x] [Ready and verified main](#hosted-timing-samples) took 2:56 and 0:22 at the median, below 5 minutes and 1 minute respectively.
- [x] [One crate and a shared input](#hosted-planner-results) select their declared readers.
- [x] The [manual soak](https://github.com/seventwo-studio/canaveral/actions/runs/49595349488)
  passed on Ubuntu in 32:41 and macOS in 35:32, both under 50 minutes.
  The lease soak passed in 1:03, under 15 minutes.
- [ ] The Renovate job log, onboarding or Dependency Dashboard shows no config error.
- [ ] The first grouped Actions pull request updates the SHA and the version
  comment together and does not automerge.
- [ ] No Renovate pull request touches `actions/cache`, the PR-message caller,
  runner labels, `node-version` or `tools/build/browser-image`, and a Cargo pull
  request changes only lockfiles.
- [ ] A deliberately failing dispatched run on a test branch produces the
  GitHub failure notification.

## Project databases and app connections

The daemon HTTP tests exercise create replay, explicit disconnect, stale
versions, watch delivery and project visibility. The store tests cover the
binding and its receipts across restart and snapshot installation. Use
`node --test tools/lab/watchlist/*.test.mjs` for the queue, offline API
and page tests. The [watchlist trial](../tools/lab/watchlist/README.md)
uses real PostgreSQL and SQLite on one guest. Only the trial's private
owner turns the two bindings into a running application.
