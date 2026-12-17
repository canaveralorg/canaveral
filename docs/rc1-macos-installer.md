# RC1 installer trial on macOS arm64

The [published 0.10.0-rc.1](https://github.com/seventwo-studio/canaveral/releases/tag/v0.10.0-rc.1)
passed the [single-node installer trial](lab.md#phase-0-macos-installer-trial)
in a clean Apple silicon VM on 16 December 2026. All times below are UTC.
This record covers the macOS installer row under [D107](architecture.md#decision-log).
The RC uses ad-hoc macOS signing. Developer ID signing and notarisation
remain required for the final release.

## Machine and preflight

The Apple Virtualization runner used a private copy of a clean, stopped
macOS restore. Host and guest both ran macOS 27.2.1 (26B131) on arm64.
The M4 Max host had 14 logical CPUs and 36 GiB of RAM. The trial guest had
2 vCPUs, 4 GiB of RAM, a 40 GiB disk, NAT, guest-only SSH and no host shares.
The existing Linux guest stayed up throughout the trial.

Before copying at 13:15:23, the host passed
`tools/lab/apple-host installer-plan --from-disk "$BASE/disk.raw" --compact`.
The guest name is redacted in the output.

```text
Memory pressure: normal.
Free memory: 92%. Projected after 1 guest(s) at 4 GiB: 80.89%. One-minute load: 1.80.
Active Lima guest (name, CPUs, memory bytes, driver): [redacted]  8  17179869184  vz
CPU budget: 14 logical CPUs, 8 active Lima vCPUs, 2 guest vCPUs, 4 reserved for the host (14 required).
Restored disk: 42949672960 bytes. No IPSW staging.
Internal: 83302672 KiB available, 69206016 required. External: 730757424 KiB available, 147849216 required.
```

The entire copied disk, auxiliary storage, hardware model, machine identifier
and network address matched the stopped base byte for byte. The runner
started only the copy at 13:23:03. The service definition, installation directory,
ledger and service account were absent, and TCP port 8080 was free.

## Published files

[Candidate 49800573685](https://github.com/seventwo-studio/canaveral/actions/runs/49800573685)
and the [tag workflow](https://github.com/seventwo-studio/canaveral/actions/runs/49805172999)
used [620fd775cac81aaf8cc983e0b81df78ea5fa00d4](https://github.com/seventwo-studio/canaveral/commit/620fd775cac81aaf8cc983e0b81df78ea5fa00d4).
The guest downloaded the public files for `v0.10.0-rc.1` and compared
`install.sh` byte for byte with the tagged script. Cosign 3.1.6 verified
the signature over `SHA256SUMS` with issuer
`https://token.actions.githubusercontent.com` and certificate identity
`https://github.com/seventwo-studio/canaveral/.github/workflows/release.yaml@refs/tags/v0.10.0-rc.1`.
The checksums matched the candidate and the downloaded files.

| File | SHA-256 |
| --- | --- |
| `SHA256SUMS` | `d0f2f55e5b37d4cb1bab4a44a2b71434ce36ac834697496114a670b89775fcbf` |
| `install.sh` | `7a3efb7d31f434275e74fcc898f03982535fe341a3e61088ae0967f38ae31749` |
| `canaveral-0.10.0-rc.1-macos-arm64.tar.gz` | `29f16668281bd06a38f78d1a6d3f579c613250277e79dab947e01c57b142c2d6` |

Both extracted executables reported `0.10.0-rc.1`. The daemon reported
`schema=50 raft=47 snapshot=CNVSNP42`. The trial kept these verified
executables outside the installation directory for inspection and removal.

## Lifecycle

| UTC | Check | Observation |
| --- | --- | --- |
| 13:23:44–53 | `sh install.sh --version 0.10.0-rc.1` | The installer independently verified the tag signature, installed the identical daemon and reported the setup file path. |
| 13:23:53 | Service and permissions | The launchd plist passed lint. Root owned the plist and binary. The service account could not write the binary. State, store and runtime were mode 0700. The database and setup file were mode 0600 under `_canaveral_core`. |
| 13:23:53–54 | Same-version reinstall | PID **596** remained **596**. The private setup file had the same digest. |
| 13:24:00–34 | Guest reboot before setup | launchd automatically started PID **311**. The setup file still had its original digest. The account owned the mode-0700 log directory, launchd reported both log paths and stderr contained the control startup event. |
| 13:24:34–35 | Setup and CLI | The service account redeemed the credential once. Operator login and authenticated `canaveral status` succeeded. The setup file disappeared. Reinstall neither recreated it nor returned its path. |
| 13:24:48–51 | Ordinary uninstall and reinstall | The external daemon removed the binary and plist and retained SQLite state. Reinstall started PID **535**. Authenticated status returned the same installation ID as before uninstall. |
| 13:24:51–52 | Unattended purge | The external daemon removed the account, launchd job, plist, binary, state, runtime, installation assets, ledger and owner link. The local API stopped responding. |
| 13:25:07 | Shutdown | The runner confirmed guest shutdown. The disposable copy and guest credentials were removed. |

Before and after the first reinstall, after reboot and after restoring the
installation, the job ran as `_canaveral_core` and listened on
`127.0.0.1:8080`. The installation endpoint returned HTTP 401 without
authentication. Local status reported both `daemonRunning` and `raftRunning`
as true each time.

The guest returned these `sysctl -n kern.boottime` values around the reboot.

```text
{ sec = 1797427384, usec = 193897 } Wed Dec 16 05:23:04 2026
{ sec = 1797427446, usec = 98935 } Wed Dec 16 05:24:06 2026
```

The trailing calendar strings use the guest's local time zone.
