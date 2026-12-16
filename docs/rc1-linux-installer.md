# RC1 installer trial on Linux x86-64

The [published 0.10.0-rc.1](https://github.com/seventwo-studio/canaveral/releases/tag/v0.10.0-rc.1)
passed the [single-node installer trial](lab.md#phase-0-linux-x86-64-installer-trial)
in a clean Debian 12 VM on 16 December 2026. All times are UTC. This record
covers the Linux x86-64 installer under [D108](architecture.md#decision-log).
It makes no claim about native CPU performance or workload virtualisation.

## Environment

The host was an Apple silicon Mac with 14 logical CPUs and 36 GiB of RAM.
An existing Linux VM retained its 8 vCPUs and 16 GiB. Memory pressure was
normal, reported free memory was 92%, one-minute load was 3.42 and the
internal disk had 79 GiB available. The new guest used 2 vCPUs, 4 GiB of
RAM and a private 12 GiB virtual disk, leaving four logical CPUs for the host.

QEMU 11.1.4 used TCG full-system x86-64 emulation, user-mode networking,
loopback-only SSH forwarding and no host shares. The guest booted a fresh
writable overlay on the [Debian 12 generic cloud image](https://cloud.debian.org/images/cloud/bookworm/latest/).
The downloaded `debian-12-genericcloud-amd64.qcow2` matched Debian's
published SHA-512 at the time of the trial.

```text
b2d62a18c4b9101f7c554b23488933d8bd7dffcfc5c0da3126b541601381bab4cd63fd12c75b25dd1cd3fbbcc43a98f796815daedd8f0e73c96e504c047292ab
```

The guest reported Debian 12.15, kernel `6.1.0-58-cloud-amd64`, architecture
`x86_64`, glibc 2.36 and systemd 252. The service unit, binary directory,
state directory, service account and group were absent. Port 8080 was free.

## Published files

[Candidate 49800573685](https://github.com/seventwo-studio/canaveral/actions/runs/49800573685)
and the [tag workflow](https://github.com/seventwo-studio/canaveral/actions/runs/49805172999)
used [620fd775cac81aaf8cc983e0b81df78ea5fa00d4](https://github.com/seventwo-studio/canaveral/commit/620fd775cac81aaf8cc983e0b81df78ea5fa00d4).
The guest fetched the public files for `v0.10.0-rc.1` over HTTPS.
The downloaded installer matched the tagged script byte for byte.
Cosign 3.1.6 verified the signature over `SHA256SUMS` with issuer
`https://token.actions.githubusercontent.com` and certificate identity
`https://github.com/seventwo-studio/canaveral/.github/workflows/release.yaml@refs/tags/v0.10.0-rc.1`.

| File | Verified SHA-256 |
| --- | --- |
| `SHA256SUMS` | `d0f2f55e5b37d4cb1bab4a44a2b71434ce36ac834697496114a670b89775fcbf` |
| `install.sh` | `7a3efb7d31f434275e74fcc898f03982535fe341a3e61088ae0967f38ae31749` |
| `canaveral-0.10.0-rc.1-linux-x86_64.tar.gz` | `b98728d3394a68f7ba00db770289aedd9333d0041820b614795f2b477adfddfb` |

Both extracted binaries reported `0.10.0-rc.1`. The daemon reported
`schema=50 raft=47 snapshot=CNVSNP42`. The trial kept both verified
executables outside the installation directory through removal.

## Lifecycle

| UTC | Check | Observation |
| --- | --- | --- |
| 16:08:04–27 | Verify and run `sh install.sh --version 0.10.0-rc.1` | The installer independently verified the tag signature. The installed daemon matched the external copy. The installer reported the setup file path. |
| 16:08:50–54 | Service and permissions | The binary and unit belonged to root. The service account could not write the binary. State, store and runtime were mode 0700. The database and setup file were mode 0600 under `canaveral-core`. |
| 16:08:50–54 | Same-version reinstall | The daemon kept PID **779**. The setup file digest was unchanged. |
| 16:08:55–16:09:24 | Guest reboot before setup | `systemctl reboot` changed the kernel boot ID. The guest's `/proc/stat` value rose from `btime 1797437218` to `btime 1797437341`. systemd automatically started PID **412**. The journal for that boot contained the control startup event. The original setup file retained its digest, ownership and mode. |
| 16:09:45–48 | Setup and CLI | The service account redeemed the credential once. Operator login and authenticated status succeeded. The setup file disappeared and reinstall neither recreated it nor returned its path. |
| 16:10:03–05 | Service restart | PID **588** served a new login and authenticated status. |
| 16:10:05–18 | Ordinary uninstall and reinstall | The external daemon removed the binary and unit and retained the database and account. Reinstall started PID **754**. Authenticated status showed the same installation ID across all three reads. The setup file remained absent. |
| 16:10:31–37 | Unattended purge | The external daemon removed the binary, state, runtime, unit, ledger, owner link, account and group. systemd reported the unit missing and nothing listened on port 8080. |
| 16:10:39 | Guest shutdown | The guest powered down and QEMU exited successfully. |

At each service check, `systemd-analyze verify` passed and the unit was
enabled and active. Its main process ran as `canaveral-core` and listened
on `127.0.0.1:8080`. Unauthenticated access to the installation endpoint
returned HTTP 401. Local status reported `daemonRunning` and `raftRunning`
as true.
