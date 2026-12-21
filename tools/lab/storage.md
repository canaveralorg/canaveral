# Jellyfin and storage on disposable Linux guests

These trials answer three separate questions. Can a Canaveral replica use
writable configuration and read-only media? Can a storage node revoke
remote writes? Can another storage node take over an up-to-date copy?

| Trial | Compute | Storage | Evidence |
| --- | --- | --- | --- |
| [Private media](#private-media) | One ARM64 Linux guest | Local config, separate cache and a read-only media mount | Playback, software transcoding and a saved position across replica replacement |
| [Remote block access](#remote-block-access) | B, then C | A exports one 32 MiB file through NVMe/TCP | Refused connections, failed writes through the old descriptor and direct reads from both sides |
| [Quorum loss](#quorum-loss) | Writers on A and B | A and B each have 128 MiB. C votes without a disk. | A loses write access before B takes over. Compare both disks before and after resynchronisation. |
| [Replicated configuration](#replicated-configuration) | C, with generated media only | A and B each have 3 GiB. C is also the diskless voter. | Keep serving with one secondary disconnected. Stop, transfer the export and start from the same filesystem on the other node. |

All guests share one Mac. The commands below are for a private,
operator-approved [Linux lab](../../docs/lab.md) only. They load kernel
modules in disposable guests. Run them from a clean checkout at the same
commit on the Mac and in each guest. Use separate, short, absolute lab homes.
Never run a storage experiment against a private media server or a real data
disk. The service trial accepts no device, mount path or network from a user.

The container runs under the real [replica runtime](../../src/core/compute/backends/container/guide.md#explicit-directory-bindings-on-a-disposable-guest)
and the pinned containerd and runc. Test code supplies the execution and
binds directories. The storage harness drives the kernel devices directly.
The installed service scheduler still refuses volume inputs. The
[storage host](../../src/core/storage/README.md#storage-host) is tested
separately. No daemon takes over an old writer or resumes a workload
automatically here.

## Private media

Start with a new lab home. Keep the guest dedicated to this workload. Use
a source you are authorised to read, containing a `movies` directory and,
optionally, a `series` directory. Only the guest needs to reach the source.
The authenticated playback check needs a seekable H.264 movie at least 30 minutes
long and larger than 32 MiB. It changes playback progress in the new
test account.

```bash
set -euo pipefail
export CANAVERAL_LAB_HOME="$HOME/.cvl-jf" CANAVERAL_LAB_PROFILE=default
lab=tools/lab/lab
guest=cvl-lab-jf
ref=$(git rev-parse HEAD)
"$lab" create "$guest" --no-nested
"$lab" sync "$guest" "$PWD" "$ref"
"$lab" container-runtime "$guest"
as_root() { "$lab" run "$guest" --root -- "$@"; }
as_root bash -ec '
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq
  apt-get install -y --no-install-recommends nfs-common ffmpeg
'
"$lab" run "$guest" -- env CARGO_BUILD_JOBS=2 CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 \
  cargo build --locked -p canaveral-container --features native-fixture --example directory-replica
as_root bash -ec '
  set -euo pipefail
  root=/srv/cvl-pilot
  mkdir -m 700 "$root"
  mkdir -m 755 "$root/media"
  install -m 700 /opt/canaveral-lab/target/debug/examples/directory-replica "$root/replica"
  install -m 700 /opt/canaveral-lab/bin/node "$root/node"
  install -m 600 tools/lab/media-playback.mjs "$root/media-playback.mjs"
'
```

Mount the approved export **read-only**. Supply the export name privately
as `MEDIA_EXPORT`. Keep the mount and its backing unchanged while the
container exists. Do not copy credentials, response bodies, filenames or
container logs into an evidence bundle.

```bash
as_root mount -t nfs -o ro,vers=4.1,nosuid,nodev,noexec,noatime \
  "$MEDIA_EXPORT" /srv/cvl-pilot/media
as_root bash -ec 'cd /srv/cvl-pilot/media && setpriv --reuid=65534 --regid=65534 --clear-groups test -r movies'
pilot() { as_root bash -ec "$(cat tools/lab/directory-replica.sh)" guest disposable-guest "$@"; }
media() {
  local pid
  pid=$(pilot task)
  as_root nsenter -t "$pid" -n /srv/cvl-pilot/node /srv/cvl-pilot/media-playback.mjs "$1" disposable-guest
}
image=registry-1.docker.io/jellyfin/jellyfin@sha256:c9f6c6d162f8eedc7344a7c66fb4a2f1fe5c871322794ba477a38ca04add9405
pilot prepare local
pilot start 1 "$image"
media init
media movies
media status
```

`prepare local` creates three new ext4 filesystems. It refuses to format
an existing file. Configuration gets 3 GiB, cache and transcodes 4 GiB,
and the image store 8 GiB. The root filesystem stays read-only and the
workload uses UID and GID 65534. A fixed registry manifest selects the Linux
arm64 image. The guest owner checks the live task and `/health` inside the
private network namespace. The helper creates the initial account only
during setup and stores its generated sign-in material under the guest's
private root. It disables remote access and library internet providers.

Let the first scan finish. Run `media series` only if that directory exists.
On a timeout, first check the library and scan state. Adding a folder may
have committed even if the client stopped waiting. Use `media status` to see
counts. For the single-user replacement check, keep other players away from
this account until the second run confirms the position.

```bash
media play
media transcode
pilot stop
pilot start 2 "$image"
media resume
pilot listen
install -m 700 tools/lab/media-connect.sh "$CANAVERAL_LAB_HOME/open"
"$lab" forward "$guest" 18096 8096
```

Keep the forward running. On a device with authorised SSH access to the
Mac, run the following command and keep that connection open.

```bash
ssh -t -L 8096:127.0.0.1:18096 USER@MAC '.cvl-jf/open'
```

Open [the web client](http://127.0.0.1:8096/web/), choose Quick Connect
and type the six digits into your SSH terminal. Press Return without a
code if already signed in. Both published sockets bind to loopback. Anyone
with management access to the guest may approve an administrator session,
so restrict that access to the owner.

`media play` compares the initial 8 MiB and a 128 KiB range halfway through
the video with direct reads, decodes three frames and records 30% progress.
`media transcode` requests a lower-resolution H.264 stream at that point
and decodes it separately. `media resume` requires a later generation with
the same server, item, stored position in both user data and Continue
Watching, and the same middle range. Leave the owner account untouched
after that check.

If startup fails, check the guest's replica unit and the task inventory.
A `run/cancel-N` directory asks the owner to contain that generation.
It can appear during the image pull, before the task exists. Only the
owner can write `run/closed-N` after confirming stop and destruction.
If the engine might have created an object before losing its reply, the
owner reopens the journal and attempts the same stop and destruction
without starting a task. It still reports the failed launch. Keep all
mounts and the journal in place if containment is uncertain.

For a planned stop, end the forward and use `pilot stop`. Check the
`run/closed-N` marker and empty task inventory before unmounting anything.
While the guest and its private engine remain up, use a fresh, higher
generation with `pilot start`, then `media status`, `pilot listen` and the
same forward. Do not rerun `media init` or `prepare`. The transient units
and mount identities do not survive a guest reboot. Keep the journal and
all backing files if a stop cannot be confirmed. This harness provides
no unattended boot recovery.

## Three-guest storage lab

Run this section in a separate shell. A and B have independent disposable
backing files. C has no DRBD disk. The three roles have fixed hostnames.
The link uses WireGuard on `10.77.0.0/24`. It carries no default route and
does not participate in the installed mesh. Each key originates in its
guest. Only the public values cross the management channel.

The [guest prerequisite script](volume-driver-guest.sh) targets Ubuntu
24.04 arm64, kernel `6.8.0-147-generic` and nvme-cli 2.8. It verifies
the LINBIT package source key and both package digests and builds DRBD
9.3.4 for that guest boot. It uses drbd-utils 9.36.1. A guest with an
existing DRBD module, volume or resource is outside this setup. Stop on a
version or digest mismatch. A distro kernel with DRBD 8 cannot run the
quorum test.

```bash
set -euo pipefail
export CANAVERAL_LAB_HOME="$HOME/.cvl-vol" CANAVERAL_LAB_PROFILE=cluster
lab=tools/lab/lab
ref=$(git rev-parse HEAD)
for slot in a b c; do
  guest="cvl-lab-vol-$slot"
  "$lab" create "$guest"
  "$lab" run "$guest" --root -- bash -ec "$(cat tools/lab/volume-driver-guest.sh)" \
    guest disposable-lab-volume-guests "$slot"
done
tools/lab/volume-link.sh up
evidence=$(mktemp -d)
confirm=--confirm=disposable-lab-volume-guests
```

Run the trials one at a time. Each command needs a new directory and
writes private `run.json`, `events.jsonl` and `result.json` files. Keep
the run ID in case of interruption. The runner requires a clean checkout
and records the Git revision in `run.json`. The service trial records
SHA-256 digests of the installed replica and playback script on C and
checks the script against the host checkout. Keep the binary digest with
its build record. A pass requires successful teardown
as well as the observations below. A refusal, incomplete run, ambiguous
reply, timeout or residue is never a pass.

### Remote block access

```bash
node tools/lab/remote-volume.mjs "$confirm" "$evidence/remote"
```

A exports a new file to B only, on its private address, port 4420. C must
fail to attach and A must log the refusal. B writes and flushes data,
including a positive control on its retained descriptor. A removes access,
disables the namespace and withdraws the export without B's cooperation.
B attempts another direct write through that descriptor. A grants C a
new export of the same file. C verifies the old data and writes its own.
B attempts another write. The target and C check for missing or stale bytes.
B must also fail to attach to either export.

This kernel and backing report no NVMe reservations. The evidence covers
withdrawal by a responsive, trusted target with distinct initiators. It
does not cover a failed target, an untrusted initiator, controller identity
impersonation or an asynchronous fencing decision.

### Quorum loss

```bash
node tools/lab/replicated-volume.mjs "$confirm" "$evidence/partition"
```

The host checks the active configuration for protocol C, majority quorum,
I/O errors without quorum, automatic promotion disabled and dual-primary
mode disabled. A and B start from verified zero-filled files. The initial
UUID shortcut is for these two **empty test disks only**. Never apply it to
an existing volume.

A writes, flushes and keeps the writer open. A cut on A's storage link
leaves B and C in quorum. A must lose quorum and return `EIO` from
`pwrite` before B promotes. B reads the original bytes and writes a new
pattern. A must again return `EIO` on that same descriptor. Before healing,
the test reads A and B independently to catch stale writes that a resync
could hide. It demotes A before reconnection, waits for clean replication
and compares the backing data again, including after both devices are down.

Two guests can describe themselves as primary during the cut. The tests
grade write results, quorum and bytes separately from those role labels.

### Replicated configuration

The compute guest uses the same pinned runtime and Jellyfin image as the
private pilot. It generates a synthetic film and keeps the read-only media,
cache, registry staging and playback comparison record on C. Only the
server's configuration, database and persisted viewing state use the
remote filesystem. This guest never mounts a real media export and opens
no web listener outside the task's network namespace.

```bash
guest=cvl-lab-vol-c
"$lab" sync "$guest" "$PWD" "$ref"
"$lab" container-runtime "$guest"
"$lab" run "$guest" -- env CARGO_BUILD_JOBS=2 CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 \
  cargo build --locked -p canaveral-container --features native-fixture --example directory-replica
node tools/lab/volume-service.mjs "$confirm" "$evidence/service"
```

1. A exports its primary DRBD device to C. C checks the exact namespace,
   size, lack of signatures and zero prefix before recording an ext4 UUID
   and formatting once. It mounts at `/config` through the directory adapter.
2. With B isolated from A and C, the running replica must stream and
   transcode the film, record progress and flush. Reconnect B, check both
   copies have caught up and confirm the same task still serves requests.
3. Require a completed stop and destruction, empty task inventory, clean
   unmount, initiator detach and target withdrawal before demoting A.
   B may then promote. C runs a read-only filesystem check and remounts
   the same UUID from B. It cannot format on this path.
4. Launch a new execution, isolate A, and check the original server,
   library, movie, position, two ranges and software transcode. Restore A,
   check the running task, then tear down in reverse order.
5. With the DRBD devices down, check both backing filesystems and compare
   SHA-256 over every byte of the logical device. The device-specific
   metadata at the end of the backing files is outside the comparison.

This is a planned, offline handover. The primary export is live whenever
its secondary is isolated. The separate quorum test supplies the old
writer check. Neither test establishes that a running workload can
survive losing its current target or its compute node.

### Cleanup

If a trial is interrupted, read its last event and inspect the named
guests first. Do not retry a write, format, seed or promotion to infer
its outcome. The same runner accepts `--cleanup=RUN_ID` in addition to
the confirmation flag and a **fresh** output directory. The service
runner preserves both copies if it cannot prove the consumer and exports
are gone. Check for mounted filesystems, the workload, controllers,
exports and the DRBD roles before acting. A failed trial with an active
consumer needs manual review. Preserve the trial while that review runs.

A successful cleanup-only run records `cleaned` with a null claim. Read
`mode`, `status` and the cleanup disposition together. An interruption
can leave residue on all three guests. Keep all ownership markers intact.

- The service runner checks every guest before removing any disk. If a
  probe fails it keeps both copies. If cleanup then fails on one guest,
  it stops there and lists the remaining guests for inspection.
- The remote block and partition runners attempt cleanup on each guest
  independently. A refusal on one guest can leave residue there while
  another guest removes its disposable backing file. Check each result.

For an interrupted service trial, inspect the following in order.

1. Match the private evidence directory and run ID to each guest's
   `/var/lib/cvl-drbd-proof/id`, the `service` mode and C's
   `/srv/cvl-pilot/trial` if it exists. Confirm the guest boots still
   match. Wait for any timed-out guest verb to release its marker lock.
2. On C, inspect the transient replica unit, its cgroup, the pilot
   containerd task inventory, the generation and any destruction marker.
   Use the pilot owner's normal stop for a live generation. Never infer
   destruction from an absent PID or a timed-out launch. If staging ended
   before any launch, also verify that no replica container was created.
3. Identify the exact export, controller and device by the recorded owner,
   namespace UUID and subsystem name. Only after confirming the workload
   is gone, flush and unmount that configuration filesystem. Check all
   mount namespaces, descriptors, holders and swap. Detach the owned
   controller before withdrawing the export. Require no remaining peer or
   listener and a closed DRBD device. Never force a disconnect.
4. Check the two roles, quorum and link state. Demote a closed primary
   before restoring a partition. Leave any ambiguous disk or diverged
   primary for inspection. Use normal retirement only with both
   destruction markers and the saved playback check. A partially staged
   C needs separate operator cleanup of its own engine, cache and image
   loops, media bind, cgroup and private tree. Verify each path and
   backing before removing it. Do not remove any mount's parent.
5. When no consumer or export remains, use the same service runner's
   cleanup mode. Check each guest for leftover devices, exports, loop
   bindings and state before deleting the disposable guests.

After clean teardown, remove the link and only the disposable guests you
created in the storage lab home. Keep the private media guest separate.

```bash
tools/lab/volume-link.sh down
for slot in c b a; do
  "$lab" stop "cvl-lab-vol-$slot"
  "$lab" destroy "cvl-lab-vol-$slot"
done
```
