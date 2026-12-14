# Core testing

Every functional pull request adds or extends tests and the
[coverage map](../../script/core/coverage.yaml). Add the smallest test that
exercises the changed behavior and test across a boundary when the contract
crosses one. Include authorization denials, retry and recovery paths where
they apply. The test must run on each supported platform in full validation
and on every pull request whose merge tree changes its inputs; most jobs run
on every ready pull request (see [ready pull requests](#ready-pull-requests)).
The foundation daemon and store currently target Linux and macOS.

## Validation is suspended

Since 2026-12-14 no workflow builds or tests this repository. The owner
suspended validation so that release 0.9 can be removed and its kept parts
ported to the new core without keeping a pipeline for both designs alive.
Validation is then rebuilt for the new core only.

| Until validation is rebuilt | What it means |
| --- | --- |
| [Validate Canaveral](../../.github/workflows/validate.yaml) reports `ci-required` and nothing else | A green check proves nothing about the change. The merge queue still serialises merges. |
| No scheduled, acceptance, soak, qualification, image or release workflow exists | Nothing runs nightly, and no release can be cut from `main`. Release 0.9 and its workflows stay readable at tag `v0.9.0`. |
| The planner, gate, coverage checker and their tests stay in `script/core/` | Nothing runs them. They and the [coverage map](../../script/core/coverage.yaml) are the starting point for the rebuild and may be stale. |
| Local checks are the only evidence | Run the focused checks in [CONTRIBUTING](../../CONTRIBUTING.md#checks) and write in the pull request what ran, what failed and what was not run. |

Tests may fail on `main` during the port. A pull request that leaves one
failing names it, so the rebuild starts from a known list. The sections below
describe the pipeline as it was on 2026-12-14. Read them as the design to
rebuild from, not as what runs today.

## Evidence by layer

| Layer | What it proves | Where it runs |
| --- | --- | --- |
| Unit | Pure domain invariants, parsing and validation, credential handling, and adapter limits. Use prepared IDs, inputs and timestamps. | Core foundation, Linux and macOS |
| HTTP contract | The daemon's methods and paths match OpenAPI. Every operation has live response checks for status, headers and schema. Exercise every stable error code, including injected store failures and handshake refusals. The domain contract test also checks every documented problem and event schema with representative values. | Core foundation |
| Tenant and authorization matrix | Drive the OpenAPI actor scopes through domain policy and the running router. Exercise the operator, organisation and project owners, members, viewers, keys, unrelated tenants, anonymous callers and expired or revoked credentials. Compare missing and hidden responses byte for byte. | Core foundation |
| Deterministic simulation | Run the same prepared commands against memory and SQLite with the same logical clock. Assert receipts, changes, retention, role transitions and restart invariants. Extend this layer for mesh and cluster partitions, delayed and reordered messages, and loss of a leader. | Core foundation and future package jobs |
| Multi-process integration | Start the real `canaverald` executable on loopback with an ephemeral port and isolated state. Drive it with the real CLI and prove that acknowledged writes survive kill and restart. Wait for structured readiness and verify the restarted state independently. | Core foundation |
| SDK contract generation | Check the generated OpenAPI bindings for drift and build the API reference. | Core foundation web, Linux |
| SDK and dashboard unit tests | Check SDK request and response schemas, dashboard states and interaction failures. | Core foundation web, Linux, macOS and Windows |
| SDK and browser end to end | Exercise SDK HTTP methods against the real daemon and the built dashboard on desktop and mobile in both themes. Verify watch recovery, text contrast and separately hosted same-origin assets. | Core foundation browser, Linux and macOS |
| Installer | Use a fake root and service manager to verify install, repair, upgrade and rollback, permissions, bootstrap credential delivery and removal. Run the daemon separately to check the contract at the service boundary. | Core installer on Linux and macOS. Windows runs CLI feature gating and unsupported-platform checks. |
| Model checking | Run bounded TLA+ configurations for node and lease protocols. Check invariants for fencing and forced recovery, and keep counterexamples as replayable regressions. | Core lease protocol model, Linux. Four jobs run the proof, projection, mutation and witness suites. |
| Privileged Linux | Create a disposable network namespace and verify loopback inside it. Add mesh dataplane tests in isolated namespaces and KVM smoke tests on runners where the device is usable. | Core Linux capability job |
| Hardware trials | Record real boot, guest isolation, host loss, suspend and resume, partition, failover timing and storage writer exclusion as specified in the architecture. | Explicit trials on real Linux and Apple hardware, recorded separately from CI coverage |

Standard fully virtualized `ubuntu-24.04` runners provide passwordless
`sudo` and the namespace tooling. Nested virtualization on GitHub-hosted
runners is experimental and GitHub provides no availability or stability
guarantee. The Linux capability job tries the namespace operation and reports
whether `/dev/kvm` is absent, opens read-write with runner `sudo`, or is
present but unusable. The probe records runner capabilities. A future KVM
smoke test must report an explicit skip when the device is absent and fail
when an available device cannot run the test. [GitHub-hosted runner support](https://docs.github.com/en/actions/concepts/runners/github-hosted-runners)
and [Ubuntu 24.04 runner image](https://github.com/actions/runner-images/blob/main/images/ubuntu/Ubuntu2404-Readme.md).

The [Linux rehearsal lab](lab.md) runs privileged Linux suites in disposable
Lima guests on Apple silicon, including nested KVM when available.

## Required pull request jobs

[Validate Canaveral](../../.github/workflows/validate.yaml) calls the
[core workflow](../../.github/workflows/core.yaml) during full validation.
For a merge group, `ci-required` requires both `validate` and the `core` caller to succeed.
On Linux and macOS, `core/foundation-store` tests the domain and store and
checks licenses and advisories. `core/foundation` tests the default daemon
and standalone CLI. It builds the test agent and CLI before the HTTP tests run.
Browser acceptance uses a separate loopback server for the dashboard.
It forwards API requests and watch connections to the daemon.
The Linux capability job is bounded to 5 minutes. The
`validate` job has 15 minutes, including compilation of test binaries to
list their names. The jobs run in parallel.

The lease protocol model runs proofs, projections, mutations and witnesses
in four required Linux jobs, each with a 15-minute bound. Each job
uses a commit-keyed TLC cache. On a cache miss the runner verifies the
pinned source archive checksum and builds TLC before running its suite.
The coverage checker lists the model checks using the same shell
dispatch as the hosted job, without starting TLC. It rejects missing
configuration files, removed checks, and checks without a coverage
mapping. The runner also rejects a configuration whose specification,
invariants or properties differ from the list pinned in `check.sh`. Mutation and witness runs assert their expected TLC result in
the runner.

Add a bounded package job at the marker in `core.yaml`. Its only condition is
the planner flag, `inputs.jobs == '' || fromJSON(inputs.jobs)['JOB'] == true`,
and it needs a row in [`ci-areas.json`](../../script/core/ci-areas.json) that
names the areas it reads.
Use the supported runner matrix, pinned action commits and cache keys scoped
to the job, runner and dependency lockfiles. Give the workflow read-only
permissions and no secrets. Register its test command and targets in the
[checker](../../script/core/check-coverage.mjs). Continue to use the one
`ci-required` gate when adding jobs inside the reusable workflow.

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

The checker derives API operations, SDK methods and error codes from OpenAPI and lifecycle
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

Vitest and Playwright suites earn credit only from the required test step
itself, on that runner, in that job run. The job's evidence step,
`node script/core/web-evidence.mjs` with an `id`, creates a fresh directory
under `$RUNNER_TEMP` and a random nonce. Each registered test step and the
per-job check step receive both as `CANAVERAL_EVIDENCE_DIR` and
`CANAVERAL_EVIDENCE_NONCE` from that step's outputs. The Vitest evidence
reporter and the Playwright safe reporter write their results there with the
nonce. Each suite runs once per nonce: before any test runs, the reporter
records an attempt under a random invocation identity and creates the suite's
start record exclusively, and it writes the result exclusively with the same
identity. No record is ever replaced or removed, so a second invocation, such
as `vitest run || vitest run` inside a package script, fails to start. The
check rejects a suite with more than one attempt or whose result and start
record name different invocations. The check reads those files and never runs
the tests again. It rejects a file without the matching nonce, a directory
inside the checkout and, on a hosted runner, one outside `$RUNNER_TEMP`. The
registry check requires the evidence step before the test steps, the check
step after them and the evidence wiring on each of them. A Playwright test
target is named `browser-<project>`.

Only an ordinary first-attempt pass earns credit. Vitest tests marked `fails`,
skipped, todo, retried or repeated, and Playwright tests expected to fail or
skip (`test.fail`, `test.fixme`) or with more than one attempt, are reported
as skipped, which fails the check unless quarantined. The reporters record
every attempt, and configured retries above zero for a suite or an acceptance
project fail the check. A checker test also scans the web test sources for
expected-failure markers and retry settings. Commands such as
generated-client drift and asset smoke checks can also provide evidence
through a check's `commands` when they run unconditionally in a mandatory job.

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
npm --prefix script/core ci --ignore-scripts --no-audit --no-fund
node --test script/core/check-coverage.test.mjs script/core/workflow-startup.test.mjs
node script/core/check-coverage.mjs
```

To check a web job's inventory, create the evidence directory and nonce, run
that job's install, build and test commands in the same shell, then run the
check, for example:

```sh
eval "$(node script/core/web-evidence.mjs)"
npm --prefix sdk/typescript test
npm --prefix sdk/typescript run build
npm --prefix dashboard/foundation test
node script/core/check-coverage.mjs --job core/foundation-web
```

For the browser job, run `CI=true npm --prefix dashboard/foundation run test:browser`
in that shell so the safe reporter records the results.

## Time, seeds and flakes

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

The [scheduled workflow](../../.github/workflows/core-soak.yaml) has a
30-minute limit per Linux or macOS runner. It repeats every store and daemon
test binary three times, runs the extended crash and replication schedules,
and runs the two ignored store measurements. The summary records each run's result and
seed. A measurement is diagnostic and has no shared-runner throughput gate.
Reproduce with `CANAVERAL_TEST_SEED=1729 bash script/core/repeat-tests.sh`.

The scheduled Linux lease job checks the repeated-carry safety invariant
with every independent per-tick clock-rate choice of 1 or 2, within that
model's bounds of two voters and one target. The required pull-request
suite checks the same invariant with the host fixed at the slower rate
and the controller and voters at the faster rate.
Run the scheduled check locally with `models/lease/check.sh soak`.

Fix a flaky test by finding the missing synchronization or product defect.
If a temporary quarantine is necessary, list the qualified test ID, owner,
issue and expiry date in [quarantine.yaml](../../script/core/quarantine.yaml)
and keep another passing proof for the capability. Validation prints the
inventory and rejects undeclared skips, stale entries and expired quarantines. Track investigation and restoration on the
existing issue. Scheduled measurements and intentionally longer soaks are
listed in the schedule and provide additional evidence.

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
| Browser dialog dismissal | Radix restores focus after the portal and focus guards disappear. | Wait for the opening control to regain focus before checking the page's Tab order. |

### Package-specific inventories

Register package-specific sources and suites in a file ending in
`.coverage.mjs` next to the checker. A registration that sets
`platformJob: true` must run `node script/core/check-coverage.mjs --job core/JOB`
after its tests. The central check verifies that the required job has both
commands. The job inventories its own tests on each runner in its matrix.
Register a command's checkout-relative `cwd` if it runs below the root.
Register Vitest and Playwright suites as `webRuns` with a `format`, the
`results` file their reporter writes, the `jobs` that run the command and
`platformJob: true`, and list each job's exact runners in the file's
`runners` export. Each listed job then inventories its own results on every
runner in its matrix, so a test skipped on one platform is never credited
there from another. The per-job check is the only source of credit for these
suites. The central check verifies the job and its commands but credits
nothing, and reports these capabilities separately, so a skipped or cancelled
job earns no coverage. `foundation-web.coverage.mjs` also derives an
`sdk-method` capability for every OpenAPI operation. Until the SDK wraps an
operation, record it under `uncovered` with `package: sdk/typescript` and a
reason.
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
declarations in [installer.coverage.mjs](../../script/core/installer.coverage.mjs).
Installer flags come from the compiled Clap tree that the foundation run
reports. On Linux and macOS, `core/installer` checks the installer with the
default daemon and `core/installer-no-default` checks the daemon with default
features disabled. `core/installer-windows` checks feature gating and
unsupported-platform errors. Each ends with its own `--job` inventory, so
every test mapped to it must run on each runner in its matrix. Real
service-manager changes are listed under `unhosted`.

## Required CI and draft feedback

[Validate Canaveral](../../.github/workflows/validate.yaml) uses a single
required GitHub Actions check and GitHub's merge queue.

| Event | Checks | Result |
| --- | --- | --- |
| Draft push | Workflow and config lint, formatting, boundaries, CI tests, source coverage, affected type checks and fast unit tests | `ci-draft` |
| Mark ready or update a ready PR | Repeat fast checks, then smoke-test affected builds in parallel | `ci-required` for queue admission |
| Merge group | Full job set and compiled coverage inventory on the batch SHA, including an isolated container deployment | `ci-required` for this batch |
| Push to main with a verified queue result in enforce mode | Verify the landed SHA and link to the queue run | Verification summary |
| Push to main without reusable queue evidence, or in shadow mode | Report the verdict and run full validation | Full validation result |
| Scheduled or forced | Full validation through the nightly soak, a manual dispatch, or `ci:full` on a PR | The gate for the triggering event |
| Release | Full validation of the tagged revision, then release qualification | Release eligibility |

### Ready pull requests

Detection compares the checkout of GitHub's proposed merge with its first
parent on every active PR event. It uses the [area map](../../script/core/ci-areas.json),
document readers, changes to coverage entries and Cargo dependencies.
Unknown inputs, forks, missing dependency graphs and CI policy changes
select all targets **in the current stage**. A document without readers
can skip all builds. Superseded pushes cancel earlier PR runs. Draft
results cannot satisfy the ready gate.

The [stage selector](../../script/core/ci-gate.mjs) supplies literal
matrix entries. The gate checks the plan against the tested SHA, matrix
outputs, job results and coverage mode. Empty matrices must be skipped.
The workflow summary lists selected checks and deferred suites. The
`ci:full` label requests full validation, including on a draft. A draft
still reports only `ci-draft`.

| Smoke target | What runs on a GitHub-hosted Linux runner |
| --- | --- |
| Service | Built coordination CLI with a template fixture, disposable controller health and authenticated template listing |
| Web | Production dashboard bundle and an API request through its proxy |
| Library | SDK tarball installed offline in a clean consumer, public import and call |
| Foundation | Production build, size budget and HTTP checks for the page and its entry scripts |
| Rust | Built Canaveral client binary with version and exit status assertions |

Title, body and ordinary label edits on a ready PR carry the outcome of
the corresponding validation for that head and base. A separate concurrency
group lets the original finish. Retargeting the base starts fresh validation.
The gate reads live PR and branch data. If it cannot confirm the queue,
a staged ready run fails. Use full validation and strict up-to-date branch
protection before considering a serialized merge.

### Queue and release

GitHub creates a new merge group when the base or batch changes. Every
required job must pass on that candidate. A failed batch must be split or
fixed and validated again. The full audit compiles and enumerates tests
and CLI surfaces that the fast `--sources` audit defers. The image job
builds the controller and dashboard from the repository's [Compose file](../../compose.yaml).
Each run gets a separate project, temporary TLS and fresh volumes. GitHub
Actions starts the services and always tears down the project and volumes.
The [Node tests](../../script/smoke/build.test.mjs) check health, access
control, served JavaScript and the catalogue through both endpoints.

Keep job dependencies, cancellation, matrices and cleanup in GitHub Actions.
Use package commands, Git, Cargo, Node's test runner and Compose directly.
Keep custom code for Canaveral's dependency graph, gate rules and product
assertions. To rerun a smoke test after building the relevant packages,
run `node --test --test-name-pattern='^web ' script/smoke/build.test.mjs`
with `web`, `service`, `library` or `foundation` as the prefix.

Release validation runs again for the tagged revision. After qualification,
the publishing job checks out that SHA. The publisher checks local and
remote tag identity and membership in main before building release artifacts.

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
| Foundation browser, MCP, `validate` and soak repeat | Restore the default daemon cache. Cargo checks which artifacts match the current build. |
| Rust execution, all four coordination shards, model/runner/Apple satellite conformance, VM driver/Linux VM/Firecracker/Apple helper, mesh control/macOS mesh wire, host supervisor, capability agent/Windows contracts, storage local/image | Restore shared Cargo downloads by runner OS and architecture. On a main cache miss, Rust execution fetches the full lockfile before saving. |
| Coordination shards, model/runner/Apple satellite conformance, dashboard, Foundation web and browser | Restore npm downloads by Node major, OS, architecture and lockfile. Coordination shard 1, dashboard and Foundation web are the main writers. Every job still installs its locked dependencies. |
| All four lease jobs and lease soak | Use one TLC key for the pinned upstream revision and the checksum-verifying script. Lease proofs writes the cache on main. |

Budget up to 3 GB for macOS compiled outputs, 3.5 GB for Linux compiled
outputs, and 0.5 GB for Cargo/npm downloads and TLC, with 3 GB of headroom under
the 10 GB repository limit. These are working-set targets for the current keys.
The Cargo download cache keeps registry archives and Git object databases.
The full-lockfile fetch fills it without compiling crates or archiving a build directory.
Use Actions cache usage to check the totals after priming and during lockfile
rotations, when GitHub can retain prior generations. Compiled caches retain
dependency libraries, fingerprints and build-script outputs. Incremental state,
standalone binaries and test executables stay local.

Compiled compatibility keys include the runner image label and architecture,
the Cargo profile and debuginfo settings, the build's feature group,
`rust-toolchain.toml`, `Cargo.toml`, `crates/**/Cargo.toml`,
`.cargo/config`, and `.cargo/config.toml`. A compatible older lockfile cache
can seed the new exact `Cargo.lock` key. Cargo always validates and rebuilds
artifacts as needed. Build or cache layout changes also require updating the
feature group or cache version when they make prior outputs incompatible.

Writer jobs save misses on `refs/heads/main` after their tests pass. Full
validation runs on main can come from the nightly core soak, a manual dispatch
of `validate.yaml` on main, or a push to main that runs the full workflow.
A candidate can run cold until one of these main runs
repopulates a changed or evicted key. The sub-15-minute timing target was
measured with cold caches in manual full runs. Candidates and pull requests
only restore. Cache state never changes which checks run.

### What the required check establishes

On a pull request, GitHub runs `validate.yaml`, the reusable workflows it
calls, the planner, the gate (`script/core/ci-gate.mjs`) and the coverage
checker from the pull request's own merge commit. A pull request that edits
them therefore defines its own gate. It can drop a job, weaken a check or make
the gate exit successfully, and it still posts a green `ci-required`. That was
already true of the workflow file before draft scoping, and nothing a pull
request changes can alter it.

A green `ci-required` therefore establishes that the candidate passed the gate
as the candidate defines it. When the pull request leaves `.github/` and the
gate tooling in `script/core/` unchanged, that definition is the one on the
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

[Verify main validation](../../.github/workflows/main.yaml) checks the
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
on every push and report what `enforce` mode would have done. To restore
the original push trigger, revert this change.

Only jobs on `refs/heads/main` save validation caches that queue and
PR runs can share across refs. These are the nightly `core-soak.yaml`
validation, manual dispatches of `validate.yaml` on `main`, and full
push runs during fallback or in shadow mode.
Runtime qualification writes its npm cache independently. GitHub evicts
entries after seven days without access or to stay within the 10 GB
repository limit. A candidate may run cold until a main-scoped run
repopulates a changed or evicted key.
Dispatch **Validate Canaveral** on `main` to warm caches after changing
their layout.

### Repository settings this depends on

- Apply active protection to the default branch and other merge targets.
  Require a pull request, block direct pushes and force pushes, and avoid
  administrator or automation bypass for this gate.
- Require review from Code Owners for `.github/workflows/**`,
  `.github/actions/**`, `script/core/**` and the CODEOWNERS file itself.
  Include the root Cargo and npm manifests and lockfiles, toolchain pins, and
  license policy. [`.github/CODEOWNERS`](../../.github/CODEOWNERS) sets
  owners for those paths and for the runtime qualification inputs. The file
  alone enforces nothing: GitHub requires these reviews only when the target
  branch's protection or ruleset turns on "Require review from Code Owners",
  and that setting is not enabled yet. Dismiss stale approvals when code
  changes and require approval of the most recent reviewable push from
  someone other than its author.
- To make the gate a trust boundary, use an organization or repository
  ruleset that requires a full validation workflow from the default branch or
  another protected source outside the candidate branch. That workflow and its
  gate must come from the protected source and use the candidate tree only as
  test input. It must not import the candidate's planner, gate implementation
  or policy to decide what must pass. This is not configured. Until it is,
  require the exact `ci-required` check from GitHub Actions and rely on
  code-owner review for changes to the gate's own files.
- Either require branches to be up to date before merging or require the merge
  queue with full validation on `merge_group`. An older green check must not
  satisfy a check for a new merge base. The gate re-reads the base only while
  it runs; this rule covers a base that moves after the gate has finished.
- Do not allow GitHub Actions to create or approve pull requests, and make
  the default workflow token read-only. Otherwise a workflow token could supply
  the required review, or write a check named `ci-required`.

See [ruleset rules](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/available-rules-for-rulesets)
and [merge queue configuration](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/configuring-pull-request-merges/managing-a-merge-queue).

### Historical ready pull request replay

Estimated runner use with the job set at `72bce151`, before and after extending
selection to all mapped jobs. Each row uses the complete PR diff and the same
per-job durations on both sides.

| Pull request | Runner jobs | Runner minutes |
| --- | ---: | ---: |
| #261, ownership docs at `3f370093` | 59 → 4 | 250.1 → 12.5 |
| #241, lease model runner and README | 63 → 9 | 268.7 → 32.2 |
| #259, workspace manifest and Rust fixtures | 62 → 59 | 254.6 → 250.3 |

To reproduce, classify each diff with the current checkout's Cargo graph and
input readers. For the earlier policy, force every job except the browser
image, native compile, container images and four lease suites. Keep remote
TLS off for both plans. Sum each selected runner's elapsed seconds from
[the full validation run](https://github.com/seventwo-studio/canaveral/actions/runs/48987017357)
and divide by 60. Count each matrix entry separately and exclude the retired
Foundation embedded job. These estimates include detection and the gate.
Cache state, planning time and runner speed can change the observed totals.

### Historical draft replay

The replay figures in this section are a historical projection, measured once
on 2026-12-06 and not re-run. The revisions were PR heads based on `main` at
`f9b410bd`, and the job counts are those of the workflows in `b2239d96`, the
commit that introduced draft scoping. The ready-event counts below also describe historical workflows.

The sample uses PRs 181, 182, 185–212, in the same 30-PR set as the earlier
replay. Read `Validate Canaveral` pull-request runs from 2026-12-06 00:00:00
through 19:50:52 UTC. Group by PR head branch and PR association when
available. Sort by run ID and keep the last record for each consecutive
(head, base) pair. Use the same single-commit fallback for #202. That yields
141 observed revisions plus one fallback.

Compute each base/head merge tree with `git merge-tree --write-tree` and
run the draft planner against that tree and base. Use the Cargo graphs and
discovered readers from those revisions. Count both the detector and gate,
each matrix runner and jobs carried forward. The on-demand TLS job is excluded.
Treat the 17 unavailable snapshots as full runs. Historical job conclusions
stand in for matching workflow job proofs. Cancelled or unobserved work adds
no success proof. Browser image success is never inferred from an older green
run because that job was optional. This replay models draft pushes and adds
one ready event per PR as a separate projection.

| Mode (2026-12-06 projection, workflows at `b2239d96`) | Runner jobs |
| --- | ---: |
| Unscoped across 142 revisions | 3,266 |
| Scoped drafts across the same revisions | 2,457 |
| Full validation added if all 30 PRs are marked ready once | 690 |

In that projection draft scoping saved 809 jobs, about 25%, and reused one
successful job proof. Most of the saving came from skipping jobs unaffected by
the PR. A ready event added 23 runner jobs, the full count of the workflows at
`b2239d96`, so 30 ready events added 690.

A ready event uses no draft proof. With the workflows after `main` at
`7d57a79a` it scheduled 39 runner jobs, counted the same way: each matrix
runner and the jobs of each called workflow, with the detector and the gate,
and without the on-demand TLS job. After `main` at `553cef13` the full set
was 43 runner jobs (the table below plus Firecracker, two capability agent
runners and capability contracts on Windows). A ready pull request whose merge
tree touched no ready-scoped area ran 35 of them at that revision.

| Jobs on a ready event | Runner jobs |
| --- | ---: |
| `detect`, `validate`, `workflow-lint`, `ci-required` | 4 |
| Browser image build | 1 |
| TypeScript shards (`coordination-shard.yaml`, 4 callers) | 4 |
| Rust execution (Linux, macOS, Windows) | 3 |
| Core foundation (Linux, macOS) | 2 |
| Core VM driver and mesh control (3 platforms each) | 6 |
| Core Linux capabilities, Linux VM, Linux mesh wire, macOS mesh wire, Apple helper | 5 |
| Core host supervisor (Linux, macOS) | 2 |
| Core lease proofs, projection, mutations and witnesses | 4 |
| Legacy validation, dashboard, model, runner and Apple satellite conformance | 5 |
| Native compile (Linux, macOS) | 2 |
| Container images | 1 |
| Total | 39 |

The 16 runners beyond the projection are the core jobs that landed on `main`
after it: VM driver, Linux VM, mesh control, Linux mesh wire, macOS mesh wire,
Apple helper, host supervisor and the four lease model jobs.

Median job durations from the 69 successful `Validate Canaveral` runs listed
by the Actions API on 2026-12-10 (n is the number of successful runs of that
job), for the jobs a ready pull request can omit:

| Job | Runner | n | Median |
| --- | --- | ---: | ---: |
| Browser image build | `ubuntu-24.04-arm` | 4 | 201 s |
| Native compile | `macos-26` | 69 | 184 s |
| Native compile | `ubuntu-24.04` | 69 | 23 s |
| Container images | `ubuntu-24.04` | 69 | 47 s |
| Lease proofs | `ubuntu-24.04` | 45 | 402 s |
| Lease projection | `ubuntu-24.04` | 45 | 301 s |
| Lease mutations | `ubuntu-24.04` | 45 | 341 s |
| Lease witnesses | `ubuntu-24.04` | 45 | 128 s |

Omitting all eight saved about 27 runner minutes per ready event, three of them
on macOS. None of them is on the critical path: the macOS foundation job has a
median of 480 s. Planning a ready event adds checkout, the planner's npm
install and the plan to `detect`, measured at a 30 s median on drafts, before
the other jobs start.

The `rust` job no longer builds or tests the three capability crates.
`core/capability-agent` (Linux, macOS) and `core/capability-windows` ran the
same `cargo clippy --all-targets` and `cargo test` commands for them on the
same three runner images.

The replay was computed before three later selection changes and has not been
re-run: formatting moved to the always-run `validate` job, every `Cargo.lock`
change selects the `cargo deny` job, and a change to the coverage checker
selects the full suite. The last two can only add jobs, so the scoped total
for the same revisions is at least 2,457. The replay script is not checked in.

### Hosted checklist

- [ ] Push to a draft and time the selected fast jobs against the one-minute target.
- [ ] Mark it ready without pushing. Check that the selected smoke jobs start
  after fast checks and that a failure blocks queue entry.
- [ ] Confirm a docs-only change with no readers skips builds.
- [ ] Check that an ordinary label edit carries the current result.
- [ ] Verify a failing merge group cannot land and that GitHub runs the full
  suite on a new SHA after changing the base or batch.
- [ ] On a release, confirm the checkout, validated tag and published revision agree.
