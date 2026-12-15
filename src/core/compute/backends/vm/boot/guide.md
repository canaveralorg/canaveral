# Linux boot bundle

A boot bundle is what a node needs to boot a Linux guest directly: a kernel,
an initrd that holds the bootstrap, a read-only root filesystem that holds
the [guest agent](../guest-agent/guide.md), and a manifest that pins them.
`src/core/compute/backends/vm/boot` assembles bundles and contains the bootstrap. The
manifest and launch formats are in `canaveral_agent_protocol::boot`.

The assembler, the formats and the agent's boot decisions have portable
tests. Booting a bundle with the current agent has not been shown, and no
node writes a launch medium yet.

## Bundle contract

`canaveral_agent_protocol::boot::Manifest` is the schema. All fields are
required and unknown fields and duplicate tool names are refused.

| Field | Value |
| --- | --- |
| `version` | `3` |
| `id`, `revision` | Printable ASCII of at most 128 bytes, and a positive safe integer |
| `arch` | `arm64` |
| `kernel`, `initrd`, `rootfs` | `{path,sha256,size}`: a relative path of ASCII letters, digits, dot, underscore, hyphen and slash without empty, dot or dot-dot parts; a lowercase SHA-256; a size in bytes |
| `commandLine` | The trusted base arguments, at most 1993 printable ASCII bytes without quotes, a standalone `--` or a `canaveral.launch=` argument |
| `agentVsockPort` | `1024` |
| `protocol` | The frame version of the agent in the bundle, now `2` |
| `toolVersions` | The first version line of each recorded tool, at most 128 printable ASCII bytes. `mkfsExt4` is required: the agent compares it before it formats the workspace |

The launcher appends exactly 54 bytes to `commandLine`: a space,
`canaveral.launch=` and a UUID. With the trailing NUL the maximum is ARM64's
2048 bytes. The arguments must contain `root=/dev/vda rootfstype=erofs ro`,
each exactly once, with no other `root=` or `rootfstype=` and no `rw`. The
manifest is invalid otherwise, and the bootstrap applies the same rule to the
kernel command line.

The kernel is an **uncompressed ARM64 Linux Image**, not EFI, PE, bzImage or
gzip. The root filesystem is read-only EROFS. Neither the schema nor a
matching digest proves that a kernel or filesystem boots.

The bundle's digest is the lowercase SHA-256 over the manifest's canonical
bytes: UTF-8 JSON without a byte order mark, whitespace or final newline,
with the keys of every object sorted by byte, integers in plain decimal, and
only quote and backslash escaped in strings. The
[known bytes](../guest-agent/protocol/tests/fixtures/boot-manifest-v3.json)
and their [digest](../guest-agent/protocol/tests/fixtures/boot-manifest-v3.sha256)
are the compatibility target for another implementation. The launcher
verifies each artifact's size and digest from storage that nobody else can
write.

Versions 1 and 2 belong to the removed release 0.9 agent and are refused.

## Launch configuration

For each boot the launcher creates a fresh boot attempt UUID and:

- appends `canaveral.launch=<boot attempt>` to the kernel arguments;
- attaches the root filesystem read-only as the first virtio disk;
- attaches a fresh EROFS launch medium, read-only, whose filesystem UUID is
  the boot attempt and whose virtio serial is the first 20 hex digits of it;
- attaches one new blank disk for the workspace, whose virtio serial is the
  first 20 hex digits of another fresh UUID;
- gives the guest an AF_VSOCK device.

The medium holds one file, `launch.json`, owned by root with mode 0400 in a
root directory with mode 0700, of at most 16 KiB:

```text
{version: 3, target, bootAttempt, bundleDigest, manifest, workspace: {serial, bytes}}
```

`target` is the identity the agent answers for. `workspace.bytes` is the exact
size of the disk, a multiple of 4096 and at least 16 MiB.

The launcher must create the workspace disk's storage exclusively for this
launch and never adopt storage that already existed. Just before it starts the
guest it must check that the storage it attaches is the one it created. The
guest cannot replace this: it finds the disk by a serial and size the launcher
chose, scans a few MiB where filesystems keep signatures, and formats a disk
whose data lies elsewhere.

