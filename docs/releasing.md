# Releasing

This guide covers the tooling that assembles, checks and publishes a release
of `canaverald` and the `canaveral` CLI. The
[release candidate workflow](#build-a-candidate) builds, trials, attests and
records a candidate and keeps it as workflow artifacts. An administrator's
annotated tag starts the [release workflow](#promote-and-publish-a-candidate),
which resolves the tag to that candidate, verifies it, signs its `SHA256SUMS`,
publishes it as a GitHub release and installs it again with the
[install script](#the-install-script). [0.10.0-rc.1](https://github.com/seventwo-studio/canaveral/releases/tag/v0.10.0-rc.1)
was published on 16 December 2026. Its [release workflow](https://github.com/seventwo-studio/canaveral/actions/runs/49805172999)
passed the installation checks on all three platforms. For this prerelease,
pass `--version 0.10.0-rc.1` to the installer. The
[runbook](#runbook-publish-a-candidate) lists the steps for another candidate. For the owner's remaining steps toward `0.10.0`, see the
[owner checklist](#first-release-owner-checklist). External users are covered by
the [public alpha release plan](#public-alpha-release-plan).

## First release owner checklist

**`0.10.0-rc.1` is done.** It was published as a prerelease on 16 December
2026 from `620fd775`, and its tag workflow passed `postcheck` on all three
platforms. Do not create or move that tag. The RC carries ad-hoc macOS
signatures (D92), and the Sigstore signature on the checksums does not
establish Developer ID signing of the binaries. A fix needs a new `-rc.N`.

**Before final `0.10.0`**, complete all four checks. Do not push a final tag
while any is outstanding.

1. Set up [macOS signing](#macos-signing-and-final-releases) and verify it
   on a fresh candidate: a successful `sign-macos` job, accepted notarisation
   and `developer-id` in `release.json`.
2. Meet every [mandatory proof](evidence.md#mandatory-proof) row. For each
   installer platform, open the `trial record` its matrix cell links and
   check that the record names the published RC, the environment label and,
   for a VM, a guest reboot with increasing boot times. Where the row names
   `builds, not trialled` as an alternative, check that the cell names the
   build instead. Run `node tools/ci/check-evidence.mjs --release 0.10.0`
   and require exit code zero. A hosted rehearsal alone does not update
   those rows.
3. Build a candidate for the final version with the workspace at `0.10.0`
   and the variable enabled. Release resolution accepts final versions on
   the same [workflow path](#promote-and-publish-a-candidate) as an RC.
   Run the pre-tag dry run with that candidate's run ID and digest, and
   require `resolve`, `verify`, `sign` and `publish-dry-run` to pass. Rehearse
   the exact signed build you intend to tag.
4. **Pushing the tag publishes immediately.** Only after approval, use the
   annotated tag command from that candidate's run summary, then check the
   release assets and every tag-run `postcheck`.

### Other owner actions

Maintainers track one-time account and organisation tasks separately.
The repeatable checks are in [dependency updates](testing.md#dependency-updates)
and the [release checklist](#first-release-owner-checklist). Record design
decisions in the [decision log](architecture.md#decision-log) and keep
unresolved items under [open decisions](architecture.md#open-decisions).

## Public alpha release plan

**Proposal for owner review.** Here, public alpha means the first signed
build announced for external testing. RC1 is already publicly downloadable.
This plan adds clean guest trials on all three platforms and Developer ID
signatures with accepted notarisation even for a prerelease. It leaves
[D91 and D92](architecture.md#decision-log) and the existing workflow gates
unchanged. The RC1 archives and trial records cover those bytes alone.

### Signing and approvals

The owner chooses a new `0.10.0-rc.N` prerelease or final `0.10.0`.
Use a version that matches the workspace. A prerelease may carry ad-hoc macOS
signatures, so check the signing mode explicitly. A final version also needs every
[mandatory proof](evidence.md#mandatory-proof).

The owner controls the Apple Developer account, Developer ID Application
certificate, private key and notarisation API key. Repository administrators
manage access to [the signing environment](#macos-signing-and-final-releases).
The owner authorises credential setup and each signing run. The environment
reviewer checks the candidate commit and workflow before allowing
`sign-macos` to run on a GitHub-hosted `macos-15` runner. The job imports
the certificate into a temporary keychain, signs the binaries and submits
them to Apple. Require the job's acceptance message and `developer-id` in
`release.json`. The script discards the submission record on exit. The
credential holder can retrieve the submission ID with `xcrun notarytool
history` and retain it with the candidate's acceptance record.

### Candidate trials

Pass the [promotion dry run](#promote-and-publish-a-candidate). Download
`release-dry-run-<version>` and [verify it](#verify-a-download) using the
dry run's `release.yaml@refs/heads/main` identity. The public installer
accepts only a tag identity. For the dry run, use the verified archive's
[`canaverald install` procedure](../src/apps/daemon/install/TRIAL.md#install-and-inspect)
in disposable guests.

| Target | Hosted trial | Clean guest trial |
| --- | --- | --- |
| Linux x86-64 | `ubuntu-24.04` | [Linux procedure](lab.md#phase-0-linux-installer-trial), x86-64 guest |
| Linux arm64 | `ubuntu-24.04-arm` | [Linux procedure](lab.md#phase-0-linux-installer-trial), arm64 guest |
| macOS arm64 | `macos-15` | [macOS procedure](lab.md#phase-0-macos-installer-trial), Apple silicon |

For the alpha, require all three guest trials, including Linux arm64. Record
the candidate digest and test environment for each. Check sign-in, state
across a guest reboot and removal. Hosted trials omit the reboot.

Exercise [upgrade and rollback](../src/apps/daemon/install/TRIAL.md#upgrade-rollback-and-recovery)
from RC1 in a separate disposable guest for each target. The state format
has changed since RC1. Expect the ordinary upgrade to refuse the change
without altering state. After checking the migration and rollback procedure,
run `sudo ./canaverald install --allow-state-format-change` from the verified
candidate archive. The public installer cannot pass this flag through.
Check the account and acknowledged state again after reboot.

Include two more checks for upgrades from RC1, and publish the results
with the upgrade instructions.

- On a container host, check existing replicas before and after the
  first checkpoint. Opening an RC1 journal leaves it at `CNVREPL4`.
  The first write upgrades it to `CNVREPL5` and preserves each replica's
  object names. The installer restores the earlier binary and SQLite
  state on a failed start. It does not roll back this separate journal.
  RC1 refuses format 5. Containers may keep running without management
  until a build that reads format 5 is installed again. Retain the
  journal and verify that the recovered host manages the same replicas.
- Inventory ingress hostnames ending in `.cvl` before updating ingress.
  Move them to public names. RC1 can serve these names and still accepts
  new claims. Updated ingress nodes leave existing claims on record but
  stop serving them. Within a project, use short names or `.cnv` until
  every host answers in the new `.cvl` zone.

In the clean macOS guest, run this script from the extracted archive
directory with network access. For both binaries, inspect the output for
`Authority=Developer ID Application: …`, the expected `TeamIdentifier`,
the `runtime` flag and a secure `Timestamp`. A successful display command
alone does not verify the signer's identity.

```sh
(
set -e
for binary in ./canaverald ./canaveral; do
  codesign --verify --strict --verbose=2 "$binary" || exit 1
  codesign -dv --verbose=4 "$binary" || exit 1
  codesign --verify --check-notarization -R="notarized" "$binary" || exit 1
done
)
```

### Publication and recovery

Stop before tagging if a check fails or remains unverified. Only after owner
approval may an administrator push the candidate's annotated tag. That push
starts publication. Require all three hosted `postcheck` jobs to pass.

Before announcing the release, download the public files without repository
credentials. Verify the tag identity, compare the digest of `SHA256SUMS`
with the tag's `Candidate-Digest` and check the release's immutable and
prerelease status. Repeat fresh installations with the [public installer](#the-install-script).
Repeat the separate upgrade and macOS checks using the verified published
archives. Include the verified-archive upgrade command, state format opt-in
and rollback limits in the release notes for RC1 users. Record the results,
then update the README,
[support](../.github/SUPPORT.md) and [security](../.github/SECURITY.md) pages.

If verification fails after publication, suspend the announcement and warn
users through the release notes. Keep the tag and assets intact. Fix the
cause and publish a new candidate or patch through the same checks.
An upgrade that cannot start restores the previous release. The installer
refuses a downgrade.

## What a release contains

The first release is `0.10.0`, preceded by `0.10.0-rc.1`. It is built for
Linux x86-64, Linux arm64 and macOS on Apple silicon. Supported means a
single-node install that passed the [install trial](#the-install-trial):
Linux x86-64 and macOS on Apple silicon must pass it, and Linux arm64 passes
one run or is listed as built but not trialled
([decision log](architecture.md#decision-log)). Canaveral OS, Windows,
container images, the guest agent, the dashboard and the SDK are not part of
it.

| File | Content |
| --- | --- |
| `canaveral-<version>-<os>-<arch>.tar.gz` | `canaverald`, `canaveral`, `LICENSE`, `RUST_STD_NOTICES.html`, `THIRD_PARTY_LICENSES.txt` and `THIRD_PARTY_NOTICES.md`, in a directory named like the archive. One archive each for `linux-x86_64`, `linux-arm64` and `macos-arm64`. |
| `<archive>.cdx.json` | CycloneDX 1.6 bill of materials for that archive |
| `release.json` | The release record described below |
| `install.sh` | The [install script](#the-install-script), copied byte for byte from [`tools/release/install.sh`](../tools/release/install.sh) |
| `SHA256SUMS` | SHA-256 of every other file except the signature |
| `SHA256SUMS.sigstore.json` | Keyless Sigstore bundle that signs `SHA256SUMS` as the [release workflow](#promote-and-publish-a-candidate) at the release tag. It is made from `SHA256SUMS`, so `SHA256SUMS` does not list it (`DETACHED_ASSETS` in [`assets.mjs`](../tools/release/assets.mjs)). |

`release.json` follows
[`release.schema.json`](../tools/release/release.schema.json). It records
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
node tools/release/cli.mjs version v0.10.0-rc.1
```

The root workspace carries one release version, `[workspace.package].version`
in `Cargo.toml`, and every member inherits it with `version.workspace = true`,
so the daemon, the CLI and every crate report the same version. The Console is
its own workspace and is not part of a release. Each release bumps that one
line, and `Cargo.lock` with it, in the change that prepares the release; the
tag then names the version the tree already carries. A test of the release
tooling fails when a member declares a version of its own.

```sh
node tools/release/cli.mjs version --workspace
node tools/release/cli.mjs version v0.10.0-rc.1 --matches-workspace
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
   signing changes their digests. For macOS it also records the
   [signature](#macos-signing-and-final-releases), `adhoc` or `developer-id`.

   ```sh
   node tools/release/cli.mjs describe --build target/builds/macos-arm64 --target macos-arm64
   ```

3. Write placeholders for the other targets. They are marked as test data, and
   a set that contains one never verifies as a release. `VERSION` is the
   version the real binaries report.

   ```sh
   VERSION=$(target/builds/macos-arm64/canaverald --version | cut -d ' ' -f 2)
   for target in linux-x86_64 linux-arm64; do
     node tools/release/test-data.mjs --builds target/builds --target "$target" \
       --version "$VERSION" \
       --state-format "$(target/builds/macos-arm64/canaverald --state-format-version)"
   done
   ```

4. Package into a new directory and verify it.

   ```sh
   node tools/release/cli.mjs package --builds target/builds --output target/assets \
     --version "$VERSION" --commit "$(git rev-parse HEAD)" --run local --allow-test-data
   node tools/release/cli.mjs verify --assets target/assets --allow-test-data
   ```

`package` refuses a build when:

- it was described at another commit, or its binaries changed afterwards;
- its binaries are for another system or processor;
- its binaries need a newer system than the [platform floor](#platform-floors);
- a binary reports another version than the release;
- the targets disagree about the state format; or
- the release is final and its macOS binaries are not Developer ID signed.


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
Apache-2.0 or [`THIRD_PARTY_NOTICES.md`](../THIRD_PARTY_NOTICES.md) names
that exact version.

### Platform floors

Each target in [`assets.mjs`](../tools/release/assets.mjs) names the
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

The [Release candidate](../.github/workflows/release-candidate.yaml)
workflow is dispatched by hand on `main` with one input, `version`. It
publishes nothing and holds no write permission on the repository.

```sh
gh workflow run release-candidate.yaml --ref main -f version=0.10.0-rc.1
```

| Job | Does |
| --- | --- |
| `plan` | `cli.mjs version <version> --matches-workspace`, then [`candidate.mjs plan`](../tools/release/candidate.mjs). It refuses a version other than the workspace version, a final version (without `-rc.N`) unless `CANAVERAL_MACOS_SIGNING` is `enabled`, a version at or above `0.10.0-rc.1` unless the [state goldens](#state-compatibility-from-0100) are frozen and match, a ref other than `refs/heads/main`, a version whose tag exists or that is not above every `v*` tag on `origin`, and a commit whose latest `Verify main validation` run for a push to `main` did not conclude `success`. It names the runner of each build and trial and the validation run. |
| `build` | One job per target on GitHub-hosted runners: `cargo build --release --locked` with the path remapping above, then `describe` on the same machine. Linux builds run in a `debian:12` container so the binaries need glibc 2.36 at most; `macos-arm64` builds on `macos-15` with `MACOSX_DEPLOYMENT_TARGET=15.0`. With signing enabled, the macOS build skips `describe` and uploads `unsigned-macos-arm64` instead. |
| `sign-macos` | Only when `CANAVERAL_MACOS_SIGNING` is `enabled`: [Developer ID signing](#macos-signing-and-final-releases) and notarisation of the macOS binaries, then `describe` on `macos-15`, uploading `build-macos-arm64` |
| `package` | `package` and `verify` over the three builds, at the dispatched commit. It runs when every build passed and `sign-macos` passed or was skipped. |
| `trial` | The [install trial](#the-install-trial) on `ubuntu-24.04`, `ubuntu-24.04-arm` and `macos-15`, each uploading its evidence as `trial-<target>` |
| `attest` | Verifies the packaged bytes again, records GitHub build provenance for every file and uploads them as the artifact `canaveral-<version>-candidate` |
| `record` | Writes [`candidate.json`](#the-candidate-record) from the assets and the trial evidence, uploads it as `candidate-record` and puts the tag command in the job summary |

The jobs pass the bytes on as workflow artifacts, so the trial installs the
packaged archives and the attested files are the trialled ones. Even when
optional signing is skipped, a successful package must go through all three
trials. Attestation requires all trials to pass, and the record requires
successful attestation. Check those jobs before using the candidate.

For each version, a new dispatch leaves the running job alone but replaces
any pending run. Every action is pinned to a full commit SHA. Builds use no cache.

Until `CANAVERAL_MACOS_SIGNING` is `enabled`, macOS binaries keep the ad-hoc
signature the linker gives them, and a final release is refused.

### macOS signing and final releases

A release candidate (`X.Y.Z-rc.N`) may ship macOS binaries with the linker's
ad-hoc signature. A final release (`X.Y.Z`) needs Developer ID signing of the
macOS binaries ([decision log](architecture.md#decision-log)).

`describe` reads the code signature of each macOS binary from its
`LC_CODE_SIGNATURE` load command
([`signing.mjs`](../tools/release/signing.mjs)). It records `adhoc` for the
linker's signature and `developer-id` when `codesign -dv` names a
`Developer ID Application` authority. It refuses an unsigned binary, binaries
signed differently and a signature by any other certificate. `release.json`
carries that `signature` for each macOS target and never for a Linux one; the
[schema](../tools/release/release.schema.json) allows `adhoc` and
`developer-id`. The rule is enforced in three places:

| Where | Refuses |
| --- | --- |
| `candidate.mjs plan` | A final version unless the repository variable `CANAVERAL_MACOS_SIGNING` is `enabled`, which the workflow passes as `--macos-signing` through the environment |
| `cli.mjs package` | A final release whose macOS target records `adhoc` |
| `cli.mjs verify` | The same, so `publish.mjs` and the release workflow refuse it too |

A final version is also refused while a
[mandatory proof](evidence.md#mandatory-proof) is unmet. For 0.10.0, the
single-node trial may run on physical hardware or in a clean VM for
[Linux x86-64 and arm64](lab.md#phase-0-linux-installer-trial) (D108) and
[macOS on Apple silicon](lab.md#phase-0-macos-installer-trial) (D107).
Without a trial, Linux arm64 can still ship as
`builds, not trialled`. The `verify` job of the release workflow runs
`node tools/ci/check-evidence.mjs --release "$VERSION"` before anything is
signed or published. For a candidate the command only lists the blockers.

The `sign-macos` job of the candidate workflow signs and notarises. It runs on
`macos-15` in the `release-signing` environment, only when the variable is
`enabled`. The macOS build then uploads its binaries undescribed as
`unsigned-macos-arm64`, and
[`sign-macos.sh`](../tools/release/sign-macos.sh):

1. checks every credential first and stops, naming the missing ones, before
   it calls any tool;
2. imports the certificate into a temporary keychain with a random password,
   which a trap deletes however the script ends;
3. runs `codesign --force --options runtime --timestamp` with the
   `Developer ID Application` identity on both binaries, then
   `codesign --verify --strict --verbose=2`;
4. zips the binaries with `ditto -c -k`, submits them with
   `xcrun notarytool submit --wait` and requires the status `Accepted`.

The job then runs `describe`, which records `developer-id`, and uploads
`build-macos-arm64`. `package` takes it like any other build. Bare Mach-O
binaries cannot be stapled, so Gatekeeper checks the notarisation online the
first time a binary runs. The script prints no secret.

1. In repository Settings → Environments, create or select `release-signing`.
   Restrict deployments to the `main` branch used by the candidate workflow.
   For the proposed alpha, configure a required owner reviewer and verify
   the approval rule before enabling signing. Use a separate dispatcher if
   self-review is disabled. Naming the environment in the workflow alone
   does not request a review.
2. Add the five environment secrets below through GitHub's secret fields.
   Keep the values out of issues, logs and commits.

| Secret | Content |
| --- | --- |
| `MACOS_DEVELOPER_ID_P12` | The Developer ID Application certificate and its private key, PKCS#12, base64 |
| `MACOS_DEVELOPER_ID_PASSWORD` | The password of that PKCS#12 file |
| `NOTARY_KEY_P8` | An App Store Connect API key for notarisation, the text of its `.p8` file |
| `NOTARY_KEY_ID` | That key's id |
| `NOTARY_ISSUER` | Its issuer id |

3. In repository Settings → Secrets and variables → Actions → Variables,
   set the repository variable `CANAVERAL_MACOS_SIGNING` to `enabled`.
4. [Build a new candidate](#build-a-candidate). Require a successful
   `sign-macos` job, accepted notarisation and `developer-id` for macOS in
   `release.json`. With the variable unset the job is skipped and the
   binaries retain their ad-hoc signatures.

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

For the [mandatory installer proof](evidence.md#mandatory-proof), use the
published RC and the [native service trial](../src/apps/daemon/install/TRIAL.md).
The hosted candidate check below restarts the service. All VM proofs
require a guest reboot before consuming the setup credential.

[`trial.mjs`](../tools/release/trial.mjs) installs a candidate on the
machine it runs on and removes it again. It needs `sudo -n` and changes the
machine, so run it on a disposable runner or virtual machine only.

```sh
node tools/release/trial.mjs --assets target/assets --target linux-x86_64 \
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
5. **sign-in**: wait until the installed daemon's `status --local --system`
   succeeds and the API answers, read the pending credential with
   `setup-credential --system`, redeem it with a new password, sign in for
   a bearer session and read `GET /api/v1/me`. The two local commands run as
   the installed service account, `canaveral-core` on Linux and
   `_canaveral_core` on macOS, because they check that the caller owns the
   private state or credential.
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

## Promote and publish a candidate

The [Release](../.github/workflows/release.yaml) workflow runs on two events.
Pushing an annotated `v*` tag publishes the release. The repository's tag
ruleset lets only administrators create `v*` tags, so that tag is the only
publish approval. A manual dispatch requires `main` and `dry_run` set to true,
including when rehearsing an annotated tag. It signs as
`release.yaml@refs/heads/main`.
The install script requires the identity at the release tag. Sigstore records
the signing event publicly even during a rehearsal. Dispatches and tag pushes
queue separately so a rehearsal cannot displace a pending publication.
Within each group, a newer pending run replaces an older pending run.

Before tagging, wait for a successful Release candidate dispatch on `main`.
The rehearsal runs the workflow from the current tip of `main` with the
candidate commit's verification scripts and artifacts. A tag push uses the
workflow at the tagged commit. To rehearse that same workflow revision,
build and rehearse the candidate before `main` advances.
Copy the run ID and the `Candidate-Digest` value from the `record` job summary
or use the `candidate_run` and `sums_sha256` fields of `candidate.json`. Set
`CANDIDATE_RUN` to the run ID and `SUMS_SHA256` to the 64 hex digits. Leave
`tag` blank and dispatch Release on `main`:

```sh
gh workflow run release.yaml --ref main \
  -f candidate_run="$CANDIDATE_RUN" -f candidate_digest="sha256:$SUMS_SHA256"
```

Check that `resolve`, `verify`, `sign` and `publish-dry-run` passed. The
`release-dry-run-<version>` workflow artifact holds the release files, SBOMs,
checksum signature and notes. Build provenance remains attached to the files
through GitHub attestations, which `verify` checks before signing.

To rehearse an existing annotated tag, supply `tag`. An optional
`candidate_run` must match the tag's trailer, and the digest comes from the tag.

```sh
gh workflow run release.yaml --ref main -f tag=v0.10.0-rc.1   # a dry run of a pushed tag
```

| Job | Runs on | Does |
| --- | --- | --- |
| `resolve` | both | Accepts `X.Y.Z-rc.N` and `X.Y.Z`. A tag must be annotated and match the workspace version and commit. Its `Candidate-Run` and `Candidate-Digest` trailers supply the inputs that a pre-tag rehearsal provides explicitly. Both paths require a successful Release candidate dispatch on this repository's `main`, one unexpired `canaveral-<version>-candidate` artifact and one unexpired `candidate-record`, and an attestation for the `SHA256SUMS` digest |
| `verify` | both | Runs `check-evidence.mjs --release <version>`, which refuses a final version with an unmet mandatory proof. Downloads both candidate artifacts and verifies the files and record against the resolved commit, version and digest. Checks the candidate commit's workspace version and the run ID in the record. Verifies each file's provenance against the Release candidate workflow, the candidate commit and `refs/heads/main`. Writes the [release notes](#write-the-release-notes) from the previous published release, skipping drafts and unpublished tags. Requires its `release.json` for the compatibility gate. Uploads the candidate, record and notes as `release-inputs` |
| `sign` | both | Downloads the verified `release-inputs` and checks the `SHA256SUMS` digest against the resolved digest. Installs cosign with `sigstore/cosign-installer`, runs `cosign sign-blob --yes --bundle SHA256SUMS.sigstore.json SHA256SUMS`, checks the bundle with `cosign verify-blob` against the identity `https://github.com/<repository>/.github/workflows/release.yaml@<ref>` and the issuer `https://token.actions.githubusercontent.com`, and uploads it as `release-signature` |
| `publish-dry-run` | dispatch | Downloads the same `release-inputs` used for signing, checks the record again, puts the signature beside `SHA256SUMS` and runs `cli.mjs publish --destination dir` with the notes into the runner's temporary directory, then uploads the would-be release as `release-dry-run-<version>` |
| `publish` | tag push | Downloads `release-inputs` and `release-signature` from the same run, checks the record against the tag's digest again, puts the signature beside `SHA256SUMS` and runs `cli.mjs publish --destination github` with the notes. The [publisher](#publish-a-release) marks a candidate as a prerelease; GitHub marks only a final release as the latest |
| `postcheck` | tag push | On `ubuntu-24.04`, `ubuntu-24.04-arm` and `macos-15`, installs cosign, downloads the published `install.sh` without a token and runs `sh install.sh --version <version>`. Checks the daemon and both installed CLI names against the release version, runs `cvl --help`, compares the installed CLI with the archive, then removes the CLI and uninstalls the service with `--purge-all-state-without-confirmation`. |

Only `publish` may write, and only `contents: write`. `sign` may mint the OIDC
token (`id-token: write`) that the keyless signature needs; every other job
holds read permissions, and `postcheck` none. The publish job reads the
candidate from its own run, so it needs no access to the candidate run. Every
action is pinned to a full commit SHA. A test in
[`workflow-startup.test.mjs`](../tools/ci/workflow-startup.test.mjs) keeps
these permissions, and one in
[`candidate.test.mjs`](../tools/release/candidate.test.mjs) the shape of the
workflow.

### Runbook: publish a candidate

An administrator publishes a candidate in four steps.

1. Dispatch the [candidate workflow](#build-a-candidate) on `main` with the
   version the workspace carries:

   ```sh
   gh workflow run release-candidate.yaml --ref main -f version=0.10.0-rc.1
   ```

2. Read the summary of its `record` job. It names the candidate run, the
   `SHA256SUMS` digest and the trials, and prints the tag command. Use the run
   ID and digest to dispatch the pre-tag dry run above when rehearsing a release.
3. From an administrator's account, create the annotated tag with the printed
   trailers and push it. `--trailer` needs Git 2.46 or later; the command the
   summary prints works with any Git:

   ```sh
   git tag -a v0.10.0-rc.1 <commit> --cleanup=verbatim -m 'Canaveral 0.10.0-rc.1' \
     --trailer 'Candidate-Run: <run id>' --trailer 'Candidate-Digest: sha256:<sums_sha256>'
   git push origin v0.10.0-rc.1
   ```

4. The push starts the Release workflow. Check that `publish` and every
   `postcheck` job passed and that the release lists the files of
   [What a release contains](#what-a-release-contains).

When a job refuses:

| Refusal | Meaning | Recovery |
| --- | --- | --- |
| `resolve`: not an annotated tag, or a trailer missing | The tag is lightweight or its message lost the trailers | Delete the tag (an administrator) before anything was published, and push an annotated tag with the printed trailers |
| `plan` or `verify` refuses a final version | Signing is disabled, the macOS binaries lack Developer ID signatures, or mandatory proof is missing | Complete [macOS signing and the installer trials](#macos-signing-and-final-releases), then build and rehearse a new candidate |
| `resolve` refuses the version, commit, run or artifacts | The tag names another version or commit than the candidate, or the candidate run is unusable | Build and rehearse a new candidate. Use the next `-rc.N` for an RC or a new patch version for a final release if the old tag already exists |
| `verify`: evidence, record, digest or attestation | The bytes are not the attested, trialled candidate | Do not publish. Dispatch a new candidate |
| `verify`: gate | The notes do not describe a state format change since the previous release | Add the printed `State format:` line to the pull request's compatibility section, which needs a new commit and a new candidate |
| `publish`: tag points at another commit, a draft targets another commit, a differing asset | A release or draft for the tag already holds other bytes | Delete the draft release by hand if nothing was published, then rerun the workflow |
| `publish` or `postcheck`: network or runner failure | The run stopped part way | Rerun the failed jobs; the publisher converges on the draft it left |

A published release and its tag are immutable: never delete or move them.
Fix a published release with a new candidate under the next `-rc.N` or patch
version. The final `0.10.0` needs Developer ID signing first
([decision log](architecture.md#decision-log)).

## Publish a release

[`publish.mjs`](../tools/release/publish.mjs) uploads a verified release
directory as it is; it never rebuilds. `cli.mjs publish` runs it:

```sh
# A local directory, for a dry run
node tools/release/cli.mjs publish --assets target/assets --destination dir --root target/published
# GitHub, with a token that may write releases in GITHUB_TOKEN
node tools/release/cli.mjs publish --assets target/assets --destination github \
  --repository seventwo-studio/canaveral --notes notes.md
```

The publisher verifies the directory and refuses to start without
`SHA256SUMS.sigstore.json` beside `SHA256SUMS`. It finds the release for tag
`v<version>` and then:

- refuses to go on when tag `v<version>` exists and points at a commit other
  than the one `release.json` names, checking again just before publishing;
- creates a draft when there is none, marked as a prerelease for a candidate
  and targeting the commit in `release.json`, so a tag GitHub creates on
  publishing names that commit and not the default branch head. A draft
  that targets another commit is refused;
- uploads each missing file, then `SHA256SUMS`, then its signature. A file
  already in the draft with the same bytes is kept, and one with other bytes
  is refused;
- publishes the draft only when its files are exactly those `SHA256SUMS`
  lists, plus `SHA256SUMS` itself and its signature.

A run that stopped part way converges when it is repeated: it finds the draft,
deletes an upload GitHub left unfinished, and uploads what is missing. A
published release is never changed; a repeated run only checks that it
matches. GitHub reports a SHA-256 for each asset; for an asset without one the
publisher downloads it and hashes it. Test data is published to a directory
only. An administrator's release tag is enough to publish: the
[release workflow](#promote-and-publish-a-candidate) runs the publisher on it.

## The install script

[`install.sh`](../tools/release/install.sh) is published with every
release and covered by `SHA256SUMS`. It is POSIX `sh` and passes
ShellCheck. It embeds no version. Each tag carries the script from its own
source revision. The published 0.10.0-rc.1 script below installs only the
daemon. Its CLI remains in the archive.

```sh
version=0.10.0-rc.1
curl -fsSLo install.sh "https://github.com/seventwo-studio/canaveral/releases/download/v$version/install.sh" &&
  sh install.sh --version "$version"
```

It maps `uname` to `linux-x86_64`, `linux-arm64` or `macos-arm64` and
refuses any other system. Without `--version` it resolves the latest
release. It downloads `SHA256SUMS` and `SHA256SUMS.sigstore.json` and runs
the [cosign command below](#verify-a-download) against the identity of the
release workflow at tag `v<version>`, before it downloads the archive. It
refuses the archive unless its SHA-256 matches the one line that lists it, and
runs
`canaverald install` from the archive with `sudo` unless it runs as root.

The script in the current source tree adds CLI installation after a successful
daemon install. It copies the archive's `canaveral` CLI unchanged to
`PREFIX/lib/canaveral-cli/canaveral` and links `PREFIX/bin/canaveral`
and the short form `PREFIX/bin/cvl` to it, so `cvl --help` runs the same
program. `PREFIX` is `/usr/local` unless `--prefix` or
`CANAVERAL_PREFIX` names another absolute directory. An upgrade replaces the
binary and keeps the links; a rerun of the same release changes nothing.

The script never replaces a path it did not install. Permissions alone do not
make a path its own: the directory carries a marker,
`PREFIX/lib/canaveral-cli/.canaveral-install-sh`, whose first line is
`canaveral-install-sh 1` and whose other lines give the SHA-256 of the binary
it installed, and of the next one while an upgrade is under way. The directory
is the script's only when it is a real directory owned by the installing
account, writable by no one else, without an access control list, and holds
nothing but the marker, a binary the marker names and their staged copies,
each a private regular file. A link is the script's only when it points at
exactly that binary and the directory is not someone else's. Anything that
cannot be listed, read or checked counts as someone else's. If
`PREFIX/bin/canaveral`, `PREFIX/bin/cvl` or the directory holds anything
else, or `PREFIX/bin` or `PREFIX/lib` is a symbolic link, the script stops
before downloading or changing anything and names the path.

The script creates each missing directory with mode 0755 whatever the umask of
`sudo`, and checks the CLI directory again after creating it, before it sets a
mode or copies into it. On macOS it removes an access control list the new
directory inherits; elsewhere it uses `setfacl -b` when it is installed. It
stages the binary in that private directory, writes the marker naming it
before the copy and renames the copy into place, so a run stopped at any step
leaves a directory that a rerun finishes and `--uninstall-cli` removes. An
empty directory, or one holding only the staged marker, is what a stopped first
run leaves, and counts as the script's. `sh install.sh --uninstall-cli` removes
the links, the binary, the marker last and the directory, leaves anything else
in place with a warning and needs no download. It leaves the service, which
`canaverald uninstall` removes. The checks guard against what was already
there; they do not stop another account that can write to `PREFIX/bin` or
`PREFIX/lib` from racing the script while it runs.
`CANAVERAL_RELEASES_URL` replaces the releases address, and
`CANAVERAL_SUDO` the command that gains root (empty for none).

cosign is a prerequisite. Without it the script stops and names
`--checksum-only`, which skips the signature and downloads no bundle. It then
prints a warning that the checksums prove the download is intact, not who made
it. The identity is always that of `seventwo-studio/canaveral`, also when
`CANAVERAL_RELEASES_URL` names a mirror.

## Write the release notes

```sh
node tools/release/cli.mjs notes --from <previous tag> --to <commit> --output notes.md
```

The notes list first-parent commits by their Conventional Commit subject under
compatibility changes, features, fixes and other changes. A commit is a
compatibility change when its type has a `!`, it has a `BREAKING CHANGE:`
footer, or the "Wire and export changes" section of its pull request says
anything other than "None." The text of the footer or section is included.

With `--version`, the command writes the full notes of that release, and
`--candidate` names its `candidate.json`:

```sh
node tools/release/cli.mjs notes --from <previous tag> --to <commit> \
  --version 0.10.0-rc.1 --candidate record/candidate.json --output notes.md
```

Two sections follow the commit sections:

- **Support** lists each target of
  [`support.json`](../tools/release/support.json). A target in
  `supported` is supported for a single-node install. A target in
  `trial_once`, Linux arm64, is "supported (one trial run)" when its installer
  cell in the evidence matrix holds a `trial record` from a physical or virtual machine.
  A hosted smoke pass alone leaves the status at "builds, not trialled".
  Clustering, joining machines, Canaveral OS, virtual machines, containers,
  the mesh and capabilities are "preview: fixture evidence only", with a
  link to the [evidence](evidence.md) at the release tag.
- **Verify this release** gives the exact `cosign verify-blob` command for
  tag `v<version>` and the [checksum commands](#verify-a-download).

`support.json` is the one list of supported targets: the candidate record
requires a passed trial of every `supported` target (`REQUIRED_TRIALS` in
[`candidate.mjs`](../tools/release/candidate.mjs)). To change what a
release supports, edit `support.json` in the change that prepares the
release, together with [SUPPORT.md](../.github/SUPPORT.md). It may name only the
targets in `assets.mjs`, each once, and must support at least one;
`readSupport` in [`notes.mjs`](../tools/release/notes.mjs) refuses
anything else.

When a pull request changes a state format, put one line per format in that
section:

```text
State format: schema 50 to 51. The upgrade migrates existing state. Older releases cannot open it.
```

The gate compares the new `release.json` with that of the previous release. It
fails when a format changed and the compatibility changes do not say so, and
prints the line to add. Several pull requests may each describe one step.

```sh
node tools/release/cli.mjs gate --previous previous/release.json --next target/assets/release.json --notes notes.md --previous-tag "$previous"
```

Set `previous` to the tag that supplied the downloaded manifest. The
[published v0.9.0 manifest](https://github.com/seventwo-studio/canaveral/releases/download/v0.9.0/release.json)
describes images and deployment. It has no core state formats. Only for
`v0.9.0` to `0.10.0-rc.1`, the gate checks that manifest against its pinned
SHA-256 and validates the new release record. An altered image manifest fails.
Every other pair goes through the normal state format comparison. If the
`v0.10.0-rc.1` tag exists but its publication failed, finish that publication
before advancing to another version. An unpublished tag cannot establish
the first core compatibility baseline.

When the previous release is `0.10.0-rc.1` or later, the gate also requires
every `State format:` line of a changed format to contain the sentence "The
upgrade migrates existing state." Without it the gate refuses the release and
names the [forward migration promise](#state-compatibility-from-0100).

## State compatibility from 0.10.0

From 0.10.0 every release migrates the state an earlier release wrote
(decision of 15 December 2026, in the
[decision log](architecture.md#decision-log)). The bytes later releases
must keep reading are pinned by the state goldens, which freeze at the
`v0.10.0-rc.1` tag.

[`goldens.json`](../tools/release/goldens.json) lists each golden by a
stable name, its path and a SHA-256: the first-release journal, transcript,
snapshot, records, Raft log and exchange corpus, the files the node-journal
golden tests read, and the golden constants kept inline in Rust. An inline
constant sits between `// golden:begin <name>` and `// golden:end <name>`
comments, and the manifest hashes the lines between them.

```sh
node tools/release/goldens.mjs check                              # every golden matches, and its bytes at frozen_at
node tools/release/goldens.mjs check --against-tag v0.10.0-rc.1   # and matches its bytes at this tag too
node tools/release/goldens.mjs update                             # rewrite the hashes, before the freeze only
node tools/release/goldens.mjs freeze v0.10.0-rc.1                # after a clean check
```

- `check --against-tag v0.10.0-rc.1` runs in `core/tools` on every change
  to a golden, its markers or the release tooling, with the tags fetched. It
  fails when a path or a marker is missing, naming the entry, and when a hash
  differs.
- The hashes in the manifest alone cannot hold the freeze, because a change
  can edit a golden and its hash together. So `check` also compares every
  golden with its bytes at the `frozen_at` tag, and at `--against-tag`,
  which still applies when a change resets `frozen_at`. A golden listed at
  the tag must stay in the manifest.
- A frozen golden is never edited. A format change adds a new golden and a
  migration test next to it; the frozen one keeps proving that the old bytes
  still open. `update` refuses once `frozen_at` is set.
- A golden that moves, such as a crate rename, keeps its name: update its
  `path` in the manifest, never its `sha256`. `--against-tag` reads the
  manifest at the tag, so a moved golden is still compared with its bytes
  there; a tag that does not exist yet is reported as not yet tagged.
- `candidate.mjs plan` refuses any version at or above `0.10.0-rc.1` unless
  the goldens are frozen and `check` passes, including the comparison with
  the `frozen_at` tag. Only the frozen version itself is planned before that
  tag exists; a later version without the tag in the checkout is refused. The change that prepares
  `0.10.0-rc.1` runs `freeze`, so that candidate is built frozen already.

## What later changes add

| Change | Adds |
| --- | --- |
| SBOM attestation | `actions/attest-sbom` in the candidate `attest` job, once per archive with its `.cdx.json` |

## Verify a download

Use the tag of the release you downloaded. For the first release candidate,
follow these steps in the directory containing the files.

1. Check the signature in `SHA256SUMS.sigstore.json` over `SHA256SUMS`
   against the identity of the release workflow at the release tag. The
   install script runs the same command.

   ```sh
   cosign verify-blob --bundle SHA256SUMS.sigstore.json \
     --certificate-identity https://github.com/seventwo-studio/canaveral/.github/workflows/release.yaml@refs/tags/v0.10.0-rc.1 \
     --certificate-oidc-issuer https://token.actions.githubusercontent.com \
     SHA256SUMS
   ```

2. Check the downloaded files against the signed checksums.

   ```sh
   sha256sum --check --ignore-missing SHA256SUMS        # Linux
   shasum -a 256 --check --ignore-missing SHA256SUMS    # macOS
   ```

The checksums alone detect a damaged download. They do not show who made the
release. `cli.mjs verify` checks a complete set of files and also reads the
archives, but it does not check the signature either.

## Hosted rehearsal

The [candidate](https://github.com/seventwo-studio/canaveral/actions/runs/49635020083)
and [pre-tag dry run](https://github.com/seventwo-studio/canaveral/actions/runs/49637704521)
ran on 15 December 2026 at `5ea4e998` for `0.10.0-rc.1`. The candidate built and
packaged archives for Linux x86-64, Linux arm64 and macOS arm64. GitHub-hosted
smoke runs installed the archives, reported versions, signed in, restarted and
uninstalled. All three smoke records matched the digests in the candidate
record. These runs establish the Linux arm64 build for D91. Mandatory
installer trials are tracked separately in the [evidence matrix](evidence.md#mandatory-proof).

The dry run checked provenance for each candidate file, accepted the pinned
v0.9.0 image manifest and verified the keyless signature on `SHA256SUMS`
with Cosign. The downloaded directory contained the signature bundle and
all eight checksummed files. The three archives, three CycloneDX 1.6 SBOMs,
installer and release record passed verification. The checksum file matched
the candidate digest
`63e49e3b38c4021f008586d93902fb6c2ed3c07c3d666c623a93aaaa697a4d48`.

## Published RC1

The [tag workflow](https://github.com/seventwo-studio/canaveral/actions/runs/49805172999)
published RC1 from `620fd775` and passed all three postchecks. The public
installer subsequently passed the full VM trials on Debian 12
([x86-64](rc1-linux-installer.md) and [arm64](rc1-linux-arm64-installer.md))
and [macOS 27.2.1 on Apple silicon](rc1-macos-installer.md). The Linux
arm64 trial followed publication, so it informs future release notes.

## Not verified

- The upgrade trial needs an earlier core release.
- The full installer trial on the exact macOS 15.0 floor remains unverified.
- No macOS binary has been signed with a Developer ID or notarised. The
  `sign-macos` job has never run, and `sign-macos.sh` has run only with stubs
  for `security`, `codesign`, `ditto` and `xcrun`. The Developer ID branch of
  `describe` has run only with a fake `codesign` and synthetic Mach-O
  signatures; the ad-hoc branch has also read binaries the linker signed.
