# Canaveral

Canaveral links the machines you own into one system that runs permanent and
ephemeral compute. You install it on one machine or on many. It forms them into a
cluster, places work where there is room and lets the operator say what each
machine provides.

The [architecture](docs/architecture.md) defines that design and the decisions
behind it.

## Status

The core is being rewritten in Rust. It is under construction and **not
released**: nothing can be installed from `main` as a supported product, and a
passing test here does not show that a guest boots or a machine fails over on real
hardware. The contract documents say what is implemented and what is not accepted
yet. [Support](SUPPORT.md) says what 0.10.0 will support once it is published.

Release 0.9, the earlier TypeScript controller, is no longer on `main`. Its code
and documents are at tag
[`v0.9.0`](https://github.com/seventwo-studio/canaveral/tree/v0.9.0). There is no
compatibility between 0.x and the new core.

The web client and the TypeScript SDK were removed on 2026-12-15.
[Canaveral Console](docs/console.md) replaces the web client and the
[Rust SDK](docs/sdk.md) replaces the TypeScript SDK (D72, D73).

## Where to read

| Read | For |
| --- | --- |
| [Architecture](docs/architecture.md) | Concepts, system shape, decisions and build order |
| [Technical guide](docs/project-guidance.md) | An index of the core's contract documents in `docs/` |
| [Contributing](CONTRIBUTING.md) | Checks, commits and pull requests |
| [Security](SECURITY.md) | Supported versions and how to report a vulnerability |

| Path | Contains |
| --- | --- |
| `crates/` | The daemon `canaverald`, the drivers and the guest agent |
| `apps/cli/` | The [`canaveral` command line client](apps/cli/README.md), with the MCP server |
| `apps/console/` | [Canaveral Console](docs/console.md), the native desktop application, in its own workspace |
| `sdk/` | The [SDK](docs/sdk.md), the one client of the API |
| `crates/canaveral-vm/apple-helper/` | The Swift package for Apple's Virtualization framework |
| `api/` | The API description |
| `models/` | The lease protocol model |
| `tools/` | Image builders and Canaveral OS |
| `docs/` | The [architecture](docs/architecture.md) and the [technical guide](docs/project-guidance.md) |
| `script/` | [Repository checks, fixtures and the lab](script/README.md) |

## Install

Once a release is published, this installs the daemon on Linux x86-64, Linux
arm64 or macOS on Apple silicon. It needs
[cosign](https://docs.sigstore.dev/cosign/system_config/installation/): the
script checks the keyless Sigstore signature over the release's `SHA256SUMS`,
checks the archive against `SHA256SUMS` and runs `canaverald install` with
`sudo`:

```sh
curl -fsSL https://github.com/seventwo-studio/canaveral/releases/latest/download/install.sh | sh
```

Add `-s -- --version X.Y.Z` after `sh` for a particular release.
`--checksum-only` installs without cosign; the checksums then prove the
download is intact, not who made it. No release of
the new core is published yet; [releasing](docs/releasing.md#the-install-script)
describes the script, the release candidate workflow and the publisher.

## Build and check

You need the Rust toolchain pinned in `rust-toolchain.toml`. The repository
scripts need Node.js 24.11 or later.

```sh
npm run setup                     # checker dependencies and Git hooks, once per clone
cargo build --locked -p canaverald -p canaveral-cli
cargo clippy -p <crate> --all-targets --locked -- -D warnings
cargo test -p <crate> --locked
npm run test:tools                # script/*.mjs and script/release/
```

`npm run hooks` installs only the Git hooks. The Console is its own workspace;
see [docs/console.md](docs/console.md#build-run-and-test).

A pull request gets fast checks only, and the merge queue runs
[full validation](docs/testing.md#the-pipeline), so run the checks for what you
changed. Native experiments, signing and deployment need
explicit operator authorization.

## License

[MIT](LICENSE). See the [third-party notices](THIRD_PARTY_NOTICES.md).
