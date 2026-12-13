#!/bin/bash
# Run in a disposable ARM64 Linux builder. Only the app crosses the isolated LAN.
set -Eeuo pipefail
umask 077
here=$(cd "$(dirname "$0")" && pwd)
cleanup() {
    if [[ -n $relay ]]; then kill "$relay" 2>/dev/null || true; fi
    rm -rf -- "${work:?}"
}
if [[ $# == 0 || ( $# == 1 && $1 == --check ) ]]; then
    mode=${1-serve}
    out=$(realpath "${WORKLOAD_DIR:-$HOME/canaveral-workload}")
    [[ -s $out/trio-v1/canaveral_1.raw && -x $out/canaverald && -x $out/canaveral ]] ||
        { echo 'Run workload/build.sh trio first' >&2; exit 1; }
    work=$(mktemp -d "$out/trio.XXXXXXXX")
    relay=
    trap cleanup EXIT
    trap 'exit 143' TERM
    trap 'exit 129' HUP
    cd "$here"
    export CGO_ENABLED=0
    go test main.go main_test.go
    go build -trimpath -ldflags='-s -w' -o "$work/trio" main.go
    cd "$work"
    echo "Private working directory $work"
    # Lima forwards this loopback port to the Mac. No control ports are forwarded.
    if [[ $mode == serve ]]; then
        socat TCP4-LISTEN:19090,bind=127.0.0.1,reuseaddr,fork UNIX-CONNECT:./browser.sock &
        relay=$!
        sleep 0.2
        kill -0 "$relay"
    fi
    sudo -n unshare --net -- bash -ec '
        ip link set lo up
        ip link add trio0 type bridge
        ip address add 192.168.76.1/24 dev trio0
        ip link set trio0 up
        for n in 1 2 3; do
            ip tuntap add dev "tap$n" mode tap user "$SUDO_USER"
            ip link set "tap$n" master trio0
            ip link set "tap$n" up
        done
        exec runuser -u "$SUDO_USER" -- bash "$1" --isolated "$2" "$3"
    ' trio "$here/run.sh" "$out" "$mode"
    exit
fi
[[ $# == 3 && $1 == --isolated && $EUID != 0 && -w /dev/kvm ]]
[[ -z $(ip route show default) && $(ip -o link show | wc -l) == 5 ]]
out=$2
export CLI=$out/canaveral
guests=()
stop() {
    for pid in "${guests[@]}"; do kill "$pid" 2>/dev/null || true; done
    wait || true
}
trap stop EXIT
trap 'exit 143' TERM
trap 'exit 129' HUP
mkdir -p disk/lib
cp -R /opt/canaveral-container-runtime/. disk/
cp "$out/canaverald" trio "$here/../"{guest,registry}.sh "$here/../../usb/ensure-identity" disk/
printf 'trio\n' > disk/app
cp "$here/../../../../script/provision_mesh_linux.sh" disk/
cp "$here/../../../../script/lib/mesh_linux_links.sh" disk/lib/
serial() { printf '%s\n' "$2" | socat - UNIX-CONNECT:"serial$1" >/dev/null; }
await_event() {
    local remaining=300
    until grep -qaE "$2" "console$1"; do
        if grep -qa 'workload guest failed at' "console$1" || (( --remaining <= 0 )); then
            echo "Guest $1 did not reach $2" >&2
            grep -aoE 'workload guest failed at [0-9]+|workload registry: [a-z ]+' "console$1" >&2 || true
            return 1
        fi
        kill -0 "${guests[$1-1]}" || return 1
        sleep 1
    done
}
for n in 1 2 3; do
    echo "$n" > disk/number
    truncate -s 512M "lab$n.raw"
    /usr/sbin/mkfs.ext4 -q -d disk "lab$n.raw"
    cp --sparse=always "$out/trio-v1/canaveral_1.raw" "node$n.raw"
    cp /usr/share/AAVMF/AAVMF_VARS.fd "vars$n.fd"
    : > "console$n"
    qemu-system-aarch64 -machine virt -accel kvm -cpu host -smp 2 -m 2560 \
        -drive if=pflash,format=raw,readonly=on,file=/usr/share/AAVMF/AAVMF_CODE.no-secboot.fd \
        -drive "if=pflash,format=raw,file=vars$n.fd" \
        -drive "if=virtio,format=raw,file=node$n.raw" \
        -drive "if=none,id=lab,format=raw,readonly=on,file=lab$n.raw" \
        -device virtio-blk-pci,drive=lab,serial=CNVWORKLOAD \
        -nic user,restrict=on,model=virtio-net-pci \
        -netdev "tap,id=lan,ifname=tap$n,script=no,downscript=no" \
        -device "virtio-net-pci,netdev=lan,mac=52:54:00:76:00:1$n" \
        -chardev "socket,id=offer,path=offer$n,server=on,wait=off" \
        -device virtio-serial-pci -device virtserialport,chardev=offer,name=canaveral.join \
        -chardev "socket,id=term,path=serial$n,server=on,wait=off,logfile=console$n" \
        -serial chardev:term -monitor none -display none &
    guests+=("$!")
done
for n in 1 2 3; do
    await_event "$n" 'canaveral-health: OK release'
    await_event "$n" 'root@.*#'
    echo "Node $n booted Canaveral OS"
    serial "$n" 'mount -o ro,nosuid,nodev /dev/disk/by-id/virtio-CNVWORKLOAD /mnt && bash /mnt/guest.sh prepare'
done
await_event 1 'Control online [0-9a-f-]{36}'
api=192.168.76.11:8443
cnv() {
    timeout 45 "$CLI" --api "https://$api" --ca-cert "$PWD/node.pem" \
        --session-file "$PWD/session" --output json "$@"
}
timeout 10 openssl s_client -connect "$api" -showcerts </dev/null 2>/dev/null | openssl x509 -out node.pem
fingerprint=$(openssl x509 -in node.pem -noout -fingerprint -sha256 | cut -d= -f2)
grep -qaF "$fingerprint" console1
tr -d '\r' <console1 | sed -n 's/^.*Owner setup code: //p' >owner
openssl rand -hex 24 >password
cnv setup --credential-file "$PWD/owner" --display-name "Cluster operator" --password-file "$PWD/password" |
    jq -er .id > account
cnv login "$(cat account)" --password-file "$PWD/password" >/dev/null
cnv status | jq -er '.installation.id' > installation
echo '{"control":false,"host":["vm"]}' > roles.json
for n in 2 3; do
    await_event "$n" "Awaiting enrolment $n"
    cnv join-token create --name "trio-$n" --roles-file "$PWD/roles.json" |
        jq -er .joinString | socat -u - UNIX-CONNECT:"offer$n"
    await_event "$n" "Member joined $n"
    echo "Node $n joined"
done
cnv node list > nodes.json
jq -e '(.items | length == 3 and (map(.id) | unique | length) == 3 and all(.cluster.state == "active"))' nodes.json >/dev/null
installation=$(cat installation)
for n in 1 2 3; do
    node=$(jq -er --arg name "trio-$n" '.items[] | select(if $name == "trio-1" then .cluster.roles.control else .name == $name end) | .id' nodes.json)
    [[ $installation =~ ^[0-9a-f-]{36}$ && $node =~ ^[0-9a-f-]{36}$ ]]
    echo "$node" > "id$n"
    serial "$n" "bash /mnt/guest.sh host $installation $node"
done
for n in 1 2 3; do await_event "$n" 'Host started'; done
echo 'Three host executors started'
bash "$here/../deploy.sh" deploy trio
# Exercise the real published route. A ready service can still be unreachable
# from ingress, or only answer from the local replica.
deadline=$((SECONDS + 90))
declare -A workers=() renderers=()
while (( SECONDS < deadline && ${#workers[@]} < 3 )); do
    if curl -q --noproxy '*' -fs --max-time 5 -D headers -o /dev/null http://192.168.76.11:9000/health; then
        worker=$(awk 'tolower($1)=="x-worker:" {sub(/\r$/, "", $2); print $2}' headers)
        renderer=$(awk 'tolower($1)=="x-sidecar:" {sub(/\r$/, "", $2); print $2}' headers)
        [[ $worker =~ ^10\.[0-9]+\.[0-9]+\.[0-9]+$ && $renderer =~ ^[0-9a-f]{8}$ ]]
        workers[$worker]=$renderer
        renderers[$renderer]=$worker
    fi
    sleep 0.2
done
[[ ${#workers[@]} == 3 && ${#renderers[@]} == 3 ]] ||
    { echo 'Ingress did not reach three web and renderer pairs' >&2; exit 1; }
echo 'Three web and renderer pairs answered through Canaveral ingress'
if [[ $3 == --check ]]; then exit 0; fi
socat UNIX-LISTEN:./browser.sock,mode=0600,fork TCP4:192.168.76.11:9000 &
guests+=("$!")
echo 'Browser ready on http://127.0.0.1:19090/'
wait -n
