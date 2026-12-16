# RC1 installer trial on Linux arm64

The [published 0.10.0-rc.1](https://github.com/seventwo-studio/canaveral/releases/tag/v0.10.0-rc.1)
passed the [single-node installer trial](lab.md#phase-0-linux-installer-trial)
in a clean Debian 12 arm64 VM on 16 December 2026. All times are UTC.
This is the Linux arm64 trial under [D91 and D108](architecture.md#decision-log).
The trial covers installation and service lifecycle only.

## Guest and release

QEMU 11.1.4 emulated a two-core Cortex-A72 guest under TCG on an Apple
silicon Mac. The host had 14 logical CPUs, 36 GiB RAM, 92% reported free
memory, a one-minute load of 1.63 and 79 GiB of available disk space.
An existing VM kept 8 vCPUs and 16 GiB. The trial guest used 2 vCPUs,
4 GiB RAM and a 12 GiB overlay with no host shares. It used user-mode
networking and loopback-only SSH forwarding.

The [Debian cloud image](https://cloud.debian.org/images/cloud/bookworm/latest/)
`debian-12-genericcloud-arm64.qcow2` matched Debian's published SHA-512.

```text
d0d422721265b17f46563cbf02f9ee0b58662619f6502dd4fb79933d7f67514ba6bea67f4c92461161e348a67d6c65892962cf20e59301455849d253922d5069
```

The guest reported Debian 12.15, kernel `6.1.0-58-cloud-arm64`,
architecture `aarch64`, glibc 2.36 and systemd 252. The service unit,
account, group, state directory and binary directory were absent. Port
8080 was free.

[Candidate 49800573685](https://github.com/seventwo-studio/canaveral/actions/runs/49800573685)
and the [tag workflow](https://github.com/seventwo-studio/canaveral/actions/runs/49805172999)
used [620fd775cac81aaf8cc983e0b81df78ea5fa00d4](https://github.com/seventwo-studio/canaveral/commit/620fd775cac81aaf8cc983e0b81df78ea5fa00d4).
The guest downloaded the public files over HTTPS. The installer matched
the tagged script byte for byte. Cosign 3.1.6 verified the checksum
signature with issuer `https://token.actions.githubusercontent.com` and
certificate identity
`https://github.com/seventwo-studio/canaveral/.github/workflows/release.yaml@refs/tags/v0.10.0-rc.1`.

| File | Verified SHA-256 |
| --- | --- |
| `SHA256SUMS` | `d0f2f55e5b37d4cb1bab4a44a2b71434ce36ac834697496114a670b89775fcbf` |
| `install.sh` | `7a3efb7d31f434275e74fcc898f03982535fe341a3e61088ae0967f38ae31749` |
| `canaveral-0.10.0-rc.1-linux-arm64.tar.gz` | `7118ca46fa19a6d36b3b97cb50f5ef8147254f80316633517af7117ab91006c0` |

Both extracted binaries reported `0.10.0-rc.1`. The daemon reported
`schema=50 raft=47 snapshot=CNVSNP42`. The verified binaries remained
outside the installation directory through removal.

## Lifecycle

| UTC | Check | Observation |
| --- | --- | --- |
| 16:18:00–27 | Verify and run `sh install.sh --version 0.10.0-rc.1` | The installer independently verified the release signature and reported the setup file path. The installed daemon matched the external copy. |
| 16:18:39–44 | Inspect and reinstall | Root owned the unit and binary. The service account could not write the binary. State, store and runtime were mode 0700. The database and setup file were mode 0600 under `canaveral-core`. Reinstall kept PID **694** and the setup file digest. |
| 16:18:45–16:19:27 | Guest reboot before setup | The boot ID changed. The guest's `/proc/stat` value rose from `btime 1797437850` to `btime 1797437935`. systemd started PID **367** automatically and the journal contained the control startup event. The original setup file retained its digest, ownership and mode. |
| 16:19:27–32 | Setup and CLI | The service account redeemed the credential once. Login and authenticated status succeeded. The setup file disappeared and reinstall neither recreated it nor returned its path. |
| 16:19:32–35 | Service restart | PID **516** served a fresh login and authenticated status. |
| 16:19:35–50 | Uninstall and reinstall | The external daemon removed the binary and unit and retained SQLite state and the account. Reinstall started PID **684**. All three authenticated status reads returned the same installation ID. |
| 16:20:06–11 | Unattended purge | The binary, state, runtime, unit, ledger, owner link, account and group were absent. systemd reported the unit missing and nothing listened on port 8080. The guest then powered off and QEMU exited successfully. |

Every service inspection passed `systemd-analyze verify`. The unit was enabled
and active, its main process ran as `canaveral-core` on `127.0.0.1:8080`
and unauthenticated access to the installation endpoint returned HTTP 401.
Local status reported `daemonRunning` and `raftRunning` as true.
