# Canaveral OS on Buildroot (test)

A test, started on 22 December 2026 at the owner's request, of building
[Canaveral OS](../README.md) with [Buildroot](https://buildroot.org) instead of
Debian packages and mkosi. It does not change the proposed direction in
[`src/os/README.md`](../README.md#decision); that choice stays with the owner
and is made from what this test shows.

The test keeps the image contract and changes only how the image is built:
the same partition layout, labels and partition types, the same erofs root
slots and unified kernel images (UKIs), the same `systemd-sysupdate`
transfers, systemd-boot boot counting, health probe and `/var` state
partition. The rootfs overlay is `src/os/mkosi.extra` itself, so both builds
share one copy of those files, and the outputs have the names the mkosi
build gives them. The lab's [`scenario.sh`](../../../tools/lab/os/scenario.sh)
runs the same steps on either build. It needed small changes to cope with the
newer systemd, listed under [findings](#findings).

## Layout

| Path | Contents |
| --- | --- |
| `external.desc`, `Config.in`, `external.mk` | The `BR2_EXTERNAL` tree `CANAVERAL_OS` |
| `configs/canaveral_aarch64_defconfig` | Generic arm64 UEFI machine |
| `configs/canaveral_x86_64_defconfig` | Generic x86-64 UEFI machine |
| `board/common/kernel.config` | Kernel fragment added to the architecture's default configuration |
| `board/x86_64/kernel.config` | Kernel fragment for common x86-64 hardware |
| `package/canaveral-core/` | canaverald and the CLI from a published release |
| `scripts/post-build.sh` | Writes `IMAGE_VERSION`, makes `/efi` and points the sysupdate transfer at this architecture |
| `scripts/post-image.sh` | Checks that the kernel has every option its fragments ask for, then builds the UKI, the root slot image, the ESP and the GPT disk with genimage |
| `scripts/ram-init` | First program of the [RAM layout](#the-ram-layout): mounts the root from memory |
| `board/ram/` | Finds the partitions on the booted disk, and stops a node that does not use its state |

The layout follows Home Assistant OS, the largest Buildroot-based appliance:
one external tree, a generic defconfig per architecture rather than per
board, and shared kernel fragments.

How the pieces map:

| Piece | mkosi build | Buildroot build |
| --- | --- | --- |
| Packages | Debian 13 binaries | Built from source by Buildroot 2026.11, pinned by commit |
| C library | Debian glibc | glibc from Buildroot's own toolchain |
| Kernel | Debian `linux-image-arm64` with a generic initrd | The arm64 default configuration and `kernel.config`, booted with no initrd |
| Root | erofs, lz4hc, written by systemd-repart | erofs, lz4hc, written by Buildroot |
| UKI | mkosi | `ukify` with the systemd-boot stub Buildroot built |
| Disk | systemd-repart from `mkosi.repart` | genimage, from the layout in `post-image.sh` |
| Presets | The shared preset, and `mkosi.finalize` | The shared preset, applied by Buildroot with `systemctl preset-all` |
| `/var` | ext4 state partition from `/etc/fstab` | The same, populated on first boot from Buildroot's `/var` factory |

## Run it

In the [lab VM](../README.md#lab):

```sh
sh /src/tools/lab/os/buildroot-build.sh 1
sh /src/tools/lab/os/buildroot-build.sh 2
sh /src/tools/lab/os/buildroot-build.sh 3 --broken
CANAVERAL_OS_RELEASES=~/canaveral-os/releases-buildroot-arm64 \
  sh /src/tools/lab/os/scenario.sh
```

The first build makes the toolchain and every package and takes about
20 minutes on 8 vCPUs. Later releases reuse the build and repeat only the root, UKI and
disk steps, and reinstall `canaveral-core`. After
removing a package or an overlay file, delete the output directory: Buildroot
leaves its files in the target tree. The build tree, downloads and Buildroot itself stay in
`~/canaveral-os/` on the lab disk.

For x86-64, build with `CANAVERAL_OS_DEFCONFIG=canaveral_x86_64_defconfig`.
Its releases go to `~/canaveral-os/releases-buildroot-x86-64/`, and
[`x86-boot.sh`](../../../tools/lab/os/x86-boot.sh) boots one under emulation
from an NVMe disk with an Intel e1000e NIC and waits for its NIC and its probe.

## The RAM layout

`CANAVERAL_OS_LAYOUT=ram` builds a second layout, a test the owner asked for
on 22 December 2026. The whole release is one UKI: its initramfs holds the
erofs root, [`ram-init`](scripts/ram-init) mounts it from memory and hands
over to systemd. It boots from the network, a USB stick or a disk. The A/B
layout stays the default.

| Started from | Its command line says | `/var` | After a reboot |
| --- | --- | --- | --- |
| Network, with `canaveral-ram-net_VERSION.efi` | `canaveral.state=none` | Memory | The node starts from nothing |
| The `.usb.raw` image | `canaveral.state=none`, from an add-on | Memory | The node starts from nothing |
| The `.raw` image on a disk | `canaveral.state=disk`, from an add-on | The `canaveral-var` partition | State is kept |
| Anything else | Neither | None | The node stops |

**A node never picks between them by itself.** It mounts no disk unless told to,
even one that holds an installed Canaveral OS. The release file itself says
nothing about state. Each image's boot partition has an add-on in
`loader/addons/` that systemd-boot's stub adds to the command line of every
release started from it, and the disk image's add-on also mounts the state
partition. A network boot reads no add-ons, so it has its own copy of the
release.

**An installed node stops in emergency mode instead of starting blank** when
its state partition is missing, its add-on is missing, or both are.
[`state-check`](board/ram/state-check) decides the last two before any ordinary
service starts. It reads only the command line, so nothing depends on which
disks or firmware variables the node finds.

**The state comes from the disk the node was started from.** Labels alone
would also match a second installed disk or a USB stick. A udev rule in
[`board/ram`](board/ram/61-canaveral-boot-disk.rules) names the partitions on
the disk whose boot partition systemd-boot recorded, and the add-on mounts only
those. This relies on unique partition UUIDs, so an installer must not leave
two disks with the same ones. The A/B layout still finds its partitions by
label.

There are no root slots. An update adds one UKI to the boot partition, and
boot counting, blessing and fallback work as in the A/B layout. Releases are
named `canaveral-ram_VERSION`, so neither layout installs the other's from a
shared mirror. The health probe checks that the root is the in-memory image and
comes from the same release as the kernel, and that `/var` and `/efi` are where
the command line says.

```sh
export CANAVERAL_OS_LAYOUT=ram
sh /src/tools/lab/os/buildroot-build.sh 1
sh /src/tools/lab/os/buildroot-build.sh 2
sh /src/tools/lab/os/buildroot-build.sh 3 --broken
sh /src/tools/lab/os/ram-scenario.sh
sh /src/tools/lab/os/ram-join.sh
```

Lab results on 22 December 2026, arm64 under KVM unless noted:

| Step | Result |
| --- | --- |
| `network`: no disk, booted by UEFI over TFTP | **Pass.** Root and `/var` in memory, no block device, canaverald running. A marker in `/var` was gone after a reboot. The probe refused the same system started from a file |
| `usb`: booted from a stick beside a disk with an installed release | **Pass.** Neither was mounted or changed. The node ran on and passed its probe again after the stick was removed and its page cache dropped |
| `x86-boot.sh`: x86-64 under emulation, booted from a stick that stays in, beside an NVMe disk with another release | **Pass.** The release on the stick ran, brought up its e1000e NIC, mounted no disk and left the NVMe disk unchanged |
| `disk`: installed, updated to 2, then the broken 3, with a second installed disk found first | **Pass.** `/var` and `/efi` came from the disk it was started from, and the other did not change. A newer A/B release and a newer network copy on the mirror were ignored. Release 2 was blessed, release 3 booted three times and fell back, and `/var` survived both |
| `missing`: installed, state partition deleted, with another installed disk and a USB stick attached | **Pass.** It stopped in emergency mode, canaverald did not start, and the other disk did not change |
| `addon`: installed, add-on deleted; the same with the state partition deleted too; an add-on that asks for the state without mounting it; and the plain release file started over the network | **Pass.** All four stopped in emergency mode before canaverald could start, and again after `systemctl default` and `systemctl start canaveral-core` |

The UKI is 144 MB: 43 MB of kernel and the 98 MB compressed root, which stays
in memory. On x86-64 it is 85 MB. A 2 GB node with canaverald running has 1.7 GB available.

Found on the way: glibc looks for libraries in `/lib64`, so the initramfs
needs that link too, or its first command fails with exit code 127 and no
message. The lab's firmware starts its network stack only with a random
number device and its full boot path (see `node_start_network` in
[`lib.sh`](../../../tools/lab/os/lib.sh)).

### Joining a cluster without a disk

`ram-join.sh` runs a control daemon in the lab VM and network-boots machines
without a disk that all claim one serial number. canaverald `0.10.0-rc.1`
already has what a node that forgets everything needs. Lab result on
22 December 2026: **pass**.

| Step | Result |
| --- | --- |
| Join with a one-time token | The node became active and reported its inventory |
| A second machine uses the same token | canaverald refused it with `invalid_credentials` |
| A second machine with the same serial number, while the first is online | The boot server stand-in refused to issue a token |
| Power loss, then a boot with nothing | After about a minute without reports, the old incarnation was removed and a new token issued. The machine rejoined with the same node ID as incarnation 2 |

The script stands in for a boot server, which does not exist yet. These are
open: who runs that server, how a token reaches the node safely, what proves
that a machine is the one it claims to be (a serial number can be copied), and
how the first node starts when the cluster itself is down. The node also ran
no workload: the image has no engines yet.

## canaverald in the image

The `canaveral-core` package installs a published release, `0.10.0-rc.1`,
checked against the release's `SHA256SUMS` in `canaveral-core.hash`. It puts
the binaries in `/usr/lib/canaveral-core`, where `canaverald install` puts them
on other Linux hosts. It also installs that installer's unit, read from
`src/apps/daemon/install/fixtures/canaveral-core.service`, its service account
and the default single-node configuration, `{}`. A drop-in sets
`CANAVERAL_HEALTH_CORE=1` for the health probe, so a release is blessed only
once canaverald and its state store are running. The release binaries need
glibc 2.34. Buildroot provides 2.44.

## Results

Lab run on 22 December 2026, on an Apple M4 Max running the Lima lab VM
(Debian 13 arm64, 8 vCPUs, 16 GiB), Buildroot 2026.11 at `fdd5941e`.

| Check | Result |
| --- | --- |
| `scenario.sh`, arm64 under KVM, releases 1, 2 and 3 (broken) | **Pass.** Release 1 installed with a read-only root, `/var` on `canaveral-var` and automatic updates off. sysupdate wrote slot B and staged `canaveral_2+3-0.efi`, and release 2 was blessed. Release 3 booted three times, failed its probe each time and was left as `canaveral_3+0-3.efi`, and systemd-boot fell back to release 2. The `/var` marker survived both. Releases 1 and 2 passed their probes only once canaverald ran |
| canaverald on the node | `0.10.0-rc.1` active after the update and the rollback, with `daemonRunning` and `raftRunning` true. Operator `setup`, `login` and `org create` through the CLI succeeded |
| `x86-boot.sh`, x86-64 under emulation | **Pass.** Booted with no initrd from the NVMe disk, mounted the erofs root and ext4 `/var`, had systemd-networkd configure the e1000e NIC and passed the probe with canaverald running |
| `scenario.sh` on the mkosi build afterwards | **Pass**, with the shared files changed as described below. It was repeated after the RAM layout's changes to the probe and lab scripts. Its image has no canaverald. |

Sizes and times, arm64 unless noted:

| | mkosi build | Buildroot build |
| --- | --- | --- |
| Root slot data | about 200 MB, without canaverald | 98 MB with canaverald (47 MB of it), 59 MB with zstd. x86-64: 65 MB |
| UKI | 147 MB, generic initrd | 43 MB, no initrd. x86-64: 17 MB |
| First build | not timed; installs Debian packages | about 20 minutes for each architecture, clean: toolchain, kernel and 26 target packages from source |
| Next release | a full mkosi build | under a minute: canaveral-core, root, UKI and disk |
| Build tree | not measured | 18 GB per architecture, plus 1.2 GB of downloads |

### Findings

- **Buildroot enables every unit that no preset names.** It runs
  `systemctl preset-all` and ships no `disable *` default. That enabled
  `systemd-sysupdate-update.service` and `systemd-sysupdate-reboot.service`,
  and through their `Also=` lines both update timers. A node would have
  updated and rebooted on its own, which [the
  architecture](../../../docs/architecture.md#installation-and-updates)
  rules out. The scenario caught it, and the shared preset now disables those
  services and timers. A product image on Buildroot should end its preset with
  `disable *` and list what it enables.
- **systemd 262 has renamed the update timer.**
  `systemd-sysupdate.timer` is now an alias for
  `systemd-sysupdate-update.timer`, and `systemd-sysupdate-auto-enable.service`
  turns on suggested components before each automatic update. Debian 13's
  systemd 257 has neither. The preset covers both names, and the scenario
  checks the timers' `UnitFileState`, which resolves the alias.
- **systemd 262 marks every shell prompt with OSC 3008 sequences** ending in
  `ESC \`. The lab's `strip_escapes` removed only sequences ending in BEL, and
  readline redrew long commands on the serial console. The lab now strips
  both forms, and the lab shell runs without line editing.
- **A busy console prints its echo late**, in the middle of a command's output.
  The lab now turns echo off after each boot.
- **The console names the unit by its description.** The scenario now accepts
  `Finished Mark the Current Boot Loader Entry as Good.` as well as the unit
  name. Its check of the renamed UKI is unchanged.
- **x86-64 kernels need host libelf** for objtool
  (`BR2_LINUX_KERNEL_NEEDS_HOST_LIBELF`).
- **Kconfig drops options it does not know without failing.** Two x86-64 options
  were missing from the first kernel. `post-image.sh` now stops the build when
  the kernel lacks an option its fragments ask for.

### Not covered

- **Real hardware.** Arctic, or any physical x86-64 machine, has not booted
  the image. Arctic has an AMD CPU. Its NIC
  driver is not known yet. `board/x86_64/kernel.config`
  builds in the common Intel, Realtek, Broadcom and Aquantia drivers.
- **CPU microcode.** With no initrd nothing loads it early, so a node depends on
  its firmware for microcode until the kernel embeds it.
- **Remote access.** canaverald listens on loopback only, and a product image
  has no shell. A node needs its TLS listener and enrolment settings at first
  boot before it is useful on a network
  ([CVRL-207](https://linear.app/seventwo/issue/CVRL-207)).
- **Workload engines.** QEMU, OVMF, swtpm, containerd and runc are Buildroot
  packages but are not in the image yet. Firecracker, Traefik and Garage have
  no Buildroot package. DRBD 9's kernel module is not packaged either.
- **Upkeep.** Buildroot has no security update feed. Every package is rebuilt
  from source for a fix, so the cost to measure next is tracking CVEs
  (`make pkg-stats`) and moving to newer Buildroot releases.
- Everything in the [main gaps list](../README.md#gaps): signing, verity, TPM,
  an installer and the control role's rollout.
