#!/usr/bin/env bash
# Streamed into an owned Linux guest. Mutations run in a transient systemd unit.
set -euo pipefail

# Each transient worker keeps the exact table name it must remove.
fault_table_prefix=cvl_lab_fault_

refuse() { printf 'fault: %s\n' "$*" >&2; exit 1; }
event() {
  local uptime
  read -r uptime _ < /proc/uptime
  printf '%s uptime=%s id=%s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%S.%NZ)" "$uptime" "$id" "$*"
}

lab_ip() {
  [[ $1 =~ ^192\.168\.104\.([1-9][0-9]{0,2})$ ]] && (( BASH_REMATCH[1] <= 254 )) || return 1
  # With SSH on user-v2, Lima assigns .1 to a guest and uses .2 for
  # the gateway. Never accept the SSH gateway as either side of a cut.
  if [[ ${SSH_CONNECTION:-} == '192.168.104.2 '* ]]; then
    [[ $1 != 192.168.104.2 ]]
  else
    [[ $1 != 192.168.104.1 ]]
  fi
}

fault_link() {
  local iface=$1 client client_port server server_port extra
  [[ $iface =~ ^[A-Za-z0-9_][A-Za-z0-9_.-]{0,14}$ ]] || refuse 'invalid user-v2 interface'
  read -r client client_port server server_port extra <<< "${SSH_CONNECTION:-}"
  [[ -n $client && -n $server && $client_port =~ ^[1-9][0-9]{0,4}$ && $client_port -le 65535 &&
     $server_port == 22 && -z $extra && $SSH_CONNECTION == "$client $client_port $server $server_port" ]] ||
    refuse 'cannot verify SSH endpoints'
  if [[ $client == *192.168.104.* || $server == *192.168.104.* ]]; then
    # Lima 2.3.1 can report lima0 in its configuration but expose the
    # sole user-v2 link as eth0. Only its directly observed SSH gateway
    # can use that layout. Never infer the interface from the peer.
    if [[ $client != 192.168.104.2 || ( $iface != lima0 && $iface != eth0 ) ]] || ! lab_ip "$server" ||
      ! ip -j -4 route show default | jq -se --arg client "$client" --arg server "$server" '
        length == 1 and (.[0] | length == 1 and (.[0] |
          .dev == "eth0" and .gateway == $client and .prefsrc == $server))' >/dev/null; then
      refuse 'cannot verify the user-v2 SSH gateway'
    fi
    iface=eth0
  fi
  printf '%s\n' "$iface"
}

