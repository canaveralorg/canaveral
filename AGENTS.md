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
here](https://github.com/seventwo-studio/canaveral/tree/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/docs) is a snapshot that no
longer changes.

Do not write documentation in this repository (the owner, 23 December 2026).
Record a decision with its reason, and evidence such as a trial record, on the
Linear issue it belongs to, in the same task as the change. The Linear pages hold
only specs, how to operate Canaveral, and higher-level planning: when a decision
changes one, update the page and link the issue. The repository keeps only the
usual files such as the README, how to install and use each program, generated
lists and the tables that checks read. `allowedDocs` in
[`tools/ci/check-links.mjs`](tools/ci/check-links.mjs) names them, and CI refuses
any other. The repository is public: do not copy private details from Linear
into code, commits or pull requests.

Before your first commit in a clone, run `npm run setup` (or `npm run hooks` for just the hooks), and follow [commits and pull requests](.github/CONTRIBUTING.md#commits-and-pull-requests) so every pull request stays one clean, conventional change.

Every core functional change extends the tests and the coverage map. See
[Testing](https://linear.app/seventwo/document/testing-11247e2282e3).

CI validates the new core only. A pull request gets fast checks and smoke
tests; every core job runs once on the merge queue candidate, so run the
focused checks for what you changed and state in the pull request what ran and
what did not. A new or renamed job, crate or app also needs its rows in
`tools/ci/`, and the coverage check must pass on every pull request.

On 17 December 2026 the owner gave agents ongoing permission to merge pull
requests for work related to the planned phases, including future work. An
agent other than the author reviews each pull
request. The author resolves the findings until that reviewer approves, then
finishes the pull request through the merge queue without waiting for the
owner's review. Releases, signing and publishing still need the owner's
approval.
