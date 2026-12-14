# Agent guide

Read the [architecture](docs/architecture.md) first. It defines what Canaveral is and the target design, and it wins over every other document. New work follows it. Do not extend a 0.9 design that it retires, and do not build on one of its open decisions as if it were settled; put the question to the owner.

Before your first commit in a clone, run `npm run hooks`, and follow [commits and pull requests](CONTRIBUTING.md#commits-and-pull-requests) so every pull request stays one clean, conventional change.

For changes to release 0.9 code, read [project guidance](docs/project-guidance.md) and the relevant technical contract. Keep implementation limits and native acceptance gaps explicit. Fixture coverage does not establish native runtime acceptance. Preserve isolation, scoped credentials, ownership checks and uncertain-operation recovery behavior. Run relevant portable checks; native experiments and deployment require operator authorization.

Every core functional change extends the tests and the coverage map. See the
[core testing guide](docs/core/testing.md).

CI validation is suspended while release 0.9 is removed and its kept parts are
ported (owner decision, 2026-12-14). The required `ci-required` check passes
without building or testing anything, so run the focused checks for what you
changed and state in the pull request what ran and what did not. Tests may be
left failing during the port; list them in the pull request so they are fixed
when validation is rebuilt. See [validation is
suspended](docs/core/testing.md#validation-is-suspended).
