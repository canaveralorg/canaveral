# Canaveral

Canaveral links the machines you own into one system that runs permanent and
ephemeral compute. You install it on one machine or on many. It forms them into a
cluster, places work where there is room and lets the operator say what each
machine provides.

The maintainers keep design and technical documentation in a private Linear
workspace, not in this repository. The last version published here is
[in its history](https://github.com/seventwo-studio/canaveral/tree/c38dc0e812fe1df83f0e2f04edaff94e77fd3d6e/docs).

## Status

The Rust core is available as a [prerelease for testing](https://github.com/seventwo-studio/canaveral/releases/tag/v0.10.0-rc.1).
There is no supported stable release of the new core yet.
See the [evidence](docs/evidence.md) for what has run on real hardware and
[support](.github/SUPPORT.md) for the planned scope of 0.10.0.

Release 0.9, the earlier TypeScript controller, is no longer on `main`. Its code
and documents are at tag
[`v0.9.0`](https://github.com/seventwo-studio/canaveral/tree/v0.9.0). There is no
compatibility between 0.x and the new core.

The web client and the TypeScript SDK were removed on 2026-12-15.
[Canaveral Console](src/apps/console/README.md) replaces the web client and the
[Rust SDK](src/sdk/rust/README.md) replaces the TypeScript SDK.

## Where to read

| Read | For |
| --- | --- |
| [Installing](src/apps/daemon/install/README.md) | Install, verify, upgrade and remove |
| [Daemon](src/apps/daemon/README.md) and [CLI](src/apps/cli/README.md) | First setup and everyday use |
| [API reference](docs/api-reference.md) | Every operation of the API |
| [Evidence](docs/evidence.md) | What has been proven, and on which platform |
| [Contributing](.github/CONTRIBUTING.md) | Checks, commits and pull requests |
| [Security](.github/SECURITY.md) | Supported versions and how to report a vulnerability |
| [Support](.github/SUPPORT.md) | How to get help |
| [Code of conduct](.github/CODE_OF_CONDUCT.md) | Community standards |

| Path | Contains |
| --- | --- |
| `src/apps/` | The [CLI](src/apps/cli/README.md), [Console](src/apps/console/README.md) and [daemon](src/apps/daemon/README.md) |
| `src/core/` | Access, cluster, compute, networking and storage, with the assembled [OpenAPI contract](src/core/api/openapi.yaml) |
| `src/sdk/rust/` | The [Rust SDK](src/sdk/rust/README.md) used by first-party clients |
| [canaveral-os](https://github.com/canaveralorg/canaveral-os) | Canaveral OS, its mkosi configuration and the boot lab |
| `docs/` | Generated references and the tables that checks read |
| `tools/` | Build, CI, lab and release tooling |

## Install

Use a disposable test machine running Linux x86-64, Linux arm64 or macOS on
Apple silicon. The prerelease uses ad-hoc macOS signatures. It has no
Developer ID signature or notarisation.

Install [cosign](https://docs.sigstore.dev/cosign/system_config/installation/)
first. Run these commands in an empty directory. The script verifies the
Sigstore signature on `SHA256SUMS`, checks the archive against it and runs
`canaverald install` with `sudo`.

```sh
version=0.10.0-rc.1
curl -fsSLo install.sh "https://github.com/seventwo-studio/canaveral/releases/download/v$version/install.sh" &&
  sh install.sh --version "$version"
```

Use the explicit tag for both steps. GitHub excludes prereleases from
`latest`. The [installer guide](src/apps/daemon/install/README.md#the-install-script)
describes verification.

Before upgrading an existing installation, read the
[installer's compatibility and rollback rules](src/apps/daemon/install/README.md).
The development branch has changed the state format since RC1. The
install script cannot opt in to that change. To accept it, back up your
state and run `sudo ./canaverald install --allow-state-format-change`
from the verified new archive. A rollback to the installer's saved copy
discards writes accepted after that copy was made.

Do not roll this change out one voter at a time. The new replication
protocol cannot communicate with voters on the previous version.

The published RC1 script installs only the daemon. The command-line client
ships in the archive as `canaveral`. The installer in this source tree also
links `canaveral` and its short form `cvl` in `/usr/local/bin`.

## Build and check

You need the Rust toolchain pinned in `rust-toolchain.toml`. The repository
scripts need Node.js 24.11 or later.

```sh
npm run setup                     # checker dependencies and Git hooks, once per clone
cargo build --locked -p canaverald -p canaveral-cli
cargo clippy -p <crate> --all-targets --locked -- -D warnings
cargo test -p <crate> --locked
npm run test:tools                # build, hook and release tool tests
```

`npm run hooks` installs only the Git hooks. The Console is its own workspace;
see [its README](src/apps/console/README.md).

A pull request gets fast checks only, and the merge queue runs
full validation, so run the checks for what you
changed. Native experiments, signing and deployment need
explicit operator authorization.

## License

[MIT](LICENSE). See the [third-party notices](THIRD_PARTY_NOTICES.md).