address() {
  local iface ip
  iface=$(fault_link "$1") || exit 1
  ip=$(ip -j -4 address show dev "$iface" scope global | jq -er '
    [.[].addr_info[] | select(.prefixlen == 24 and .scope == "global") | .local] |
    select(length == 1) | .[0]') || refuse 'expected one global /24 address on user-v2'
  lab_ip "$ip" || refuse 'address is outside the pinned user-v2 guest range'
  if [[ ${SSH_CONNECTION:-} == '192.168.104.2 '* && $SSH_CONNECTION != *" $ip 22" ]]; then
    refuse 'SSH server does not match the user-v2 address'
  fi
  printf '%s\n' "$ip"
}

route_to_peer() {
  local iface=$1 own=$2 peer=$3 current
  iface=$(fault_link "$iface") || exit 1
  lab_ip "$own" && lab_ip "$peer" && [[ $own != "$peer" ]] || refuse 'invalid fault address pair'
  current=$(address "$iface") || exit 1
  [[ $current == "$own" ]] || refuse 'user-v2 address changed'
  ip -j -4 route get "$peer" | jq -se --arg iface "$iface" --arg own "$own" '
    length == 1 and (.[0] | length == 1 and (.[0] |
      .dev == $iface and .prefsrc == $own and (.gateway // null) == null))' >/dev/null ||
    refuse 'peer is not directly routed through user-v2'
  # The routed mesh uses a separate endpoint through this next hop. The
  # input/output rules below cannot isolate forwarded traffic.
  ip -j -4 route show table all via "$peer" | jq -se 'length == 1 and .[0] == []' >/dev/null ||
    refuse 'the peer routes other endpoints; a direct address cut would be incomplete'
}

validate_daemon_target() {
  local LC_ALL=C
  [[ $daemon =~ ^[a-zA-Z0-9_][a-zA-Z0-9_.@:-]*\.service$ ]] ||
    refuse 'expected one systemd daemon service name'
  [[ $daemon_binary =~ ^(/[a-zA-Z0-9_.-]+)+/canaverald$ ]] ||
    refuse 'expected an absolute path to the canaverald binary'
}

daemon_identity() {
  local pid invocation
  systemctl is-active --quiet "$daemon" || refuse "start $daemon in the guest first"
  pid=$(systemctl show --property=MainPID --value "$daemon")
  invocation=$(systemctl show --property=InvocationID --value "$daemon")
  [[ $pid =~ ^[1-9][0-9]*$ && $pid != 1 && $invocation =~ ^[0-9a-f]{32}$ &&
     $(readlink "/proc/$pid/exe") == "$daemon_binary" ]] ||
    refuse "the active main process of $daemon is not $daemon_binary"
  printf '%s %s\n' "$invocation" "$pid"
}

signal_daemon() {
  systemctl kill --kill-whom=main --signal="$1" "$daemon"
}

qmp() {
  # Connect only to a private, explicitly opted-in standalone KVM fixture.
  /opt/canaveral-lab/bin/node --input-type=module - "$1" "$state/qmp-id" <<'JS'
import { lstatSync, readFileSync, writeFileSync } from 'node:fs';
import { createConnection } from 'node:net';
import { createInterface } from 'node:readline';

const [action, marker] = process.argv.slice(2);
const directory = '/run/canaveral-lab-qemu';
const path = `${directory}/qmp.sock`;
const parent = lstatSync(directory);
const entry = lstatSync(path, { bigint: true });
if (!parent.isDirectory() || parent.uid !== 0 || (parent.mode & 0o077) ||
    !entry.isSocket() || entry.uid !== 0n) throw new Error('QMP requires a private root-owned fixture socket');
const identity = `${entry.dev}:${entry.ino}`;
if (action === 'resume' && readFileSync(marker, 'utf8') !== identity) {
  throw new Error('fixture socket changed during the fault');
}

const socket = createConnection(path);
const reader = createInterface({ input: socket, crlfDelay: Infinity });
const deadline = setTimeout(() => socket.destroy(new Error('QMP reply deadline exceeded')), 4000);
const lines = reader[Symbol.asyncIterator]();
async function receive() {
  const { done, value } = await lines.next();
  if (done) throw new Error('fixture QMP disconnected');
  return JSON.parse(value);
}
async function request(execute) {
  socket.write(`${JSON.stringify({ execute, id: execute })}\n`);
  while (true) {
    const reply = await receive();
    if (reply.id === execute && Object.hasOwn(reply, 'return')) return reply.return;
    if (!reply.event) throw new Error(`unexpected QMP reply for ${execute}`);
  }
}

try {
  if (!(await receive()).QMP) throw new Error('missing QMP greeting');
  const connected = lstatSync(path, { bigint: true });
  if (`${connected.dev}:${connected.ino}` !== identity) throw new Error('fixture socket changed while connecting');
  await request('qmp_capabilities');
  const { name } = await request('query-name');
  const { enabled } = await request('query-kvm');
  if (name !== 'canaveral-lab-fault' || enabled !== true) throw new Error('expected the named nested KVM fixture');
  const { status, running } = await request('query-status');
  if (action === 'pause') {
    if (status !== 'running' || running !== true) throw new Error('fixture must be running before pause');
    writeFileSync(marker, identity, { flag: 'wx', mode: 0o600 });
    await request('stop');
    const paused = await request('query-status');
    if (paused.status !== 'paused' || paused.running !== false) throw new Error('fixture did not pause');
  } else {
    if (status === 'paused' && running === false) await request('cont');
    const resumed = await request('query-status');
    if (resumed.status !== 'running' || resumed.running !== true) throw new Error('fixture did not resume');
  }
} finally {
  clearTimeout(deadline);
  reader.close();
  socket.destroy();
}
JS
}

partition() {
  # A single atomic transaction. The matching element expires in the kernel
  # even if the worker or cleanup service is killed before deleting the table.
  local ingress='' rules
  if [[ $mode == partition ]]; then
    ingress="add chain ip $table input { type filter hook input priority -150; policy accept; }
add rule ip $table input iifname \"$iface\" ip saddr @peer ip daddr $own counter drop"
  fi
  rules="create table ip $table
add set ip $table peer { type ipv4_addr; flags timeout; }
add element ip $table peer { $peer timeout ${seconds}s }
add chain ip $table output { type filter hook output priority -150; policy accept; }
add rule ip $table output oifname \"$iface\" ip saddr $own ip daddr @peer counter drop
$ingress"
  : > "$state/partition"
  nft -f - <<< "$rules" || return
}

worker() {
  local identity
  case $mode in
    partition|partition-one-way) partition ;;
    daemon-pause|daemon-kill)
      identity=$(daemon_identity) || exit 1
      if [[ $mode == daemon-kill ]]; then
        signal_daemon SIGKILL
        event applied
        return
      fi
      # Freeze the daemon service as a unit. A systemd job automatically
      # thaws the unit before a restart. Never leave a new process stopped.
      [[ $(systemctl show -p FreezerState --value "$daemon") == running ]] ||
        refuse 'the daemon unit is not running or was already frozen'
      printf '%s\n' "$identity" > "$state/daemon-freeze"
      systemctl freeze "$daemon"
      [[ $(systemctl show -p FreezerState --value "$daemon") == frozen &&
         $(daemon_identity) == "$identity" ]] || refuse 'daemon changed during freeze'
      ;;
    vm-pause) qmp pause ;;
    *) refuse 'unknown worker mode' ;;
  esac
  event applied
  sleep "$seconds"
}

