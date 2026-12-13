#!/bin/bash
# Run in the disposable arm64 Linux builder, never on a physical node.
set -euo pipefail
umask 077
here=$(cd "$(dirname "$0")" && pwd)
if [[ ${1-} != --isolated ]]; then
    app=${1-hello}
    if (( $# > 1 )) || [[ $app != hello && $app != ntfy && $app != postgres ]]; then
        echo "Usage: $0 [hello|ntfy|postgres]" >&2
        exit 2
    fi
    out=$(realpath "${WORKLOAD_DIR:-$HOME/canaveral-workload}")
    test -s "$out/$app" || { echo "Run build.sh $app first" >&2; exit 1; }
    test -s "$out/lan-v1/canaveral_1.raw" || { echo "Run build.sh $app to refresh the lab OS" >&2; exit 1; }
    # The client sees the same address as the certificate. No external
    # network exists in this namespace. Drop privileges before running QEMU.
    exec sudo -n unshare --net -- bash -ec '
        ip link set lo up
        ip addr add 10.0.2.15/32 dev lo
        if [[ $3 == ntfy || $3 == postgres ]]; then
            ip tuntap add dev trial-lan mode tap user "$SUDO_USER"
            ip addr add 192.168.76.1/30 dev trial-lan
            ip link set trial-lan up
        fi
        exec runuser -u "$SUDO_USER" -- bash "$1" --isolated "$2" "$3"
    ' trial "$here/rehearse.sh" "$out" "$app"
fi
[[ $# == 3 && $EUID != 0 && ( $3 == hello || $3 == ntfy || $3 == postgres ) ]]
out=$2
app=$3
if [[ $app == ntfy || $app == postgres ]]; then
    test "$(ip -o link show | wc -l)" = 2
    grep -Fq 'inet 192.168.76.1/30 ' <<< "$(ip -4 -o addr show dev trial-lan)"
    test -z "$(ip route show default)"
else
    test "$(ip -o link show | wc -l)" = 1
fi
export CLI=$out/canaveral
work=$(mktemp -d "$out/trial.XXXXXXXX")
cd "$work"
guest=
proxy=
stop() {
    if [[ -n $guest ]]; then
        kill "$guest" 2>/dev/null || true
        wait "$guest" 2>/dev/null || true
        guest=
    fi
}
serial() { printf '%s\n' "$1" | socat - UNIX-CONNECT:serial; }
cleanup() {
    result=$?
    if (( result != 0 )) && [[ -S serial ]]; then
        serial 'journalctl -b -u core -u mesh -u executor -u engine --no-pager -n 25 -o cat' || true
        sleep 1
        grep -aoE 'workload guest failed at [0-9]+|ntfy probe failed at [a-z]+|condition="?[^" ]+|[a-z_]+_(failed|unavailable|invalid|refused|missing)|workload registry: [a-z ]+' console | tail -15 >&2 || true
    fi
    stop
    if [[ -n $proxy ]]; then
        kill "$proxy" 2>/dev/null || true
        wait "$proxy" 2>/dev/null || true
    fi
    rm -rf -- "$work"
}
trap cleanup EXIT
trap 'exit 143' TERM
trap 'exit 129' HUP
mkdir -p disk/lib
cp -R /opt/canaveral-container-runtime/. disk/
cp "$out/canaverald" "$out/$app" "$here/"{guest,registry}.sh "$here/../usb/ensure-identity" disk/
printf '%s\n' "$app" > disk/app
devices=()
cpus=2
if [[ $app == ntfy || $app == postgres ]]; then
    # Format once, outside the boot loop. Never format on a guest retry.
    cat /proc/sys/kernel/random/uuid > disk/data.uuid
    if [[ $app == postgres ]]; then
        cpus=4
        export POSTGRES_PLAN=$out/postgres-lab
        export PATH=/usr/lib/postgresql/17/bin:$PATH
        bash "$here/postgres.sh" init "$out"
    else
        echo '1432d9e21b83dff1f174985f91631083ddab5ac4096fa482e0b6c7914fade49c  disk/ntfy' | sha256sum --check
        truncate -s 128M data.raw
        /usr/sbin/mkfs.ext4 -q -U "$(cat disk/data.uuid)" -L cnv-data data.raw
    fi
    devices=(-drive "if=none,id=data,format=raw,file=data.raw"
        -device "virtio-blk-pci,drive=data,serial=CNVDATA"
        -netdev "tap,id=lan,ifname=trial-lan,script=no,downscript=no"
        -device "virtio-net-pci,netdev=lan,mac=52:54:00:76:00:02")
fi
cp "$here/../../../script/provision_mesh_linux.sh" disk/
cp "$here/../../../script/lib/mesh_linux_links.sh" disk/lib/
truncate -s 512M lab.raw
/usr/sbin/mkfs.ext4 -q -d disk lab.raw
cp --sparse=always "$out/lan-v1/canaveral_1.raw" node.raw
cp /usr/share/AAVMF/AAVMF_VARS.fd vars.fd

await_console() {
    local remaining=${2:-180}
    while (( remaining-- > 0 )); do
        if grep -qaE 'workload guest failed at' console; then break; fi
        if grep -qaE "$1" console; then return; fi
        kill -0 "$guest" || break
        sleep 1
    done
    echo "Missing guest event $1" >&2
    return 1
}
cnv() {
    "$CLI" --api https://10.0.2.15:8443 --ca-cert "$PWD/node.pem" \
        --session-file "$PWD/session" --output json "$@"
}
# Let QEMU see a loopback client instead of the guest's own source IP.
socat TCP4-LISTEN:8443,bind=10.0.2.15,reuseaddr,fork TCP4:127.0.0.1:18443 &
proxy=$!
for phase in deploy verify; do
    : > console
    qemu-system-aarch64 -machine virt -accel kvm -cpu host -smp "$cpus" -m 3072 \
        -drive if=pflash,format=raw,readonly=on,file=/usr/share/AAVMF/AAVMF_CODE.no-secboot.fd \
        -drive if=pflash,format=raw,file=vars.fd \
        -drive if=virtio,format=raw,file=node.raw \
        -drive if=none,id=lab,format=raw,readonly=on,file=lab.raw \
        -device virtio-blk-pci,drive=lab,serial=CNVWORKLOAD \
        -nic user,restrict=on,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:18443-:8443 \
        "${devices[@]}" \
        -chardev socket,id=term,path=serial,server=on,wait=off,logfile=console \
        -serial chardev:term -monitor none -display none &
    guest=$!
    await_console 'canaveral-health: OK release'
    await_console "root@.*#"
    echo "Canaveral OS booted for $phase"
    serial 'mount -o ro,nosuid,nodev /dev/disk/by-id/virtio-CNVWORKLOAD /mnt && bash /mnt/guest.sh prepare'
    await_console 'Control online [0-9a-f-]{36}'
    boot=$(grep -aoE 'Control online [0-9a-f-]{36}' console)
    if [[ $phase == deploy ]]; then
        timeout 10 openssl s_client -connect 10.0.2.15:8443 -showcerts </dev/null 2>/dev/null | openssl x509 -out node.pem
        fingerprint=$(openssl x509 -in node.pem -noout -fingerprint -sha256 | cut -d= -f2)
        grep -qaF "$fingerprint" console
        tr -d '\r' <console | sed -n 's/^.*Owner setup code: //p' >owner
        test -s owner
        openssl rand -hex 24 >password
        cnv setup --credential-file "$PWD/owner" --display-name "Trial owner" --password-file "$PWD/password" |
            jq -er .id > account
        original=$boot
    else
        test "$original" != "$boot"
        grep -qaF "$fingerprint" console
    fi
    cnv login "$(cat account)" --password-file "$PWD/password" >/dev/null
    cnv status | jq -er '[.installation.id,.nodes[0].id] | join(" ")' > "$phase.ids"
    cmp deploy.ids "$phase.ids"
    ids=$(cat "$phase.ids")
    [[ $ids =~ ^[0-9a-f-]{36}\ [0-9a-f-]{36}$ ]]
    serial "bash /mnt/guest.sh host $ids"
    await_console 'Host started'
    echo 'Control and host started'
    bash "$here/deploy.sh" "$phase" "$app"
    permit=$(cat "$phase.permit")
    [[ $permit =~ ^[1-9][0-9]*$ ]]
    if [[ $app == ntfy || $app == postgres ]]; then
        bash "$here/probe-$app.sh" "$phase"
        echo "$app LAN round trip verified on permit $permit"
        if [[ $phase == verify ]]; then
            bash "$here/deploy.sh" withdraw "$app"
            bash "$here/probe-ntfy.sh" withdrawn
            if [[ $app == postgres ]]; then
                serial "bash /mnt/guest.sh stop-postgres $permit"
                await_console "PostgreSQL shut down for permit ${permit}[[:space:]]" 100
                echo 'PostgreSQL confirmed a clean shutdown before service retirement'
                scope=(permanent --organisation 10000000-0000-4000-8000-000000000001
                    --project 10000000-0000-4000-8000-000000000002 service)
                service=10000000-0000-4000-8000-000000000003
                version=$(cnv "${scope[@]}" show "$service" |
                    jq -er 'select(.spec.name == "postgres") | .version')
                cnv "${scope[@]}" delete "$service" --version "$version" >/dev/null
            fi
        fi
        # PostgreSQL must recover from the loss of the guest without a
        # shutdown checkpoint or an extra guest-wide sync from the harness.
        if [[ $app == ntfy ]]; then
            serial "bash /mnt/guest.sh sync-data $permit"
            await_console "Data synced for permit ${permit}[[:space:]]" 30
        fi
    else
        serial "bash /mnt/guest.sh probe $permit"
        await_console "HTTP success $app permit ${permit}[[:space:]]" 30
        echo "Received hello-canaveral over HTTP on permit $permit"
    fi
    stop
done
echo 'The same installation, node and service recovered after a cold boot'
