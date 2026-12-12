# Install a first Canaveral node from USB

Use this unsigned lab build only in an isolated virtual machine with disposable
virtual disks. It creates a fresh, single-node installation. Joining an existing
cluster, upgrading an existing node and installing on physical hardware are
outside this lab's scope.

Run the CLI or [Canaveral Manage](../clients/ManageUSB/README.md) separately
from the target. Both connect to the live USB, which contains the installer
API and disk writer. The target's local console authorizes each write. After
installation, the CLI uses the daemon's public API for owner setup and sign-in.

## Try it in an isolated VM

From the repository root on a Debian 13 arm64 builder, use the Rust toolchain
from this checkout, mkosi and a working nested KVM setup. Allow disk space for
the Rust build, image build and rehearsal scratch files. The builder needs
access to Debian packages and the Rust dependency registry. The full installation
rehearsal is arm64-only. QEMU gives the guest a restricted network and forwards installer
port 9443 and node API port 8443 to builder loopback ports 19443 and 18443.

```sh
sudo apt-get install build-essential pkg-config libssl-dev git ca-certificates \
  mkosi systemd-container systemd-boot systemd-boot-efi systemd-ukify \
  systemd-repart dosfstools mtools erofs-utils busybox-static rsync zstd \
  qemu-system-arm qemu-efi-aarch64 socat curl jq openssl
tools/canaveral-os/usb/test-node-identity.sh
tools/canaveral-os/usb/build.sh
(cd target/usb && sha256sum -c canaveral-usb-arm64.raw.zst.sha256)
tools/canaveral-os/usb/rehearse.sh
```

The build produces a compressed raw disk and checksum in `target/usb`.
Use a fresh `USB_OUTPUT` directory for a new build. The checksum detects
corruption. The build is unsigned.

Run `rehearse.sh [--hidden-data | --manage] [image [cli]]`. Put the mode
before the paths. The optional paths default to
`target/usb/canaveral-usb-arm64.raw.zst` and `target/release/canaveral`.
Relative paths are resolved from the repository root. For a build with
`USB_PROFILE=debug`, pass the compressed image path followed by
`target/debug/canaveral` when using Cargo's default target directory.

The default rehearsal attaches the live image as read-only USB storage and
creates two 6 GiB virtio disks. It checks that a wrong code is rejected, the
CLI offers only the blank disk and that disk remains sparse while serial
confirmation is pending. It checks the occupied disk's digest, detaches the
USB, boots the installed node and creates an owner. After another boot, it
signs in again and compares installation IDs and certificate fingerprints.

```sh
tools/canaveral-os/usb/rehearse.sh --hidden-data
# Use custom paths when overriding the image and CLI.
tools/canaveral-os/usb/rehearse.sh --hidden-data /path/to/canaveral-usb-arm64.raw.zst \
  /path/to/canaveral
```

This mode puts a nonzero byte in the middle of the destination disk. The disk
still appears in the inventory because its edges are blank and the signature
probe passes. After serial confirmation, the full scan must reject the disk
and the install command must fail. The rehearsal checks both disk digests and
ends before booting an installed node. This mode uses loopback port 29443.

