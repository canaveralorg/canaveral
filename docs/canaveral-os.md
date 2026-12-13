# Canaveral OS

Prototype. Canaveral OS is the dedicated-node installation path from
[host installation paths](host-installation-paths.md): an image-based Linux
appliance whose OS, bundled runtime and updates Canaveral owns. canaverald
itself stays portable to any supported host; the OS only adds a guaranteed
platform and control over boot, updates and configuration.

The prototype in [`tools/canaveral-os/`](../tools/canaveral-os) proves the
A/B update and rollback mechanism on Debian 13 arm64. It is not a product
image: it is unsigned, has a lab shell and does not run canaverald.

The [paired USB installer](canaveral-usb.md) builds a separate live image
and a first-node image from this base. It removes the lab shell and boots
the installed daemon with persistent state. Both images are experimental.

The [installed node controls](canaveral-usb.md#manage-the-installed-node)
live in `canaverald`. The operator uses the same API from the CLI or dashboard.
The installed image enables two local systemd sockets for graceful restart and
shutdown. This keeps hardware management in the existing daemon without giving
it general root access. Wake-on-LAN runs on a separate client because a powered
down machine cannot answer the API.

## Run a first service in the lab

The [workload rehearsal](../tools/canaveral-os/workload/rehearse.sh)
deploys one ARM64 HTTP service through the CLI to a single Canaveral OS
voter. It uses the actual scheduler, mesh gate, supervisor, containerd and
runc. The lab starts the node services as root because the current host
executor and daemon must share the same private queue and identity. The
ordinary USB image keeps its restricted service account and has no executor.
This lab image has a root serial shell. Keep it inside the disposable VM.

On an Apple silicon Mac with nested virtualization, start a new lab with
`CANAVERAL_OS_LAB=canaveral-workload tools/canaveral-os/lab/lab-vm.sh create`.
Enter it with `limactl shell canaveral-workload`. Inside the builder, install
the Rust toolchain pinned in the checkout, then run:

```bash
sudo apt-get install -y build-essential pkg-config libssl-dev
cd /src
tools/canaveral-os/workload/build.sh
tools/canaveral-os/workload/rehearse.sh
```

The builder downloads Debian packages and the pinned arm64 container tools.
It caches the base OS in `~/canaveral-workload/lan-v1`. Use a fresh builder after
changing the OS package list. The rehearsal copies the disk and attaches
the daemon, tools and [HTTP example](../crates/canaveral-container/tests/fixtures/host_http.c)
on a second read-only virtual disk. A private network namespace isolates
the CLI and QEMU from the Mac's network. Management uses loopback and
restricted QEMU networking. The guest-only HTTPS registry serves just this
image, with a deterministic digest and a fresh trust root on each boot.

| Step | Evidence |
|---|---|
| Deploy | The CLI creates the organisation, project and service. Control places one replica on the dedicated node and reports it ready. |
| Read | The default client receives `hello-canaveral` inside the replica's network namespace. The ntfy client uses a separate virtual Ethernet link from outside the guest. |
| Cold boot | After syncing the disks, the harness stops QEMU and starts the node services again. It checks a changed boot ID, the original certificate, account, installation and node. |
| Recover | With no service write on the second boot, the same service must report a new ready permit and pass the HTTP checks again. |

### Try a notification app

For a real application, run these commands inside the same builder in
`/src`. Each rehearsal creates a fresh installation on a disposable disk.

```bash
tools/canaveral-os/workload/build.sh ntfy
tools/canaveral-os/workload/rehearse.sh ntfy
```

The builder checks the SHA-256 of the [ntfy 2.38.4 ARM64 release](https://github.com/binwiederhier/ntfy/releases/tag/v2.38.4)
before extraction. The rehearsal verifies the executable again and packages
it in a single-layer OCI image. ntfy listens on port 8080 and stores its
SQLite cache at `/data/messages.db`. The rehearsal formats a separate
128 MiB ext4 disk once and verifies its UUID on each boot. The optional
`lab-data` build binds the disk read-write with `nosuid,nodev,noexec` only
for the configured project's first-generation, single-replica ntfy service.
The host checks the mounted directory's identity before releasing the task.
The rest of the image stays read-only.

The CLI delegates only TCP port 9000, grants publication permission and
publishes the service's named HTTP port through Canaveral ingress. The
[probe](../tools/canaveral-os/workload/probe-ntfy.sh) runs in the builder
at `192.168.76.1` on an isolated two-host LAN with no default route.

| Phase | Required evidence at `http://192.168.76.2:9000` |
|---|---|
| Deploy | Fetch the health endpoint and web page, publish a unique message and match the delivery to its receipt. |
| Cold boot | Keep the publication claim, require a new ready execution permit and read the original ID, topic and body **before** sending another message. Check the second delivery too. |
| Withdraw | Wait for the claim to become inert. A new TCP connection must be refused. A timeout or HTTP error fails the check. |

This is unauthenticated HTTP with a public route audience inside the isolated
LAN. The rehearsal opens no listener on the Mac or physical LAN and contacts
no external push service.

### Run PostgreSQL on Canaveral OS

Use the same disposable Debian 13 ARM64 builder as above. Install the
client tools in the builder, then run the test from the checkout.

```bash
sudo apt-get install -y postgresql-client-17 fakeroot
cd /src
tools/canaveral-os/workload/build.sh postgres
tools/canaveral-os/workload/rehearse.sh postgres
```

The builder downloads the matching Debian server package and extracts it
without installing a system service. It packages the server, libraries,
time zones and dictionaries into one OCI layer. The [database plan](../crates/canaveral-domain/src/database.rs)
requests one writer on a named project volume. For this rehearsal the
[adapter](../tools/canaveral-os/workload/deploy.sh) checks the volume UUID
and supplies the same disk through the lab executor's fixed `/data` mount.
The normal executor still refuses workloads with attached volume inputs.

The launcher creates an empty 512 MiB ext4 disk, initialises `/data/pgdata`
with data checksums and generates a one-run SCRAM login without administrator
privileges. The image contains neither the password nor a database. The
private client uses TCP `192.168.76.2:9000` on the isolated link. Ingress
forwards to PostgreSQL on port 5432. The route has no TLS and must stay
inside this lab. It opens no listener on the Mac.

| Phase | Required evidence |
| --- | --- |
| First boot | Connect using SQL, check the role, settings and server version, then commit and roll back distinct values. Reconnect and verify both outcomes. Save a logical dump outside the guest. |
| Recovery | Stop QEMU without asking the database to shut down or the guest to sync. Boot the same disk. Require a new guest boot ID, execution permit and PostgreSQL start time. Read the original rows and commit another write. |
| Restore | Restore the previous dump into a second empty database in the same instance. Require the original commit and exclude both the rolled-back row and the later write. |
| Retirement | Withdraw the route and require a refused connection. The guest checks the task against the current permit's network namespace and disk, requests PostgreSQL fast shutdown through containerd, checks the control file for a clean shutdown, then deletes the test service. |

This is a disposable database. The launcher deletes its database disks,
credentials and dump on exit. This tests VM loss and logical restore within
one instance. The guest performs the planned shutdown explicitly. Ordinary
service deletion can fence the task immediately. Physical power loss,
failover, independent backup storage and
the [managed database lifecycle](core/storage.md#managed-database-prototype)
remain separate acceptance work.

### Three-node browser demo

Use the same disposable ARM64 builder and Rust toolchain as above. Allow
16 GiB of builder memory and eight virtual CPUs. Inside the builder run

```bash
sudo apt-get install -y build-essential pkg-config libssl-dev golang-go
cd /src
tools/canaveral-os/workload/build.sh trio
tools/canaveral-os/workload/trio/run.sh
```

Wait for `Browser ready`, then open [the live render](http://127.0.0.1:19090/)
on the Mac running Lima. Choose **Render another variation** to request 32
new tiles. **Color by replica** shows which web container returned each tile.
Select a tile to see the replica address and renderer ID. Counts come from
the responses for this render. A failed request can be retried on another node.

The [launcher](../tools/canaveral-os/workload/trio/run.sh) creates three
independent Canaveral OS disks from the cached `trio-v1` image. The first
guest hosts the sole control voter and ingress. The two workers join with
separate offers over private serial ports. All three guests run an executor,
with capacity for one web container and one renderer each. Each web container
asks its paired renderer for PNG tiles over replica loopback. Only the web
port is published through Canaveral. The launcher checks placement on the
three enrolled nodes and requires three distinct pairs to answer through
ingress before announcing readiness.

The guests share an isolated Ethernet bridge with no external route. Only
the app crosses that boundary through a Unix socket and a builder loopback
listener. Lima forwards it to Mac loopback. No login is required for this
temporary app. Keep the listener private. Press Ctrl-C to stop the demo and
remove the trial disks. For an unattended check, run
`tools/canaveral-os/workload/trio/run.sh --check` instead. It skips the
browser listener and exits after the ingress check. The demo has no persistent
app state and does not exercise control failover.

### Scope and cleanup

The ntfy disk survives a synced cold boot within one run. This lab supplies
the disk directly. Managed volume provisioning, unexpected power loss,
physical LAN clients, multi-node recovery and USB provisioning remain unverified.
The rehearsal removes its trial disks and credentials on exit. Delete the
disposable builder from the Mac with
`CANAVERAL_OS_LAB=canaveral-workload tools/canaveral-os/lab/lab-vm.sh delete`.

## Decision

Proposed direction, chosen for the prototype on 3 December 2026:

- **Base:** Debian 13 (trixie) packages. They provide the kernel, systemd,
  QEMU, libvirt and security updates under community governance, on x86_64
  and arm64 from one source. Canaveral owns the image, signing, slots,
  extensions and release channels.
- **Build:** [mkosi](https://github.com/systemd/mkosi) assembles the image
  from packages. No from-source distribution toolchain.
- **Updates:** `systemd-sysupdate` writes each release into the inactive root
  slot and adds its unified kernel image (UKI). systemd-boot boot counting
  trial-boots it and falls back on failure.
- **Shape:** a minimal core with per-node `systemd-sysext` extensions (GPU
  drivers, optional kubelet, time-boxed debug) and management only through
  canaverald, with no SSH, getty or shell. The prototype keeps a serial shell
  for the lab.

Considered and not chosen:

| Option | Why not |
| --- | --- |
| Fork of Talos with Kubernetes removed | Talos ships no QEMU, libvirt, OVMF, swtpm or Node; Canaveral would package and patch them in Talos's from-source toolchain. Talos has no systemd, which libvirt supervision relies on. Kubernetes is built into machined, its configuration and PKI, so every upstream release needs a rebase. |
| Talos | Kubernetes only; no host libvirt. |
| Flatcar | A/B and sysext exist, but QEMU and libvirt are not in its base and changing the core means its Gentoo-based SDK. Runner-up. |
| Fedora or CentOS bootc | Viable; ostree deployments instead of per-node extensions and a second distribution family next to the Debian guest images. |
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

The sysupdate timers Debian enables are disabled in the image: the controller
decides when a node updates and reboots, after a drain, following the
[rollout proposal](host-installation-paths.md#automatic-os-rollout-proposal).

## Lab

The lab runs nodes as QEMU/KVM virtual machines inside a Debian 13 Lima VM
with nested virtualization. It runs on an Apple silicon Mac with an M3 or
later chip; the scripts inside the lab VM also run on any arm64 Linux host
with KVM.

```sh
tools/canaveral-os/lab/lab-vm.sh create          # on the Mac
limactl shell canaveral-os-lab                   # then, inside the lab VM:
sh /src/tools/canaveral-os/lab/build.sh 1
sh /src/tools/canaveral-os/lab/build.sh 2
sh /src/tools/canaveral-os/lab/build.sh 3 --broken
sh /src/tools/canaveral-os/lab/scenario.sh
tools/canaveral-os/lab/lab-vm.sh delete          # on the Mac, when done
```

`build.sh 3 --broken` builds a release that is identical except that its
health probe fails. `scenario.sh` installs release 1 on a fresh node, writes a
marker to `/var`, updates to 2, then to 3, and fails unless every check below
holds.

## Dev loop

The dev loop is for iterating on canaverald and on the OS userspace together,
without rebuilding disk images or rebooting VMs. It runs the image's `dev`
profile as a `systemd-nspawn` container inside the lab VM:

- canaverald runs from the source checkout, which is bind-mounted read-only at
  `/src`, in [standalone mode](standalone-host.md) with an owner-only local API.
- The container creates its own `/dev/kvm` and `/dev/vhost-net` nodes, so
  canaverald's libvirt module can boot real VMs. Bind-mounting the lab's nodes
  is not safe: the image's `static-nodes-permissions.conf` chgrps `/dev/kvm`
  to the container's `kvm` group, which changed the shared node's group in the
  lab VM and locked the VM lane out of KVM.
- The image stays read-only under a throwaway overlay (`--volatile=overlay`).
  canaverald state and VM disks are bind mounts on the lab disk.

The `dev` profile (`tools/canaveral-os/mkosi.profiles/dev/`) adds the
following to the product image. It is never shipped.

- **Packages:** libvirt, QEMU and its firmware and ROMs, `swtpm`, and debug
  tools.
- **Node.js 24.11.0:** the same pinned and checksummed release the guest
  builder uses.
- **Units:** `canaverald-dev.service`, plus a unit that starts libvirt's
  default network.
- **VM storage:** the group and directory required by
  [libvirt VM storage](running.md#libvirt-vm-storage).

From the Mac, with the lab VM created once (`tools/canaveral-os/dev lab`, which
also updates an existing lab's packages). The wrapper refuses a lab VM that
mounts a different checkout at `/src`. The local API credential stays inside
the container as a mode 0600 header file, and API paths are checked before
they reach the container.

```sh
tools/canaveral-os/dev                # build canaverald, restart it, print /v1/host
tools/canaveral-os/dev os             # rebuild the dev image and reboot the container
tools/canaveral-os/dev logs           # canaverald's journal
tools/canaveral-os/dev api /v1/host/modules
tools/canaveral-os/dev template       # add a Debian 13 arm64 cloud image template
tools/canaveral-os/dev post /v1/machines '{"id":"<uuid>","name":"vm","templateId":"linux-server"}'
tools/canaveral-os/dev sh virsh -c qemu:///system list
tools/canaveral-os/dev reset          # stop, delete dev state and VM disks
tools/canaveral-os/dev vm             # full lane: build releases 1-3, run the A/B scenario
```

Changes to the kernel, initrd, partitions, boot or updates still need the full
VM lane. The container has no slots, and it masks the `/var` and ESP mounts
and the health probe.

Measured on 3 December 2026, on the same Mac and lab VM as the evidence below:

| Change | Command | Time to a running result |
| --- | --- | --- |
| canaverald source | `dev` | 7 s: incremental `tsc` on the Mac, daemon restart, local API answers. The new build was confirmed in the running container. |
| OS userspace: units, config, presets | `dev os` | 4 to 9 s: mkosi reuses its cached package tree |
| OS packages | `dev os` | About 30 s with cached packages, about 90 s cold |
| First dev image | `dev up` | About 35 s |
| Full A/B scenario | `dev vm` | About 10 minutes |

In the container, canaverald's libvirt module reported `ready`. A
`POST /v1/machines` with the Debian template had the VM `running` within 5 to
6 s, under KVM nested inside the lab VM. The dev loop surfaced these findings:

- **Debian package scripts enable libvirt's TCP and TLS sockets.** The base
  image now disables them in `mkosi.finalize` and in its preset. The preset
  matters because a first boot with a writable `/etc` reapplies presets.
- **mkosi does not install Debian `Recommends`.** QEMU needed `ipxe-qemu` for
  its virtio network ROM. The product image must list every runtime
  dependency.
- **canaverald on Linux, standalone (not native acceptance):** a graceful
  `lifecycle/stop` of the Debian cloud guest stayed `stopping` for more than 4
  minutes. Local libvirt machines offer only `start` and `stop`, not `delete`.
  Both are for the pending Linux trial of the standalone host.

The dev container runs canaverald as root with KVM access. It
does not test the service account, the systemd hardening or the product
image's boot, so it is not acceptance evidence.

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
- **Extensions:** no `systemd-sysext` images, so no GPU drivers, kubelet or
  debug extension, and no per-node selection.
- **canaverald:** not in the product image; only the dev profile runs it, from
  a source checkout. Debian 13 ships Node.js 20 and canaverald needs Node.js
  24, so the product image will need Canaveral's managed runtime. The health
  probe checks the slot layout only; workload, KVM and GPU probes are open.
- **Controller:** no controller-driven rollout, drain, commit after
  reconciliation or admission fence. Updates are started by hand in the lab.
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
