# Linux desktop and browser images

Two ARM64 disk images carry the guest agent for Linux guests: the
[desktop image](../tools/build/desktop-image/README.md) and the
[browser image](../tools/build/browser-image/README.md). Both are install-only. The
image holds the agent at `/usr/sbin/canaveral-agent` and nothing starts it, or a
desktop session or a browser, until the core defines how a target identity, an
unprivileged user, a workspace mount and a channel reach a guest that boots its
own disk. The [Linux guest builder](../tools/build/linux-guest-builder/README.md)
makes the direct-boot inputs for Apple Virtualization and is a separate recipe.
[Canaveral OS](../src/os/README.md) is the node image.

## Inputs

| Input | Where it comes from |
| --- | --- |
| Debian 13 genericcloud ARM64 disk and the dated Debian package snapshot | Pinned by SHA-512 in each `build.sh`, which verifies them before customisation |
| The guest agent | `bash tools/build/linux-agent/build.sh OUTPUT [PROBE]`, a glibc build for systems no newer than Debian 13 (glibc 2.41) |
| Node 24.11.0 and `playwright-core` | The browser image only: pinned archive digest and `tools/build/browser-image/package-lock.json` |
| Chromium, Firefox, WebKit, the Chromium headless shell and FFmpeg | The browser image only: archives pinned by SHA-256 in `tools/build/browser-image/browsers.lock` |

The optional `PROBE` is the session probe, a trial tool built from
`src/core/compute/backends/vm/guest-agent/examples/session_probe.rs`. It is uploaded to the
trial's guest and never installed in an image.

## Outputs

Each build writes one uncompressed, standalone QCOW2 and prints its SHA-256.
The image holds no account, SSH host key, machine ID or authorized key, and the
build fails if any remain. Filesystem metadata can vary between builds, so
compare the inputs, not the disk bytes. Verify the digest before installing an
image on a host.

## Build and boot on ARM64 Linux

On a disposable native ARM64 Linux machine with root access, QEMU with its
ARM64 firmware (`qemu-system-arm`, `qemu-efi-aarch64`), libguestfs
(`libguestfs-tools`, `linux-image-generic`) and, for the browser image,
ImageMagick, run from the checkout:

```sh
bash tools/build/linux-agent/build.sh canaveral-agent session-probe
sudo bash tools/build/desktop-image/build.sh desktop-arm64.qcow2 canaveral-agent
sudo bash tools/lab/image-trial/boot.sh desktop-arm64.qcow2 desktop session-probe
```

Use `tools/build/browser-image/build.sh` and `browser` for the browser image. The
trial boots a throwaway overlay without a network. It passes when the agent
starts as an unprivileged user and answers one protocol session, and for the
browser image when each engine renders a known page. With no KVM, QEMU runs
under software emulation and a boot takes 15 to 75 minutes. Set
`TRIAL_SERIAL_LOG` to keep the guest's console output; a failed trial prints
its last 200 lines.

## The linux-images workflow

The [linux-images workflow](../.github/workflows/linux-images.yaml) does the
same on an ARM64 runner for both images. It runs on manual dispatch only:
nothing schedules it, no pull request starts it and it gates nothing. It
uploads the console log of each boot and no disk. It has not run yet: its first
run is a manual dispatch.
