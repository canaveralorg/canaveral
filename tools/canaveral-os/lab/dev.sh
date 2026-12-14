#!/bin/sh
# Canaveral OS dev loop, run inside the lab VM (or any arm64 Debian 13 host with
# systemd-nspawn, mkosi and a C compiler). It builds canaverald and the canaveral
# CLI from the source checkout at /src and runs them in the dev image, booted as
# a systemd-nspawn container. See docs/canaveral-os.md#dev-loop.
#
#   dev.sh build            build canaverald and canaveral (incremental)
#   dev.sh image            build the dev image (incremental)
#   dev.sh up               boot it, building first what is missing
#   dev.sh restart          build, restart canaverald and wait until it is ready
#   dev.sh os               stop, rebuild the image and boot again
#   dev.sh status           canaverald's local status
#   dev.sh cli ARGS...      run the canaveral CLI against the local API
#   dev.sh sh CMD...        run CMD in the container
#   dev.sh logs [N]         canaverald's journal
#   dev.sh down             stop the container
#   dev.sh reset            stop the container and delete canaverald's dev state
set -eu
src=${CANAVERAL_OS_SRC:-/src}
work=${CANAVERAL_OS_WORK:-$HOME/canaveral-os}
machine=canaveral-dev
unit=$machine.service

# Everything this script deletes as root lives under $dev, a real directory
# directly inside an absolute work root.
case $work in /?*) ;; *) echo "CANAVERAL_OS_WORK must be an absolute path" >&2; exit 2 ;; esac
[ "$work" != / ] && [ ! -L "$work" ] || { echo "unsafe work directory: $work" >&2; exit 2; }
dev=$work/dev
image_dir=$dev/image
bin=$dev/bin
state=$dev/state
operator=$dev/operator

in_machine() { sudo systemd-run --machine="$machine" --quiet --wait --pipe --collect "$@"; }
# Running until both the transient unit is inactive or failed (deactivating
# counts as running) and machined has dropped the machine.
running() {
  case $(sudo systemctl is-active "$unit" 2>/dev/null) in inactive|failed) ;; *) return 0 ;; esac
  sudo machinectl show "$machine" >/dev/null 2>&1
}
wait_for() { # wait_for SECONDS DESCRIPTION COMMAND...
  wf_end=$(( $(date +%s) + $1 )); wf_what=$2; shift 2
  until "$@" >/dev/null 2>&1; do
    [ "$(date +%s)" -lt "$wf_end" ] || { echo "timed out: $wf_what" >&2; return 1; }
    sleep 0.5
  done
}
not_running() { ! running; }

stop() {
  running || return 0
  sudo machinectl poweroff "$machine" 2>/dev/null || true
  if ! wait_for 30 "container poweroff, killing it" not_running; then
    # The payload runs in machined's own scope, not in $unit.
    sudo machinectl kill --kill-whom=all --signal=KILL "$machine" 2>/dev/null || true
    sudo systemctl kill --signal=KILL "$unit" 2>/dev/null || true
    wait_for 30 "container kill" not_running
  fi
}

# Cargo reads the pinned toolchain from /src and writes only to the lab disk:
# /src is mounted read-only.
build() {
  export CARGO_HOME="$work/cargo" RUSTUP_HOME="$work/rustup"
  mkdir -p "$work"
  if [ ! -x "$CARGO_HOME/bin/rustup" ]; then
    curl -fsSL --retry 3 -o "$work/rustup.sh" https://sh.rustup.rs
    sh "$work/rustup.sh" -y --profile minimal --default-toolchain none --no-modify-path
    rm "$work/rustup.sh"
  fi
  (cd "$src" && "$CARGO_HOME/bin/cargo" build --locked --target-dir "$work/target" \
    -p canaverald --bin canaverald -p canaveral-cli --bin canaveral)
  sudo install -d -m 0755 "$bin"
  sudo install -m 0755 "$work/target/debug/canaverald" "$work/target/debug/canaveral" "$bin/"
}

image() {
  # Built as root so the tree has real ownership when it boots in a container;
  # an unprivileged build leaves every file owned by the building user.
  sudo mkdir -p "$dev/tree" "$dev/cache/packages"
  sudo rsync -a --delete --exclude mkosi.output --exclude mkosi.cache "$src/tools/canaveral-os/" "$dev/tree/"
  (cd "$dev/tree" && sudo mkosi --profile=dev --format=directory --bootable=no --incremental=yes \
    --image-version=dev --output=image \
    --package-cache-dir="$dev/cache/packages" --cache-dir="$dev/cache" \
    --output-dir="$dev" -f build)
}

up() {
  if ! running; then
    [ -d "$image_dir" ] || image
    [ -x "$bin/canaverald" ] || build
    # systemd gives the state directory to the service account on first start.
    sudo install -d -m 0700 "$state" "$operator"
    # --volatile=overlay keeps the built image untouched; writes go to a tmpfs
    # overlay and are lost on reboot, except the bind mounts on the lab disk:
    # canaverald's state and root's home, where the CLI keeps its session.
    # Private network: the image's networkd must not configure the lab VM's NICs.
    # The slot layout does not exist in a container: no /var or ESP partition,
    # and the health probe (which reboots on failure) checks that layout, so
    # those units are masked. The VM lane covers them.
    sudo systemd-run --unit="$machine" --collect \
      systemd-nspawn --quiet --boot --machine="$machine" --directory="$image_dir" \
        --private-network --volatile=overlay --bind-ro="$bin:/usr/lib/canaveral-core" \
        --bind="$state:/var/lib/canaveral-core" --bind="$operator:/root" \
        systemd.mask=systemd-networkd-wait-online.service \
        systemd.mask=var.mount systemd.mask=efi.automount systemd.mask=efi.mount \
        systemd.mask=canaveral-health.service
  fi
  wait_for 60 "container boot" in_machine true
  in_machine systemctl is-system-running --wait >/dev/null 2>&1 || true
  ready
}

# The same local view the installer's health check uses, as the service account.
status() {
  in_machine --uid=canaveral-core /usr/lib/canaveral-core/canaverald --output json status --local --system
}
healthy() { status | jq -e '.daemonRunning and .raftRunning'; }
ready() { wait_for 30 "canaverald" healthy; status; }

# A terminal when there is one: setup and login prompt for a password.
cli() {
  if [ -t 0 ]; then io=--pty; else io=--pipe; fi
  sudo systemd-run --machine="$machine" --quiet --wait --collect "$io" \
    --setenv=HOME=/root /usr/lib/canaveral-core/canaveral "$@"
}

case "${1:-}" in
build) build ;;
image) stop; image ;;
up) up ;;
restart)
  build
  if running; then
    in_machine systemctl restart canaverald-dev.service
    ready
  else
    up
  fi ;;
os)
  # Stop first: the container runs on the image directory that a build replaces.
  stop; image; up ;;
status) status ;;
cli) shift; cli "$@" ;;
sh) shift; in_machine "$@" ;;
logs) in_machine journalctl -u canaverald-dev.service --no-pager -n "${2:-100}" ;;
down) stop ;;
reset) stop; sudo rm -rf -- "$state" "$operator" ;;
*) sed -n '2,17p' "$0" >&2; exit 2 ;;
esac
