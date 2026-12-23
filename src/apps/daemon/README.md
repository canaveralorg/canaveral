# Canaveral daemon

`canaverald` serves the [Canaveral API](../../core/api/openapi.yaml) and
reports the local node's inventory. It keeps its state in SQLite. It runs on
Linux and macOS.

A single node is the supported setup. Clustering, joined machines, the mesh,
virtual machines, containers and failover are previews with fixture evidence
only. See the [evidence](../../../docs/evidence.md).

To run it as a system service, see the [installer](install/README.md).

## Run locally

```sh
cargo build -p canaverald --locked
canaverald serve
```

By default it listens on `http://127.0.0.1:8080`.

## First setup

On first start the daemon writes `operator-setup.token` (mode 0600) in the
state directory. A foreground daemon prints its path. Redeem it with the
[CLI](../cli/README.md#first-setup). It expires within 24 hours. The file is
removed once it is redeemed or expired. `canaverald setup-credential` prints a
pending credential. Treat it as a password.

A CLI newer than 0.10.0-rc.1 also creates the installation recovery key file
during setup. Move it offline and keep it secret.

## TLS and network

- A listener that is not on loopback requires TLS. Set both `tls_cert` and
  `tls_key` (PEM).
- Set `origin` to the exact address browsers use, with scheme and any
  non-default port.
- To reach a loopback listener from another machine, use an SSH port forward.

## Commands

| Command | Does |
| --- | --- |
| `serve` | Run the daemon. `--system` uses the system paths. |
| `install`, `uninstall` | Manage the [system service](install/README.md). |
| `status --local` | Read local state through filesystem permissions, without the network. |
| `setup-credential` | Print the pending operator setup credential. |
| `join` | Enrol this machine with a join string from stdin or `--offer-file`. |
| `control-request` | Create a control learner request for this enrolled node. |
| `mesh-worker` | Run the WireGuard mesh worker (Linux). |
| `mesh-rotate-local` | Replace this node's mesh key. Stop the daemon first. |
| `host-executor` | Run the container supervisor (Linux). |
| `host-executor-clear-namespace` | Remove a stale container namespace. Stop the executor first. |
| `vm-placement` | Export this host's VM supervisor placement pins. |

`--output json` works with every command. `--version` prints the version,
`--state-format-version` the state formats and `--openapi` the API contract.
The last two read no state or configuration.

## Configuration

Settings come from one JSON file, environment variables and flags. A flag
wins over the environment, which wins over the file. Choose the file with
`serve --config PATH` or `CANAVERAL_CORE_CONFIG`. Unknown fields are refused.

Each field below has the flag `--field-with-dashes` and the variable
`CANAVERAL_CORE_FIELD`. For example `tls_cert` is `--tls-cert` and
`CANAVERAL_CORE_TLS_CERT`.

| Field | Meaning (default) |
| --- | --- |
| `bind` | API listen address (`127.0.0.1:8080`) |
| `origin` | Exact address browsers use |
| `tls_cert`, `tls_key` | PEM paths |
| `state_dir`, `runtime_dir` | See [state](#state-and-backups) |
| `control`, `host` | Node roles, `true` or `false` (both `true`) |
| `installation_name` | `Canaveral` |
| `node_name` | `Local node` |
| `api_advertise` | API address other control nodes use |
| `enrolment_bind`, `enrolment_advertise` | Join listener and the address members reach (off) |
| `replication_bind` | Creates a replica. Fixed at creation (off) |
| `node_certificate_seconds` | 60 to 86400 (12 hours) |
| `node_renew_before_seconds` | 15 to 86400 (2 hours) |
| `mesh_advertise` | WireGuard address. Unset disables the mesh |
| `mesh_listen_port`, `mesh_interface` | `51820`, `cnvwg0` |
| `mesh_socket` | `mesh.sock` in the runtime directory |
| `acme_directory` | Let's Encrypt production (default) or staging URL |
| `acme_accept_terms` | Enables certificate orders (`false`) |
| `acme_wrapping_key_file` | 32-byte key you provide (`hostname-wrapping-key` in state) |
| `registry_imports` | Registry import catalogue path |
| `max_connections` | 512 |
| `max_connections_per_prefix` | 64 per IPv4 /24 or IPv6 /64, loopback exempt |
| `max_watch_streams` | 128 |
| `max_watches_per_principal` | 8 |
| `watch_ping_seconds`, `watch_missed_pongs` | 30, 2 |
| `snapshot_total_bytes`, `snapshot_frame_bytes` | Snapshot size limits |
| `ordinary_renewal` | Execution lease renewal, replicated control only (`false`) |
| `protected_host_failover` | Chosen when a replicated installation is created |
| `renewal_freshness_seconds` | 5, below the 90-second lease |
| `loss_timing_profile` | JSON loss timing profile path |
| `loss_timing_lab` | Lab builds only |

Other variables:

| Variable | Meaning |
| --- | --- |
| `CANAVERAL_CORE_DIAGNOSTIC_LOG` | `service-names` adds DEBUG lines about service names |
| `CANAVERAL_HOST_EXECUTOR_QUEUE` | Queue directory of `host-executor` |

Logs are JSON lines on stderr.

## State and backups

| Mode | Configuration file | State directory |
| --- | --- | --- |
| macOS foreground | `~/Library/Application Support/Canaveral Core/config.json` | `.../Canaveral Core/state` |
| macOS system | `/Library/Application Support/Canaveral Core/config.json` | `.../Canaveral Core/state` |
| Linux foreground | `$XDG_CONFIG_HOME/canaveral-core/config.json` | `$XDG_STATE_HOME/canaveral-core` |
| Linux system | `/etc/canaveral-core/config.json` | `/var/lib/canaveral-core` |

Unset XDG variables fall back to `~/.config` and `~/.local/state`. The runtime
directory is `runtime` beside the macOS state, `/run/canaveral-core` for the
Linux system service, and otherwise `$XDG_RUNTIME_DIR/canaveral-core`, or
`runtime` in the state directory.

The database is in `store/` under the state directory. `identity.json` marks
the installation. A marker without its matching database stops startup.

**A copy of the state directory is a secret.** It holds private keys, such as
`control-ca.json`, `node-enrolment.json` and `mesh-key.json`, and
credentials. Stop the daemon, copy the whole directory and encrypt the copy.

## Upgrade

Upgrade an installed service with the newer release's
[installer](install/README.md#upgrade). Upgrades are one way: the installer
refuses a downgrade, and an older release cannot open newer state.

Do not:

- edit, move or delete files in the state directory, or put credentials, TLS
  files or runtime files in `store/`;
- delete `store/` or `identity.json` to get past a startup error;
- run two daemons on one state directory;
- change `replication_bind` after the replica is created;
- upgrade a replicated cluster node by node across a replication protocol
  change (database schema 57 to 58 is one). Old and new voters cannot
  replicate. Plan for loss of quorum.

## Joining more machines (preview)

Start the control daemon with `--enrolment-bind`, create a join string with
`canaveral join-token create`, then on the new machine run `canaverald join`
and `canaverald serve` with the same state directory. The join string is a
secret. Keep clocks within 60 seconds of each other.

A voter set of one or two cannot lose a voter. The mesh needs Linux 6.6 or
later and a separate network namespace, which you provision yourself (see
[`provision-linux.sh`](../../../tools/lab/mesh/provision-linux.sh)). The host
firewall and IP forwarding stay your responsibility.

## Develop

```sh
cargo test -p canaverald -p canaveral-cli --locked
```
