# Canaveral CLI

`canaveral` manages an installation through the
[API](../../core/api/openapi.yaml). The current
[install script](../daemon/install/README.md#the-install-script) links it as
`canaveral` and `cvl`. The 0.10.0-rc.1 script installs only the daemon, so run
`canaveral` from that release's archive.

The CLI and its MCP server support Linux and macOS. Windows is not supported.

```sh
cargo build -p canaveral-cli --locked
```

## First setup

[Start the daemon](../daemon/README.md#run-locally). Replace `CREDENTIAL_FILE`
with the path it printed, and `ACCOUNT_ID` with the ID that `setup` prints:

```sh
canaveral setup --credential-file "CREDENTIAL_FILE" --display-name "Operator"
canaveral login "ACCOUNT_ID"
canaveral status
```

Operator setup writes a recovery key file named
`canaveral-recovery-key-<installation>-<revision>.txt` in the current
directory. **Move it offline and keep it secret.** Choose the path with
`--recovery-key-file`.

Passwords are prompted without echo. For automation use `--password-file` with
a user-only file. Commands that create setup credentials or project keys show
them once. Keep them private. `setup --accept` joins another organisation with
the account you are signed in to.

## Connection

| Option | Variable | Meaning |
| --- | --- | --- |
| `--api` | `CANAVERAL_CORE_API` | Origin without `/api/v1` |
| `--ca-cert` | `CANAVERAL_CORE_CA_CERT` | PEM CA to trust for HTTPS |
| `--profile` | `CANAVERAL_CORE_PROFILE` | Named sign-in (`default`) |
| `--session-file` | `CANAVERAL_CORE_SESSION_FILE` | A single session file |

The address is HTTPS, or HTTP on loopback only. Without `--api` the CLI uses
the origin and CA of the profile you name with `--profile`, or else
`http://127.0.0.1:8080`. The default profile supplies only its sign-in. `--profile` and
`--session-file` cannot be combined. Sign-ins are stored in user-only files
and shared with the [Console](../console/README.md). A session works only with
the origin that issued it. To reach a loopback daemon on another machine, use
an SSH port forward.

## Commands

| Command | For |
| --- | --- |
| `setup`, `login`, `logout`, `whoami`, `account` | Your account |
| `status`, `installation`, `openapi` | The installation |
| `recovery-key` | Offline recovery key |
| `org`, `member`, `project`, `key` | Organisations, projects and keys |
| `node`, `node-defaults`, `join-token` | Nodes (preview) |
| `environment`, `queue`, `placement` | Ephemeral environments |
| `permanent`, `service`, `ingress` | VMs, services and routes (preview) |
| `database`, `volume` | Storage (preview) |
| `mcp` | [MCP server](src/mcp/README.md) |

Run `canaveral <command> --help` for arguments. `--output json` gives machine
output. Changes to an existing resource take its `--version` or
`--generation` from the latest `show`. Page lists with `--limit` and
`--cursor`.

Some things are previews. Installed hosts do not provision database engines
yet, so a database is saved intent only. Virtual machines run only on hosts
configured for them. A project cannot be deleted
while it holds a database, and databases cannot be deleted yet.

## Exit codes and retries

| Code | Meaning |
| --- | --- |
| 0 | Success |
| 2 | Invalid input, configuration or local file error |
| 3 | Authentication or access denied |
| 4 | Not found, or cursor expired |
| 5 | Conflict or failed version check |
| 6 | Rate limited |
| 7 | Network or server failure |
| 8 | Outcome unknown: the change may have been applied |

On exit 8, repeat the same command with `--operation-id <id>` from the message
within 24 hours. It is applied at most once. Setup, login and logout cannot be
repeated this way. Read the current state instead, for example with `whoami`.
