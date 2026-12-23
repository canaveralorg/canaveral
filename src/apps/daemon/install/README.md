# Install the Canaveral service

`canaverald install` sets up the daemon as a launchd job on Apple silicon
macOS or a systemd unit on Linux (x86-64 or arm64). It creates an
unprivileged service account and listens on `127.0.0.1:8080`. See the
[daemon](../README.md) for configuration.

## The install script

[`install.sh`](../../../../tools/release/install.sh) is published with every
release and covered by `SHA256SUMS`. The published 0.10.0-rc.1 script below
installs only the daemon. Its CLI remains in the archive.

```sh
version=0.10.0-rc.1
curl -fsSLo install.sh "https://github.com/seventwo-studio/canaveral/releases/download/v$version/install.sh" &&
  sh install.sh --version "$version"
```

Without `--version` it takes the latest release. It checks the signature with
cosign, which you must install first, then the archive checksum, and runs
`canaverald install` with `sudo`. `--checksum-only` skips the signature. The
checksums then show the download is intact, not who made it.

The script in the current source tree also installs the CLI, as
`canaveral` and `cvl` under `/usr/local/bin`. Use `--prefix DIR` or
`CANAVERAL_PREFIX` for another place. It never replaces a file it did not
install. `sh install.sh --uninstall-cli` removes only the CLI.
`CANAVERAL_RELEASES_URL` names a mirror. `CANAVERAL_SUDO` names the command
that gains root (empty for none).

## Install from an archive

Run the verified executable from a directory outside the installation.

```sh
sudo ./canaverald install
```

It prints the path of the setup credential file when one is pending. Running
the same command again verifies or repairs the service. If it is interrupted,
run it again.

| | Linux | macOS |
| --- | --- | --- |
| Service | `canaveral-core.service` | `system/com.canaveral.core` |
| Account | `canaveral-core` | `_canaveral_core` |
| Binary | `/usr/lib/canaveral-core/canaverald` | `/Library/Application Support/Canaveral Core/canaverald` |
| State | `/var/lib/canaveral-core` | `/Library/Application Support/Canaveral Core/state` |
| Configuration | `/etc/canaveral-core/config.json` | `/Library/Application Support/Canaveral Core/config.json` |
| Logs | systemd journal | `/Library/Application Support/Canaveral Core/logs` |

## First setup

The CLI requires the caller to own the credential file, even under `sudo`, so
run setup as the service account. That account cannot reach your private
directories, so give it a copy of the verified CLI and a directory of its own
for the installation recovery key. Run this next to the extracted `canaveral`,
on Linux:

```sh
account=canaveral-core
state=/var/lib/canaveral-core
scratch=$(mktemp -d /tmp/canaveral-setup.XXXXXXXX)
install -m 755 ./canaveral "$scratch/canaveral"
chmod 711 "$scratch"
sudo install -d -m 700 -o "$account" "$scratch/keys"
sudo -u "$account" -- "$scratch/canaveral" --session-file "$scratch/unused" \
  setup --credential-file "$state/operator-setup.token" \
  --display-name "Operator" --recovery-key-file "$scratch/keys/recovery-key.txt"
```

On macOS use `account=_canaveral_core` and
`state="/Library/Application Support/Canaveral Core/state"`. The 0.10.0-rc.1
CLI has no `--recovery-key-file`: leave it out.

**Move `recovery-key.txt` offline, keep it secret and check the copy**, then
remove the scratch directory with `sudo rm -r`. Sign in with
`canaveral login <account-id>`.

## Upgrade

Run the newer release's executable.

```sh
sudo ./canaverald-next install
```

The installer compares the state formats of both releases. If the new release
does not start, it restores the previous binary and service definition.

A release that changes a state format needs
`--allow-state-format-change`. The installer then copies the stopped state
first, which needs free space equal to the state's size.

## Roll back

If an upgrade of a **running service** fails, it rolls back by itself. With a
format change it also restores the state copy. **Writes the new release
accepted after the copy are lost.** A successful upgrade deletes the copy, and
the installer refuses a downgrade. Back up the state before an upgrade if you
may need to go back.

**There is no automatic copy or rollback when you install over state that an
uninstall kept.** A newer release can then change that state for good. Make
your own backup of the state directory first.

Replicated clusters: `--allow-state-format-change` permits a local change
only. It cannot keep a mixed group available or coordinate rollback across
nodes. A rolling upgrade across a replication protocol change, such as
database schema 56 to 57, is unsupported. Plan for loss of quorum.

## Uninstall

To remove the service and keep its state and account:

```sh
sudo ./canaverald uninstall
```

**A purge permanently deletes the database and the configuration.** It asks you
to type the installation name, which needs a healthy daemon:

```sh
sudo ./canaverald uninstall --purge
```

If the daemon no longer runs, `--purge-all-state-without-confirmation` in
place of `--purge` deletes everything **without asking**.

While an unfinished format upgrade still needs its state copy, plain
`uninstall` refuses. Fix the reported error and run `install` again. If that
cannot work, only a purge removes the service, and it deletes the state and
the copy.

## Joining an existing cluster (preview)

The mode and network settings are fixed for a state directory. Remove a member
through the cluster before you delete its state. To add a host, on Linux:

```sh
sudo ./canaverald install --mode host-join --stage
sudo -u canaveral-core /usr/lib/canaveral-core/canaverald join --system < private-offer
sudo ./canaverald install
```

A control node needs more steps, because the cluster must admit it first:

1. Run `install --mode control-join --stage --network-config JSON`. The JSON
   sets `replication_bind`.
2. Enrol it with `join --system` as above, using an offer with control
   disabled, then grant it the control role through the existing cluster.
3. As the service account, run the staged executable with
   `control-request --system --replication-address ADDRESS:PORT`, the same
   address as `replication_bind`. It prints an `AddLearner` change.
4. On the existing cluster, commit that change in two calls of
   `canaveral --operation-id ID node membership REQUEST.json`. Choose one new
   UUID as `ID` and use it for both. `REVISION` is the `term`, `index` and
   `leader` of the current membership, from
   `canaveral node control-set --output json`. The first file holds
   `{"action":"prepare","expectedRevision":REVISION,"change":CHANGE}`, the
   second `{"action":"apply","expectedRevision":REVISION}`.
5. Run `sudo ./canaverald install` again. It checks the admission before it
   starts the service. Wait until the node has caught up before you promote it.

## Verify a download

Use the tag of the release you downloaded. For the first release candidate,
follow these steps in the directory containing the files.

1. Check the signature in `SHA256SUMS.sigstore.json` over `SHA256SUMS`
   against the identity of the release workflow at the release tag. The
   install script runs the same command.

   ```sh
   cosign verify-blob --bundle SHA256SUMS.sigstore.json \
     --certificate-identity https://github.com/seventwo-studio/canaveral/.github/workflows/release.yaml@refs/tags/v0.10.0-rc.1 \
     --certificate-oidc-issuer https://token.actions.githubusercontent.com \
     SHA256SUMS
   ```

2. Check the archive against the signed checksums. Set `archive` to the exact
   name of the file you downloaded. It must print that name and `OK`.

   ```sh
   archive=canaveral-0.10.0-rc.1-linux-x86_64.tar.gz
   awk -v file="$archive" '$2 == file' SHA256SUMS | sha256sum --check        # Linux
   awk -v file="$archive" '$2 == file' SHA256SUMS | shasum -a 256 --check    # macOS
   ```

The checksums alone detect a damaged download. They do not show who made the
release.
