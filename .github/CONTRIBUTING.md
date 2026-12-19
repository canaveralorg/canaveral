# Contributing

Thank you for helping. Canaveral is MIT licensed. Start with the
[architecture](../docs/architecture.md) and the
[technical guide](../docs/project-guidance.md), which links the contract for each
area. Report a vulnerability privately, not in an issue; see
[security](SECURITY.md).

## Checks

Run `npm run setup` once in a clone to install the checker dependencies and
the Git hooks, or `npm run hooks` for just the hooks. The
commit message hook checks the PR message rules. Pre-commit formats staged Rust
sources with rustfmt, using the toolchain and edition of the workspace each file
is in, and a missing rustfmt blocks those commits. Formatting updates the index
and preserves local edits, so review both `git diff --cached` and `git diff`
after formatting.

The hook checks whitespace, conflict markers, file size, Python sources,
config syntax and workflow lint. Install actionlint 1.7.12, ShellCheck and
Mike Farah yq v4 for workflow and TOML checks. The hook passes ShellCheck to
actionlint, so the shell in `run:` steps is checked as in CI. Missing optional
parsers or linters produce a local warning. CI requires the tools and checks
the committed diff without rewriting it.

Before you push, run the checks for what you changed. CI runs the rest (see
[the pipeline](../docs/testing.md#the-pipeline)), so a full local run is
rarely worth its time. Pull requests get only the fast checks: a crate's tests
first run in the merge queue, so run them yourself.

| You changed | Run |
| --- | --- |
| A Rust crate | `cargo clippy -p <crate> --all-targets --locked -- -D warnings` and `cargo test -p <crate> --locked` |
| `src/core/compute/backends/vm/providers/apple/helper/` | `swift test --package-path src/core/compute/backends/vm/providers/apple/helper` |
| `tools/build/*.mjs`, the hook or boundary tools, or `tools/release/` | `npm run test:tools` |
| `tools/lab/` | `node --test tools/lab/lab.test.mjs` |
| `tools/ci/` or `.github/workflows/` | `npm --prefix tools/ci ci`, `node --test tools/ci/*.test.mjs`, `node tools/ci/check-coverage.mjs` and `actionlint -shellcheck=shellcheck` |
| `tools/build/linux-guest-builder/` | `node --test tools/build/linux-guest-builder/*.test.mjs` |
| Other shell tooling under `tools/` | No automated check exists; `bash -n` and `shellcheck` on the changed scripts are optional |
| `src/apps/console/` | In that directory: `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`, `cargo test --locked`, `cargo deny check` (see [Console](../src/apps/console/guide.md#build-run-and-test)) |
| `src/core/cluster/models/lease/` | `src/core/cluster/models/lease/check.sh fast` (needs Java; see [src/core/cluster/models/lease](../src/core/cluster/models/lease/README.md#run)) |
| Documentation only | Nothing beyond the hooks |

These checks do not prove that a guest boots, native input works or owned resources are reclaimed.
Native experiments, signing, installation and deployment need explicit operator
authorization, and a passing fixture does not establish native acceptance; keep
acceptance gaps explicit in the contract you change.

## Component boundaries

`npm run check:boundaries` fails when the daemon and the CLI stop being separate
programs. It checks their workspace dependencies, the daemon's HTTP clients and
subcommands, and that the daemon serves no static assets.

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
  builds. The merge queue requires full validation on its candidate. Editing
  the title or body of a ready pull request reruns the two metadata checks
  without rebuilding or retesting. Adding a label other than `ci:full` also
  carries forward the last validation result for a ready pull request. Drafts
  rerun fast validation on edits. Read a failed job's log before pushing a fix
  or rerunning it; a flaky test is a bug to report, not a retry. Do not use
  `[skip ci]`: `ci-required` would never report and the pull request could
  not merge.
- A push to `main` verifies the full queue result for the landed SHA.
  See [main after the queue](../docs/testing.md#main-after-the-queue)
  for fallback rules and how to force a full run.
- **Description.** The required `pr-description` check enforces the template
  sections when a pull request is opened, edited, reopened, updated or marked
  ready.
  Drafts get the same check. Before creating or editing a pull request, run
  `node tools/ci/pr-description.mjs body.md`, then use
  `gh pr create --body-file body.md` or `gh pr edit --body-file body.md`.
- Update the contract document with the code it describes.