Use `tools/canaveral-os/usb/rehearse.sh --manage` for the
[Swift client test](../clients/ManageUSB/README.md#test-against-a-qemu-installer).
It waits for Manage on loopback port 9443 and cancels at the virtual console
without writing. All modes remove their private files on exit.
The separate identity test covers DHCP address changes, a missing
key and repeated failures to flush files to disk.

## Build and test the x86-64 installer

On a native Debian 13 x86-64 builder, the same build command produces
`canaveral-usb-amd64.raw.zst`. On an arm64 builder, install the cross compiler,
the Rust target and QEMU user emulation first. The kernel must have the
`qemu-x86_64` binary format handler enabled. Keep the two outputs separate.

```sh
sudo apt-get install gcc-x86-64-linux-gnu libc6-dev-amd64-cross qemu-user qemu-user-binfmt
rustup target add x86_64-unknown-linux-gnu
USB_ARCH=amd64 USB_OUTPUT=target/usb-x86 tools/canaveral-os/usb/build.sh
(cd target/usb-x86 && sha256sum -c canaveral-usb-amd64.raw.zst.sha256)
```

For the x86-64 smoke test, use a CLI native to the builder. The test boots
the read-only USB with OVMF and reads the QR from the virtual display. It
expects virtio, SATA and NVMe disks in the inventory and excludes an extra
empty USB disk. It presses Return on the virtual keyboard to cancel and
checks all four disks stayed untouched. It uses loopback port 39443.
The following commands assume the
cross-build output path above.

```sh
sudo apt-get install qemu-system-x86 ovmf zbar-tools
cargo build --locked --release -p canaveral-cli
tools/canaveral-os/usb/rehearse-amd64.sh target/usb-x86/canaveral-usb-amd64.raw.zst target/release/canaveral
```

## Interactive setup

1. Decompress the verified image with `zstd -d canaveral-usb-arm64.raw.zst`
   from its output directory. Attach the resulting `.raw` file as read-only
   USB storage to an isolated arm64 UEFI VM with Secure Boot off, wired DHCP
   on a private IPv4 network and a blank internal virtual disk. Use the
   `ttyAMA0` console. The build script targets the builder's architecture and
   uses the VGA console on `tty1` for amd64. Use wired Ethernet. The lab
   image has no Wi-Fi setup or supplemental non-free firmware bundle.
2. Scan the target's QR code with an iPhone running Manage, enter its
   address and code in Manage, or run the command on screen. For example,
   `canaveral usb 192.168.1.20:9443` prompts privately for the pairing code.
   Keep the console private. There is no default password or account.
3. Review the model, serial, capacity and disk ID. No disk is selected by
   default. In Manage, select one and request installation. With the CLI,
   repeat the command with `--disk ID` using the exact ID returned earlier.
4. Check the target console. Type its full erase phrase within two minutes
   to proceed. Enter alone cancels. Leave power connected during the blank
   scan, write and SHA-256 read-back. The full scan can take a long time.
5. After **Disk verified**, power off, detach the USB and boot the installed
   disk. Wait for the daemon and local Raft member to pass the health check.
   Only then does the console show the node URL, certificate fingerprint and
   separate owner setup credential. The installer's code is no longer valid.

To claim the node, fetch only the public certificate, compare its full SHA-256
fingerprint with the installed machine's console, and stop on any mismatch.
Substitute the address shown on that console.

```sh
address=192.168.1.20:8443
lab=$(mktemp -d)
openssl s_client -connect "$address" </dev/null 2>/dev/null | openssl x509 -out "$lab/node.pem"
openssl x509 -in "$lab/node.pem" -noout -fingerprint -sha256
# Continue only after verifying the fingerprint locally.
canaveral --api "https://$address" --ca-cert "$lab/node.pem" setup --display-name Owner
canaveral --api "https://$address" --ca-cert "$lab/node.pem" \
  --session-file "$lab/session.json" login ACCOUNT_ID
canaveral --api "https://$address" --ca-cert "$lab/node.pem" \
  --session-file "$lab/session.json" status
```

Enter the owner credential and password at the prompts. Replace `ACCOUNT_ID`
with the ID returned by setup. Use the same lab session file for subsequent
commands. If DHCP changes the address or the node refreshes its certificate,
fetch the certificate again and verify it against the current console
fingerprint. Sign in again if the API address changes. The private key,
installation identity and database live on the installed disk's state partition.

## Pairing and recovery

- Each boot generates an ephemeral TLS certificate and a 32-character
  unpadded base64url code. Its decoded bytes contain the first 12 bytes of
  SHA-256 over the leaf DER and 12 random bytes for the bearer. The QR
  link has the form `canaveral://usb/ADDRESS:9443#CODE`. Never log the link
  or pass the code as a command argument. The CLI also accepts a user-only
  file via `--pairing-file`.
- The CLI probes `GET /usb/v1/identity` without credentials. Both clients
  pin the leaf before sending the base64url bearer. Authenticated clients
  read `GET /usb/v1/status` and can request `POST /usb/v1/install` with
  `{"disk":"ID"}`. One request can reserve a disk in the first 15 minutes.
  Once reserved, the same code can read status for up to 75 minutes from
  startup. The local console remains authoritative after that.
- Only whole, internal, non-hotplug disks with 512-byte logical sectors
  and sufficient capacity qualify. The inventory excludes partitions,
  mounted or held devices, recognized signatures and nonzero disk edges.
  After local confirmation, the service stages the image in RAM, checks its
  digest, rechecks the disk identity under exclusive access and reads the
  entire disk. Any nonzero byte or read error prevents the write.
- If the CLI disconnects or times out, run it again with the same `--disk ID`
  and pairing code to follow the same boot's progress. A repeated request
  cannot start a second write. After cancellation, reboot for a fresh code.
  After power loss or a failed write, treat the disk as incomplete. There
  is no persistent journal or automatic resume across power loss. Inspect
  the disk separately and use a new blank disk for a fresh attempt. Never
  assume an absent disk is safe to erase.
