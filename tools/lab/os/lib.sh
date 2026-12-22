# shellcheck shell=sh
# Shared helpers for the Canaveral OS lab. Source from the other lab scripts.
# Helpers take the node name as their first argument and keep their own
# variables prefixed so they never overwrite the caller's.
work=${CANAVERAL_OS_WORK:-$HOME/canaveral-os}
mirror_port=${CANAVERAL_OS_MIRROR_PORT:-8080}
# Each builder has its own release directory, so a scenario never mixes them.
releases=${CANAVERAL_OS_RELEASES:-$work/releases}

valid_name() { case $1 in ''|*[!A-Za-z0-9-]*) return 1 ;; esac; }
node_dir() { valid_name "$1" || { echo "invalid node name: $1" >&2; return 1; }; echo "$work/nodes/$1"; }

# Boot node NAME under QEMU/KVM with the serial console on a Unix socket
# (commands) and a log file (output), and the QEMU monitor on another socket.
# Further arguments are its disks and NIC; the default is disk.raw and one NIC.
node_start() {
  _d=$(node_dir "$1") || return 1
  shift
  [ $# -gt 0 ] || set -- -drive "if=virtio,format=raw,file=$_d/disk.raw" -nic user,model=virtio-net-pci
  qemu-system-aarch64 -machine virt -accel kvm -cpu host -smp 2 -m 2048 \
    -drive if=pflash,format=raw,readonly=on,file=/usr/share/AAVMF/AAVMF_CODE.no-secboot.fd \
    -drive if=pflash,format=raw,file="$_d/vars.fd" \
    "$@" \
    -chardev "socket,id=s0,path=$_d/serial.sock,server=on,wait=off,logfile=$_d/serial.log" \
    -serial chardev:s0 -display none -monitor "unix:$_d/monitor.sock,server=on,wait=off" \
    -daemonize -pidfile "$_d/qemu.pid"
}

# Boot node NAME without a disk from FILE in DIR over TFTP. The firmware
# needs a random number device for its network stack, and tries the network
# only on the full boot path: menu=on, and no bootindex.
# Usage: node_start_network NAME DIR FILE [QEMU ARGUMENTS...]
node_start_network() {
  _n=$1 _net="user,id=net0,tftp=$2,bootfile=$3"; shift 3
  node_start "$_n" -netdev "$_net" -device virtio-net-pci,netdev=net0 -device virtio-rng-pci -boot menu=on "$@"
}

node_stop() {
  _d=$(node_dir "$1") || return 0
  if [ -f "$_d/qemu.pid" ]; then kill "$(cat "$_d/qemu.pid")" 2>/dev/null || true; fi
  rm -f "$_d/qemu.pid"
}

# Send one shell line to the node's serial console. The connection stays open
# for 3 seconds, because a busy node reads a long line slowly.
node_send() {
  _d=$(node_dir "$1") || return 1
  printf '%s\n' "$2" | socat -t 3 - "UNIX-CONNECT:$_d/serial.sock"
}

# Send one command to the node's QEMU monitor.
node_monitor() {
  _d=$(node_dir "$1") || return 1
  printf "%s\n" "$2" | socat -t 2 - "UNIX-CONNECT:$_d/monitor.sock" >/dev/null
}

# Serial output without carriage returns and terminal escape sequences.
# Operating system commands (ESC ]) end with BEL or with ESC \; systemd 262
# wraps every shell prompt and command in OSC 3008 context marks.
strip_escapes() { tr -d '\r' | sed 's/\x1b\[[0-9;=?!]*[a-zA-Z]//g; s/\x1b\][^\x07\x1b]*\(\x07\|\x1b\\\)//g'; }

log_size() { _d=$(node_dir "$1") || return 1; wc -c < "$_d/serial.log" 2>/dev/null || echo 0; }

# Serial output of node NAME after byte OFFSET.
node_log() { _d=$(node_dir "$1") || return 1; tail -c +"$(($2 + 1))" "$_d/serial.log" | strip_escapes; }

# Wait until PATTERN appears in the serial log after byte OFFSET.
node_wait() {
  _end=$(( $(date +%s) + ${4:-300} ))
  while [ "$(date +%s)" -lt "$_end" ]; do
    node_log "$1" "${3:-0}" 2>/dev/null | grep -a -q -- "$2" && return 0
    sleep 2
  done
  echo "timeout waiting for: $2" >&2; return 1
}

# Publish release VERSION (UKI, and root partition in the A/B layout) to the
# static mirror.
publish() {
  valid_name "$1" || { echo "invalid version: $1" >&2; return 1; }
  mkdir -p "$work/mirror"
  _n=0
  for _f in "canaveral-ram_$1.efi" "canaveral_$1.efi" "canaveral_$1.root-arm64.raw"; do
    if [ -f "$releases/$1/$_f" ]; then cp "$releases/$1/$_f" "$work/mirror/"; _n=$((_n + 1)); fi
  done
  # One file in the RAM layout, two in the A/B layout.
  if [ -f "$releases/$1/canaveral-ram_$1.efi" ]; then _want=1; else _want=2; fi
  [ "$_n" -eq "$_want" ] || { echo "release $1 is not complete in $releases" >&2; return 1; }
  (cd "$work/mirror" && sha256sum canaveral* > SHA256SUMS)
}

# Put files on the mirror that a node must not install, such as a newer release
# of the other layout. publish() adds them to the checksums.
decoy() {
  mkdir -p "$work/mirror"
  for _f in "$@"; do echo decoy > "$work/mirror/$_f"; done
}

# Serve the mirror in the foreground of a background job we own.
mirror_start() {
  mkdir -p "$work/mirror"
  busybox httpd -f -p "127.0.0.1:$mirror_port" -h "$work/mirror" &
  echo $! > "$work/mirror.pid"
}
mirror_stop() {
  if [ -f "$work/mirror.pid" ]; then kill "$(cat "$work/mirror.pid")" 2>/dev/null || true; fi
  rm -f "$work/mirror.pid"
}
