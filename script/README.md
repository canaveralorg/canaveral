# Repository tools

Use Node 24.11 or later and the pinned Rust toolchain. The root npm package is
private. It has no dependencies and publishes nothing.

| Command | What it does |
| --- | --- |
| `npm run setup` | Installs the locked `script/core` dependencies, then the hooks |
| `npm run hooks` | Points Git at `.githooks` and nothing else; the logic is in `githooks.mjs` |
| `npm run test:tools` | Runs the tests beside the scripts in this directory and in `release/` |
| `npm run generate` | Runs `generate.mjs`: regenerates the API bundle, the Rust server bindings, the SDK's generated code and the API reference, in that order |
| `npm run check:generated` | `generate.mjs --check`: read-only; fails on a stale, hand-edited or unmarked generated output and runs the single-source guard (`--guard` runs the guard alone), see [core testing](../docs/core/testing.md) |
| `node --test script/core/*.test.mjs` | Runs the validation tooling tests; needs `npm --prefix script/core ci` or `npm run setup` first |
| `node --test script/lab/lab.test.mjs` | Runs the rehearsal lab tests |
| `node --test tools/linux-guest-builder/*.test.mjs` | Runs the Linux guest builder tests |
| `node script/release/cli.mjs` | Packages, verifies and writes notes for a release, see [releasing](../docs/core/releasing.md) |
| `npm run check:no-python` | Scans tracked and new files for Python sources, interpreter calls and embedded source |
| `npm run check:boundaries` | Checks that the daemon and the CLI stay separate programs: their workspace dependencies, HTTP clients, daemon subcommands and static assets, plus the component registry, the owner order, record and persistence access, the module map and the VM driver crate rule below. `-- --report` prints the module map and what each module still breaks; `-- --complete` adds the end state. Needs cargo. |
| `node script/check_boundaries.mjs --seed-compile` | Local only, not in CI: compiles a scratch copy of the domain crate with a module that builds a sealed Cluster key, and expects a privacy error |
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

An owner crate lifted out of the domain, such as
`crates/canaveral-domain-foundation`, is a `library` component that names its
owner, and its manifest also sets `component = "owner"` and `owner` under
`[package.metadata.canaveral]`. The domain re-exports it, so the CLI's tests
may reach it behind their link to `canaveral-domain`; the CLI may not declare
one itself.

## Startup names no policy

`crates/canaverald/src/transport.rs`, `config.rs`, `config/compose.rs`,
`main.rs` and `local_cli.rs` carry bytes and wire the pieces together. They
may not name `authorise`, `Principal`, `Visibility`, `require_operator`,
`Action::`, `ProjectRole` or `OrganisationRole` outside test code and
comments. The words are matched on word boundaries, so clap's
`ArgAction::Set` passes. Who may do what is decided in the API and in the
owners. The API is built from one `ApiPorts` value, and the composition root
names `CapabilityPorts::Refusing` where no connector exists yet.

## The owner order

Decision 8 orders the owners: Access > Environment > {Compute, Container} >
{Network, Storage} > Cluster > Identity > Foundation. `owners` is the
machine-readable copy of the consumer table under 'Permitted dependencies' in
the [ownership map](../docs/core/ownership.md): each owner lists the owners it
may use, as the table grants them and not their closure. Host and Lifecycle
follow the outer publisher table, and `composition`, the daemon's composition
and the transaction coordinator, may use every owner. The check rejects a
cycle, a Foundation that uses anything and any owner that uses composition, and
a test fails when `owners` and the table differ.

A `daemon`, `library` or `persistence` component names its owner after its
kind, as in `"crates/canaveral-vm": "library compute"`, or `mixed` for a
crate whose modules have several owners: the domain and the daemon, which the
module map below divides. Clients, the SDK, tools and the contract crate name
no owner; their kinds govern them. Every crate edge between owned components,
whether normal, build or development, behind a feature or for one platform,
stays within one owner or is one that `owners` permits. The metadata is read
with `--all-features` and without a platform filter for that reason. A change
that adds a crate registers its kind and owner in the same commit.