restore() {
  local status=0
  if [[ -f $state/partition ]]; then
    if nft list table ip "$table"; then
      nft delete table ip "$table" || status=1
    else
      # A failed atomic transaction may have created nothing.
      nft -j list tables | jq -e --arg table "$table" \
        'all(.nftables[]; .table.name != $table)' >/dev/null || status=1
    fi
  elif [[ -s $state/daemon-freeze ]]; then
    systemctl thaw "$daemon" || status=1
    [[ $(systemctl show -p FreezerState --value "$daemon") == running ]] || status=1
  elif [[ -s $state/qmp-id ]]; then
    qmp resume || qmp resume || status=1
  fi
  if (( status != 0 )); then
    event "cleanup_failed state=$state"
    return 1
  fi
  rm -rf -- "$state"
  event cleanup_finished
}

write_worker() {
  {
    printf 'set -euo pipefail\nexport LC_ALL=C PATH=/usr/sbin:/usr/bin:/sbin:/bin\n'
    printf 'id=%q mode=%q seconds=%q daemon=%q daemon_binary=%q table=%q iface=%q own=%q peer=%q state=%q\n' \
      "$id" "$mode" "$seconds" "$daemon" "$daemon_binary" "$table" "$iface" "$own" "$peer" "$state"
    declare -f refuse event daemon_identity signal_daemon qmp partition worker restore
    # shellcheck disable=SC2016 # Write the worker's dispatch literally.
    printf 'case $1 in worker) worker ;; restore) restore ;; *) exit 2 ;; esac\n'
  } > "$state/worker"
}

run_service() {
  local unit="canaveral-lab-fault-$id" state status=0 log
  local table="$fault_table_prefix$id"
  state=$(mktemp -d /run/canaveral-lab-fault.XXXXXXXX)
  # Keep the worker independent of SSH. It removes its private state in
  # ExecStopPost, which runs even when systemd terminates its main process.
  write_worker
  systemd-run --quiet --wait --collect --unit="$unit" --service-type=exec \
    --property=TimeoutStartSec=10s --property="RuntimeMaxSec=$((seconds + 12))s" --property=TimeoutStopSec=10s \
    --property="ExecStopPost=/bin/bash $state/worker restore" \
    /bin/bash "$state/worker" worker || status=$?
  # If registration itself failed, ExecStopPost could not remove this file.
  # A D-Bus/SSH disconnect can leave a submitted unit running, so retain it
  # unless systemd confirms that it has already been unloaded.
  if [[ -d $state && ! -e $state/partition && ! -e $state/daemon-freeze && ! -e $state/qmp-id &&
        $(systemctl show --property=LoadState --value "$unit.service") == not-found ]]; then
    rm -rf -- "$state"
  fi
  log=$(journalctl -b --no-pager -o cat -u "$unit.service") || return 1
  printf '%s\n' "$log"
  (( status == 0 )) && grep -q "id=$id applied$" <<< "$log" && grep -q "id=$id cleanup_finished$" <<< "$log"
}