The agent recomputes the manifest's digest and refuses a launch whose digest,
boot attempt or medium differs. The file holds no credential. Commands in the
guest cannot read it, which protects the configuration from them and not from
the guest's root.

These checks bind the parts of one launch together. They do not attest which
kernel or root filesystem is running, and the launcher remains trusted. Never
put a launch into a bundle.

The root filesystem provides `/proc`, `/sys`, `/dev`, `/tmp`, `/run`,
`/workspace` and `/etc/canaveral` as empty directories owned by root. What
the agent does as PID 1 is in [booting a Linux guest](../guest-agent/guide.md#booting-a-linux-guest).
A boot attempt is used once. After a failure the launcher creates a new one
with a new workspace disk.

## Operator kernel/rootfs build contract (construction remains external)

The [experimental Linux guest builder recipe](../../../../../../tools/build/linux-guest-builder/README.md)
provides a bounded disposable Lima builder, a committed minimal arm64 kernel
fragment, diagnostic-only init, signed upstream input checks, Debian snapshot
rootfs construction, native macOS erofs-utils construction and immutable
installation. It feeds the existing assembler and preflight below. Its pins are
experimental operator choices, not production trust decisions; successful
construction does not close native acceptance or production signature gates.

A release builder must supply all these inputs, without defaults: Debian snapshot timestamp and signed Release digest/trust root; exact arm64 package versions and SHA256 values for bash, coreutils, git, ca-certificates, e2fsprogs and transitive packages; official Node `v24.11.0` linux-arm64 tarball SHA256 and signature verification material; Rust `1.99.1` toolchain/target archive SHA256 values; kernel source version/archive SHA256, committed config and patch digests; EROFS tool version/digest; bootstrap source/digest and trusted configuration-medium contract. Unknown checksums are **required inputs**, not placeholder pins or floating defaults. Fixture version values in unit tests are synthetic, never release inputs.

1. In an isolated authorized release builder, verify the pinned Debian snapshot metadata and every package digest before extracting packages into a fresh staging root. Do not install packages at boot. Include /bin/sh, Git, CA certificates and all shared libraries. Fix locale, timezone, file order, ownership and SOURCE_DATE_EPOCH to explicit release inputs.
2. Verify the official pinned Node tarball; extract Node to `/usr/local/bin/node` with its support files. Run separate argv probes and check each exit code and expected version. A compound shell command's final status is not proof that all tools work.
3. Build `canaveral-agent` from the public source revision and Cargo.lock using Rust 1.99.1 and `aarch64-unknown-linux-musl`, `--locked --release`. Verify the resulting ELF is static; copy it as `/sbin/canaveral-agent`. No Python production daemon or host executable bridge belongs in this root.
4. Build the pinned minimal kernel with virtio MMIO/PCI, virtio block, virtio vsock transport, EROFS, ext4, tmpfs, procfs, sysfs, devtmpfs and devpts **built in**, plus the selected architecture/console/bootstrap requirements. Include loopback TCP and `openat2`, which the agent needs for Network streams and path confinement. Produce uncompressed `arch/arm64/boot/Image`. EROFS root must be mounted `ro`. The agent formats only the disk its launch names.
5. Precreate mount points and uid/gid 1000 metadata; assemble deterministic EROFS using the pinned tool and fixed metadata. If needed, produce a deterministic bootstrap initrd from audited source. Keep per-launch configuration external to hashed artifacts. Package no private credentials, retained disks or parent repository history.
6. Record artifact paths, actual byte sizes and computed hashes, exact kernel command line and all tool pins in the manifest. Canonicalize and compute image.digest. Publish only after a separate authorized run in which a guest boots the bundle and its agent answers the node.

## Bounded local authoring

`canaveral-boot-bundle assemble --recipe FILE --inputs DIR --output NEW_DIR` consumes an operator-built uncompressed ARM64 Linux Image, EROFS rootfs and static AArch64 bootstrap ELF. Authoring requires a Unix host; Windows binaries refuse the operation explicitly. It never executes these files, probes tools, downloads packages, builds a kernel/rootfs or verifies package signatures. Provenance declarations are required evidence fields; they do not establish signature trust, the transitive package closure or rootfs contents.

The recipe is strict JSON (at most 1 MiB): duplicate keys at every depth and unknown fields are errors. Required top-level fields are `version=2`, `id`, `revision`, `commandLine`, `toolVersions` (exactly `shell`, `git`, `node` and `mkfsExt4`: the first line each tool printed, where shell is `canaveral-shell-v1` and Node is `v24.11.0`), `epoch` (unsigned 32-bit seconds), `kernel`, `rootfs`, `bootstrap`, `provenance`. Each artifact is `{path,sha256,size}` with the manifest's relative path and lowercase SHA256 rules. Bounds are kernel 256 MiB, rootfs 8 GiB, bootstrap 64 MiB. Root arguments must include exactly one each of `root=/dev/vda rootfstype=erofs ro` and no `rw`. All release digests must come from the operator; synthetic test pins are not release inputs.

Every provenance pin is `{identity,sha256}`: a nonempty trimmed printable ASCII identity (up to 512 bytes) and an explicit lowercase SHA256. `provenance` requires:

- `debian`: `{snapshot,release,signingKey,signature,packages}`. Snapshot is `YYYYMMDDTHHMMSSZ`; the three metadata/trust fields are pins. `packages` is a nonempty pin array with identities `package=exact-version:arm64` (or `:all`), including bash, coreutils, git, ca-certificates and e2fsprogs. Operators must enumerate and verify all transitive packages independently.
- `node`, `nodeSignature`, `nodeSigningKey`: pins, with Node identity exactly `node-v24.11.0-linux-arm64.tar.xz`.
- `rust`: pin array containing the host `rust-1.99.1-<host>.tar.xz` toolchain archive and `rust-std-1.99.1-aarch64-unknown-linux-musl.tar.xz` target archive.
- `kernelSource`, `kernelConfig`, `erofsTool`, `bootstrapSource`: pins identifying exact versions/source revisions and content. Bootstrap source evidence must include its Cargo.lock. `kernelPatches` is an explicit pin array, empty only when no patches apply. Duplicate identities within arrays are rejected.

The assembler walks input/output ancestry with no-follow directory descriptors, rejects traversal, symlinks, nonregular files and artifact hardlinks, and requires directories controlled by root/current uid without group/other write access (root-owned sticky ancestors allowed). Use real absolute paths: resolve macOS `/tmp` or `/var` aliases yourself. Inputs and directory entries must stay under the trusted operator's control during assembly; same-user malicious filesystem mutation is not an isolation boundary. It streams bounded copies, compares descriptor identity/change metadata and exact hashes, then rehashes staged copies. Header checks reject malformed ARM64 Image, EROFS and ELF data; EROFS header checks are not a filesystem verifier or mountability proof. Bootstrap must be little-endian ELF64 AArch64 ET_EXEC, with bounded program headers, an executable entry segment and no PT_INTERP or PT_DYNAMIC. Build a static non-PIE MUSL executable for this contract.

Output contains `Image`, `rootfs.erofs`, `initrd.cpio`, canonical `manifest.json`, no-newline `image.digest`, and normalized `recipe.json`. The manifest type and its digest come from `canaveral_agent_protocol::boot`. The uncompressed newc archive has sorted entries `dev`, `etc`, `etc/canaveral`, `init`, `newroot`, `proc`, `sys`, then trailer; uid/gid 0, fixed inode sequence, explicit epoch, directory mode 0700, init mode 0500, zero padding and a 512-byte archive boundary. Identical pinned input bytes and recipe produce identical artifact bytes across source paths and umasks. This is artifact assembly determinism, not distro build reproducibility.

Files are flushed, then a private staging directory is published atomically using rename-without-replacement, and the parent is flushed. Existing outputs, including incomplete directories, are never adopted/replaced. Error cleanup removes only known files in the owned staging directory. A crash may leave private staging; there is no scavenger or automatic recovery. If publication succeeds but the final directory flush fails, the command reports an error and leaves the complete output in place for operator inspection. Mode 0400 does **not** set filesystem immutable flags: separate authorized operator installation and helper admission are still required.

## Read-only production-input preflight

The [wrapper](../../../../../../tools/build/verify-linux-boot-inputs.mjs) invokes the Rust `verify-inputs` command with locked, offline dependencies and at most two Cargo jobs:

```sh
node tools/build/verify-linux-boot-inputs.mjs \
  --recipe /private/build/recipe.json \
  --inputs /private/build/inputs \
  --evidence /private/build/evidence.json
```

The argument order shown is required. Rust/toolchain and cached dependencies must already be installed; the wrapper does not provision them. Evidence is strict JSON `{"version":1,"files":[{"role":"debian.release","path":"Release","size":123}]}`. This fragment illustrates one entry only: enumerate every provenance pin using dotted roles and zero-based indices, such as `debian.signingKey`, `debian.packages[0]`, `node`, `nodeSignature`, `rust[0]`, `kernelSource` and `kernelPatches[0]`. Paths are relative to inputs, sizes are exact bytes and hashes come from the recipe. Missing, duplicate or unknown roles fail. Kernel/rootfs/bootstrap artifacts are also checked against recipe hashes and bounded format rules.

Exit zero proves local byte equality only. JSON reports recipe/evidence digests, checked file count and `localDigestsVerified: true`; `cryptographicSignaturesVerified`, `debianTransitiveClosureVerified` and `productionBuildReady` remain **false**. Matching key or signature file bytes does not verify a signature. Review `missingBuildInputs` and independently authorize trust roots, signature validation, package closure, reproducible construction and native boot acceptance. No output bundle is assembled or installed by preflight.

Wrapper fixtures establish argv/error handling only, not execution of Rust validation or production readiness. Report actual Rust check results separately for the delivered revision.

## Minimal bootstrap source and handoff

`canaveral-bootstrap` refuses non-Linux or non-PID1 invocation before privileged effects. Linux PID1 uses direct libc syscall interfaces, no shell or utility execution, no device formatting and no fallback shell. It mounts temporary proc/sysfs/devtmpfs, requires one canonical nonnil `canaveral.launch` UUID and the root arguments above, then mounts `/dev/vda` as read-only EROFS at `/newroot`. Rootfs mountpoints must already exist as root-owned nonsymlink directories.

Discovery scans at most 256 block entries per pass, for at most 200 passes separated by 10 ms. Selection requires exactly one whole block device, distinct from root, with EROFS superblock UUID equal to the full bootAttempt and sysfs serial equal to its first 20 lowercase UUID hex digits, as `mkfs.erofs -U` sets it. It never assumes `/dev/vdb`. The filesystem root is mounted at future `/etc/canaveral` with `ro,nosuid,nodev,noexec`, then checked for uid 0, mode 0700 and the selected device.

Handoff unmounts temporary dev/sys/proc, changes cwd into the future root, moves that root mount to `/` with MS_MOVE (retaining its nested launch mount), chroots into the moved root, changes cwd to `/`, and execs `/sbin/canaveral-agent` without arguments and with an empty environment as PID1. The agent remains responsible for mounting its own proc/sys/dev and validating launch.json. No old-root directory descriptor is retained; initramfs storage is not recursively reclaimed by this bounded bootstrap. Errors terminate PID1; they never continue into a shell. These source-level properties and cross-compilation do not establish native handoff acceptance.

Header layouts were checked against official Linux [EROFS definitions](https://github.com/torvalds/linux/blob/master/fs/erofs/erofs_fs.h), [ELF definitions](https://github.com/torvalds/linux/blob/master/include/uapi/linux/elf.h) and [ARM64 Image definitions](https://github.com/torvalds/linux/blob/master/arch/arm64/include/asm/image.h).

## Verification

Ordinary tests decode the initrd independently, compare assembly output across
source paths and umasks, refuse invalid recipes, headers, links and existing
output, and cover the manifest, launch, nonce, device selection, mount and
blank-disk decisions. The Linux system calls are compiled and linted for the
musl target and are not executed by any test.

The release 0.9 agent booted bundles of the earlier versions in experimental
runs, recorded in the [native evidence record](https://github.com/seventwo-studio/canaveral/blob/v0.9.0/coordination/native-acceptance/README.md).
That evidence does not carry over to the current agent.