The owner crates, the packages whose manifest names `component = "owner"`
under `[package.metadata.canaveral]`, keep the order at crate level.
`ownerCrates` maps each of them, and no other package, to its owner and rank,
as in `"canaveral-domain-access": "access 6"`, Foundation 0 and Access
highest; Network and Storage share a rank, as Compute and Container do. A
dependency of an owner crate on a workspace member, of any kind and for any
platform, must be an owner crate of strictly lower rank or a package its
owner's `ownerAllowances` entry lists (Access uses `canaveral-capability` and
`canaveral-agent-protocol`). So an upward edge, an edge to a sibling of the
same rank, the cycle an upward development dependency closes, and an edge to
the coordinator, the store, the daemon, a client or an engine all fail, and so
do an owner crate missing from `ownerCrates` and an entry with no package.
`ownerAdapters` names the engines that implement an owner's ports, with that
owner and its rank: an adapter uses only its own owner's crate and owner
crates of lower rank, never the coordinator. `adapterExceptions` lists an
adapter that still links `canaveral-domain`, with the issue that removes the
edge; like the other exception lists it only shrinks.

The same check rejects a file outside `crates/canaveral-domain` and the
`persistence` component that names `Record`, `RecordKey`, `Reader`,
`Transaction`, `read_view`, `scan_changes` or `apply` from `canaveral_domain`
other than through `canaveral_domain::persistence`. No file does any more, so
`recordAccessExceptions` is gone. The crate root no longer re-exports the
record layout either: `use canaveral_domain::RecordKey;` fails to compile, and
a doctest in `persistence.rs` and `boundary_fixtures.rs` holds that.

Outside the domain and the `persistence` component, non-test sources do not
name `canaveral_domain::persistence` at all. Tests, a `#[cfg(test)]` item and
files named `tests.rs` or `*_tests.rs` may. `persistenceAccessExceptions`
lists the daemon files that still do, each with the issue that removes it.
Like the record exceptions before it, the list only shrinks: an exception whose
file no longer offends fails the check, so the change that fixes a file
deletes its line in the same commit. A path reached through a glob import of
`canaveral_domain` is not seen.

## The module map

`modules` maps every module below the domain library
(`canaveral-domain::…`), the daemon library (`canaverald::…`) and the daemon
binary (`canaverald-bin::…`, rooted at `crates/canaverald/src/main.rs`) to its
owner in the [ownership map](../docs/core/ownership.md). A module that has a
mapped child maps all of its children, as `canaveral-domain::apply`,
`canaverald::reconcile` and `canaverald-bin::remote_placement` do. Test modules
(`tests`, `*_tests`) are not mapped. An entry reads:

| Entry | Meaning |
| --- | --- |
| `identity` | Identity owns the module; the owner rules below are reported, not enforced |
| `identity converted` | As above, and the module keeps the owner rules: it reaches a mapped peer only through the peer's root, so a `crate::` path into a peer's submodule fails |
| `unsplit compute container CVRL-103` | The module still holds several owners' code; the issue splits it |
| `alias cluster CVRL-95` | A path kept for old callers, a module or a `use … as name;`; the issue removes it |

`npm run check:boundaries` rejects a module without an entry, an entry whose
module is gone and a `converted` module that reaches into a peer. It also
keeps Network out of Container and Cluster internals (decision 8): Network
files name no readiness, placement, remote-service or cluster-mutation module,
read Identity keys and Cluster helpers only in `apply/network/ports.rs`, and
only `apply/endpoint_projection.rs` combines Container readiness with Network.
`npm run check:boundaries -- --report` prints the map, needs no cargo, and
fails only on the module rules.

`composition` marks the coordinator: the domain's `apply` root and its
`apply::mutation` dispatch root (both still `unsplit`), the daemon's `config`
and the `api` envelope. Foundation keeps the primitives, such as `model`,
`store`, `wire` and `cursor`, and the persistence facade.

Outside test code, a `converted` module also keeps these owner rules, named
as an exception cites them:

| Rule | What it rejects |
| --- | --- |
| `glob` | `use crate::*`, a glob of the parent (`use super::*`) or of a peer, and any `pub use …::*`; a `#[cfg(test)]` item or a `*_tests.rs` file may glob its parent |
| `root-path` | A single-segment `crate::Name` for an item the crate root only re-exports; name the owner's module instead |
| `owner-order` | A path into another owner's module that `owners` does not permit, and any path into a `composition` module |
| `record` | A `Record`, `RecordKey`, `Reader`, `Transaction`, `read_view` or `scan_changes` path; the `key_owner` ratchet in `apply/scope.rs` stays the precise guard for writes |

