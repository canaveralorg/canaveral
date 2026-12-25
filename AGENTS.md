# Agent guide

Documentation lives in Linear, in team CVRL. Read [Design and
decisions](https://linear.app/seventwo/document/design-and-decisions-b130347bc9c9)
first. It defines what Canaveral is and the target design, and it wins over
every other document. New work follows it. Do not extend a 0.9 design that it
retires, and do not build on one of its open decisions as if it were settled;
put the question to the owner. Its sibling pages cover the cluster, containers,
databases and storage, virtual machines and agent sandboxes, device simulators,
Canaveral OS, access and the API, testing, and releases. If you cannot open
Linear, say so and ask; the [last version published
here](https://github.com/canaveralorg/canaveral/tree/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/docs) is a snapshot that no
longer changes.

Do not write documentation in this repository (the owner, 23 December 2026).
Record a decision with its reason, and evidence such as a trial record, on the
Linear issue it belongs to, in the same task as the change. The Linear pages hold
only specs and higher-level planning: when a decision changes one, update the
page and link the issue. The repository keeps only the usual files such as the
README, how to install and use each program, generated lists and the tables that
checks read. `allowedDocs` in
[`tools/ci/check-links.mjs`](tools/ci/check-links.mjs) names them, and CI refuses
any other. The repository is public: do not copy private details from Linear
into code, commits or pull requests.

Before your first commit in a clone, run `npm run setup` (or `npm run hooks` for just the hooks), and follow [commits and pull requests](.github/CONTRIBUTING.md#commits-and-pull-requests) so every pull request stays one clean, conventional change.

Every core functional change extends the tests and the coverage map. See
[Testing](https://linear.app/seventwo/document/testing-11247e2282e3).

## Verify a project stack before pushing

For one reviewable project outcome, build a local stack of small conventional
commits on a single integration branch. Give independent parts to agents in
separate worktrees with exclusive files. Use different providers and models
when they can work in parallel. Keep one owner for each issue and serialize
edits to shared contracts, schemas and generated clients. Integrate in
dependency order. Split unrelated, independently releasable or approval-bound
changes into separate pull requests.

1. Run focused tests while developing. Fetch the current base, integrate it
   and inspect the combined diff. From a clean committed checkout, preview
   `npm run check:stack -- --plan` and run `npm run check:stack` against
   `origin/main`. Pass a different base explicitly when needed.
2. Resolve failures locally. Review the additional suites in
   [the developer test map](tools/ci/local-suites.yaml). Run the relevant
   broader tests and compiled inventories on the target platforms. Verify
   installed behavior in disposable VMs before claiming readiness. Record
   the base and head SHAs, commands, platforms, results, skips and remaining
   acceptance work in the PR and Linear. Repeat verification if either
   revision moves. Keep unavailable or approval-bound checks open.
3. Push the verified branch once and open one pull request for the stack.
   Review its complete diff. Use a draft if unfinished work must be saved.
   Keep issue status, evidence and remaining acceptance checks in Linear.

Run ordinary test suites during development only. Hosted PR checks enforce
source coverage, policy and workflow integrity. A ready PR also builds the
CLI when Foundation is affected. The protected queue requires every hosted
build and security check for the candidate. A push to `main` verifies that
result for the exact commit and repeats those checks if verification fails.
Use `ci:full` only for an early run of those hosted checks. To rebuild evicted
caches, manually dispatch **Verify main validation** on `main`.
Keep release verification, signing and publication gates separate.
Local results never replace required checks or independent review. A new or
renamed job, crate or app also needs its rows in `tools/ci/`, and the coverage
check must pass on every pull request.

On 17 December 2026 the owner gave agents ongoing permission to merge pull
requests for work related to the planned phases, including future work. An
agent other than the author reviews each pull
request. The author resolves the findings until that reviewer approves, then
finishes the pull request through the merge queue without waiting for the
owner's review. Releases, signing and publishing still need the owner's
approval.
