#!/bin/bash
# Run in an isolated Debian 13 builder. The CLI must run natively on the builder.
# Usage: rehearse-amd64.sh IMAGE.raw.zst CLI
set +x
set -euo pipefail
umask 077
ulimit -c 0

fail() { printf '%s\n' "$*" >&2; exit 1; }

# Bound decompression, boot, requests and cleanup together.
if [[ ${1:-} != --timed ]]; then
    [[ $# == 2 ]] || fail "Usage: $0 IMAGE.raw.zst CLI"
    exec timeout --kill-after=5s 295s "$BASH" "$0" --timed "$@"
fi
shift
[[ $# == 2 && -f $1 && -f $2 && -x $2 ]] || fail 'Provide a regular-file image and an executable CLI.'
image=$(realpath -- "$1")
cli=$(realpath -- "$2")
work=$(mktemp -d "$HOME/usb-amd64.XXXXXXXX")
vm_pid=
client_pid=

stop_vm() {
    if [[ -n $vm_pid ]]; then
        kill -KILL "$vm_pid" 2>/dev/null || true
        wait "$vm_pid" 2>/dev/null || true
        vm_pid=
    fi
}
cleanup() {
    if [[ -n $client_pid ]]; then
        kill -KILL "$client_pid" 2>/dev/null || true
        wait "$client_pid" 2>/dev/null || true
    fi
    stop_vm
    rm -rf -- "$work"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM
cd "$work"
export TMPDIR="$work"

zstd -qd -o usb.raw -- "$image"
truncate -s 6G target.raw
cp /usr/share/OVMF/OVMF_VARS_4M.fd vars.fd

qemu-system-x86_64 -machine q35 -accel tcg -smp 2 -m 3072 \
    -nodefaults -no-reboot -display none -serial none -device VGA \
    -drive if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd \
    -drive if=pflash,format=raw,file=vars.fd \
    -drive if=none,id=live,format=raw,readonly=on,file=usb.raw \
    -device qemu-xhci -device usb-storage,drive=live,bootindex=1 \
    -drive if=none,id=target,format=raw,file=target.raw \
    -device virtio-blk-pci,drive=target,serial=CANAVERALTEST \
    -nic user,restrict=on,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:39443-:9443 \
    -monitor unix:monitor.sock,server=on,wait=off </dev/null >/dev/null &
vm_pid=$!

monitor() {
    printf '%s\n' "$1" | socat -t 1 -T 2 - UNIX-CONNECT:monitor.sock >/dev/null 2>&1
}
read_qr() {
    rm -f screen.ppm
    monitor 'screendump screen.ppm' && [[ -s screen.ppm ]] &&
        zbarimg --quiet --raw --nodbus screen.ppm 2>/dev/null |
        sed -nE 's|^canaveral://usb/10\.0\.2\.15:9443#([A-Za-z0-9_-]{32})$|\1|p' > pairing &&
        [[ $(stat -c %s pairing) == 33 ]]
}

while ! read_qr; do
    kill -0 "$vm_pid" 2>/dev/null || fail 'QEMU exited before the boot QR appeared.'
    sleep 1
done
rm -f screen.ppm

endpoint=127.0.0.1:39443
# Change the first base64 character to invalidate the pin while preserving the bearer.
sed 's/^A/B/; t; s/^./A/' pairing > wrong-pin
if ! { "$cli" usb "$endpoint" --pairing-file wrong-pin 2>&1 || true; } |
    grep -F 'USB installer certificate does not match the pairing code' >/dev/null; then
    fail 'The CLI did not reject the altered certificate pin.'
fi
status() { "$cli" --output json usb "$endpoint" --pairing-file pairing 2>/dev/null; }
disk=$(status | jq -er '
    select(.state == "ready" and (.disks | length) == 1
        and .disks[0].serial == "CANAVERALTEST" and .disks[0].bytes == 6442450944)
    | .disks[0].id | select(type == "string" and length > 0)
') || fail 'Expected one eligible 6 GiB disk with serial CANAVERALTEST.'

"$cli" usb "$endpoint" --pairing-file pairing --disk "$disk" >/dev/null 2>&1 &
client_pid=$!
await_state() {
    local state=$1 deadline=$((SECONDS + 30))
    while (( SECONDS < deadline )); do
        if status | jq -e --arg disk "$disk" --arg state "$state" \
            '.state == $state and .disk == $disk' >/dev/null; then
            return
        fi
        kill -0 "$vm_pid" 2>/dev/null || break
        sleep 1
    done
    fail "Installer did not reach state $state for the test disk."
}

await_state confirm
[[ $(stat -c %b target.raw) == 0 ]] || fail 'Target allocated blocks before cancellation.'
monitor 'sendkey ret' || fail 'Could not send Return through the QEMU monitor.'
await_state cancelled
if wait "$client_pid"; then
    fail 'The CLI reported success after cancellation.'
fi
client_pid=
stop_vm
[[ $(stat -c '%s %b' target.raw) == '6442450944 0' ]] || fail 'The target did not remain empty and sparse.'
printf '%s\n' 'Boot QR pin and inventory verified. Return cancelled the install and the test disk remained sparse.'