The owner edges of converted modules, with the crate edges, form no cycle.
`recordAccess` marks the persistence port (`port`), and lists each converted
module that still names the record layout with its issue. `moduleExceptions`
lists, for each converted module, the issue that clears it and the rules it
still breaks. Both lists only shrink: an entry whose module no longer breaks
the rule fails, so the change that fixes a module deletes its entry.
`fixtures` names, per module, the negative-compile fixtures that its crate's
`src/boundary_fixtures.rs` holds as `# <name>` headings; a missing heading
fails.

`--report` lists, after the map, every crossing a module not yet converted
would break, and the crossings an exception excuses: the extraction owners'
to-do list. `node script/check_boundaries.mjs --complete` also fails on every
module that is not converted and on every `moduleExceptions`,
`persistenceAccessExceptions` and issue-bearing `recordAccess` entry. It
fails today; CVRL-108 switches it on.

`check_boundaries.test.mjs` also runs the real check on the real repository
and its Cargo metadata, with one violation seeded at a time: a peer
implementation import, an edge against the owner order, a crate cycle, direct
record access, a daemon link to a client, an unregistered component or module,
and a glob import. It needs cargo, and fails rather than skips without it.
`--seed-compile` proves in a scratch copy of the domain crate that a module
outside Cluster cannot build a sealed protected-execution key; it compiles the
crate, so it runs locally and not in CI.

From now on, a change that adds, removes or renames a mapped module edits its
own `modules` line in the same pull request, and a change that moves a module behind
its peers' roots and passes the owner rules marks it `converted`, in the same
commit.

## Compute

Compute owns the VM driver crate (CVRL-97). Outside `crates/canaveral-vm`,
non-test sources name `canaveral_vm` only in `canaverald::compute` and
`crates/canaveral-supervisor`. `vmDriverExceptions` lists the daemon modules
that still do, each with the issues that remove it: the remote executor's
worker, `canaverald-bin::node_enrolment::executor::worker`, and its driver
adapter `…::worker::driver`, which CVRL-98 and CVRL-103 retire. An exception
covers its module's own file only, and the list only shrinks: an exception
whose file no longer names the crate fails the check.

In the domain, the owner order above already holds Compute in place (decision
8): Compute reaches only Cluster, Storage, Network, Identity and Foundation,
and only Environment, Access, Host and composition reach Compute. A seeded
Network import of `crate::apply::compute::VmView` fails that rule, so Compute
adds no domain rule of its own. The `compute-vm-view` fixture in
`boundary_fixtures.rs` shows that no other crate reaches its staging port.

## Record families

`recordFamilies` maps a `RecordKey` variant to the module that owns it; today
it lists Identity's fifteen families, owned by
`canaveral-domain::apply::identity`. Outside its tests, a non-test file in
`crates/canaveral-domain/src` names a family only when the module map gives
the file's module to the family's owner: Identity's families appear only in
`src/identity*` and `src/apply/identity*`. A `RecordKey::Session` path, a
`use` group such as `RecordKey::{Session, Setup}` and a `use RecordKey as K;`
alias all count. `persistence.rs`, the file that defines `enum RecordKey`,
`tests.rs`, `*_tests.rs` and `tests/` are exempt, and `canaveral-store` is
the persistence component, out of scope. Peers use Identity's `Grant`,
`authorize`, `project_membership` and queries instead.

`recordFamilyExceptions` lists, one line per file and family
(`"<path> <Family>": "<issue>"`), the files that still name a family, each
with the issue that removes it. Today only `apply/scope.rs`, which classifies
every key for the ownership ratchet, does. Like `persistenceAccessExceptions`,
the list only shrinks: an exception whose file no longer names its family
fails the check. A later owner adds its own families to `recordFamilies`.

The file is sorted with one entry per line, and a test holds it to that form.
A change adds or removes only the lines for the components, exceptions or
modules it creates, removes or fixes, and edits no other line.
