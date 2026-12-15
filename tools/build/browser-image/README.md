# Linux browser image

Builds an ARM64 disk with Chromium, Firefox, WebKit, the Playwright release that
drives them and the Canaveral agent at `/usr/sbin/canaveral-agent`.

## Install-only

Nothing in the image starts a browser or the agent. The core has the browser
host role and the browser session kind, but no driver that starts a browser
session or gives a client its automation endpoint. It also does not yet define
how a target identity, user and workspace reach an agent in a guest that boots
its own disk. The image ships no unit until it does.

## Build

Use a disposable native ARM64 Linux runner with root access, outbound HTTPS,
loop-device partition scanning, ext4, udev and systemd-nspawn namespace support.
On Ubuntu 24.04 install `qemu-utils cloud-guest-utils gdisk fdisk e2fsprogs
util-linux mount udev systemd-container curl ca-certificates coreutils bash`,
and a C compiler and the Rust toolchain that `rust-toolchain.toml` pins for the
agent. Allow space for the downloaded base, the sparse 16 GiB raw working disk
and the final qcow2. Run from the checkout:

```sh
bash tools/build/linux-agent/build.sh canaveral-agent
sudo bash tools/build/browser-image/build.sh browser.qcow2 canaveral-agent
```

The [build recipe](build.sh) verifies the dated Debian 13 genericcloud ARM64
disk and the Node 24.11.0 archive against pinned SHA-512 and SHA-256 digests
before customization. It expands the root partition in place on a derived raw
disk, retaining GPT partition numbers, uses a dated Debian package snapshot,
installs `playwright-core` from its [lockfile](package-lock.json), and installs
the ARM64 archives selected by that Playwright release. Only the build container
shares runner networking. Its temporary resolver and service-start policy are
removed before conversion to qcow2. Each browser archive, the Chromium headless
shell and FFmpeg are SHA-256 verified against the
[browser lockfile](browsers.lock) before extraction. The build checks the
installed executable paths and qcow2 structure before publishing the output and
printing its SHA-256. The inputs select fixed releases. Filesystem metadata can
vary across builds.

## Boot trial

The trial needs QEMU with its ARM64 firmware, libguestfs and ImageMagick. It
boots the disk on a throwaway overlay without a network, checks that the agent
starts as an unprivileged user and answers a protocol session, and launches each
engine in its sandbox to render a known page:

```sh
bash tools/build/linux-agent/build.sh canaveral-agent session-probe
sudo TRIAL_SERIAL_LOG=serial.log bash tools/lab/image-trial/boot.sh browser.qcow2 browser session-probe
```

The optional session probe makes the agent check a protocol session. A failed
trial prints the last 200 lines of the guest's console log, which
`TRIAL_SERIAL_LOG` keeps. The
[linux-images workflow](../../../.github/workflows/linux-images.yaml) builds and
boots both images on an ARM64 runner. It runs on manual dispatch only, gates
nothing, and has not run yet: its first hosted run is still outstanding.
