# Canaveral OS

Canaveral OS is the dedicated-node route of
[installation and updates](../../docs/architecture.md#installation-and-updates): a
small, read-only Linux that Canaveral controls and replaces as a whole.
canaverald itself stays portable to any supported host; the OS adds a guaranteed
platform and control over boot, updates and configuration.

What exists today in [`src/os/`](.) is a prototype. It proves the A/B update
and rollback mechanism on Debian 13 arm64. It is not a product image: it is
unsigned, untrimmed, has a lab shell and does not run canaverald.

## Direction

Decided by the owner on 22 December 2026
([D126](../../docs/architecture.md#decision-log)):

- **Aim:** an alternative to Talos that needs no Kubernetes.
- **Base:** trimmed Debian 13 (trixie) packages. They provide the kernel,
  systemd and security updates on x86_64 and arm64 from one source, and the
  engines for later add-ons.
- **Build:** [mkosi](https://github.com/systemd/mkosi) assembles the image
  from packages. No from-source distribution toolchain, and no kernel of our own.
- **Size:** as small as possible. The image starts the machine, reaches the
  network, runs canaverald, updates itself and installs runtimes. Everything
  in it needs a reason tied to one of those.
- **Runtimes:** none built in, not even containers. An operator chooses them
  per node, and each arrives as a signed `systemd-sysext` add-on versioned with
  the OS. See [runtimes](../../docs/architecture.md#runtimes).
- **Control:** management only through canaverald, with no SSH, getty, shell or
  package manager. The prototype keeps a serial shell for the lab.
- **First program:** systemd. canaverald is a separate service without
  privileges.
- **Updates:** `systemd-sysupdate` writes each release into the inactive root
  slot and adds its unified kernel image (UKI). systemd-boot boot counting
  trial-boots it and falls back on failure.

Not pursued:

| Option | Why not |
| --- | --- |
| Talos | It and Canaveral would both control the machine: its own `machined` starts it and owns its disks, network and updates. Talos is no longer only for Kubernetes: it has [a hypervisor](https://www.siderolabs.com/talos-hypervisor) based on KVM, a release candidate on 22 December 2026, and version 1.15 can be configured without Kubernetes. It has no systemd. |
| Fork of Talos with Kubernetes removed | The same work as an OS of our own, plus a rebase on every upstream release. |
| Buildroot | Tested on 22 December 2026 in [`buildroot/`](buildroot/README.md). It works and is the smallest, but drivers, engines and security fixes would all be ours to track. That build stays only until its boot from memory runs on the Debian image. |
| Debian with a kernel of our own | Smaller, but we would track kernel security fixes ourselves. |
| Flatcar | A/B and sysext exist, but changing its core needs its Gentoo-based SDK. |
| Fedora or CentOS bootc | ostree deployments instead of per-node extensions, and a second distribution family next to the Debian guest images. |
| NixOS, Ubuntu Core | No signed-slot and verity model; snap store dependency. |

## Layout

| Partition | Label | Contents |
| --- | --- | --- |
| ESP | `esp` | systemd-boot and one UKI per installed release in `EFI/Linux/` |
| Root slot A | `canaveral_<version>` | Read-only erofs root of a release |
| Root slot B | `_empty` until the first update | The other release |
| State | `canaveral-var` | `/var`: identity, credentials, receipts, workload data. Never replaced by an update. |

Each UKI carries `root=PARTLABEL=canaveral_<version>` on its kernel command
line, so a kernel only boots its own root. Signing the UKI will make that
binding tamper-proof. The partition layout is fixed when the image is
installed; the prototype writes it at build time.

## Release and update

A release is a version number, a root partition image and a UKI built from
the same configuration:

```sh
mkosi --image-version=2 build   # canaveral_2.root-arm64.raw, canaveral_2.efi
```

The node's `/usr/lib/sysupdate.d/` transfers fetch both from a static mirror
with a `SHA256SUMS` index:

1. The root image goes into the slot that does not hold the booted release
   (`ProtectVersion=%A`).
2. The UKI is installed as `canaveral_<version>+3-0.efi`: three boot tries.
3. On reboot systemd-boot picks the newest entry and decrements its counter.
4. `canaveral-health.service` runs before `boot-complete.target`. If it
   passes, `systemd-bless-boot` renames the UKI to `canaveral_<version>.efi`
   and the release is committed. If it fails, `FailureAction=reboot` reboots
   and uses another try.
5. When the tries run out the entry becomes `canaveral_<version>+0-3.efi`,
   sorts last, and systemd-boot boots the previous release without help
   from userspace.

The sysupdate timers Debian enables are disabled in the image: the control role
decides when a node updates and reboots, after a drain, as
[the architecture](../../docs/architecture.md#installation-and-updates) describes.

## Lab

The lab runs nodes as QEMU/KVM virtual machines inside a Debian 13 Lima VM
with nested virtualization. It runs on an Apple silicon Mac with an M3 or
later chip; the scripts inside the lab VM also run on any arm64 Linux host
with KVM.

```sh
tools/lab/os/lab-vm.sh create          # on the Mac
limactl shell canaveral-os-lab                   # then, inside the lab VM:
sh /src/tools/lab/os/build.sh 1
sh /src/tools/lab/os/build.sh 2
sh /src/tools/lab/os/build.sh 3 --broken
sh /src/tools/lab/os/scenario.sh
tools/lab/os/lab-vm.sh delete          # on the Mac, when done
```

`build.sh 3 --broken` builds a release that is identical except that its
health probe fails. `scenario.sh` installs release 1 on a fresh node, writes a
marker to `/var`, updates to 2, then to 3, and fails unless every check below
holds.

## Dev loop

The dev loop is for iterating on canaverald and on the OS userspace together,
without rebuilding disk images or rebooting VMs. It runs the image's `dev`
profile as a `systemd-nspawn` container inside the lab VM:

- The lab VM builds `canaverald` and the `canaveral` CLI from the source
  checkout, which is mounted read-only at `/src`. The Rust toolchain that
  `rust-toolchain.toml` pins, the Cargo cache and the build output stay on the
  lab disk.
- The two binaries are bind-mounted read-only at `/usr/lib/canaveral-core`,
  where the installer puts them on other Linux hosts. The image's root is
  read-only, so nothing runs `canaverald install` here. The dev unit repeats
  the service account, hardening and paths of the unit the installer writes.
- The image stays read-only under a throwaway overlay (`--volatile=overlay`).
  canaverald's state and the CLI session are bind mounts on the lab disk.
- canaverald runs with its default roles: it owns the API and state and
  reports the inventory of its host. The container has no `/dev/kvm` and no
  Canaveral hypervisor package, so it starts no VM. If a later version needs
  KVM, do not bind-mount the lab's nodes: the image's
  `static-nodes-permissions.conf` chgrps `/dev/kvm` to the container's `kvm`
  group, which changed the shared node's group in the lab VM and locked the VM
  lane out of KVM.

The `dev` profile (`src/os/mkosi.profiles/dev/`) adds debug tools,
`canaverald-dev.service`, its configuration and its service account to the
product image. It is never shipped.

From the Mac, with the lab VM created once (`src/os/dev lab`, which
also updates an existing lab's packages). The wrapper refuses a lab VM that
mounts a different checkout at `/src`.

```sh
src/os/dev                # build canaverald, restart it, print its status
src/os/dev os             # rebuild the dev image and reboot the container
src/os/dev status         # canaverald's local status
src/os/dev logs           # canaverald's journal
src/os/dev sh CMD...      # run a command in the container
src/os/dev cli ARGS...    # run the canaveral CLI against the local API
src/os/dev reset          # stop, delete canaverald's state and the CLI session
src/os/dev vm             # full lane: build releases 1-3, run the A/B scenario
```

The API needs an operator account. To create one on a new state directory:

```sh
src/os/dev sh install -m 0600 \
  /var/lib/canaveral-core/operator-setup.token /root/setup.token
src/os/dev cli setup --display-name Operator --credential-file /root/setup.token
src/os/dev cli login ACCOUNT_ID    # the id that setup printed
```

Changes to the kernel, initrd, partitions, boot or updates still need the full
VM lane. The container has no slots, and it masks the `/var` and ESP mounts
and the health probe.

The dev loop with the Rust canaverald has not been run yet. The release 0.9
dev loop surfaced these findings on 3 December 2026, which still apply to the
image:

- **Debian package scripts enable libvirt's TCP and TLS sockets.** The image
  no longer contains libvirt. A package that enables a network listener needs
  an entry in `mkosi.finalize` and in the preset. The preset matters because a
  first boot with a writable `/etc` reapplies presets.
- **mkosi does not install Debian `Recommends`.** QEMU needed `ipxe-qemu` for
  its virtio network ROM. The product image must list every runtime
  dependency.

The dev container does not test the installer or the product image's boot, so
it is not acceptance evidence.

## Evidence

Lab run on 3 December 2026, on an Apple M4 Max running a Lima vz VM (Debian
13, systemd 257, QEMU 10.0, edk2 without Secure Boot) with one 2-vCPU, 2 GiB
node. `scenario.sh` passed:

| Step | Observed |
| --- | --- |
| Install release 1 | Booted from `canaveral_1`, `/var` on `canaveral-var`, root read-only, health probe passed, sysupdate timers disabled |
| Update to 2 | sysupdate wrote slot B and staged `canaveral_2+3-0.efi` (checked before the reboot); the trial boot passed its probe and `systemd-bless-boot` renamed it to `canaveral_2.efi`; the `/var` marker survived |
| Update to broken 3 | sysupdate replaced release 1 in slot A, protecting the running 2. Release 3 was staged as `canaveral_3+3-0.efi`, booted 3 times (counted from its kernel command line) and failed its probe each time; systemd-boot then booted release 2 by itself, the entry was left as `canaveral_3+0-3.efi`, and the `/var` marker survived |

Sizes: the root slot is 2 GiB with about 200 MB of erofs data, and the UKI is
147 MB. The prototype downloads the full uncompressed slot image on update;
zstd reduces it to about 160 MB.

## Gaps

None of the following is implemented or verified:

- **Signing and integrity:** UKIs are not signed, the root has no dm-verity,
  Secure Boot is off and `SHA256SUMS` is not signed (`--verify=no`). Signing
  out-of-tree modules such as NVIDIA's requires a kernel built with
  Canaveral's key.
- **TPM:** no measured boot, no TPM-sealed `/var` encryption, no attestation.
- **Runtimes:** no `systemd-sysext` add-ons, and no way to choose one for a
  node.
- **canaverald:** not in the product image; only the dev profile runs it, from
  a source checkout. The installer writes to `/usr/lib`, which is read-only
  here, so the image build must place the binaries, unit and service account.
  The health probe checks the slot layout only; workload, KVM and GPU probes are open.
- **Control role:** it drives no rollout, drain, commit after reconciliation
  or admission fence. Updates are started by hand in the lab.
- **Installer:** no installer or disk confirmation; the lab copies the built
  disk image.
- **Untested failure paths:** an update interrupted mid-write, a kernel or
  initrd that hangs or panics before the health probe, a full ESP, and power
  loss during the blessing rename. Only a probe that fails cleanly was tested.
- **Platforms:** arm64 in a VM only. x86_64, real firmware, GPUs, NICs and
  disks are untested.
- **Efficiency:** uncompressed downloads, no delta updates, a 147 MB UKI with
  a generic initrd, and Debian packages are not pinned to a snapshot.
- **Product shape:** the image still has a serial root shell, bash and dpkg
  metadata.
