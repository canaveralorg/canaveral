# Daemon CLI integration

The daemon enables the optional installer dependency by default. The
`installer` feature exposes `install` and
`uninstall [--purge | --purge-all-state-without-confirmation]`. The daemon
dispatches both locally without opening an API session. Installation reports
the result and the setup file path when one is pending.

The default bootstrap service uses `serve --system` with explicit `--config`, `--bind`,
`--state-dir`, `--runtime-dir` and `--origin` flags. The managed config file is
an empty JSON object. The state path is the parent of the daemon's private
`store/` directory and the mode-0600 `operator-setup.token`. The daemon
preserves the token across restarts until redemption or expiry, then removes
it. Run [CLI setup](TRIAL.md#install-and-inspect) as the service account.
The CLI requires the caller to own the credential file, even under sudo.

Health verification runs the installed executable as the service account
with `status --local --system --state-dir PATH --runtime-dir PATH --output json`.
Bootstrap and voter verification require `daemonRunning` and `raftRunning`.
For plain HTTP they also require an unauthenticated loopback request to
`GET /api/v1/installation` to return 401. Interactive purge
reads `installationName` from the daemon's live status and verifies it again
after confirmation.

## Install a member into an existing cluster

Pass `--mode host-join --stage` to prepare a host, or
`--mode control-join --stage --network-config JSON` to prepare a control
learner. The staged result includes the installed executable and service
account at the [platform paths](TRIAL.md#install-and-inspect). It leaves the
service definition unpublished. The mode and network settings are fixed for
that state directory. A plain `install` resumes using the journal, including
after an upgrade or a keep-state removal.
A 0.10.0 installer cannot manage a joined node's manifest. Use an installer
that supports joining modes for repair, upgrade and removal.

Run `join --system` with the staged executable as the service account.
Give it the offer over standard input or through a private file owned by
that account. For example, on Linux run

```sh
sudo ./canaverald install --mode host-join --stage
sudo -u canaveral-core /usr/lib/canaveral-core/canaverald join --system < private-offer
sudo ./canaverald install
```

For a control learner, issue an offer with control disabled, enrol it, and
grant the control role through the existing cluster. Run
`control-request --system --replication-address ADDRESS` as the service
account using the same address as `replication_bind`. Include any advertised
enrolment addresses. [Commit the learner intent](../README.md#enrol-an-inventory-only-member)
on the current cluster before repeating `install`. Before publishing the
definition, the installer's unprivileged daemon probe checks the enrolled
identity and persists the verified learner admission. Wait for catch-up
before promoting the learner.

| Mode | Network settings and activation |
| --- | --- |
| `bootstrap` | Plain `install` keeps the loopback API and single-node roles. To seed a replicated control-only service, supply `--mode bootstrap` and a network object with concrete `replication_bind` and `enrolment_bind` addresses. |
| `host-join` | An optional `mesh_advertise` address identifies the mesh endpoint. Health requires a fresh member status report and no Raft process. |
| `control-join` | Supply `replication_bind` and optionally `enrolment_bind` and `mesh_advertise`. Health requires local Raft, the bound control listener and a verified learner or voter report. |

Both control modes accept `bind`, `api_advertise`, `tls_cert` and `tls_key`.
For a non-loopback API bind, provide both absolute TLS paths readable by the
service account. TLS health uses the live report published after the listener
binds. A joining control daemon reports `controlJoinRole: learner` once it
has applied membership for its enrolled installation and incarnation, and
has received recent replication traffic from its leader. This is sufficient
for learner activation, since the API read needs voter authority. Promotion
still checks catch-up independently. An unverified join fails activation,
including on TLS. After promotion, the normal voter check applies. Older
control releases without the role field retain their original health check
for upgrade rollback.

These settings carry addresses and file paths. The journal stores no join
offer or private key contents.

A replicated bootstrap can set `"ordinary_renewal": true` and
`"protected_host_failover": true` in the same network object. Failover
requires ordinary renewal and is committed when the installation is created.
Control joins accept `ordinary_renewal` with an enrolment listener so all
control replicas can support lease-aware membership. To qualify measured-lab
loss timing, set `"loss_timing_lab": true` at replicated bootstrap with a
`lab-raft-faults` build. Loss requires a separate qualified timing profile before
it can trigger failover.

Two further settings are lab-only and accept only `true`. They apply to the
replicated seed and to control joins, never to a host or a standalone
node. Only a Linux daemon built with `lab-raft-faults` installs or
upgrades a deployment that carries them. A production build or macOS
refuses before claiming anything, and removal needs no lab build.

| Setting | Effect |
| --- | --- |
| `lab_raft_cuts` | The installer adds one fixed line, `Environment=CANAVERAL_LAB_RAFT_CUTS=1`, to its exact Linux unit. The Raft cut hook still requires the guest's `/etc/canaveral-lab-guest` marker. |
| `lab_loss_timing_profile` | At each start the control daemon reads `/run/canaveral-lab/loss-timing.json` when it is present. See [protected execution heartbeats](../README.md#protected-execution-heartbeats). It does not set `loss_timing_lab`, which stays a separate choice at the seed. |

Both settings are written to the managed configuration file and fixed in
the journal like the other network settings, so upgrades keep the same
unit and configuration bytes. Deployments without them are unchanged.

Linux host activation also starts `canaveral-supervisor.service`. It uses
cgroup v2 with `cgroup.kill`, Linux 6.5+ and systemd 255+. The renewal socket
under `/run/canaveral-supervisor` uses mode 0660 and the daemon account's
primary group. The daemon keeps its current transport until package 8
attaches an active VM session. The process
that owns protected VM authority uses a different UID and keeps the journal
under `/var/lib/canaveral-supervisor`. Protected QEMU scopes live under
`canaveral-vm.slice`, independently of daemon restarts and upgrades.
A supervisor protocol upgrade fences them before it replaces the supervisor.

Remove or retire the member through the cluster before deleting its local
state. Use keep-state removal to reinstall the same identity. When the live
local daemon cannot report the installation name, including a host-only
service, unattended purge requires the explicit all-state override.

The standalone `canaverald --state-format-version` prints one line,
`schema=N raft=N snapshot=TAG`, without opening state or configuration. It
reports the SQLite schema, the Raft log format and the snapshot format. The
daemon passes the same three values, compiled in from `canaveral-store`, to
`install_current_with_options`, so the comparison probes only the installed
release, as the service account. Upgrades
require all three to match unless the caller explicitly opts in, in which case
the installer backs up the stopped state and restores it on rollback.
