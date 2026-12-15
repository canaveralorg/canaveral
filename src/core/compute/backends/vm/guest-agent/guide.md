# Guest agent

`src/core/compute/backends/vm/guest-agent` is the one agent that runs inside a guest, and
`src/core/compute/backends/vm/guest-agent/protocol` is the one protocol it speaks to its node.
This document covers how the agent starts, how the node reaches it and what
it took over from the release 0.9 agent. What it offers, and the frames it
exchanges, are in the [capability contract](../../../../access/capabilities/guide.md).

Nothing here has run in a guest yet. The portable parts have tests, and the
Linux parts are compiled and linted for `aarch64-unknown-linux-musl`,
`aarch64-unknown-linux-gnu` and `x86_64-unknown-linux-gnu`. A guest that the
image builders produce, that starts this agent and that answers its node is
still to be shown.

## Start modes

| Started as | Channel | Used by |
| --- | --- | --- |
| `canaveral-agent ROOT UID GID TARGET` | Standard input and output, one connection | Diagnostics |
| The same with `broker:FD` | Connected Unix streams handed over an inherited socketpair | A supervisor on the same kernel |
| The same with `vsock:PORT`, Linux only | An AF_VSOCK listener that admits the host only | The node of a virtual machine |
| PID 1 without arguments, Linux only | Boots the guest, then starts the `vsock:1024` mode | A [boot bundle](../boot/guide.md) |

The modes share the arguments, checks and capabilities. One agent takes one
transport. The executable reads no environment variable and has no option
that skips the workspace check.

## The vsock channel

The agent listens on port 1024 for any local address and reads each peer's
context ID from the kernel. Only the host, CID 2, gets an answer. Processes
in the guest can connect as well, and every connection enters one kernel
backlog before the agent can check its peer. The agent closes refused ones at
once and keeps accepting while a channel is served, so guests that hold
connections open do not occupy the backlog. Guests that connect faster than
the agent accepts still can, so a node retries a refused connection.

Each admitted connection first receives the agent's generation as eight
big-endian bytes, as in stdio mode. The node then sends Hello with that
generation. The agent serves one channel at a time. The newest connection
that arrives meanwhile waits for the open channel to end and replaces one
that was already waiting. Transfers, terminals and receipts survive between
channels. An agent that starts again has a fresh generation, which refuses a
channel bound to the old one.

The host's CID proves that the peer is on the host side. It does not say
which host process connected. The driver restricts who can open its end; see
[sandboxes](../providers/kvm/README.md).

## Booting a Linux guest

As PID 1 the agent does this once, in order, and refuses the boot at the
first failure:

1. Mount `/proc`, a read-only `/sys`, `/dev` and `/dev/pts`, and require a
   read-only root filesystem.
2. Read `launch.json` from the launch medium. The medium must be an EROFS
   filesystem of its own, mounted `ro,nosuid,nodev,noexec` at
   `/etc/canaveral`. Its virtio serial and its content must both name the
   boot attempt on the kernel command line.
3. Mount bounded tmpfs filesystems at `/tmp` (16 MiB) and `/run` (1 MiB,
   `noexec`) and bring up the loopback interface, which Network streams need.
4. Find the workspace disk by the serial in the launch. Exactly one device
   may carry it. It must have the exact size and no partition, holder or
   mount. Under an exclusive claim on the device, its first and last MiB and
   the btrfs mirror locations must be zero.
5. Compare `mkfs.ext4 -V` with the version line in the manifest, format the
   disk, mount it `nosuid,nodev` at `/workspace`, give it to user and group
   1000 with mode 0700, and check the resulting mount. Formatting and
   mounting use the descriptor that was checked. Formatting discards nothing.
   `mkfs.ext4` and the mount each take the exclusive claim for themselves and
   refuse a device that anything else has claimed, so the agent's own claim
   ends with the scan.
6. Start `/sbin/canaveral-agent /workspace 1000 1000 TARGET vsock:1024` as
   user and group 1000 with no supplementary groups, `no_new_privs`, an
   environment of only `PATH`, and no standard input.

