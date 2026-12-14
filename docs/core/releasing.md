# Releasing

This guide covers the tooling that assembles and checks a release of
`canaverald` and the `canaveral` CLI. **Nothing publishes a release yet.** No
workflow builds, signs or uploads one, and the tooling only reads and writes
local files. The [later changes](#what-later-changes-add) add those steps.

## What a release contains

The first release is `0.10.0`, preceded by `0.10.0-rc.1`. It supports Linux
x86-64, Linux arm64 and macOS on Apple silicon. Canaveral OS, Windows,
container images, the guest agent, the dashboard and the SDK are not part of
it.

| File | Content |
| --- | --- |
| `canaveral-<version>-<os>-<arch>.tar.gz` | `canaverald`, `canaveral`, `LICENSE`, `THIRD_PARTY_NOTICES.md` and `THIRD_PARTY_LICENSES.txt`, in a directory named like the archive. One archive each for `linux-x86_64`, `linux-arm64` and `macos-arm64`. |
| `<archive>.cdx.json` | CycloneDX 1.6 bill of materials for that archive |
| `release.json` | The release record described below |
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

## Package locally

Use Node 24.11 or later, the pinned Rust toolchain and a checkout without
uncommitted changes. The steps below package a macOS arm64 build and use
placeholders for the Linux targets.

1. Build both binaries. The remapping keeps paths of the build machine out of
   them. Cargo separates encoded flags with the byte `0x1f`.

   ```sh
   export CARGO_ENCODED_RUSTFLAGS="$(printf '%s\037%s' \
     "--remap-path-prefix=$HOME/.cargo=/cargo" \
     "--remap-path-prefix=$PWD=/canaveral")"
   cargo build --release --locked -p canaverald -p canaveral-cli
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
- a binary reports another version than the release; or
- the targets disagree about the state format.

Every crate still reports `0.1.0`, so only version `0.1.0` can be packaged
until the workspace has a single release version.

Packaging the same inputs twice with the same Node version on the same kind of
machine gives identical files. Another Node version or processor may compress
the archives differently. Rebuilding the binaries is not claimed to be
reproducible.

### SBOM and licences

The SBOM and `THIRD_PARTY_LICENSES.txt` list the packages Cargo links into the
two binaries for that target. `cargo metadata` supplies the package facts and
`Cargo.lock` the checksums. `cargo tree` supplies the dependency edges because
metadata resolves features for the whole workspace and names packages that
neither binary contains. Build scripts, procedural macros and the Rust
standard library are not listed.

A package published without a licence file fails packaging unless it offers
Apache-2.0 or [`THIRD_PARTY_NOTICES.md`](../../THIRD_PARTY_NOTICES.md) names
that exact version.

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
| Single workspace version | Binaries that report the release version |
| Candidate workflow | Builds and tests on each target, `describe` there, then one `package` run. The tested bytes are the packaged bytes. |
| Signing | `SHA256SUMS.sigstore.json`, a keyless Sigstore signature over `SHA256SUMS`. Add it to `DETACHED_ASSETS` in [`assets.mjs`](../../script/release/assets.mjs). Developer ID signing for macOS happens before `describe`. |
| Install script | `install.sh`. Add it to `EXTRA_ASSETS` in the same file so `SHA256SUMS` covers it. |
| Publishing | Uploads the verified candidate without rebuilding it, as an immutable GitHub release |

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

- No Linux build has been packaged. The Linux targets have run only with
  placeholders.
- The oldest supported glibc, intended to be that of Debian 12, is neither
  enforced nor tested.
- No macOS binary has been signed with a Developer ID or notarised.
