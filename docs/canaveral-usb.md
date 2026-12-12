# Install a first Canaveral node from USB

This is an unsigned lab build for isolated virtual machines. It creates a new,
single-node installation. It has no join flow, release signing, supported
hardware list or production update channel. Never use it on a machine with
data you need.

The CLI and [Canaveral Manage](../clients/ManageUSB/README.md) share a small
installer API. Only the live USB has a disk writer. The installed daemon has
no install endpoint. The keyboard attached to the target authorizes each
write so that a pairing code alone cannot erase a disk.

## Try it in an isolated VM

Use a native Debian 13 arm64 builder with nested KVM, the Rust toolchain from
this checkout, mkosi and enough space for two disk images and a Rust build.
The builder needs access to Debian packages and the Rust dependency registry.
The nested test machine gets a private network and two loopback-only forwards.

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
Use a fresh `USB_OUTPUT` directory for a new build. For faster iteration,
set `USB_PROFILE=debug` and pass the compressed image path and
`target/debug/canaveral` as arguments to the rehearsal. The checksum detects
corruption. It does not authenticate the publisher.

The test attaches the live image as read-only USB storage and creates two
6 GiB virtio disks. It rejects a wrong code, checks that the CLI offers only
the blank disk and verifies the target is untouched until serial confirmation.
It checks the occupied disk's digest, detaches the USB, boots the installed
node and creates an owner. After another boot, it signs in again and compares
installation IDs and certificate fingerprints. The test removes its private
files on exit. The separate identity test covers DHCP address changes, a
missing key and repeated failures to flush files to disk.

## Interactive setup

1. Attach the uncompressed image as a USB disk to an isolated UEFI VM
   with Secure Boot off, wired DHCP on a private IPv4 network and a blank
   internal disk. The arm64 console is `ttyAMA0`. The untested amd64 build
   uses `tty1`. The builder uses the local architecture.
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
openssl s_client -connect "$address" </dev/null 2>/dev/null | openssl x509 -out node.pem
openssl x509 -in node.pem -noout -fingerprint -sha256
# Continue only after verifying the fingerprint locally.
canaveral --api "https://$address" --ca-cert node.pem setup --display-name Owner
canaveral --api "https://$address" --ca-cert node.pem login ACCOUNT_ID
canaveral --api "https://$address" --ca-cert node.pem status
```

Enter the owner credential and password at the prompts. Keep the returned
account ID for login. Verify the fingerprint again if DHCP changes the
address or the node refreshes its certificate. The private key, installation
identity and database live on the installed disk's state partition.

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
  Before writing, the service stages the image in RAM, checks its digest,
  rechecks the disk identity under exclusive access and reads the entire
  disk. Any nonzero byte or read error stops the write.
- If the client disconnects, reconnect to the same boot. A repeated request
  cannot start a second write. After cancellation, reboot for a fresh code.
  After power loss or a failed write, treat the disk as incomplete. There
  is no persistent journal or automatic resume across power loss. Inspect
  the disk separately and use a new blank disk for a fresh attempt. Never
  assume an absent disk is safe to erase.
