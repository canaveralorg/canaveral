# Repository tools

Use Node 24.11 or later and the pinned Rust toolchain. The root npm package is
private. It has no dependencies and publishes nothing.

| Command | What it does |
| --- | --- |
| `npm run hooks` | Points Git at `.githooks`; the logic is in `githooks.mjs` |
| `node script/tasks.mjs install` | Installs the locked `script/core` dependencies, then the hooks |
| `npm run test:tools` | Runs the tests beside the scripts in this directory |
| `npm run check:no-python` | Scans tracked and new files for Python sources, interpreter calls and embedded source |
| `npm run check:boundaries` | Checks that the daemon and the CLI stay separate programs: their workspace dependencies, HTTP clients, daemon subcommands and static assets. Needs cargo. |
| `node script/verify_linux_boot_inputs.mjs` | Read-only check of Linux boot bundle inputs, see [Linux boot bundle](../docs/linux-boot-bundle.md) |

| Path | Contains |
| --- | --- |
| `core/` | The coverage map and the validation tooling, see [core testing](../docs/core/testing.md) |
| `lab/` | The [Linux rehearsal lab](../docs/core/lab.md) and Apple rehearsals |
| `provision_mesh_linux.sh`, `test_mesh_linux.sh`, `test_mesh_macos.sh`, `test_daemon_mesh_linux.sh`, `lib/` | Mesh provisioning and its privileged wire fixtures |
| `build_guest_bundle.mjs` | Guest bundle assembly for the desktop image |

No release can be cut from `main` while
[validation is suspended](../docs/core/testing.md#validation-is-suspended). The 0.9
release procedure is in the
[0.9 tool guide](https://github.com/seventwo-studio/canaveral/blob/v0.9.0/script/README.md#release-procedure).