**The host must prove that the workspace disk is new.** The check in step 4 is
a bounded scan and not proof of an empty disk: a disk with data elsewhere, the
expected serial and the expected size is formatted. Every driver that uses
version 3 launches must create the disk's storage exclusively for that one
launch, so that it never adopts storage that already existed, and must check
just before it starts the guest that the storage it attaches is the one it
created. The [launch configuration](../boot/guide.md#launch-configuration)
states the same requirement. No driver does this for version 3 launches yet.

The disk layout and the disk serials are unverified on Firecracker. Its driver
attaches one writable root disk today, while this boot needs a read-only root,
a launch medium and a workspace disk. The boot also relies on the host choosing
each virtio disk's serial, and no test shows that Firecracker allows it. Test
both before the Firecracker driver binds boot bundles.

A refused boot ends PID 1, which panics the kernel. The refusal is printed on
the console. Nothing formats a disk a second time, and nothing falls back to
a shell or to another disk.

PID 1 then only reaps processes the guest orphans. When the agent ends or is
stopped by a signal, PID 1 kills every other process and holds the guest
without starting anything. The node sees the channel close and stops the
machine.
PID 1 proves nothing to the node: a compromised guest kernel controls all of
it, so stopping the machine from the host is the only fence.

The launch carries the target, the boot attempt, the bundle's manifest and
digest, and the workspace's serial and size. It carries no credential. The
formats are in `canaveral_agent_protocol::boot`, and the bundle they describe
is in [Linux boot bundles](../boot/guide.md).

## What a command can do to the agent

Commands and terminals run as the agent's own user, 1000. In release 0.9 the
control agent ran as root in PID 1, out of their reach. Now a command can end
its guest, but it cannot read or take over the node's channel:

| A command tries to | Result |
| --- | --- |
| Kill or stop the agent with a signal | Works. PID 1 sees either and ends the guest. If the agent is continued before PID 1 sees the stop, it was only delayed |
| Slow the agent down: exhaust processes or memory, lower its priority or its resource limits | Works. PID 1 does not see it. An agent that ends as a result ends the guest |
| Trace the agent, or read its memory or descriptors under `/proc` | Refused. The agent marks itself non-dumpable before it serves, which leaves both to root. Its arguments and status stay readable |
| Use the node's connection | Refused. No command inherits a descriptor of the agent |
| Connect to the agent's port | Refused by the peer's context ID |
| Signal or trace PID 1 | Refused. PID 1 runs as root |
| Read or write another command's files, terminal or memory | Works. All commands share one user |

The node must therefore treat each of these as the loss of the guest and stop
the machine: a channel that closes and does not come back, and a channel that
does not answer Ping within the [idle deadline](../../../../access/capabilities/guide.md#driver), also
when the machine itself still runs.

**Open: a separate user for commands.** It would keep signals and resource
limits from reaching the agent. It is not a small change. The agent would have
to keep the privileges to switch users, to signal processes of the other user,
and to create, read and replace files owned by it, while it now starts with
none and refuses to run as anyone but the one configured user. The same agent
also runs where a supervisor gives it a single user. Nobody has decided whether
the gain is worth a privileged agent; the question is listed under [open
decisions](../../../../../../docs/architecture.md#open-decisions).

## Release 0.9 agent

Release 0.9 had a second agent (`crates/guest-agent`), its protocol
(`crates/guest-protocol`), and a Node worker that the `seven-agent` service
ran in guests. All three are removed and stay readable at tag `v0.9.0`. This
table lists what they did that this agent did not, and what became of it.

| Release 0.9 behaviour | Now | Reason |
| --- | --- | --- |
| AF_VSOCK listener on port 1024 for the host only | Ported | It is how a node reaches an agent in a virtual machine. It now keeps the target across connections |
| PID 1 boot: kernel mounts, launch medium and nonce checks, tmpfs bounds, loopback | Ported | Boot bundles need it. `/dev/pts` is new, because terminals need it |
| Workspace disk: discovery by serial, blank check, one format, verified mount | Ported | The agent requires a workspace that is its own mount. The checks protect a disk that holds data |
| Drop to user 1000, orphan reaping, kill and hold when supervision ends | Ported | The agent now runs as that user too. In 0.9 it served as root; see [what a command can do to the agent](#what-a-command-can-do-to-the-agent) |
| Boot manifest and launch formats, canonical bytes and digest | Ported as version 3 | One crate describes both ends. The second data port, the egress policy, the lease binding and the disk overhead are gone |
| `mkfs.ext4` version check | Ported | It guards the one destructive step |
| Frames and messages of protocol 1 (1 MiB frames, `exec`, `credit`, `receipt`) | Dropped | Replaced by the [capability frames](../../../../access/capabilities/guide.md#node-to-guest) with negotiation, streams and flow control |
| One session for each boot | Dropped | The node reconnects to the same generation |
| Second vsock port and nonce handshake for file data | Dropped | Files use the same channel |
| Lease, member and revision binding, `renew` and expiry inside the guest | Dropped | The daemon holds leases. The host's watchdog deadline fences a node that lost its daemon, and the guest cannot be trusted to fence itself |
| One command at a time, with every guest process killed after each | Dropped | Commands and terminals run concurrently, each in its own process group. A process that leaves its group lives until the guest stops |
| Public HTTPS egress through a loopback `CONNECT` proxy | Dropped | [Workload networks](../../../../networking/workloads/guide.md) decide egress on the node |
| Preview service mode | Dropped | Routes and Network streams reach a guest's ports |
| Shell, Git and Node version probes at boot | Dropped | The manifest's digest fixes the root filesystem. The boot bundle recipe still records the versions |
| Fixed `HOME`, `TMPDIR` and npm directories in the workspace | Dropped | The caller passes a command's environment |
| Workspace on tmpfs | Dropped | It was the first 0.9 launch version |
| File steps with their own replay journal and second digest | Dropped | Files already confines paths, verifies digests, publishes atomically and keeps receipts |
| Accessibility tree over AT-SPI on Linux | Not ported | No agent offers Accessibility yet. The reader needs a dynamically linked glibc build and a desktop session, which the static agent does not have. Start from `v0.9.0` when the capability is added |
| Node worker, `seven-agent` service and its cloud-init provisioning | Dropped | One agent in Rust serves every platform |
| Linux namespace supervision fixture | Dropped | It drove the removed supervisor. A guest boot replaces it as evidence |
| Node X11 and AT-SPI desktop bridge (`VirtualMachines/GuestHelpers`) | Dropped | Read it at `v0.9.0` when Accessibility is added |
