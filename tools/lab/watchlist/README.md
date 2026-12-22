# A watchlist with two project databases

Screening Room runs in one Canaveral container on a dedicated Linux ARM64
lab guest. The app writes to SQLite first, even if PostgreSQL has stopped.
It shows the pending count and the last known connection state.

| Component | Role |
| --- | --- |
| Canaveral daemon and CLI | Save a project, service and two database declarations through the [project API](../../../docs/api-contract.md#project-databases). The control node has no compute role. |
| Guest owner | Verify the service spec and both API bindings, prepare the engines and start one pinned Node replica through the native container fixture. |
| PostgreSQL 16 | Store a history of committed changes on a separate ext4 filesystem. The application role can read and append. Peer authentication maps the container UID on a Unix socket. There is no TCP listener. |
| SQLite | Commit the list and each queued edit in the same transaction on a second persistent ext4 filesystem. WAL and full synchronization are enabled. |
| Browser | Use an SSH tunnel to reach the guest's loopback proxy. There is no user login. Anyone with access to that loopback port can edit the list. |

Each event carries a unique ID and the whole updated item or its removal.
The worker sends events in order. It drops a queued event only after the
PostgreSQL statement succeeds. The unique constraint makes replay after a
lost reply harmless. When the queue is empty, the app reads the latest
event per item. It discards that snapshot if a local write raced the read.

## Run on a new guest

Use the [lab prerequisites](../cluster.md) with a new private lab home,
the default profile and no existing guest of this name. This single-tenant
test trusts the guest, the synced revision and the pinned image. Keep the
guest private. Do not mount personal files or use live credentials.

Use the default guest profile. Its [provisioner](../provision.sh) installs
Node and npm in `/opt/canaveral-lab/bin`. The setup script uses that npm
to install the locked client dependencies with lifecycle scripts disabled.
The running app uses Node from the pinned container image.

```bash
export CANAVERAL_LAB_HOME="$(mktemp -d "$HOME/.cvl-db.XXXXXXXX")"
export CANAVERAL_LAB_PROFILE=default
guest=cvl-lab-db
lab=tools/lab/lab
guest_root() { "$lab" run "$guest" --root -- "$@"; }
control() { guest_root bash tools/lab/watchlist/control.sh disposable-guest "$1"; }
"$lab" create "$guest" --no-nested
"$lab" sync "$guest" "$PWD" "$(git rev-parse HEAD)"
"$lab" container-runtime "$guest"
guest_root bash -ec '
  export DEBIAN_FRONTEND=noninteractive
  apt-get install -y --no-install-recommends postgresql-common
  echo "create_main_cluster = false" >>/etc/postgresql-common/createcluster.conf
  apt-get install -y --no-install-recommends postgresql-16 sqlite3 jq'
build() { "$lab" run "$guest" -- env CARGO_BUILD_JOBS=2 CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 cargo build --locked "$@"; }
build -p canaverald -p canaveral-cli --bins
build -p canaveral-container --features native-fixture --example directory-replica
control init
control check
control prepare
control start
guest_root bash tools/lab/watchlist/exercise.sh disposable-guest
control watch
"$lab" forward "$guest" 18097 8096
```

Open `http://127.0.0.1:18097` on the lab host, or forward that loopback
port over SSH. Use disposable titles only. The history includes deleted titles.

The exercise requires an unused list. It records an online edit, stops
PostgreSQL, queues ten changes, replaces the container with PostgreSQL
still down, and verifies all eleven events, the watched flag and SQLite
integrity after reconnect. It removes its ten trial items through the app.

## Change a connection

The optional timer checks the API about every 15 seconds after its previous
run finishes. Run `control disconnect` to remove the PostgreSQL binding.
The next check stops the app and closes the proxy. The disks remain.
Run `control connect` to restore the binding. The owner checks the exact
service and both databases again before opening the proxy for a fresh
generation. A failed API read also causes a stop. If the private session
has expired, run `control login`. Without the timer, run `control reconcile`
after either change. Stopping PostgreSQL alone leaves both bindings intact
and permits offline edits.

To stop the experiment, interrupt the forward, stop
`cvl-watchlist-bindings.timer` in the guest if enabled and wait for its
service to exit. Use `control stop` if a replica is running. Confirm the
matching `closed-N` in `/srv/cvl-pilot/run` before stopping the container
engine (`cvl-pilot-engine`), PostgreSQL (`cvl-watchlist`) and the daemon
(`cvl-watchlist-control`). Then shut down the guest.
Keep the guest if its data is needed. The units and mounts are temporary.
Do not rerun initialization on an existing data directory.

## Limits

This owner handles one known pair and one service. It never interprets a
tenant-supplied path, executable or arbitrary image as a host command.
It uses guest loop devices and a dedicated runtime owner. Installed hosts
do not yet schedule engines, inject connections, or report readiness.
There is no writer handover, guest reboot recovery, backup or restore
claim. The cluster format and permissions are described in the
[architecture](../../../docs/architecture.md#storage).
