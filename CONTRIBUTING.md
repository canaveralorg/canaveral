# Contributing

Thank you for helping. Canaveral is MIT licensed. Start with the
[getting started guide](docs/getting-started.md#contribute) and the
[technical guide](docs/project-guidance.md), which links the contract for each
area.

## Checks

Run `npm run setup` in a source checkout to install dependencies and Git
hooks. Use `npm run hooks` to install just the hooks. The commit message hook
checks the PR message rules. Pre-commit formats staged Rust and dashboard
sources with rustfmt and the dashboard's locked Prettier. Missing formatters
block applicable commits. Formatting updates the index and preserves local
edits, so review both `git diff --cached` and `git diff` after formatting.

The hook checks whitespace, conflict markers, file size, Python sources,
config syntax, workflow lint and component boundaries. Install actionlint
1.7.12 and Mike Farah yq v4 for workflow and TOML checks. Missing optional
parsers or linters produce a local warning. CI requires the tools and checks
the committed diff without rewriting it.

Before you push, run the checks for what you changed. CI runs the rest (see
[the pipeline](docs/core/testing.md#the-pipeline)), so a full local run is
rarely worth its time. Pull requests get only the fast checks: a crate's tests
first run in the merge queue, so run them yourself.

| You changed | Run |
| --- | --- |
| A Rust crate | `cargo clippy -p <crate> --all-targets --locked -- -D warnings` and `cargo test -p <crate> --locked` |
| `sdk/typescript/` | `npm --prefix sdk/typescript run typecheck` and `npm --prefix sdk/typescript test` |
| `dashboard/foundation/` | `npm --prefix dashboard/foundation test`, then `npm --prefix dashboard/foundation run build` |
| `VirtualMachines/` | `swift test --package-path VirtualMachines` |
| `script/` | `node --test` with the test file beside the script |
| `script/core/` or `.github/workflows/` | `npm --prefix script/core ci`, `node --test script/core/*.test.mjs`, `node script/core/check-coverage.mjs` and `actionlint -shellcheck=shellcheck` |
| Documentation only | Nothing beyond the hooks |

`npm run check` runs the repository checks together. These checks do not prove
that a guest boots, native input works or owned resources are reclaimed.
Native experiments, signing, installation and deployment need explicit operator
authorization, and a passing fixture does not establish native acceptance; keep
acceptance gaps explicit in the contract you change.

## Component boundaries

`npm run check:boundaries` fails when the host, its modules, the controller or
the SDK import across a boundary. Shared code goes in
`coordination/src/protocol/`. The allowlist in `script/boundary-allowlist.json`
only shrinks. See [where new code goes](docs/component-boundaries.md#where-new-code-goes)
and [reading `check:boundaries` failures](docs/component-boundaries.md#reading-checkboundaries-failures).

## Commits and pull requests

- **One change per pull request.** Leave out unrelated fixes, refactors and
  reformatting of code you did not change; open another pull request for them.
  Before pushing, read `git diff origin/main...HEAD --stat` and remove anything
  you did not mean to include: build output, logs, local state, debug code.
- **Every commit message is a [Conventional Commit](https://www.conventionalcommits.org/)**,
  not only the title: `<type>: <summary>` or `<type>(<scope>): <summary>`,
  lowercase type, summary up to 72 characters, a blank line before any body.
  The PR message check reads every commit, and the hook applies the same rules.
- **Title.** Pull requests are squash-merged, so the title becomes the commit
  subject, and GitHub appends ` (#123)`. The title check counts that suffix
  inside the 72 characters, which leaves 65 for the summary of a pull request
  with a three-digit number.
- **Never rewrite pushed history.** To update a branch, merge its base with a
  conventional message: `git merge origin/main -m "chore: merge main into <branch>"`.
  Git's default `Merge branch …` message fails the PR message check.
- **Push when the focused checks pass, not after every commit.** Work in a
  draft pull request. Each push runs fast checks and reports `ci-draft`.
  Marking it ready or pushing again while ready adds smoke tests of affected
  builds. The merge queue requires full validation on its candidate. Editing the
  title, body or labels other than `ci:full` reruns nothing; a carried run
  reports the last validation result. Read a failed job's log before pushing a fix
  or rerunning it; a flaky test is a bug to report, not a retry. Do not use
  `[skip ci]`: `ci-required` would never report and the pull request could
  not merge.
- A push to `main` verifies the full queue result for the landed SHA.
  See [main after the queue](docs/core/testing.md#main-after-the-queue)
  for fallback rules and how to force a full run.
- **Description.** Follow the template: what changed, wire changes (routes,
  fields, headers, error codes) and package export changes or "None"
  ([compatibility and versioning](docs/component-boundaries.md#compatibility-and-versioning)),
  the checks you ran, and what is not verified.
- Update the contract document and the [error catalogue](docs/error-codes.md)
  with the code they describe; a repository test checks the catalogue against
  the source.
