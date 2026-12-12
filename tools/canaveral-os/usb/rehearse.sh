#!/bin/bash
# Inside an isolated arm64 Debian builder with nested KVM. No host devices.
set -euo pipefail
umask 077
cd "$(dirname "$0")/../../.."
image=$(realpath "${1:-target/usb/canaveral-usb-arm64.raw.zst}")
cli=$(realpath "${2:-target/release/canaveral}")
work=$(mktemp -d "$HOME/usb-trial.XXXXXXXX")
cd "$work"
stop() {
    if [[ -s pid ]]; then
        kill "$(cat pid)" 2>/dev/null || true
        wait "$(cat pid)" 2>/dev/null || true
        rm pid
    fi
}
cleanup() {
    stop
    rm -rf -- "$work"
}
trap cleanup EXIT
boot() {
    cp /usr/share/AAVMF/AAVMF_VARS.fd vars.fd
    : > console
    qemu-system-aarch64 -machine virt -accel kvm -cpu host -smp 2 -m 3072 \
        -drive if=pflash,format=raw,readonly=on,file=/usr/share/AAVMF/AAVMF_CODE.no-secboot.fd \
        -drive if=pflash,format=raw,file=vars.fd \
        -drive if=none,id=target,format=raw,file=target.raw \
        -device virtio-blk-pci,drive=target,serial=CANAVERALTEST \
        -nic user,restrict=on,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:19443-:9443,hostfwd=tcp:127.0.0.1:18443-:8443 \
        -chardev socket,id=term,path=serial,server=on,wait=off,logfile=console \
        -serial chardev:term -monitor none -display none "$@" &
    echo $! > pid
}
await_console() {
    local remaining=${2:-240}
    while (( remaining-- > 0 )); do
        if grep -qaE "$1" console; then return; fi
        kill -0 "$(cat pid)" || break
        sleep 1
    done
    echo "Missing expected boot event: $1" >&2
    grep -aE 'Failed to start|canaveral-health: FAIL|Timed out|Kernel panic|Installer stopped' console | tail -10 >&2
    exit 1
}
zstd -qd "$image" -o usb.raw
truncate -s 6G target.raw
printf 'Keep this disk intact' > occupied.raw
truncate -s 6G occupied.raw
sha256sum occupied.raw > occupied.sha256
boot -device qemu-xhci -drive if=none,id=live,file=usb.raw,format=raw,readonly=on \
    -drive if=none,id=occupied,format=raw,file=occupied.raw \
    -device virtio-blk-pci,drive=occupied,serial=OCCUPIED \
    -device usb-storage,drive=live,bootindex=1
await_console 'Pairing code: [A-Za-z0-9_-]{32}'
tr -d '\r' < console | sed -nE 's/.*Pairing code: ([A-Za-z0-9_-]{32}).*/\1/p' > pairing
test "$(wc -c < pairing)" -eq 33
endpoint=127.0.0.1:19443
printf '%032d\n' 0 > wrong
if "$cli" usb "$endpoint" --pairing-file wrong >/dev/null 2>&1; then exit 1; fi
test "$(curl -ksS -o /dev/null -w '%{http_code}' "https://$endpoint/usb/v1/status")" = 401
echo "Rejected wrong pairing code and unauthenticated status"
status() { "$cli" --output json usb "$endpoint" --pairing-file pairing; }
status > inventory
disk=$(jq -er 'select(.state=="ready" and (.disks|length)==1 and .disks[0].serial=="CANAVERALTEST") | .disks[0].id' inventory)
echo "Only the blank destination is offered"
"$cli" usb "$endpoint" --pairing-file pairing --disk "$disk" > result &
client=$!
await_console "Type ERASE $disk [0-9]{4} within"
status | jq -e '.state=="confirm"' >/dev/null
test "$(stat -c %b target.raw)" = 0
sed -nE "s/.*Type (ERASE $disk [0-9]{4}) within.*/\1/p" console | socat - UNIX-CONNECT:serial
await_console 'Disk verified|Installation failed' 900
wait "$client" || { grep -a "Installer stopped" console >&2 || true; exit 1; }
status | jq -e '.state=="complete"' >/dev/null
echo "Write and read-back completed after local confirmation"
stop
sha256sum -c occupied.sha256
boot
await_console 'Canaveral node ready at'
await_console 'canaveral-health: OK release'
# Pin the certificate from the virtual console, then exercise the installed API.
openssl s_client -connect 127.0.0.1:18443 -showcerts </dev/null 2>/dev/null | openssl x509 -out node.pem
fingerprint=$(openssl x509 -in node.pem -noout -fingerprint -sha256 | cut -d= -f2)
grep -qF "$fingerprint" console
test "$(curl --noproxy '*' --cacert node.pem --connect-to 10.0.2.15:8443:127.0.0.1:18443 -sS -o /dev/null -w '%{http_code}' https://10.0.2.15:8443/api/v1/installation)" = 401
echo "Installed node booted without installer, daemon and Raft running, HTTPS requires authentication"
# Exercise first-owner setup and prove that the account survives a cold boot.
# Keep credentials and session responses inside the private scratch directory.
api() {
    curl -fsS --noproxy '*' --cacert node.pem --connect-to 10.0.2.15:8443:127.0.0.1:18443 \
        "https://10.0.2.15:8443/api/v1/$1" "${@:2}"
}
put() {
    api "$1" -X PUT -H "Operation-Id: $(cat /proc/sys/kernel/random/uuid)" \
        -H 'Content-Type: application/json' --data-binary @-
}
tr -d '\r' < console | sed -n 's/^.*Owner setup code: //p' | head -1 > owner
test -s owner
openssl rand -hex 24 > password
jq -n --rawfile owner owner --rawfile password password \
    '{token: ($owner | rtrimstr("\n")), displayName: "Trial owner", password: ($password | rtrimstr("\n"))}' |
    put auth/setup | jq -er .id > account
login() {
    jq -n --rawfile id account --rawfile password password \
        '{accountId: ($id | rtrimstr("\n")), password: ($password | rtrimstr("\n")), delivery: "bearer"}' |
        put "auth/sessions/$(cat /proc/sys/kernel/random/uuid)" |
        jq -er '"Authorization: Bearer " + .token' > authorization
    api installation -H @authorization | jq -er .id
}
login > original
stop
boot
await_console 'Canaveral node ready at'
await_console 'canaveral-health: OK release'
grep -qF "$fingerprint" console || { echo "Node certificate changed on reboot" >&2; exit 1; }
login > reopened
cmp original reopened
echo "Owner login and installation identity survived a second boot"
