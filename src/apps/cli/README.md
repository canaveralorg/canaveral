# Canaveral CLI

`canaveral` manages a running installation through the [public API](../../core/api/openapi.yaml).
The [source installer](../../../docs/releasing.md#the-install-script)
links `canaveral` and its short form `cvl` to the same binary. Try
`cvl --help` or `cvl status`. Both names report `canaveral` with
`--version`. The binary, its package and the `CANAVERAL_*` environment
variables keep the long name. The published 0.10.0-rc.1 script installs
only the daemon. Run `canaveral` from that release's extracted archive.
Every command and the MCP server reach it through the [SDK](../../sdk/rust/guide.md).
The CLI links no workspace crate but the SDK: its build has no store, driver
or apply dependency. Its tests alone also link `canaveral-domain`, to check
the CLI's copy of the output escape against the host's, and
`npm run check:boundaries` refuses any other link.

The CLI and MCP tools support Linux and macOS. Windows is not supported in the
first release (decision of 15 December 2026): the stored sign-in needs Unix
permissions, and the [SDK guide](../../sdk/rust/guide.md#windows) lists what
Windows would need.

## Project databases

Use a project owner or member session. A viewer can run `list` and `show`.
The database ID and service ID below are UUIDs. Use a disposable project
because it cannot be deleted while a database exists. Database deletion
is not available yet.

```bash
db() { canaveral database --organisation "$org" --project "$project" "$@"; }
db create "$id" --name library --engine postgresql
db list
db show "$id"
db connect "$id" --version 1 --service "$service"
db disconnect "$id" --version 2
```

Choose `sqlite` for an embedded database. Use the version from the latest
response when changing a connection. These calls save the desired binding.
The [private Linux pilot](../../../tools/lab/watchlist/README.md) shows how a
host acts on it. Installed hosts do not provision database engines yet.

## Ephemeral environments

`environment` requests and follows environments in one project as the
signed-in person, the same calls the MCP server makes with a project key.
`request` reads a JSON file in the `EphemeralSubmit` shape of the
[contract](../../core/api/openapi.yaml). `renew`, `release` and `cancel`
name the request's current `generation` from the latest `show`.

```bash
environment() { canaveral environment --organisation "$org" --project "$project" "$@"; }
environment request "$id" --spec request.json
environment show "$id"
environment explain "$id"        # where it would run, or why it waits
environment renew "$id" --generation 2 --ttl-seconds 3600
environment release "$id" --generation 3
environment policy               # and set-policy --spec policy.json
canaveral queue          # waiting requests in the installation, as an operator
canaveral org policy "$org"   # org set-policy, ceiling and set-ceiling
```

`placement` asks where a workload of a given size would go, for example
`canaveral placement --architecture aarch64 --role vm --bucket permanent
--cpu-millicores 1000 --memory-bytes 2147483648`. `installation rename`
and `account rename` take the version from `installation show` and
`whoami`. `member --project UUID candidates` lists the organisation members
who could join the project, and `member audit-show SETUP_ID` reads one
setup credential record.

These commands do not open a terminal, files or a tunnel into an
environment yet: the CLI has no capability or `network.tunnel` command.

## Run locally

Build the client with `cargo build -p canaveral-cli --locked`. For a local
installation, [start the daemon](../daemon/README.md#run-locally) first.

```sh
canaveral setup --credential-file /path/printed/by/serve --display-name "Local operator"
canaveral login <account-id-from-setup>
canaveral --output json status
```

Setup and login prompt for passwords without echo. For automation, pass
`--password-file` pointing to a user-only file. Keep the newly issued setup
credentials and project keys printed by provisioning commands private. Those
commands return the credential once. `login` saves the bearer token in a
user-only file and prints the session metadata. Use `--session-file` for
separate sign-ins, such as an operator and a tenant owner. To join under an
existing account, sign in and use `setup --accept` with the invitation token.
Use `org create --self-owner` to take the initial ownership grant directly.
As an operator, use `org replace-setup <organisation-id>` while `ownerSetup`
is `pending`. The command invalidates the previous credential and prints
the new one once in `setupCredential`. As an organisation owner, pass the
pending member ID as the second argument to replace that member's setup.

`canaveral openapi` prints the API contract that the daemon serves to a
signed-in caller: the same document as `canaverald --openapi` of that build.
A session file belongs to the exact API origin that issued it. Without
`--session-file`, the CLI shares its sign-in with the other first-party programs.

A profile keeps a sign-in per installation. `--profile NAME`, or
`CANAVERAL_CORE_PROFILE`, picks one: `login` creates or updates it with the
origin of `--api`, the account and a copy of `--ca-cert`, and later commands
use that origin and certificate unless `--api` or `--ca-cert` says otherwise.
Without `--profile` the CLI uses the profile `default`, with `--api` and
`--ca-cert` as before. The first run moves an existing sign-in into it.
`logout` forgets the session only if it is still the one it signed out, so a
newer sign-in by another program stays. See [profiles](../../sdk/rust/guide.md#profiles-and-the-shared-sign-in).

`org` manages organisations and pending first-owner setup. `member
--organisation UUID` manages organisation members and lists setup audit
records. Add `--project UUID` for project membership operations. `project`
and `key` manage resources in their respective parent scopes. A project
key starts with an empty allowlist unless `key create --project-read` is used.
`show` returns the version for edits and deletions. Pass it to
`update --version` or `delete --version`. Use `--limit` and `--cursor` on
list commands to page through results.

| Exit code | Meaning |
| --- | --- |
| 0 | Success |
| 2 | Invalid input, configuration or local file error |
| 3 | Authentication or access denied |
| 4 | Resource absent or cursor expired |
| 5 | Conflict or failed version precondition |
| 6 | Rate limited |
| 7 | Network or server failure |
| 8 | Outcome unknown: a change may have been applied |

A change that Canaveral answers with a server error or a timeout may have
been applied. The CLI then exits with 8 and reports `outcome_unknown` with
the operation ID. Repeat the same command with `--operation-id <id>` within
24 hours: Canaveral applies it at most once and returns its outcome. Setup,
login and logout cannot be repeated that way, so read the current state
instead, for example with `whoami`. A refusal in a `watch` stream, such as
`cursor_expired`, exits with the code of that refusal.

## API connection

For HTTPS, supply a PEM trust anchor with `--ca-cert` or
`CANAVERAL_CORE_CA_CERT`. The CLI's `--api` or `CANAVERAL_CORE_API` takes the
origin without the `/api/v1` path. To reach a loopback listener remotely, use
an SSH port forward.
