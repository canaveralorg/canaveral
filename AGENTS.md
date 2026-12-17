# Agent guide

Read the [architecture](docs/architecture.md) first. It defines what Canaveral is and the target design, and it wins over every other document. New work follows it. Do not extend a 0.9 design that it retires, and do not build on one of its open decisions as if it were settled; put the question to the owner.

Before your first commit in a clone, run `npm run setup` (or `npm run hooks` for just the hooks), and follow [commits and pull requests](.github/CONTRIBUTING.md#commits-and-pull-requests) so every pull request stays one clean, conventional change.

Every core functional change extends the tests and the coverage map. See the
[core testing guide](docs/testing.md).

CI validates the new core only. A pull request gets fast checks and smoke
tests; every core job runs once on the merge queue candidate, so run the
focused checks for what you changed and state in the pull request what ran and
what did not. A new or renamed job, crate or app also needs its rows in
`tools/ci/`, and the coverage check must pass on every pull request. See
[the pipeline](docs/testing.md#the-pipeline) and
[adding a crate or an app](docs/testing.md#adding-a-crate-or-an-app-to-validation).

Agents may merge pull requests that carry out the planned phases in the
[architecture](docs/architecture.md#build-order). Another agent than the
author reviews each one, the author resolves the findings until the review
reaches a conclusion, and the pull request merges once the merge queue
passes. The owner does not review these pull requests and granted this as
standing permission on 17 December 2026. Releases, signing and publishing
still need the owner's approval.
