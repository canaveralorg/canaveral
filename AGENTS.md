# Agent guide

Read the [architecture](docs/architecture.md) first. It defines what Canaveral is and the target design, and it wins over every other document. New work follows it. Do not extend a 0.9 design that it retires, and do not build on one of its open decisions as if it were settled; put the question to the owner.

Before your first commit in a clone, run `npm run hooks`, and follow [commits and pull requests](CONTRIBUTING.md#commits-and-pull-requests) so every pull request stays one clean, conventional change.

For changes to release 0.9 code, read [project guidance](docs/project-guidance.md) and the relevant technical contract. Keep implementation limits and native acceptance gaps explicit. Fixture coverage does not establish native runtime acceptance. Preserve isolation, scoped credentials, ownership checks and uncertain-operation recovery behavior. Run relevant portable checks; native experiments and deployment require operator authorization.

Every core functional change extends the tests and the coverage map. See the
[core testing guide](docs/core/testing.md).

CI validates the new core only. A pull request gets fast checks and smoke
tests; every core job runs once on the merge queue candidate, so run the
focused checks for what you changed and state in the pull request what ran and
what did not. A new job, a renamed job or a new `canaveral-*` crate also needs
its row in `script/core/ci-areas.json`, and the coverage check must pass on
every pull request. See [the pipeline](docs/core/testing.md#the-pipeline).
