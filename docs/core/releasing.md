# Releasing

This guide covers the tooling that assembles, checks and publishes a release
of `canaverald` and the `canaveral` CLI. **Nothing publishes a release yet.**
The [release candidate workflow](#build-a-candidate) builds, trials, attests
and records a candidate and keeps it as workflow artifacts. The
[release workflow](#promote-a-candidate-dry-run) resolves an administrator's
tag to that candidate, verifies it and publishes it to a directory only. The
[publisher](#publish-a-release) and the [install script](#the-install-script)
exist, but no workflow runs the publisher against GitHub. The
[later changes](#what-later-changes-add) add signing and publishing.

## What a release contains

The first release is `0.10.0`, preceded by `0.10.0-rc.1`. It is built for
Linux x86-64, Linux arm64 and macOS on Apple silicon. Supported means a
single-node install that passed the [install trial](#the-install-trial):
Linux x86-64 and macOS on Apple silicon must pass it, and Linux arm64 passes
one run or is listed as built but not trialled
([decision log](../architecture.md#decision-log)). Canaveral OS, Windows,
container images, the guest agent, the dashboard and the SDK are not part of
it.

| File | Content |
| --- | --- |
| `canaveral-<version>-<os>-<arch>.tar.gz` | `canaverald`, `canaveral`, `LICENSE`, `RUST_STD_NOTICES.html`, `THIRD_PARTY_LICENSES.txt` and `THIRD_PARTY_NOTICES.md`, in a directory named like the archive. One archive each for `linux-x86_64`, `linux-arm64` and `macos-arm64`. |
| `<archive>.cdx.json` | CycloneDX 1.6 bill of materials for that archive |
| `release.json` | The release record described below |
| `install.sh` | The [install script](#the-install-script), copied byte for byte from [`script/release/install.sh`](../../script/release/install.sh) |
| `SHA256SUMS` | SHA-256 of every other file |

`release.json` follows
[`release.schema.json`](../../script/release/release.schema.json). It records
the version, the commit, the run that built the binaries and, per target, the
digest and size of the archive, the SBOM and each binary. `state_format` holds
the three formats the installer compares before an upgrade: the SQLite schema,
the Raft log entries and the snapshot stream.

### Versions and tags

A version is `X.Y.Z` or `X.Y.Z-rc.N`, and its tag adds a leading `v`. A
candidate precedes its final release. Build metadata such as `+build` is
refused because `canaveral-install` ignores it when it compares releases. Two
builds that differ only there would look like one version with conflicting
binaries. Check a version or tag with:

```sh
node script/release/cli.mjs version v0.10.0-rc.1
```

The root workspace carries one release version, `[workspace.package].version`
in `Cargo.toml`, and every member inherits it with `version.workspace = true`,
so the daemon, the CLI and every crate report the same version. The Console is
its own workspace and is not part of a release. Each release bumps that one
line, and `Cargo.lock` with it, in the change that prepares the release; the
tag then names the version the tree already carries. A test of the release
tooling fails when a member declares a version of its own.

```sh
node script/release/cli.mjs version --workspace
node script/release/cli.mjs version v0.10.0-rc.1 --matches-workspace
```

The second command fails unless the tag names the workspace version.

## Package locally

Use Node 24.11 or later, the pinned Rust toolchain and a checkout without
uncommitted changes. The steps below package a macOS arm64 build and use
placeholders for the Linux targets.

1. Build both binaries. The remapping keeps paths of the build machine out of
   them. Cargo separates encoded flags with the byte `0x1f`. The deployment
   target holds the binaries to the [macOS floor](#platform-floors).

   ```sh
   export CARGO_ENCODED_RUSTFLAGS="$(printf '%s\037%s' \
     "--remap-path-prefix=$HOME/.cargo=/cargo" \
     "--remap-path-prefix=$PWD=/canaveral")"
   MACOSX_DEPLOYMENT_TARGET=15.0 cargo build --release --locked -p canaverald -p canaveral-cli
   mkdir -p target/builds/macos-arm64
   cp target/release/canaverald target/release/canaveral target/builds/macos-arm64/
   ```

2. Describe the build **on the target's own system**. The command runs both
   binaries and writes their versions, digests and state formats to
   `build.json` beside them. Sign macOS binaries before this step, because
   signing changes their digests.

   ```sh
   node script/release/cli.mjs describe --build target/builds/macos-arm64 --target macos-arm64
   ```

3. Write placeholders for the other targets. They are marked as test data, and
   a set that contains one never verifies as a release. `VERSION` is the
   version the real binaries report.

   ```sh
   VERSION=$(target/builds/macos-arm64/canaverald --version | cut -d ' ' -f 2)
   for target in linux-x86_64 linux-arm64; do
     node script/release/test_data.mjs --builds target/builds --target "$target" \
       --version "$VERSION" \
       --state-format "$(target/builds/macos-arm64/canaverald --state-format-version)"
   done
   ```

4. Package into a new directory and verify it.

   ```sh
   node script/release/cli.mjs package --builds target/builds --output target/assets \
     --version "$VERSION" --commit "$(git rev-parse HEAD)" --run local --allow-test-data
   node script/release/cli.mjs verify --assets target/assets --allow-test-data
   ```

`package` refuses a build when:

- it was described at another commit, or its binaries changed afterwards;
- its binaries are for another system or processor;
- its binaries need a newer system than the [platform floor](#platform-floors);
- a binary reports another version than the release; or
- the targets disagree about the state format.


Packaging the same inputs twice with the same Node version and Rust toolchain
on the same kind of machine gives identical files. Another Node version or
processor may compress the archives differently. Rebuilding the binaries is
not claimed to be reproducible.

### SBOM and licences

The SBOM and `THIRD_PARTY_LICENSES.txt` list the packages Cargo links into the
two binaries for that target. `cargo metadata` supplies the package facts and
`Cargo.lock` the checksums. `cargo tree` supplies the dependency edges because
metadata resolves features for the whole workspace and names packages that
neither binary contains. Build scripts and procedural macros are not listed.

The Rust standard library is linked into both binaries but is not a Cargo
package. Packaging copies the `share/doc/rust/COPYRIGHT-library.html` of the
installed toolchain into every archive as `RUST_STD_NOTICES.html`, and the
SBOM lists the library as `rust-std` at the toolchain version, with the
SHA-256 of that file in the property `canaveral:notices:sha256`. Packaging
fails when `rustc --version` is not the channel pinned in
`rust-toolchain.toml`, or when the toolchain lacks the file. The notices come
from the toolchain of the machine that packages, so build the binaries with
the same pinned toolchain; `build.json` does not record the compiler.

A package published without a licence file fails packaging unless it offers
Apache-2.0 or [`THIRD_PARTY_NOTICES.md`](../../THIRD_PARTY_NOTICES.md) names
that exact version.

### Platform floors

Each target in [`assets.mjs`](../../script/release/assets.mjs) names the
oldest system its binaries must run on: glibc 2.36, that of Debian 12, for
both Linux targets, and macOS 15.0 for `macos-arm64`. `describe` and
`package` read each binary and refuse one that needs more:

- **Linux.** The tooling walks the ELF section headers to every
  `SHT_GNU_verneed` section, reads the symbol versions it needs from each
  shared library through the linked string table, and refuses any
  `GLIBC_x.y` above the floor. Other version names, such as `GLIBC_PRIVATE`
  or those of `libgcc_s`, are not compared. A binary without section headers
  is refused because its needs cannot be read.
- **macOS.** The tooling reads the minimum macOS from every
  `LC_BUILD_VERSION` load command, and from `LC_VERSION_MIN_MACOSX` where an
  older linker wrote one, and refuses anything above the floor. A binary with
  neither command, or built for another Apple platform, is refused. Build with
  `MACOSX_DEPLOYMENT_TARGET=15.0`.

Placeholder builds marked as test data carry no version information, so only
they may lack it. A malformed section table or load command fails packaging.
The check reads what the binary declares; it does not run it on the oldest
system.

## Build a candidate

The [Release candidate](../../.github/workflows/release-candidate.yaml)
workflow is dispatched by hand on `main` with one input, `version`. It
publishes nothing and holds no write permission on the repository.

```sh
gh workflow run release-candidate.yaml --ref main -f version=0.10.0-rc.1
```

| Job | Does |
| --- | --- |
| `plan` | `cli.mjs version <version> --matches-workspace`, then [`candidate.mjs plan`](../../script/release/candidate.mjs). It refuses a version without `-rc.N` or other than the workspace version, a ref other than `refs/heads/main`, a version whose tag exists or that is not above every `v*` tag on `origin`, and a commit whose latest `Verify main validation` run for a push to `main` did not conclude `success`. It names the runner of each build and trial and the validation run. |
| `build` | One job per target on GitHub-hosted runners: `cargo build --release --locked` with the path remapping above, then `describe` on the same machine. Linux builds run in a `debian:12` container so the binaries need glibc 2.36 at most; `macos-arm64` builds on `macos-15` with `MACOSX_DEPLOYMENT_TARGET=15.0`. |
| `package` | `package` and `verify` over the three builds, at the dispatched commit |
| `trial` | The [install trial](#the-install-trial) on `ubuntu-24.04`, `ubuntu-24.04-arm` and `macos-15`, each uploading its evidence as `trial-<target>` |
| `attest` | Verifies the packaged bytes again, records GitHub build provenance for every file and uploads them as the artifact `canaveral-<version>-candidate` |
| `record` | Writes [`candidate.json`](#the-candidate-record) from the assets and the trial evidence, uploads it as `candidate-record` and puts the tag command in the job summary |

The jobs pass the bytes on as workflow artifacts, so the trial installs the
packaged archives and the attested files are the trialled ones. Runs for one
version queue behind each other and are never cancelled. Every action is
pinned to a full commit SHA. Builds use no cache.

macOS binaries keep the ad-hoc signature the linker gives them. Developer ID
signing needs credentials the workflow does not have, and a final release is
refused until it is in place. `release.json` does not record the signature
yet: its schema has no field for it.

### The candidate record

`candidate.mjs record` writes `candidate.json`, which ties the trials to the
bytes they ran on:

| Field | Content |
| --- | --- |
| `schema_version` | `1` |
| `version`, `commit` | As in `release.json` |
| `candidate_run` | The run id of the candidate workflow; `release.json` records it with the attempt, `<run id>-<attempt>` |
| `sums_sha256` | SHA-256 of `SHA256SUMS` |
| `validation_run` | The `Verify main validation` run the plan checked |
| `trials` | Per target, `{ archive_sha256, ok, runner, evidence_sha256 }`: the archive digest the trial evidence names, whether the trial passed on this version and commit, the runner label and the SHA-256 of the evidence file. `linux-arm64` without a trial is `{ "status": "not-trialled" }`. |

Writing the record is refused unless `linux-x86_64` and `macos-arm64`
(`REQUIRED_TRIALS`) each passed on the archive digest `release.json` records.
A failed `linux-arm64` trial, or a trial of any other digest, is refused as
well. `checkCandidateRecord` applies the same rules to a downloaded record
and also checks `sums_sha256` against `SHA256SUMS`.

Once the record is written, the job summary shows the commands an
administrator runs to approve the candidate. The annotated tag is the only
publish approval:

```sh
git tag -a v0.10.0-rc.1 <commit> --cleanup=verbatim -F - <<'EOF'
Canaveral 0.10.0-rc.1

Candidate-Run: <run id>
Candidate-Digest: sha256:<sums_sha256>
EOF
git push origin v0.10.0-rc.1
```

### The install trial

[`trial.mjs`](../../script/release/trial.mjs) installs a candidate on the
machine it runs on and removes it again. It needs `sudo -n` and changes the
machine, so run it on a disposable runner or virtual machine only.

```sh
node script/release/trial.mjs --assets target/assets --target linux-x86_64 \
  [--previous-assets <directory of an earlier release>] --evidence trial.json
```

Each step records its result and duration in the evidence file:

1. **verify**: `verify` on the assets, and the target must be this machine.
2. **unpack**: the archive of that target into a temporary directory.
3. **install**: `canaverald install` from the archive, which must report
   `installed`. With `--previous-assets`, the earlier release is installed
   first.
4. **versions**: `canaverald --version`, `canaveral --version` and
   `canaverald --state-format-version` must match `release.json`.
5. **sign-in**: wait until `canaverald status --local --system` succeeds and
   the API answers, redeem the installer's setup credential with a new
   password, sign in for a bearer session and read `GET /api/v1/me`.
6. **restart**: restart the service, `systemctl restart canaveral-core.service`
   on Linux and `launchctl kickstart -k system/com.canaveral.core` on macOS,
   wait for it and sign in again with the same account.
7. **upgrade**: only with `--previous-assets`. Install the candidate over the
   earlier release, which must report `upgraded`, and sign in again with the
   account made before the upgrade. `--allow-state-format-change` is passed
   only when the two `release.json` files record different state formats, and
   the step records whether it was.
8. **uninstall**: `canaverald uninstall --purge-all-state-without-confirmation`,
   then no installed path may remain and the API must not answer. This step
   runs even after a failure, once something was installed.

The evidence also names the SHA-256 of the archive it trialled, which the
candidate record matches against `release.json`. The uninstall step checks
the paths of the Linux or the macOS layout. The trial exits with status 1
unless every step passed or was skipped.

## Promote a candidate (dry run)

The [Release](../../.github/workflows/release.yaml) workflow is dispatched by
hand with `tag`, an optional `candidate_run` and `dry_run`, which defaults
to `true`. It refuses `false`: publishing to GitHub is a later change. Runs
queue in one `release` group and are never cancelled.

```sh
gh workflow run release.yaml --ref main -f tag=v0.10.0-rc.1
```

| Job | Does |
| --- | --- |
| `resolve` | Checks out the tag and runs `candidate.mjs resolve`. It refuses a final version (a final release waits for Developer ID signing), a version other than the tagged workspace version, a lightweight tag, a tag without exactly one `Candidate-Run` and one `Candidate-Digest` trailer, a `candidate_run` input other than the trailer, a run that is not a successful Release candidate run of the tagged commit, a run without unexpired `canaveral-<version>-candidate` and `candidate-record` artifacts, and a `SHA256SUMS` digest without an attestation in the repository |
| `verify` | Downloads both artifacts from the candidate run, runs `cli.mjs verify` and `candidate.mjs check-record` with the tag's digest, then `gh attestation verify` on every file against the Release candidate workflow and the tagged commit |
| `publish-dry-run` | Checks the record again and runs `cli.mjs publish --destination dir` into the runner's temporary directory, then uploads the would-be release as `release-dry-run-<version>` |

Every job holds read permissions only, and every action is pinned to a full
commit SHA.

## Publish a release

[`publish.mjs`](../../script/release/publish.mjs) uploads a verified release
directory as it is; it never rebuilds. `cli.mjs publish` runs it:

```sh
# A local directory, for a dry run
node script/release/cli.mjs publish --assets target/assets --destination dir --root target/published
# GitHub, with a token that may write releases in GITHUB_TOKEN
node script/release/cli.mjs publish --assets target/assets --destination github \
  --repository seventwo-studio/canaveral --notes notes.md
```

The publisher verifies the directory, finds the release for tag
`v<version>` and then:

- refuses to go on when tag `v<version>` exists and points at a commit other
  than the one `release.json` names, checking again just before publishing;
- creates a draft when there is none, marked as a prerelease for a candidate
  and targeting the commit in `release.json`, so a tag GitHub creates on
  publishing names that commit and not the default branch head. A draft
  that targets another commit is refused;
- uploads each missing file, `SHA256SUMS` last. A file already in the draft
  with the same bytes is kept, and one with other bytes is refused;
- publishes the draft only when its files are exactly those `SHA256SUMS`
  lists, plus `SHA256SUMS` itself and any signature next to it.

A run that stopped part way converges when it is repeated: it finds the draft,
deletes an upload GitHub left unfinished, and uploads what is missing. A
published release is never changed; a repeated run only checks that it
matches. GitHub reports a SHA-256 for each asset; for an asset without one the
publisher downloads it and hashes it. Test data is published to a directory
only. An administrator's release tag is enough to publish; the workflow that
runs the publisher on that tag is a later change.

## The install script

[`install.sh`](../../script/release/install.sh) is published with every
release and covered by `SHA256SUMS`. It is POSIX `sh` and passes
ShellCheck. It embeds no version, so the same bytes serve every release.

```sh
curl -fsSL https://github.com/seventwo-studio/canaveral/releases/latest/download/install.sh | sh
sh install.sh --version 0.10.0-rc.1
```

It maps `uname` to `linux-x86_64`, `linux-arm64` or `macos-arm64` and
refuses any other system. Without `--version` it resolves the latest
release. It downloads the archive and `SHA256SUMS`, refuses the archive
unless its SHA-256 matches the one line that lists it, and runs
`canaverald install` from the archive with `sudo` unless it runs as root.
It installs the daemon only; the `canaveral` CLI stays in the archive.
`CANAVERAL_RELEASES_URL` replaces the releases address, and
`CANAVERAL_SUDO` the command that gains root (empty for none).

## Write the release notes

```sh
node script/release/cli.mjs notes --from <previous tag> --to <commit> --output notes.md
```

The notes list first-parent commits by their Conventional Commit subject under
compatibility changes, features, fixes and other changes. A commit is a
compatibility change when its type has a `!`, it has a `BREAKING CHANGE:`
footer, or the "Wire and export changes" section of its pull request says
anything other than "None." The text of the footer or section is included.

When a pull request changes a state format, put one line per format in that
section:

```text
State format: schema 50 to 51. The upgrade migrates existing state. Older releases cannot open it.
```

The gate compares the new `release.json` with that of the previous release. It
fails when a format changed and the compatibility changes do not say so, and
prints the line to add. Several pull requests may each describe one step.

```sh
node script/release/cli.mjs gate --previous previous/release.json --next target/assets/release.json --notes notes.md
```

`0.10.0-rc.1` has no earlier `release.json`, so the gate starts with the
release after it. The gate checks that a change is described, not that the
description is correct.

## What later changes add

| Change | Adds |
| --- | --- |
| Signing | `SHA256SUMS.sigstore.json`, a keyless Sigstore signature over `SHA256SUMS`. Add it to `DETACHED_ASSETS` in [`assets.mjs`](../../script/release/assets.mjs). Developer ID signing for macOS happens before `describe`. |
| Publish workflow | Lets the [release workflow](#promote-a-candidate-dry-run) run `cli.mjs publish --destination github` with `dry_run` false, over the same verified candidate, as an immutable GitHub release |
| SBOM attestation | `actions/attest-sbom` in the candidate `attest` job, once per archive with its `.cdx.json` |

## Verify a download

This applies once releases are published and signed. A user:

1. checks the signature in `SHA256SUMS.sigstore.json` over `SHA256SUMS`
   against the identity of the release workflow at the release tag. The
   signing change documents the exact command.
2. checks the downloaded files in their directory:

   ```sh
   sha256sum --check --ignore-missing SHA256SUMS        # Linux
   shasum -a 256 --check --ignore-missing SHA256SUMS    # macOS
   ```

The checksums alone detect a damaged download. They do not show who made the
release. `cli.mjs verify` checks a complete set of files and also reads the
archives, but it does not check the signature either.

## Not verified

- The release candidate workflow has not been dispatched. Its plan, build,
  trial, attestation and record steps have run only as `actionlint` and the
  fixture tests; the plan's tag and main validation checks have run against a
  fake of the GitHub API only.
- The release workflow has not been dispatched. `resolve` has run against a
  fake of the GitHub API only, and `gh attestation verify` has never run
  against a real attestation.
- The install trial has run only against fakes of the installer, the service
  managers and the API, and never on a macOS or Linux arm64 runner. The
  upgrade step needs an earlier published release.
- The publisher has run against a directory and a fake of the GitHub API only.
- The install script has run against a local fixture server, with a stand-in
  for `canaverald`.

- No Linux build has been packaged. The Linux targets have run only with
  placeholders.
- No binary has been started on Debian 12 or macOS 15.0. Packaging checks the
  glibc and macOS versions the binaries declare, not that they run there.
- No macOS binary has been signed with a Developer ID or notarised.