apply_fault() {
  local mode=$1 seconds=$2 iface=$3 own=$4 peer=$5 daemon=$6 daemon_binary=$7
  case $mode in
    partition|partition-one-way)
      command -v nft >/dev/null || refuse 'install nftables in the guest before partitioning'
      iface=$(fault_link "$iface") || exit 1
      route_to_peer "$iface" "$own" "$peer"
      ;;
    vm-pause)
      [[ -c /dev/kvm && -x /opt/canaveral-lab/bin/node ]] || refuse 'vm-pause requires nested KVM and the lab Node executable'
      ;;
    daemon-pause|daemon-kill)
      validate_daemon_target
      event "daemon_target unit=$daemon binary=$daemon_binary"
      ;;
    guest-power-off)
      [[ $seconds == 0 ]] || refuse 'guest-power-off takes no duration'
      local -a poweroff=(/usr/bin/systemctl poweroff --force --force --no-wall)
      systemd-run --quiet --collect --unit="canaveral-lab-fault-$id" \
        --on-active=3s --timer-property=AccuracySec=100ms --property=RuntimeMaxSec=5s \
        "${poweroff[@]}"
      event "poweroff_scheduled method=${poweroff[*]}"
      return
      ;;
    *) refuse 'unknown fault mode' ;;
  esac
  if [[ $mode != daemon-kill ]]; then
    [[ $seconds =~ ^[1-9][0-9]{0,2}$ ]] || refuse 'invalid fault duration'
    (( seconds <= 300 )) || refuse 'invalid fault duration'
  else
    [[ $seconds == 0 ]] || refuse 'daemon-kill takes no duration'
  fi
  event request
  run_service
}

# The phase1 group plan is based on the lab's routed WireGuard topology.
group_link() { [[ $1 =~ ^[A-Za-z0-9][A-Za-z0-9_-]{0,14}$ && $1 != lo ]]; }
group_uuid() { [[ $1 =~ ^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$ ]]; }
group_port() { [[ $1 =~ ^(0|[1-9][0-9]{0,4})$ ]] && (( $1 <= 65535 )); }
mesh_ipv4() {
  local octet
  local -a octets
  local IFS=.
  [[ $1 =~ ^(0|[1-9][0-9]{0,2})(\.(0|[1-9][0-9]{0,2})){3}$ ]] || return 1
  read -ra octets <<< "$1"
  ((octets[0] > 0 && octets[0] != 127 && octets[0] < 224)) || return 1
  for octet in "${octets[@]}"; do (( octet <= 255 )) || return 1; done
  [[ $1 != 192.168.104.* ]]
}

