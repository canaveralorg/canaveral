# Linux desktop image

Builds a credential-free ARM64 desktop base disk. It starts from the same pinned
Debian 13 genericcloud disk as the [browser image](../browser-image/README.md)
and uses the same dated Debian package snapshot. It preinstalls XFCE,
xfce4-terminal, TigerVNC, D-Bus, AT-SPI, X11 utilities, scrot, OpenSSH and curl
with their recommendations, and the Canaveral agent at
`/usr/sbin/canaveral-agent`. The disk keeps the snapshot's package indexes. It
boots to `multi-user.target` without a display manager.

The image holds no account, SSH host key, machine ID or authorized key. The
build fails if any of these remain.

## Install-only

The image installs the agent and nothing starts it, or a desktop session. The
agent needs a target identity, an unprivileged user and a workspace mount for
each VM, and a channel that depends on the VM driver. The core does not yet
define how these reach a guest that boots its own disk. The image ships no unit
until it does.

## Build

Build both inputs on a disposable ARM64 Linux machine, from the checkout. The
agent is a glibc build, so use a system whose glibc is not newer than Debian
13's 2.41, with the Rust toolchain that `rust-toolchain.toml` pins and a C
compiler. The image build needs root and the tools that `build.sh` checks for.

```sh
bash tools/build/linux-agent/build.sh canaveral-agent
sudo bash tools/build/desktop-image/build.sh desktop-arm64.qcow2 canaveral-agent
sudo bash tools/lab/image-trial/boot.sh desktop-arm64.qcow2 desktop
```

The output is an uncompressed standalone QCOW2. Verify its SHA-256 value before
installing it on a host. The trial needs QEMU with its ARM64 firmware and
libguestfs. It boots the image on a throwaway overlay and passes when the agent
starts as an unprivileged user and answers one protocol session. It does not
test a desktop session or a node's channel to the agent.

## Boot trial

Build the session probe with the agent and pass it to the trial, which then
checks a protocol session and not only the agent's generation. Set
`TRIAL_SERIAL_LOG` to keep the guest's console output; a failed trial prints
its last 200 lines.

```sh
bash tools/build/linux-agent/build.sh canaveral-agent session-probe
sudo TRIAL_SERIAL_LOG=serial.log bash tools/lab/image-trial/boot.sh desktop-arm64.qcow2 desktop session-probe
```

The [linux-images workflow](../../../.github/workflows/linux-images.yaml) builds
and boots both images on an ARM64 runner. It runs on manual dispatch only, gates
nothing, and has not run yet: its first hosted run is still outstanding. See
[Linux images](../../../docs/images.md).
