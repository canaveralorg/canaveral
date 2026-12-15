# Repository tools

Use Node 24.11 or later and the pinned Rust toolchain. The root npm package is
private. It has no dependencies and publishes nothing.

| Command | What it does |
| --- | --- |
| `npm run setup` | Installs the locked `script/core` dependencies, then the hooks |
| `npm run hooks` | Points Git at `.githooks` and nothing else; the logic is in `githooks.mjs` |
| `npm run test:tools` | Runs the tests beside the scripts in this directory and in `release/` |
| `node --test script/core/*.test.mjs` | Runs the validation tooling tests; needs `npm --prefix script/core ci` or `npm run setup` first |
| `node --test script/lab/lab.test.mjs` | Runs the rehearsal lab tests |
| `node --test tools/linux-guest-builder/*.test.mjs` | Runs the Linux guest builder tests |
| `node script/release/cli.mjs` | Packages, verifies and writes notes for a release, see [releasing](../docs/core/releasing.md) |
| `npm run check:no-python` | Scans tracked and new files for Python sources, interpreter calls and embedded source |
| `npm run check:boundaries` | Checks that the daemon and the CLI stay separate programs: their workspace dependencies, HTTP clients, daemon subcommands and static assets. Needs cargo. |
| `node script/verify_linux_boot_inputs.mjs` | Read-only check of Linux boot bundle inputs, see [Linux boot bundle](../docs/linux-boot-bundle.md) |

| Path | Contains |
| --- | --- |
| `core/` | The coverage map and the validation tooling, see [core testing](../docs/core/testing.md) |
| `lab/` | The [Linux rehearsal lab](../docs/core/lab.md) and Apple rehearsals |
| `release/` | Release packaging, verification and notes, see [releasing](../docs/core/releasing.md) |
| `provision_mesh_linux.sh`, `test_mesh_linux.sh`, `test_mesh_macos.sh`, `test_daemon_mesh_linux.sh`, `lib/` | Mesh provisioning and its privileged wire fixtures |

script/release/ assembles, verifies and writes notes for a release from local
files; nothing publishes one yet. See [releasing](../docs/core/releasing.md).