group_check() {
  local mode=$1 iface=$2 installation=$3 node_id=$4 direct=$5 raft=$6 namespace=$7
  local host_link=$8 wireguard=$9 endpoint=${10} port=${11} daemon=${12} daemon_binary=${13}
  local marker="/run/canaveral-mesh/$namespace" identity pid
  if ! { group_uuid "$installation" && group_uuid "$node_id" && group_link "$host_link" && group_link "$wireguard" &&
    [[ $namespace =~ ^[A-Za-z0-9][A-Za-z0-9_-]{0,47}$ ]] &&
    lab_ip "$direct" && mesh_ipv4 "$endpoint" && group_port "$raft" && group_port "$port" && (( port > 0 )); }; then
    refuse 'invalid deployment target'
  fi
  [[ $(address "$iface") == "$direct" ]] || refuse 'deployed user-v2 address does not match the guest'
  [[ -f $marker && ! -L $marker && $(stat -c '%u:%a' "$marker") == 0:600 &&
     $(sed -n '1,3p' "$marker") == "$(printf '%s\n' "canaveral/$installation/$node_id" "$host_link" "$endpoint")" ]] ||
    refuse 'deployed mesh does not match the lab ownership marker'
  [[ $(ip netns exec "$namespace" wg show "$wireguard" listen-port) == "$port" ]] ||
    refuse 'deployed WireGuard port does not match the live interface'
  if (( raft > 0 )); then
    ss -H -4 -ltn | awk -v endpoint="$direct:$raft" '$4 == endpoint { found=1 } END { exit !found }' ||
      refuse 'deployed Raft listener is missing'
  fi
  if [[ $mode == raft-requests-one-way ]]; then
    validate_daemon_target
    identity=$(daemon_identity) || exit 1
    pid=${identity##* }
    grep -zFxq CANAVERAL_LAB_RAFT_CUTS=1 "/proc/$pid/environ" ||
      refuse 'running phase1 daemon must opt in to lab Raft faults'
    grep -aFq 'lab dropped outbound Raft request' "/proc/$pid/exe" ||
      refuse 'running daemon was not built with the phase1 Raft fault hook'
  else
    command -v nft >/dev/null || refuse 'install nftables in the guest before partitioning'
  fi
  event 'deployment_verified'
}

group_plan() {
  local plan=$1 line node_id direct raft endpoint port
  IFS=$'\t' read -r local_direct local_raft mesh_link local_mesh local_port namespace wireguard <<< "$plan"
  if ! { lab_ip "$local_direct" && group_port "$local_raft" && group_link "$mesh_link" &&
    mesh_ipv4 "$local_mesh" && group_port "$local_port" && (( local_port > 0 )) &&
    [[ $namespace =~ ^[A-Za-z0-9][A-Za-z0-9_-]{0,47}$ ]] && group_link "$wireguard"; }; then
    refuse 'invalid actor cut plan'
  fi
  while IFS= read -r line; do
    IFS=$'\t' read -r node_id direct raft endpoint port <<< "$line"
    group_uuid "$node_id" && lab_ip "$direct" && group_port "$raft" && mesh_ipv4 "$endpoint" &&
      group_port "$port" && (( port > 0 )) && [[ $local_direct != "$direct" && $local_mesh != "$endpoint" ]] ||
      refuse 'invalid peer cut plan'
    peer_nodes+=("$node_id")
    peer_direct+=("$direct")
    peer_raft+=("$raft")
    peer_mesh+=("$endpoint")
    peer_ports+=("$port")
  done <<< "${plan#*$'\n'}"
}

verify_group_routes() {
  local i direct endpoint marker="/run/canaveral-mesh/$namespace" wireguard_endpoints
  [[ $(address "$iface") == "$local_direct" ]] || refuse 'actor user-v2 address changed'
  wireguard_endpoints=$(ip netns exec "$namespace" wg show "$wireguard" endpoints) ||
    refuse 'cannot inspect live WireGuard peer endpoints'
  for i in "${!peer_direct[@]}"; do
    direct=${peer_direct[i]}
    endpoint=${peer_mesh[i]}
    grep -Fxq "$endpoint=$direct" "$marker" || refuse 'mesh next hop does not match the owned deployment'
    awk -v endpoint="$endpoint:${peer_ports[i]}" '$2 == endpoint { found=1 } END { exit !found }' <<< "$wireguard_endpoints" ||
      refuse 'recorded WireGuard peer is not on a directly configured path'
    ip -j -4 route get "$direct" | jq -e --arg dev "$iface" --arg src "$local_direct" '
      length == 1 and (.[0] | .dev == $dev and .prefsrc == $src and .gateway == null)' >/dev/null ||
      refuse 'peer management address is not on the owned user-v2 link'
    ip -j -4 route get "$endpoint" | jq -e --arg dev "$iface" --arg via "$direct" '
      length == 1 and (.[0] | .dev == $dev and .gateway == $via)' >/dev/null ||
      refuse 'peer WireGuard endpoint is not routed through the recorded guest'
  done
  event 'paths_verified'
}

write_group_rules() {
  local table=$1 mode=$2 seconds=$3 iface=$4 local_direct=$5 local_raft=$6 mesh_link=$7 local_mesh=$8 local_port=$9
  local direct raft endpoint port
  shift 9
  cat <<RULES
create table ip $table
add set ip $table direct { type ipv4_addr; flags timeout; }
add set ip $table raft { type ipv4_addr . inet_service; flags timeout; }
add set ip $table mesh { type ipv4_addr . inet_service; flags timeout; }
add chain ip $table output { type filter hook output priority -150; policy accept; }
add chain ip $table forward { type filter hook forward priority -150; policy accept; }
add rule ip $table output oifname "$iface" ip saddr $local_direct ip daddr . tcp dport @raft counter drop
add rule ip $table forward iifname "$mesh_link" oifname "$iface" ip saddr $local_mesh udp sport $local_port ip daddr . udp dport @mesh counter drop
RULES
  if (( local_raft > 0 )); then
    printf 'add rule ip %s output oifname "%s" ip saddr %s tcp sport %s ip daddr @direct counter drop\n' \
      "$table" "$iface" "$local_direct" "$local_raft"
  fi
  printf 'add rule ip %s output oifname "%s" ip saddr %s ip daddr @direct counter drop\n' "$table" "$iface" "$local_direct"
  if [[ $mode == paths ]]; then
    cat <<RULES
add chain ip $table input { type filter hook input priority -150; policy accept; }
add rule ip $table input iifname "$iface" ip daddr $local_direct ip saddr . tcp sport @raft counter drop
add rule ip $table forward iifname "$iface" oifname "$mesh_link" ip daddr $local_mesh udp dport $local_port ip saddr . udp sport @mesh counter drop
RULES
    if (( local_raft > 0 )); then
      printf 'add rule ip %s input iifname "%s" ip daddr %s tcp dport %s ip saddr @direct counter drop\n' \
        "$table" "$iface" "$local_direct" "$local_raft"
    fi
    printf 'add rule ip %s input iifname "%s" ip daddr %s ip saddr @direct counter drop\n' "$table" "$iface" "$local_direct"
  fi
  while (( $# )); do
    direct=$1 raft=$2 endpoint=$3 port=$4
    shift 4
    printf 'add element ip %s direct { %s timeout %ss }\n' "$table" "$direct" "$seconds"
    printf 'add element ip %s mesh { %s . %s timeout %ss }\n' "$table" "$endpoint" "$port" "$seconds"
    if (( raft > 0 )); then
      printf 'add element ip %s raft { %s . %s timeout %ss }\n' "$table" "$direct" "$raft" "$seconds"
    fi
  done
}

group_worker() {
  local marker expiry node path
  if [[ $mode == raft-requests-one-way ]]; then
    expiry=$(awk -v seconds="$seconds" '{printf "%.2f\n", $1+seconds}' /proc/uptime)
    for node in "${peer_nodes[@]}"; do
      path="/run/canaveral-lab-raft-cuts/$installation/$node"
      for marker in "/run/canaveral-lab-raft-cuts" "/run/canaveral-lab-raft-cuts/$installation" "$path"; do
        [[ ! -L $marker ]] || refuse 'unexpected Raft cut directory'
        mkdir -m 755 -- "$marker" 2>/dev/null || [[ -d $marker ]] || refuse 'cannot create Raft cut directory'
        [[ $(stat -c '%u:%a' "$marker") == 0:755 ]] || refuse 'Raft cut directory must be root-owned'
      done
      marker="$path/$id"
      printf '%s\n' "$marker" >> "$state/raft-markers"
      printf '%s\n' "$expiry" > "$path/.$id"
      chmod 644 "$path/.$id"
      mv -T -- "$path/.$id" "$marker"
    done
  else
    : > "$state/partition"
    nft -f "$state/rules"
  fi
  event applied
  systemd-notify --ready
  sleep "$seconds"
}

group_restore() {
  local marker
  if [[ -f $state/raft-markers ]]; then
    while IFS= read -r marker; do
      rm -f -- "$marker" "${marker%/*}/.${marker##*/}"
    done < "$state/raft-markers"
  fi
  restore
}

group_start() {
  local mode=$1 seconds=$2 iface=$3 installation=$4 plan=$5
  local state unit="canaveral-lab-cut-$id.service" table="$fault_table_prefix$id" i
  local local_direct local_raft mesh_link local_mesh local_port namespace wireguard
  local -a peer_nodes=() peer_direct=() peer_raft=() peer_mesh=() peer_ports=() rules=()
  [[ $mode == paths || $mode == paths-one-way || $mode == raft-requests-one-way ]] || refuse 'invalid cut mode'
  [[ $seconds =~ ^[1-9][0-9]{0,2}$ && $seconds -le 300 ]] || refuse 'invalid cut duration'
  group_uuid "$installation" || refuse 'invalid installation'
  iface=$(fault_link "$iface") || exit 1
  group_plan "$plan"
  verify_group_routes
  state=$(mktemp -d /run/canaveral-lab-cut.XXXXXXXX)
  if [[ $mode != raft-requests-one-way ]]; then
    for i in "${!peer_direct[@]}"; do
      rules+=("${peer_direct[i]}" "${peer_raft[i]}" "${peer_mesh[i]}" "${peer_ports[i]}")
    done
    write_group_rules "$table" "$mode" "$seconds" "$iface" "$local_direct" "$local_raft" "$mesh_link" \
      "$local_mesh" "$local_port" "${rules[@]}" > "$state/rules"
    if ! nft -c -f "$state/rules"; then
      rm -rf -- "$state"
      refuse 'nftables rejected the planned transaction'
    fi
  fi
  {
    printf 'set -euo pipefail\nexport LC_ALL=C PATH=/usr/sbin:/usr/bin:/sbin:/bin\n'
    printf 'id=%q mode=%q seconds=%q table=%q installation=%q state=%q\n' \
      "$id" "$mode" "$seconds" "$table" "$installation" "$state"
    declare -p peer_nodes
    declare -f refuse event restore group_worker group_restore
    # shellcheck disable=SC2016 # Write the worker dispatch literally.
    printf 'case $1 in worker) group_worker ;; restore) group_restore ;; *) exit 2 ;; esac\n'
  } > "$state/worker"
  event request
  if ! systemd-run --quiet --collect --unit="$unit" --service-type=notify --property=NotifyAccess=all \
       --property=UMask=0077 --property=TimeoutStartSec=10s \
       --property="RuntimeMaxSec=$((seconds + 12))s" --property=TimeoutStopSec=10s \
       --property="ExecStopPost=/bin/bash $state/worker restore" /bin/bash "$state/worker" worker; then
    if [[ -d $state && ! -e $state/partition && ! -e $state/raft-markers &&
          $(systemctl show --property=LoadState --value "$unit") == not-found ]]; then
      rm -rf -- "$state"
    fi
    return 1
  fi
  event ready
}

group_stop() {
  local unit="canaveral-lab-cut-$id.service" log load status=0
  load=$(systemctl show --property=LoadState --value "$unit") || [[ $load == not-found ]] || return 1
  if [[ $load != not-found ]]; then
    systemctl stop "$unit" || [[ $(systemctl show --property=LoadState --value "$unit") == not-found ]] || status=1
  fi
  log=$(journalctl -b --no-pager -o cat -u "$unit") || return 1
  printf '%s\n' "$log"
  # A submitted job may have failed before it created a cut.
  if grep -q "id=$id applied$" <<< "$log"; then
    grep -q "id=$id cleanup_finished$" <<< "$log" || status=1
  elif grep -q "id=$id cleanup_failed " <<< "$log"; then
    status=1
  fi
  event "stop_status=$status"
  return "$status"
}

group_routes() {
  local iface=$1 installation=$2 plan=$3
  local local_direct local_raft mesh_link local_mesh local_port namespace wireguard
  local -a peer_nodes=() peer_direct=() peer_raft=() peer_mesh=() peer_ports=()
  group_uuid "$installation" || refuse 'invalid installation'
  iface=$(fault_link "$iface") || exit 1
  group_plan "$plan"
  verify_group_routes
}

fault_guest_main() {
  export LC_ALL=C PATH=/usr/sbin:/usr/bin:/sbin:/bin
  umask 077
  [[ $(uname -s) == Linux && $EUID == 0 && -d /run/systemd/system ]] || refuse 'expected a systemd Linux guest and noninteractive root access'
  [[ -n ${SSH_CONNECTION:-} && -d /opt/canaveral-lab/source && -f /etc/canaveral-lab-guest ]] ||
    refuse "faults require an SSH session in a provisioned disposable lab guest"
  local action=$1 id
  shift
  case $action in
    address) address "$@" ;;
    route) route_to_peer "$@" ;;
    mark|apply|group-check|group-routes|group-start|group-stop)
      id=$1
      shift
      [[ $id =~ ^[0-9a-f]{32}$ ]] || refuse 'invalid fault identifier'
      case $action in
        mark)
          [[ $1 == actor_ready || $1 == peer_ready || $1 == peer_finished ]] || refuse 'invalid peer marker'
          event "$1"
          ;;
        apply) apply_fault "$@" ;;
        group-check) group_check "$@" ;;
        group-routes) group_routes "$@" ;;
        group-start) group_start "$@" ;;
        group-stop) group_stop ;;
      esac
      ;;
    *) refuse 'unknown guest command' ;;
  esac
}

# Bash -s executes the streamed script. Sourcing it permits offline tests of
# its firewall, route and cleanup functions without a guest or root access.
if [[ -z ${BASH_SOURCE[0]:-} ]]; then
  fault_guest_main "$@"
elif [[ ${BASH_SOURCE[0]} == "$0" ]]; then
  refuse 'use the lab fault command'
fi
