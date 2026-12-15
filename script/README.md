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
| `npm run check:boundaries` | Checks that the daemon and the CLI stay separate programs: their workspace dependencies, HTTP clients, daemon subcommands and static assets, plus the component registry and raw record access below. Needs cargo. |
| `node script/verify_linux_boot_inputs.mjs` | Read-only check of Linux boot bundle inputs, see [Linux boot bundle](../docs/linux-boot-bundle.md) |

| Path | Contains |
| --- | --- |
| `core/` | The coverage map and the validation tooling, see [core testing](../docs/core/testing.md) |
| `lab/` | The [Linux rehearsal lab](../docs/core/lab.md) and Apple rehearsals |
| `release/` | Release packaging, verification and notes, see [releasing](../docs/core/releasing.md) |
| `provision_mesh_linux.sh`, `test_mesh_linux.sh`, `test_mesh_macos.sh`, `test_daemon_mesh_linux.sh`, `lib/` | Mesh provisioning and its privileged wire fixtures |

script/release/ assembles, verifies and writes notes for a release from local
files; nothing publishes one yet. See [releasing](../docs/core/releasing.md).

## The component registry

`boundaries.json` registers every manifest directory, the Console included,
as a component of one kind, and lists for each kind the kinds it may depend on.
A `contract` is a generated wire-types crate that depends on no workspace
crate except another contract. `npm run check:boundaries` rejects a manifest
without a component, a component without a manifest, an edge its kind does not
allow and a cycle between components.

The same check rejects a file outside `crates/canaveral-domain` and the
`persistence` component that names `Record`, `RecordKey`, `Reader`,
`Transaction`, `read_view`, `scan_changes` or `apply` from `canaveral_domain`
other than through `canaveral_domain::persistence`. `recordAccessExceptions`
lists the files that still do, each with the issue that removes it. The list
only shrinks: an exception whose file no longer offends fails the check, so the
change that fixes a file deletes its line in the same commit.

The file is sorted with one entry per line, and a test holds it to that form.
A change adds or removes only the lines for the components, exceptions or
modules it creates, removes or fixes, and edits no other line.
