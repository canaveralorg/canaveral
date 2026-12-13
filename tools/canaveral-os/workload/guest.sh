#!/bin/bash
# Driven only over the lab guest's private serial console.
set -Eeuo pipefail
umask 077
trap 'echo "workload guest failed at $LINENO"' ERR
test "$(findmnt -no SOURCE /mnt)" = "$(readlink -f /dev/disk/by-id/virtio-CNVWORKLOAD)"
test "$(findmnt -no PARTLABEL /var)" = canaveral-var
state=/var/lib/canaveral-core
runtime=/run/canaveral-core
root=/var/lib/canaveral-host
queue=$root/queue
export PATH=/run/runtime/bin:/usr/sbin:/usr/bin
address=10.0.2.15
registry=10.77.0.1
read -r app < /mnt/app
[[ $app == hello || $app == postgres || $app == ntfy || $app == trio ]]
number=1
if [[ $app == trio ]]; then
    number=$(cat /mnt/number)
    [[ $number =~ ^[123]$ ]]
    address=192.168.76.1$number
fi
guard=$runtime/project-guard
run() {
    local unit=$1
    shift
    systemd-run --quiet --unit="$unit" --setenv=PATH="$PATH" \
        --setenv=CANAVERAL_PRIVATE_REGISTRY_IPS="$registry" \
        --setenv=CANAVERAL_HOST_EXECUTOR_QUEUE="$queue" "$@"
}
prepare() {
    install -d -m700 "$state" "$runtime" "$root" "$queue" "$root/images" /run/runtime/bin
    if [[ $app == trio ]]; then
        grep -qF "inet $address/24 " <<< "$(ip -4 -o addr show)"
    fi
    if [[ $app == postgres || $app == ntfy ]]; then
        grep -Fq 'inet 192.168.76.2/30 ' <<< "$(ip -4 -o addr show)"
        local volume=/dev/disk/by-id/virtio-CNVDATA
        test "$(blkid -s UUID -o value "$volume")" = "$(cat /mnt/data.uuid)"
        install -d -m700 "$root/data"
        mount -t ext4 -o nosuid,nodev,noexec "$volume" "$root/data"
        chown 65534:65534 "$root/data"
        chmod 0700 "$root/data"
    fi
    install -m755 /mnt/bin/* /run/runtime/bin/
    (cd /run/runtime && sha256sum --check /mnt/binaries.sha256)
    ip addr add "$registry/32" dev lo
    bash /mnt/registry.sh "$registry"
    cd "$state"
    echo '{}' > "$runtime/config.json"
    if [[ $number != 1 ]]; then
        # A separate, non-logging virtio port carries only this node's offer.
        local port offer
        port=$(grep -lFx canaveral.join /sys/class/virtio-ports/*/name)
        port=${port%/name}
        exec 8<>"/dev/${port##*/}"
        echo "Awaiting enrolment $number"
        until IFS= read -r -t 120 offer <&8; do sleep 0.2; done
        exec 8>&-
        /mnt/canaverald --output json join --system --name "trio-$number" --state-dir "$state" <<< "$offer" >/dev/null
        unset offer
        run core /mnt/canaverald serve --system --config "$runtime/config.json" \
            --state-dir "$state" --runtime-dir "$runtime" --control false --host true \
            --mesh-advertise "198.18.124.$number:51820"
        echo "Member joined $number"
        return
    fi
    /mnt/ensure-identity "$address"
    run core /mnt/canaverald serve --system --config "$runtime/config.json" \
        --state-dir "$state" --runtime-dir "$runtime" --control true --host true \
        --ordinary-renewal true --registry-imports /run/imports.json \
        --replication-bind 127.0.0.1:18444 --enrolment-bind "$address:18443" \
        --mesh-advertise 198.18.124.1:51820 --bind "$address:8443" \
        --origin "https://$address:8443" --tls-key "$state/node.key" --tls-cert "$state/node.pem"
    for _ in {1..60}; do
        if test -s node-enrolment.json && [[ $(curl -s --noproxy '*' --cacert node.pem --max-time 2 \
            -o /dev/null -w '%{http_code}' "https://$address:8443/api/v1/installation") == 401 ]]; then
            break
        fi
        systemctl is-active --quiet core
        sleep 1
    done
    test -s node-enrolment.json
    test "$(curl -sS --noproxy '*' --cacert node.pem --max-time 2 -o /dev/null -w '%{http_code}' \
        "https://$address:8443/api/v1/installation")" = 401
    openssl x509 -in node.pem -noout -fingerprint -sha256
    if test -s operator-setup.token; then printf 'Owner setup code: %s\n' "$(cat operator-setup.token)"; fi
    echo "Control online $(cat /proc/sys/kernel/random/boot_id)"
}
mesh() {
    local options=() topology=(--single-node) peer
    if [[ $app == trio ]]; then
        topology=()
        for peer in 1 2 3; do
            if [[ $peer != "$number" ]]; then
                topology+=(--peer "198.18.124.$peer=192.168.76.1$peer")
            fi
        done
    fi
    sysctl -qw net.ipv4.ip_forward=1 net.ipv4.conf.all.rp_filter=0 net.ipv4.conf.default.rp_filter=0
    if test -e /proc/sys/net/bridge/bridge-nf-call-iptables; then
        sysctl -qw net.bridge.bridge-nf-call-iptables=0
    fi
    bash /mnt/provision_mesh_linux.sh prepare "${topology[@]}" --acknowledge-host-forwarding \
        --namespace cnv-mesh --host-link cnv-mesh-host --installation "$1" --node "$2" \
        --endpoint "198.18.124.$number" --gateway 169.254.241.1
    install -d -m700 "$state/mesh-adapter" "$runtime/mesh-bpffs"
    if [[ $app == postgres || $app == ntfy || $app == trio ]]; then
        ip netns exec cnv-mesh sysctl -qw net.ipv4.ip_forward=1
        if [[ -e /proc/sys/net/bridge/bridge-nf-call-iptables ]]; then
            ip netns exec cnv-mesh sysctl -qw net.bridge.bridge-nf-call-iptables=0
        fi
        options=(--project-guard "$guard")
    fi
    mount -t bpf -o mode=0700 bpf "$runtime/mesh-bpffs"
    run mesh ip netns exec cnv-mesh /mnt/canaverald mesh-worker \
        --socket "$runtime/mesh.sock" --bpffs "$runtime/mesh-bpffs" \
        --adapter-runtime "$state/mesh-adapter" --inside g-in --outside g-out --underlay mesh-lan "${options[@]}"
}
tool() {
    local path
    path=$(realpath "$(command -v "$1")")
    jq -n --arg path "$path" --arg sha "$(sha256sum "$path" | cut -d ' ' -f1)" '{path:$path,sha256:$sha}'
}
executor() {
    if [[ ! -e $root/cache.ext4 ]]; then
        truncate -s 384M "$root/cache.ext4"
        mkfs.ext4 -q "$root/cache.ext4"
    fi
    mount -o loop,nodev,nosuid "$root/cache.ext4" "$root/images"
    chmod 0700 "$root/images"
    echo '+cpu +memory +pids' > /sys/fs/cgroup/cgroup.subtree_control
    mkdir /sys/fs/cgroup/canaveral-executor
    install -d -m700 /run/engine
    cat >/run/engine/config.toml <<CONFIG
version = 3
root = "$root/images"
state = "/run/engine/state"
disabled_plugins = ["io.containerd.cri.v1.images", "io.containerd.cri.v1.runtime", "io.containerd.nri.v1.nri"]
[grpc]
  address = "/run/engine/containerd.sock"
CONFIG
    run engine /run/runtime/bin/containerd --config /run/engine/config.toml
    socket=/run/engine/containerd.sock
    # Concurrent KVM guests can spend more than 30s starting the engine.
    for _ in {1..120}; do
        test ! -S "$socket" || break
        systemctl is-active --quiet engine
        sleep 1
    done
    test -S "$socket"
    chmod 0600 "$socket"
    jq -n --arg app "$app" --arg runtime "$runtime" --arg guard "$guard" --arg number "$number" \
        --arg root "$root" --arg socket "$socket" --arg version "$(cat /mnt/version)" \
        --argjson ctr "$(tool ctr)" --argjson shim "$(tool containerd-shim-runc-v2)" \
        --argjson runc "$(tool runc)" --argjson ip "$(tool ip)" --argjson nft "$(tool nft)" \
        --argjson nsenter "$(tool nsenter)" --argjson conntrack "$(tool conntrack)" '
        {organisation:"10000000-0000-4000-8000-000000000001",
         runtimeRoot:($root+"/runtime"),networkRoot:($root+"/network"),
         registryStaging:($root+"/registry-staging"),imageRoot:($root+"/images"),
         containerdSocket:$socket,containerdVersion:$version,
         cgroupParent:"/sys/fs/cgroup/canaveral-executor",cpuMillis:1000,
         memoryBytes:268435456,processLimit:64,imageCacheBytes:402653184,imageBytes:134217728,
         range:{base:"10.80.0.0",prefix:24,project_prefix:28},
         ctr:$ctr,shim:$shim,runc:$runc,ip:$ip,nft:$nft,nsenter:$nsenter,conntrack:$conntrack}
        + (if $app == "postgres" or $app == "ntfy" or $app == "trio" then {
            ingress:($number == "1"),
            routedNetwork:{namespace:"/run/netns/cnv-mesh",interface:"cnvwg0",
                           meshRuntime:$runtime,projectGuard:$guard}
          } else {} end)
        | (if $app == "trio" then .range.base = ("10.8"+$number+".0.0") else . end)
        + (if $app == "postgres" or $app == "ntfy" then {
            labData:{project:"10000000-0000-4000-8000-000000000002",
                     service:"10000000-0000-4000-8000-000000000003",member:$app}
          } else {} end)' \
        > "$root/executor.json"
    run executor --property=LimitNOFILE=65536 /mnt/canaverald host-executor --state-dir "$state" --queue "$queue" --config "$root/executor.json"
}
case $1 in
    prepare) prepare ;;
    host) mesh "$2" "$3"; executor; echo 'Host started' ;;
    stop-postgres)
        [[ $app == postgres && $2 =~ ^[1-9][0-9]*$ ]]
        mountpoint -q "$root/data"
        # A normal execution fence must contain tasks immediately. Request a
        # planned fast shutdown in the lab *before* retiring the service.
        generation=$(jq -er .generation "$queue/$2-intent.json")
        [[ $generation =~ ^[0-9a-f-]{36}$ ]]
        pin=$queue/$generation/netns
        mountpoint -q "$pin"
        ctr=(ctr --address /run/engine/containerd.sock --namespace org-10000000000040008000000000000001)
        task=$("${ctr[@]}" tasks list | awk 'NR > 1 {print $1, $2, $3}')
        [[ $task =~ ^(cnv-[a-f0-9]{64})\ ([1-9][0-9]*)\ RUNNING$ ]]
        id=${BASH_REMATCH[1]}
        pid=${BASH_REMATCH[2]}
        [[ /proc/$pid/ns/net -ef $pin && /proc/$pid/root/data -ef $root/data ]]
        [[ $(readlink "/proc/$pid/exe") == /usr/lib/postgresql/17/bin/postgres ]]
        "${ctr[@]}" tasks kill --signal SIGINT "$id"
        for _ in {1..90}; do
            if [[ ! -e $root/data/pgdata/postmaster.pid ]] &&
                LC_ALL=C /mnt/pg_controldata "$root/data/pgdata" |
                    grep -E '^Database cluster state: +shut down$' >/dev/null; then
                echo "PostgreSQL shut down for permit $2"
                exit 0
            fi
            sleep 1
        done
        exit 1 ;;
    sync-data)
        [[ $app == ntfy && $2 =~ ^[1-9][0-9]*$ ]]
        mountpoint -q "$root/data"
        test -s "$root/data/messages.db"
        sync
        echo "Data synced for permit $2" ;;
    probe)
        # Read through the task's own isolated network. No ingress is published.
        [[ $2 =~ ^[1-9][0-9]*$ ]]
        generation=$(jq -er .generation "$queue/$2-intent.json")
        [[ $generation =~ ^[0-9a-f-]{36}$ ]]
        pin=$queue/$generation/netns
        mountpoint -q "$pin"
        test "$app" = hello
        body=$(nsenter --net="$pin" curl --noproxy '*' -fsS --max-time 4 http://127.0.0.1:8080/)
        test "$body" = hello-canaveral
        sync
        echo "HTTP success $app permit $2" ;;
    *) exit 2 ;;
esac
