#!/usr/bin/env bash
# Opt-in NVMe over TCP export of the replicated lab volume, for the private
# three-guest storage and Jellyfin acceptance trial. It serves the running
# DRBD device that replicated-volume-guest.sh started in service mode
# (/dev/drbd71 of resource cvl-RUN, disks on vol-a and vol-b, diskless voter
# on vol-c) from its current owner to vol-c, and takes that path down again.
#
# The Mac streams this file through remote-volume.mjs labRunner, which runs
#   bash --noprofile --norc -c SCRIPT cvl-remote-volume VERB RUN ROLE CONFIRM OWNER
# as root in one guest. Roles: target (lima-cvl-lab-vol-a, 10.77.0.1), first
# (vol-b, .2), second (vol-c, .3). OWNER is a or b: the guest whose DRBD copy
# is Primary and serves the volume.
#
#   export, check-export, withdraw   on the owner only (role target for a, first for b)
#   attach, check-attach, detach     on vol-c only (role second)
#
# Every verb prints exactly one line of JSON on stdout. It always carries ok,
# run, slot, verb and owner; failures add error (refused|failed), reason and
# rollback (none, clean, or residue: what an export or attach that had begun
# left after undoing its own steps). Exit status: 0 done, 1 failed, 2 refused
# (a guard said no). The subsystem NQN, host NQN and namespace UUID are derived
# from RUN and OWNER alone, so both sides agree without more arguments.
#
# Nothing here formats, mounts, writes to or partitions a block device, or
# changes DRBD, the network, the firewall, a loop device or a service. The only
# changes are this run's nvmet configfs entries on the owner, one NVMe/TCP
# controller on vol-c, and the private directory /var/lib/cvl-drbd-proof/
# volume-export, which a verified withdraw or detach removes again. A
# disconnect names one controller; there is no disconnect-all and no rm -r.
# shellcheck disable=SC2016 # single-quoted strings are jq programs
set -Eeuo pipefail
umask 077
export LC_ALL=C LANG=C
PATH=/usr/sbin:/usr/bin:/sbin:/bin
export PATH

readonly confirm_token=disposable-lab-volume-guests
readonly marker=/etc/canaveral-lab-guest
readonly proof=/var/lib/cvl-drbd-proof
readonly work=/var/lib/cvl-drbd-proof/volume-export
readonly other_volume=/var/lib/canaveral-lab-volume
readonly drbd_dev=/dev/drbd71
readonly drbd_minor=71
readonly drbd_devnum=147:71
readonly drbd_version=9.3.4
readonly disk_bytes=3221225472 # the 3 GiB service-mode loop file
readonly kernel_prefix=6.8.0-147-
readonly overlay_if=cvlvol0
readonly overlay_alias=canaveral-storage-lab
readonly wg_port=41963
readonly c_address=10.77.0.3
readonly nvme_port=4420
readonly port_id=1
readonly nsid=1
readonly nvmet=/sys/kernel/config/nvmet
readonly subsys_prefix=nqn.2026-12.studio.seventwo.canaveral:lab-volume-export
readonly host_prefix=nqn.2014-08.org.nvmexpress:uuid
readonly uuid_re='^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
readonly nvme_re='^nvme version 2\.8([. ]|$)'
readonly up_re='<([^>]*,)?UP(,[^>]*)?>'
readonly wg_re='[[:space:]]wireguard[[:space:]]'
readonly address_re='^traddr=([0-9.]+),trsvcid=([0-9]+)(,host_traddr=([0-9.]+))?(,src_addr=([0-9.]+))?$'

# Every path below is a kernel path. Access goes through "$R$path". R is
# always empty on a guest; only the offline tests, which source this file
# with CVLEXP_LIB=1 and never run main on their own, point it at a fixture.
R=

verb='' run='' slot='' owner='' pending='' out_done=0 err_line='' rollback_result=none
nqn='' hostnqn='' host_uuid='' ns_uuid='' owner_addr='' owner_node='' drbd_name=''

# ------------------------------------------------------------------ output
jstr() { if [[ -n $1 ]]; then printf '"%s"' "$1"; else printf null; fi; }
finish() { # code kind reason
  trap - EXIT ERR
  set +e
  if [[ -n $pending ]]; then "rollback_$pending"; fi
  local reason
  reason=$(printf '%s' "$3" | tr -c '[:print:]' '_' | tr '\042\134' '__' | cut -c1-200)
  printf '{"ok":false,"run":%s,"slot":%s,"verb":%s,"owner":%s,"error":"%s","reason":"%s","rollback":"%s"}\n' \
    "$(jstr "$run")" "$(jstr "$slot")" "$(jstr "$verb")" "$(jstr "$owner")" "$2" "$reason" "$rollback_result"
  printf 'volume-export: %s: %s\n' "$2" "$reason" >&2
  exit "$1"
}
refuse() { finish 2 refused "$1"; }
fail() { finish 1 failed "$1"; }
on_exit() {
  local rc=$?
  if [[ $out_done == 1 ]]; then return 0; fi
  finish 1 failed "unexpected error near line ${err_line:-unknown} (status $rc)"
}
# Print the success line: common fields plus the verb's own (jq args, filter).
emit() {
  local filter=$1 line boot uptime
  shift
  boot=$(read_line /proc/sys/kernel/random/boot_id)
  uptime=$(read_line /proc/uptime)
  uptime=${uptime%% *}
  [[ $boot =~ $uuid_re && $uptime =~ ^[0-9]+\.[0-9]{2}$ ]] || fail 'missing clock sample'
  line=$(jq -cn --arg run "$run" --arg slot "$slot" --arg verb "$verb" --arg owner "$owner" \
    --arg nqn "$nqn" --arg hostnqn "$hostnqn" --arg uuid "$ns_uuid" --arg traddr "$owner_addr" \
    --arg boot "$boot" --arg uptime "$uptime" --argjson trsvcid "$nvme_port" "$@" \
    "{ok: true, boot: \$boot, uptime: \$uptime, run: \$run, slot: \$slot, verb: \$verb, owner: \$owner, subsystem_nqn: \$nqn, host_nqn: \$hostnqn,
      namespace_uuid: \$uuid, transport: \"tcp\", traddr: \$traddr, trsvcid: \$trsvcid} + ($filter)") ||
    fail 'cannot render the result'
  [[ $line == '{'*'}' && $line != *$'\n'* ]] || fail 'cannot render the result'
  pending=''
  out_done=1
  printf '%s\n' "$line"
}

# ------------------------------------------------- probes (tests replace these)
is_root() { [[ $EUID -eq 0 ]]; }
probe_meta() { stat -c '%F|%u|%g|%a|%h|%s' -- "$R$1" 2> /dev/null || true; }
probe_devnum() { # block device -> major:minor in decimal, nothing otherwise
  local s
  s=$(stat -c '%F|%t|%T' -- "$R$1" 2> /dev/null) || return 0
  if [[ $s =~ ^block\ special\ file\|([0-9a-f]+)\|([0-9a-f]+)$ ]]; then
    printf '%d:%d' "0x${BASH_REMATCH[1]}" "0x${BASH_REMATCH[2]}"
  fi
}
bounded() { timeout --kill-after=3 "$@"; }
pause() { sleep "$1"; }
cfs_mkdir() { mkdir -- "$R$1"; }
cfs_rmdir() { rmdir -- "$R$1"; }
cfg_write() { printf '%s\n' "$2" > "$R$1"; }

# ----------------------------------------------------------------- helpers
read_line() { local v=''; { IFS= read -r v || true; } 2> /dev/null < "$R$1" || true; printf '%s' "$v"; }
canon_dir() { (cd -P -- "$1" 2> /dev/null && pwd -P); }
entries() { if [[ -d $R$1 ]]; then ls -A -- "$R$1"; fi; }
csv() { sort -u | paste -sd, -; }
private_file() { # kernel path, wanted size or *: root:root 0600, one link, not a symlink
  local m
  [[ -f $R$1 && ! -L $R$1 ]] || return 1
  m=$(probe_meta "$1")
  [[ $m =~ ^regular\ (empty\ )?file\|0\|0\|600\|1\|([0-9]+)$ ]] || return 1
  [[ $2 == '*' || ${BASH_REMATCH[2]} == "$2" ]]
}
private_dir() { [[ -d $R$1 && ! -L $R$1 && $(probe_meta "$1") =~ ^directory\|0\|0\|700\| ]]; }
absent() { [[ ! -e $R$1 && ! -L $R$1 ]]; }
wait_until() { # seconds command...
  local n=$(($1 * 5)) i
  shift
  for ((i = 0; i < n; i++)); do
    if "$@"; then return 0; fi
    pause 0.2
  done
  "$@"
}
slot_address() { case $1 in a) echo 10.77.0.1 ;; b) echo 10.77.0.2 ;; c) echo 10.77.0.3 ;; esac; }
slot_node() { case $1 in a) echo 0 ;; b) echo 1 ;; c) echo 2 ;; esac; }

# A canonical RFC 9562 version 8 UUID from SHA-256 over the run, the owner and
# a label: stable for one run and owner, distinct for every other.
derive_uuid() {
  local h v
  h=$(printf 'canaveral-lab-volume-export:v1:%s:%s:%s' "$run" "$owner" "$1" | sha256sum)
  h=${h:0:32}
  v=$(((16#${h:16:1} & 3) | 8))
  printf '%s-%s-8%s-%x%s-%s' "${h:0:8}" "${h:8:4}" "${h:13:3}" "$v" "${h:17:3}" "${h:20:12}"
}
derive_names() {
  nqn=$subsys_prefix:$run-$owner
  ns_uuid=$(derive_uuid namespace)
  host_uuid=$(derive_uuid host)
  hostnqn=$host_prefix:$host_uuid
  owner_addr=$(slot_address "$owner")
  owner_node=$(slot_node "$owner")
  drbd_name=cvl-$run
  [[ $ns_uuid =~ $uuid_re && $host_uuid =~ $uuid_re && $ns_uuid != "$host_uuid" ]] || fail 'cannot derive identities'
}

# ------------------------------------------------------------------ guards
guard_guest() {
  is_root || refuse 'the verb must run as root'
  [[ $(hostname) == "lima-cvl-lab-vol-$slot" ]] || refuse "this guest is not lima-cvl-lab-vol-$slot"
  private_file "$marker" 0 || refuse "$marker is not an empty root:root 0600 regular file"
  # The compute probe runs check-attach under the same open lock. Flocking
  # its inherited file description again is safe and still requires the lock.
  if [[ ! /proc/self/fd/8 -ef "$R$marker" ]]; then exec 8< "$R$marker"; fi
  flock -w 30 8 || refuse 'another lab operation holds this guest'
  [[ $(uname -r) == "$kernel_prefix"* ]] || refuse "the kernel is not $kernel_prefix*"
  [[ $(read_line /sys/module/drbd/version) == "$drbd_version" ]] || refuse "DRBD $drbd_version is required"
  [[ $(read_line "/sys/class/net/$overlay_if/ifalias") == "$overlay_alias" ]] || refuse 'the private volume link is required'
  local want
  want=$(slot_address "$slot")/24
  ip -o -4 addr show | awk -v want="$want" -v ifn="$overlay_if" '
    $3 == "inet" { if ($4 == want) { total++; if ($2 == ifn) good++ } if ($2 == ifn) onif++ }
    END { exit !(total == 1 && good == 1 && onif == 1) }' ||
    refuse "$overlay_if must hold $want as its only address, on no other interface"
  local link
  link=$(ip -d -o link show dev "$overlay_if" 2> /dev/null || true)
  [[ $link =~ $up_re && $link =~ $wg_re ]] || refuse "$overlay_if is not an up WireGuard interface"
  [[ $(wg show "$overlay_if" listen-port 2> /dev/null) == "$wg_port" ]] || refuse 'the private link transport is not as provisioned'
  [[ $(wg show "$overlay_if" peers 2> /dev/null | wc -l | tr -d ' ') == 2 ]] || refuse 'the private link must have exactly two peers'
  absent "$other_volume" || refuse 'another volume rehearsal has state on this guest'
}
guard_proof() {
  local root=''
  private_dir "$proof" || refuse "$proof is not a root-owned 0700 directory"
  if [[ -n $R ]]; then root=$(canon_dir "$R"); fi
  [[ $(canon_dir "$R$proof") == "$root$proof" ]] || refuse "$proof is reached through a link"
  if ! private_file "$proof/id" '*' || [[ $(cat -- "$R$proof/id") != "$run" ]]; then
    refuse "$proof/id does not name this run"
  fi
  if ! private_file "$proof/mode" '*' || [[ $(cat -- "$R$proof/mode") != service ]]; then
    refuse "$proof/mode is not service"
  fi
}
# The owner's private loop disk, and the backing link DRBD was given.
guard_backing() {
  local node backs
  private_file "$proof/disk" "$disk_bytes" || refuse "$proof/disk is not the private 3 GiB disk"
  private_file "$proof/loop" '*' || refuse "$proof/loop is not private"
  node=$(cat -- "$R$proof/loop")
  [[ $node =~ ^/dev/loop[0-9]+$ ]] || refuse "$proof/loop does not name a loop device"
  [[ ! -L $R$node && $(probe_devnum "$node") =~ ^7:[0-9]+$ ]] || refuse "$node is not a loop block device"
  [[ -L $R$proof/backing && $(readlink -- "$R$proof/backing") == "$node" ]] || refuse "$proof/backing does not link $node"
  backs=$(losetup -ln -O NAME,BACK-FILE | awk -v f="$proof/disk" '$2 == f { print $1 }' | csv)
  [[ $backs == "$node" ]] || refuse "$proof/disk is not backed by exactly $node"
  [[ $(drbdsetup show "$drbd_name" | awk '$1 == "disk" && $2 ~ /^".*";$/ { print substr($2, 2, length($2) - 3) }' | csv) == \
    "$proof/backing" ]] || refuse "$drbd_name is not attached to $proof/backing"
}
# Facts of the one DRBD resource: role|disk|quorum|open|primary peers.
drbd_facts=''
drbd_size=0
guard_drbd() {
  local all one
  all=$(drbdsetup status --json) || refuse 'DRBD status is unreadable'
  [[ $(jq -r 'if type == "array" then [length, (.[0].name // "")] | map(tostring) | join(" ") else "x" end' <<< "$all") == \
    "1 $drbd_name" ]] || refuse "$drbd_name must be the only DRBD resource"
  one=$(drbdsetup status "$drbd_name" --json --verbose --statistics) || refuse 'DRBD status is unreadable'
  drbd_facts=$(jq -r --arg n "$drbd_name" --argjson minor "$drbd_minor" '
    if type == "array" and length == 1 and .[0].name == $n and (.[0].devices | length) == 1 and .[0].devices[0].minor == $minor
    then .[0] | [.role, .devices[0]."disk-state", (.devices[0].quorum | tostring), (.devices[0].open | tostring),
      ([.connections[]? | select(."peer-role" == "Primary") | ."peer-node-id" | tostring] | join(","))] | join("|")
    else "mismatch" end' <<< "$one") || refuse 'DRBD status is unreadable'
  [[ $drbd_facts != mismatch ]] || refuse "$drbd_name is not exactly one volume on minor $drbd_minor"
  [[ ! -L $R$drbd_dev && $(probe_devnum "$drbd_dev") == "$drbd_devnum" &&
    $(read_line /sys/block/drbd71/dev) == "$drbd_devnum" ]] || refuse "$drbd_dev is not block device $drbd_devnum"
  drbd_size=$(read_line /sys/block/drbd71/size)
  [[ $drbd_size =~ ^[1-9][0-9]*$ ]] || refuse "$drbd_dev has no size"
  drbd_size=$((drbd_size * 512))
}
drbd_field() { local IFS='|' f; read -r -a f <<< "$drbd_facts"; printf '%s' "${f[$1]:-}"; }
# On vol-c: the owner's copy as vol-c sees it. connection|peer role|peer disk.
owner_seen() {
  drbdsetup status "$drbd_name" --json --verbose --statistics | jq -r --argjson id "$owner_node" '
    [.[0].connections[]? | select(."peer-node-id" == $id) |
      [."connection-state", ."peer-role", (.peer_devices[0]."peer-disk-state" // "")] | join(":")] | join(",")' ||
    true
}

# Mount ids, open descriptors, holders and swap entries of block devices.
proc_files() { local f; for f in "$R"/proc/[0-9]*/"$1"; do if [[ -r $f ]]; then cat -- "$f" 2> /dev/null || true; fi; done; }
mounts_of() { # major:minor... -> distinct mounts, in every namespace
  proc_files mountinfo | awk -v want=" $* " 'index(want, " " $3 " ") { seen[$1] = 1 } END { n = 0; for (k in seen) n++; print n }'
}
fds_of() { # device paths... -> open descriptors of any process
  local expr=() d
  for d in "$@"; do expr+=(${expr[0]+-o} -lname "$d"); done
  { find "$R"/proc/[0-9]*/fd -mindepth 1 -maxdepth 1 \( "${expr[@]}" \) 2> /dev/null || true; } | wc -l | tr -d ' '
}
holders_of() { local n=0 b; for b in "$@"; do n=$((n + $(entries "/sys/class/block/$b/holders" | wc -l))); done; echo "$n"; }
swaps_of() { # device paths...
  { awk 'NR > 1 { print $1 }' "$R/proc/swaps" 2> /dev/null || true; } | awk -v want=" $* " 'index(want, " " $1 " ") { n++ } END { print n + 0 }'
}
listeners() { # every local address on the NVMe port
  { ss -H -ltn 2> /dev/null || true; } | awk -v tail=":$nvme_port" '{ a = $4; if (substr(a, length(a) - length(tail) + 1) == tail) print a }' | csv
}
tcp_estab() { { ss -H -tn 2> /dev/null || true; } | awk '$1 == "ESTAB" { print $4, $5 }'; }
port_peers() { # on the owner: peer addresses established to any local address on the NVMe port
  tcp_estab | awk -v tail=":$nvme_port" '{ if (substr($1, length($1) - length(tail) + 1) == tail) { p = $2; sub(/:[0-9]+$/, "", p); print p } }' | csv
}
estab_to_port() { # on vol-c: local remote pairs whose remote is on the NVMe port
  tcp_estab | awk -v tail=":$nvme_port" '{ if (substr($2, length($2) - length(tail) + 1) == tail) print $1 " " $2 }'
}

# ----------------------------------------------------------------- state
state_put() { printf '%s=%s\n' "$1" "$2" >> "$R$work/state"; }
state_get() { awk -F= -v k="$1" '$1 == k { v = substr($0, length(k) + 2); f = 1 } END { if (f) print v }' "$R$work/state"; }
new_state() { # kind
  absent "$work" || refuse "$work exists; finish the earlier $1 first"
  mkdir -m 0700 -- "$R$work"
  (set -C; : > "$R$work/state")
  if ! private_dir "$work" || ! private_file "$work/state" 0; then fail "$work is not private"; fi
  state_put run "$run"
  state_put owner "$owner"
  state_put slot "$slot"
  state_put kind "$1"
  state_put nqn "$nqn"
  state_put hostnqn "$hostnqn"
  state_put ns_uuid "$ns_uuid"
}
open_state() { # kind -> phase
  private_dir "$work" || refuse "$work is not a root-owned 0700 directory"
  private_file "$work/state" '*' || refuse "$work/state is not private"
  [[ -z $(entries "$work" | grep -vx state || true) ]] || refuse "$work holds files this tool did not make"
  local k want
  for k in run owner slot kind nqn hostnqn ns_uuid; do
    case $k in
      run) want=$run ;; owner) want=$owner ;; slot) want=$slot ;; kind) want=$1 ;;
      nqn) want=$nqn ;; hostnqn) want=$hostnqn ;; ns_uuid) want=$ns_uuid ;;
    esac
    [[ $(state_get "$k") == "$want" ]] || refuse "$work belongs to another run, owner or verb ($k)"
  done
}
drop_state() {
  rm -- "$R$work/state"
  rmdir -- "$R$work"
  absent "$work"
}

# ------------------------------------------------------------ owner side
sub_path() { printf '%s/subsystems/%s' "$nvmet" "$nqn"; }
port_path() { printf '%s/ports/%s' "$nvmet" "$port_id"; }
owner_guards() { # open? (true|false|any)
  guard_backing
  guard_drbd
  [[ -z $(entries /sys/class/nvme) ]] || refuse 'the owner has NVMe host controllers'
  if [[ $1 != any ]]; then
    [[ $(drbd_field 0) == Primary && $(drbd_field 1) == UpToDate && $(drbd_field 2) == true ]] ||
      refuse "$drbd_name is not Primary, UpToDate and in quorum here"
    [[ -z $(drbd_field 4) ]] || refuse 'another DRBD node is Primary'
    [[ $(drbd_field 3) == "$1" ]] || refuse "$drbd_dev open is $(drbd_field 3), expected $1"
    [[ $(mounts_of "$drbd_devnum" "$(probe_devnum "$(cat -- "$R$proof/loop")")") == 0 ]] ||
      refuse "$drbd_dev or its loop disk is mounted"
    [[ $(fds_of "$drbd_dev" "$(cat -- "$R$proof/loop")") == 0 ]] || refuse "a process holds $drbd_dev or its loop disk open"
    [[ $(holders_of drbd71) == 0 && $(swaps_of "$drbd_dev") == 0 ]] || refuse "$drbd_dev is used by another device or swap"
  fi
}
# Which nvmet entries exist, and whether every one of them is this run's.
foreign_entries() { # -> names that are not ours (allowing only what state says we made)
  local made_host made_sub made_port e out=''
  made_host=$(state_get made_host 2> /dev/null || true)
  made_sub=$(state_get made_sub 2> /dev/null || true)
  made_port=$(state_get made_port 2> /dev/null || true)
  while IFS= read -r e; do [[ -z $e || ($e == "$hostnqn" && $made_host == 1) ]] || out+=" host"; done < <(entries "$nvmet/hosts")
  while IFS= read -r e; do [[ -z $e || ($e == "$nqn" && $made_sub == 1) ]] || out+=" subsystem"; done < <(entries "$nvmet/subsystems")
  while IFS= read -r e; do [[ -z $e || ($e == "$port_id" && $made_port == 1) ]] || out+=" port"; done < <(entries "$nvmet/ports")
  if [[ -d $R$(sub_path) ]]; then
    while IFS= read -r e; do [[ -z $e || $e == "$hostnqn" ]] || out+=" allowed-host"; done < <(entries "$(sub_path)/allowed_hosts")
    while IFS= read -r e; do [[ -z $e || $e == "$nsid" ]] || out+=" namespace"; done < <(entries "$(sub_path)/namespaces")
    if [[ -d $R$(sub_path)/namespaces/$nsid && $(read_line "$(sub_path)/namespaces/$nsid/device_path") != "$drbd_dev" ]]; then
      out+=' namespace-device'
    fi
  fi
  if [[ -d $R$(port_path) ]]; then
    while IFS= read -r e; do [[ -z $e || $e == "$nqn" ]] || out+=" port-link"; done < <(entries "$(port_path)/subsystems")
    if [[ $(read_line "$(port_path)/addr_traddr") != "$owner_addr" ]]; then out+=' port-address'; fi
  fi
  printf '%s' "${out# }"
}
# Read back the whole export from configfs, the socket table and DRBD.
verify_export() {
  local sub port ns peers
  sub=$(sub_path) port=$(port_path) ns=$(sub_path)/namespaces/$nsid
  [[ $(entries "$nvmet/hosts") == "$hostnqn" && $(entries "$nvmet/subsystems") == "$nqn" &&
    $(entries "$nvmet/ports") == "$port_id" ]] || fail 'nvmet holds more or less than this export'
  [[ $(read_line "$sub/attr_allow_any_host") == 0 ]] || fail 'the subsystem allows any host'
  [[ $(read_line "$sub/attr_cntlid_max") == 1 ]] || fail 'the subsystem allows more than one controller'
  [[ $(entries "$sub/allowed_hosts") == "$hostnqn" && -L $R$sub/allowed_hosts/$hostnqn ]] || fail 'the subsystem does not allow exactly one host'
  [[ $(entries "$sub/namespaces") == "$nsid" ]] || fail 'the subsystem has another namespace'
  [[ $(read_line "$ns/device_path") == "$drbd_dev" && $(read_line "$ns/device_uuid") == "$ns_uuid" &&
    $(read_line "$ns/enable") == 1 ]] || fail "the namespace is not $drbd_dev, enabled, with the derived UUID"
  [[ $(read_line "$port/addr_trtype") == tcp && $(read_line "$port/addr_adrfam") == ipv4 &&
    $(read_line "$port/addr_traddr") == "$owner_addr" && $(read_line "$port/addr_trsvcid") == "$nvme_port" ]] ||
    fail "the port is not tcp $owner_addr:$nvme_port"
  [[ $(entries "$port/subsystems") == "$nqn" && -L $R$port/subsystems/$nqn ]] || fail 'the port serves another subsystem'
  [[ $(listeners) == "$owner_addr:$nvme_port" ]] || fail "the listener is not exactly $owner_addr:$nvme_port"
  peers=$(port_peers)
  [[ -z $peers || $peers == "$c_address" ]] || fail "a host other than vol-c is connected: $peers"
  guard_drbd
  [[ $(drbd_field 3) == true ]] || fail "the namespace does not hold $drbd_dev open"
  export_peers=$peers
}
export_peers=''
emit_export() { # result
  emit '{result: $result, device: $device, device_numbers: $devnum, size_bytes: $size, namespace_id: $nsid,
      namespace_enabled: true, allow_any_host: false, allowed_hosts: [$hostnqn], controller_limit: 1, listener: $listener,
      connected_peers: ($peers | if . == "" then [] else split(",") end),
      drbd: {resource: $resource, minor: $minor, role: $role, disk: $disk, quorum: $quorum, open: $open}}' \
    --arg result "$1" --arg device "$drbd_dev" --arg devnum "$drbd_devnum" --argjson size "$drbd_size" --argjson nsid "$nsid" \
    --arg listener "$owner_addr:$nvme_port" --arg peers "$export_peers" --arg resource "$drbd_name" \
    --argjson minor "$drbd_minor" --arg role "$(drbd_field 0)" --arg disk "$(drbd_field 1)" \
    --argjson quorum "$(drbd_field 2)" --argjson open "$(drbd_field 3)"
}

verb_export() {
  local sub port ns
  absent "$work" || refuse "$work exists; withdraw the earlier export first"
  owner_guards false
  if ! modprobe nvmet 2> /dev/null || ! modprobe nvmet-tcp 2> /dev/null; then refuse 'nvmet-tcp cannot be loaded'; fi
  grep -qs '^configfs /sys/kernel/config configfs ' "$R/proc/mounts" || refuse 'configfs is not mounted'
  local d
  for d in hosts subsystems ports; do
    [[ -d $R$nvmet/$d ]] || refuse "nvmet configfs has no $d"
    [[ -z $(entries "$nvmet/$d") ]] || refuse "nvmet already has $d; the owner must export nothing else"
  done
  [[ -z $(listeners) ]] || refuse "something already listens on port $nvme_port"
  [[ -z $(port_peers) ]] || refuse "a connection on port $nvme_port already exists"
  sub=$(sub_path) port=$(port_path) ns=$(sub_path)/namespaces/$nsid
  new_state export
  state_put port_id "$port_id"
  state_put phase creating
  pending='export'
  # The ACL exists before anything listens: host, subsystem closed to all but
  # that host and one controller, the namespace, the allowed-host link, and
  # only then the port and its link, which starts the listener.
  cfs_mkdir "$nvmet/hosts/$hostnqn"
  state_put made_host 1
  cfs_mkdir "$sub"
  state_put made_sub 1
  cfg_write "$sub/attr_allow_any_host" 0
  cfg_write "$sub/attr_cntlid_max" 1
  cfs_mkdir "$ns"
  cfg_write "$ns/device_path" "$drbd_dev"
  cfg_write "$ns/device_uuid" "$ns_uuid"
  cfg_write "$ns/device_nguid" "$ns_uuid"
  cfg_write "$ns/enable" 1
  ln -s -- "$R$nvmet/hosts/$hostnqn" "$R$sub/allowed_hosts/$hostnqn"
  cfs_mkdir "$port"
  state_put made_port 1
  cfg_write "$port/addr_adrfam" ipv4
  cfg_write "$port/addr_trtype" tcp
  cfg_write "$port/addr_traddr" "$owner_addr"
  cfg_write "$port/addr_trsvcid" "$nvme_port"
  ln -s -- "$R$sub" "$R$port/subsystems/$nqn"
  verify_export
  state_put phase exported
  emit_export exported
}

verb_check_export() {
  if absent "$work"; then refuse 'this owner has no export of this run'; fi
  owner_guards true
  open_state export
  [[ $(state_get phase) == exported ]] || refuse 'the export was not completed'
  [[ -z $(foreign_entries) ]] || refuse "nvmet holds entries that are not this export: $(foreign_entries)"
  verify_export
  emit_export exported
}

# Remove this run's entries in the order that closes access first: the ACL,
# then the namespace (a synchronous barrier after which nvmet serves no I/O
# and releases the device), then the port link, then the empty leftovers.
# Returns nonzero on the first step that does not take effect.
remove_export() {
  local sub port ns
  sub=$(sub_path) port=$(port_path) ns=$(sub_path)/namespaces/$nsid
  if [[ -L $R$sub/allowed_hosts/$hostnqn ]]; then rm -- "$R$sub/allowed_hosts/$hostnqn" || return 1; fi
  if [[ -d $R$ns && $(read_line "$ns/enable") != 0 ]]; then
    cfg_write "$ns/enable" 0 || return 1
    [[ $(read_line "$ns/enable") == 0 ]] || return 1
  fi
  if [[ -L $R$port/subsystems/$nqn ]]; then rm -- "$R$port/subsystems/$nqn" || return 1; fi
  if [[ -d $R$ns ]]; then cfs_rmdir "$ns" || return 1; fi
  if [[ -d $R$sub ]]; then cfs_rmdir "$sub" || return 1; fi
  if [[ -d $R$nvmet/hosts/$hostnqn ]]; then cfs_rmdir "$nvmet/hosts/$hostnqn" || return 1; fi
  if [[ -d $R$port && $(state_get made_port) == 1 && -z $(entries "$port/subsystems") ]]; then
    cfs_rmdir "$port" || return 1
  fi
  [[ -z $(entries "$nvmet/hosts")$(entries "$nvmet/subsystems")$(entries "$nvmet/ports") ]]
}
rollback_export() {
  if remove_export && wait_until 5 no_listener && drop_state; then rollback_result=clean; else rollback_result=residue; fi
}
no_listener() { [[ -z $(listeners) ]]; }
drbd_closed() { guard_drbd; [[ $(drbd_field 3) == false ]]; }

verb_withdraw() {
  owner_guards any
  if absent "$work"; then
    [[ -z $(entries "$nvmet/hosts")$(entries "$nvmet/subsystems")$(entries "$nvmet/ports") ]] ||
      refuse 'nvmet holds an export without this run'\''s state; leaving it alone'
    [[ -z $(listeners) ]] || refuse "something listens on port $nvme_port without this run's state"
    emit '{result: "absent", listener: null, drbd: {resource: $resource, role: $role, open: ($open == "true")}}' \
      --arg resource "$drbd_name" --arg role "$(drbd_field 0)" --arg open "$(drbd_field 3)"
    return
  fi
  open_state export
  local foreign
  foreign=$(foreign_entries)
  [[ -z $foreign ]] || refuse "nvmet holds entries that are not this export: $foreign"
  if [[ $(state_get phase) == exported ]]; then
    [[ -L $R$(sub_path)/allowed_hosts/$hostnqn && -d $R$(sub_path)/namespaces/$nsid && -L $R$(port_path)/subsystems/$nqn ]] ||
      refuse 'the recorded export is not complete; it changed outside this tool'
  fi
  [[ -z $(port_peers) ]] || refuse 'a host is still connected; detach on vol-c first'
  remove_export || fail 'the export could not be removed completely'
  wait_until 10 no_listener || fail "port $nvme_port still listens"
  wait_until 10 drbd_closed || fail "$drbd_dev is still open after withdrawal"
  [[ -z $(port_peers) ]] || fail 'a connection survived the withdrawal'
  drop_state || fail "$work could not be removed"
  emit '{result: "withdrawn", listener: null, drbd: {resource: $resource, role: $role, open: $open}}' \
    --arg resource "$drbd_name" --arg role "$(drbd_field 0)" --argjson open "$(drbd_field 3)"
}

# ------------------------------------------------------------- vol-c side
c_guards() { # need the owner Primary? (1|0)
  local seen
  for seen in disk loop backing; do absent "$proof/$seen" || refuse "vol-c must be diskless, but $proof/$seen exists"; done
  guard_drbd
  [[ $(drbd_field 0) == Secondary && $(drbd_field 1) == Diskless && $(drbd_field 3) == false ]] ||
    refuse "$drbd_name on vol-c must be Secondary, Diskless and closed"
  [[ $(mounts_of "$drbd_devnum") == 0 && $(fds_of "$drbd_dev") == 0 ]] || refuse "$drbd_dev is in use on vol-c"
  [[ -z $(entries "$nvmet/subsystems") ]] || refuse 'vol-c exports NVMe subsystems'
  [[ $(nvme version 2> /dev/null | head -n 1 || true) =~ $nvme_re ]] || refuse 'nvme-cli 2.8 is required'
  if [[ $1 == 1 ]]; then
    seen=$(owner_seen)
    [[ $seen == Connected:Primary:UpToDate ]] || refuse "vol-c does not see $owner as the connected UpToDate Primary"
    [[ $(drbd_field 4) == "$owner_node" ]] || refuse "the owner is not the only DRBD Primary"
  fi
}
controllers_of() { # exact subsystem NQN and host NQN -> controller names
  local d
  for d in "$R"/sys/class/nvme/nvme[0-9]*; do
    [[ -d $d ]] || continue
    if [[ $(read_line "${d#"$R"}/subsysnqn") == "$nqn" && $(read_line "${d#"$R"}/hostnqn") == "$hostnqn" ]]; then
      printf '%s\n' "${d##*/}"
    fi
  done
}
subsystems_of() { # exact subsystem NQN -> subsystem names
  local d
  for d in "$R"/sys/class/nvme-subsystem/nvme-subsys[0-9]*; do
    [[ -d $d ]] || continue
    if [[ $(read_line "${d#"$R"}/subsysnqn") == "$nqn" ]]; then printf '%s\n' "${d##*/}"; fi
  done
}
namespaces_of() { # subsystem name, controller -> namespace block names (multipath head or plain)
  local p n
  for p in "$R/sys/class/nvme-subsystem/$1"/nvme[0-9]*n[0-9]* "$R/sys/class/nvme/$2"/nvme[0-9]*n[0-9]*; do
    [[ -e $p ]] || continue
    n=${p##*/}
    if [[ $n =~ ^nvme[0-9]+n[0-9]+$ ]]; then printf '%s\n' "$n"; fi
  done | sort -u
}
ctrl_live() { [[ $(read_line "/sys/class/nvme/$1/state") == live ]]; }
block_ready() { [[ -n $(probe_devnum "/dev/$1") && ! -L $R/dev/$1 ]]; }
# Read back the attachment: the only controller, our NQNs, TCP to the owner,
# live, the derived namespace, and the DRBD volume's exact size.
ctrl='' dev='' src_addr='' cntlid='' sectors=0 lbs=0 tcp_count=0
verify_attach() {
  local addr subs names links
  [[ $ctrl =~ ^nvme[0-9]+$ && $(entries /sys/class/nvme) == "$ctrl" ]] || fail 'vol-c has a controller other than this attachment'
  [[ $(read_line "/sys/class/nvme/$ctrl/subsysnqn") == "$nqn" && $(read_line "/sys/class/nvme/$ctrl/hostnqn") == "$hostnqn" &&
    $(read_line "/sys/class/nvme/$ctrl/hostid") == "$host_uuid" ]] || fail "$ctrl does not carry the derived NQNs"
  [[ $(read_line "/sys/class/nvme/$ctrl/transport") == tcp ]] || fail "$ctrl is not TCP"
  ctrl_live "$ctrl" || fail "$ctrl is not live"
  cntlid=$(read_line "/sys/class/nvme/$ctrl/cntlid")
  [[ $cntlid == 1 ]] || fail "$ctrl is not the export's single controller"
  addr=$(read_line "/sys/class/nvme/$ctrl/address")
  # Linux prints traddr, trsvcid, host_traddr when given, then nvme-tcp's src_addr.
  [[ $addr =~ $address_re ]] || fail "$ctrl has an unexpected address"
  local traddr=${BASH_REMATCH[1]} trsvcid=${BASH_REMATCH[2]} host_traddr=${BASH_REMATCH[4]:-}
  src_addr=${BASH_REMATCH[6]:-}
  [[ $traddr == "$owner_addr" && $trsvcid == "$nvme_port" ]] || fail "$ctrl is not connected to $owner_addr:$nvme_port"
  [[ $host_traddr == "$c_address" ]] || fail "$ctrl is not bound to $c_address"
  [[ -z $src_addr || $src_addr == "$c_address" ]] || fail "$ctrl does not leave from $c_address"
  src_addr=${src_addr:-$host_traddr}
  subs=$(subsystems_of)
  [[ $subs =~ ^nvme-subsys[0-9]+$ ]] || fail 'expected exactly one subsystem for the NQN'
  names=$(namespaces_of "$subs" "$ctrl")
  [[ $names =~ ^nvme[0-9]+n[0-9]+$ ]] || fail 'expected exactly one namespace'
  [[ -z $dev || $dev == "$names" ]] || fail "the namespace is no longer $dev"
  dev=$names
  if ! block_ready "$dev" || [[ $(read_line "/sys/block/$dev/dev") != "$(probe_devnum "/dev/$dev")" ]]; then
    fail "/dev/$dev is not its block device"
  fi
  [[ $(read_line "/sys/block/$dev/uuid" | tr A-F a-f) == "$ns_uuid" ]] || fail "$dev does not carry the derived namespace UUID"
  sectors=$(read_line "/sys/block/$dev/size")
  lbs=$(read_line "/sys/block/$dev/queue/logical_block_size")
  [[ $sectors =~ ^[1-9][0-9]*$ && $lbs =~ ^[1-9][0-9]*$ ]] || fail "$dev has no size"
  [[ $((sectors * 512)) == "$drbd_size" ]] || fail "$dev is not the size of $drbd_name"
  (((sectors * 512) % lbs == 0)) || fail "$dev size is not whole blocks"
  links=$(estab_to_port)
  tcp_count=$(printf '%s\n' "$links" | awk -v r="$owner_addr:$nvme_port" -v l="$c_address:" \
    'NF { if ($2 == r && index($1, l) == 1) ok++; else bad++ } END { print (bad ? -1 : ok + 0) }')
  [[ $tcp_count -ge 1 ]] || fail "no TCP connection from $c_address to $owner_addr:$nvme_port only"
}
device_users() { # -> mounts users
  local devs=() nums=() b p
  devs=("/dev/$dev")
  nums=("$(probe_devnum "/dev/$dev")")
  b=$dev
  for p in "$R/sys/class/block/$dev/$dev"p[0-9]*; do
    [[ -d $p ]] || continue
    devs+=("/dev/${p##*/}")
    nums+=("$(read_line "${p#"$R"}/dev")")
    b="$b ${p##*/}"
  done
  # shellcheck disable=SC2086 # b is a list of plain block names
  printf '%s %s' "$(mounts_of "${nums[@]}")" "$(($(fds_of "${devs[@]}") + $(holders_of $b) + $(swaps_of "${devs[@]}")))"
}
emit_attach() { # result
  local use seen owner_role owner_disk
  use=$(device_users)
  seen=$(owner_seen)
  [[ $seen == Connected:Primary:UpToDate ]] || fail 'owner changed during attachment'
  IFS=: read -r _ owner_role owner_disk <<< "$seen"
  emit '{result: $result, controller: $ctrl, controller_state: "live", controller_id: 1, src_addr: (if $src == "" then null else $src end),
      device: $dev, size_bytes: $bytes, sectors: $sectors, logical_block_bytes: $lbs, blocks: $blocks, tcp_connections: $tcp,
      mounts: $mounts, users: $users,
      drbd: {resource: $resource, role: $role, disk: $disk, owner_role: $owner_role, owner_disk: $owner_disk, size_bytes: $drbd_bytes}}' \
    --arg result "$1" --arg ctrl "$ctrl" --arg src "$src_addr" --arg dev "$dev" --argjson bytes "$((sectors * 512))" \
    --argjson sectors "$sectors" --argjson lbs "$lbs" --argjson blocks "$((sectors * 512 / lbs))" --argjson tcp "$tcp_count" \
    --argjson mounts "${use% *}" --argjson users "${use#* }" --arg resource "$drbd_name" \
    --arg role "$(drbd_field 0)" --arg disk "$(drbd_field 1)" --argjson drbd_bytes "$drbd_size" \
    --arg owner_role "$owner_role" --arg owner_disk "$owner_disk"
}

verb_attach() {
  c_guards 1
  [[ -z $(entries /sys/class/nvme) && -z $(entries /sys/class/nvme-subsystem) ]] || refuse 'vol-c already has an NVMe controller'
  [[ -z $(estab_to_port) ]] || refuse "vol-c already has a connection to port $nvme_port"
  absent "$work" || refuse "$work exists; detach the earlier attachment first"
  modprobe nvme-tcp 2> /dev/null || refuse 'nvme-tcp cannot be loaded'
  new_state attach
  state_put phase connecting
  pending='attach'
  bounded 60 nvme connect -t tcp -a "$owner_addr" -s "$nvme_port" -w "$c_address" -n "$nqn" \
    --hostnqn "$hostnqn" --hostid "$host_uuid" --nr-io-queues=1 --ctrl-loss-tmo=600 --reconnect-delay=2 \
    --keep-alive-tmo=5 > /dev/null || fail 'nvme connect failed'
  ctrl=$(controllers_of)
  [[ $ctrl =~ ^nvme[0-9]+$ ]] || fail 'expected exactly one controller for the derived NQNs'
  state_put ctrl "$ctrl"
  wait_until 15 ctrl_live "$ctrl" || fail "$ctrl did not become live"
  wait_until 15 namespace_ready || fail 'the namespace did not appear'
  verify_attach
  state_put dev "$dev"
  state_put phase attached
  emit_attach attached
}
namespace_ready() {
  local subs names
  subs=$(subsystems_of)
  [[ $subs =~ ^nvme-subsys[0-9]+$ ]] || return 1
  names=$(namespaces_of "$subs" "$ctrl")
  [[ $names =~ ^nvme[0-9]+n[0-9]+$ ]] && block_ready "$names"
}
# Disconnect only controllers that carry this run's exact NQNs, by name.
disconnect_ours() {
  local c
  for c in $(controllers_of); do bounded 30 nvme disconnect --device="$c" > /dev/null 2>&1 || true; done
  wait_until 15 detached
}
detached() {
  [[ -z $(controllers_of) && -z $(subsystems_of) ]] || return 1
  [[ -z $dev ]] || absent "/sys/block/$dev"
}
rollback_attach() {
  if disconnect_ours && drop_state; then rollback_result=clean; else rollback_result=residue; fi
}
open_attachment() {
  open_state attach
  [[ $(state_get phase) == attached ]] || refuse 'the attachment was not completed'
  ctrl=$(state_get ctrl) dev=$(state_get dev)
  [[ $ctrl =~ ^nvme[0-9]+$ && $dev =~ ^nvme[0-9]+n[0-9]+$ ]] || refuse "$work/state does not name a controller and device"
}

verb_check_attach() {
  c_guards 1
  if absent "$work"; then refuse 'vol-c has no attachment of this run'; fi
  open_attachment
  verify_attach
  emit_attach attached
}

verb_detach() {
  c_guards 0
  if absent "$work"; then
    [[ -z $(entries /sys/class/nvme) && -z $(entries /sys/class/nvme-subsystem) ]] ||
      refuse 'vol-c has an NVMe controller without this run'\''s state; leaving it alone'
    emit '{result: "absent", controller: null, device: null}'
    return
  fi
  open_attachment
  [[ $(entries /sys/class/nvme) == "$ctrl" && $(controllers_of) == "$ctrl" ]] ||
    refuse "vol-c has controllers other than this run's $ctrl"
  ctrl_live "$ctrl" || refuse "$ctrl is not live; an unconfirmed path is left for the operator"
  if ! block_ready "$dev" || [[ $(read_line "/sys/block/$dev/uuid" | tr A-F a-f) != "$ns_uuid" ]]; then
    refuse "$dev is no longer the derived namespace"
  fi
  local use
  use=$(device_users)
  [[ $use == '0 0' ]] || refuse "$dev is in use (mounts and users: $use); unmount and stop its users first"
  bounded 30 nvme flush "/dev/$dev" > /dev/null || fail "$dev could not be flushed"
  use=$(device_users)
  [[ $use == '0 0' ]] || fail "$dev came into use during detach"
  bounded 30 nvme disconnect --device="$ctrl" > /dev/null || fail "$ctrl could not be disconnected"
  wait_until 15 detached || fail "$ctrl or $dev is still present"
  wait_until 10 no_port_links || fail "a connection to port $nvme_port survived the detach"
  drop_state || fail "$work could not be removed"
  emit '{result: "detached", controller: $ctrl, device: $dev}' --arg ctrl "$ctrl" --arg dev "$dev"
}
no_port_links() { [[ -z $(estab_to_port) ]]; }

# -------------------------------------------------------------------- main
main() {
  trap on_exit EXIT
  trap 'err_line=$LINENO' ERR
  [[ $# -eq 5 ]] || refuse 'expected VERB RUN ROLE CONFIRM OWNER'
  [[ $4 == "$confirm_token" ]] || refuse 'the explicit opt-in token is missing'
  [[ $2 =~ ^[0-9a-f]{16}$ ]] || refuse 'the run id is not 16 lowercase hex digits'
  run=$2
  case $1 in export | check-export | withdraw | attach | check-attach | detach) verb=$1 ;; *) refuse 'unknown verb' ;; esac
  case $3 in target) slot=a ;; first) slot=b ;; second) slot=c ;; *) refuse 'unknown role' ;; esac
  case $5 in a | b) owner=$5 ;; *) refuse 'the owner is a or b' ;; esac
  case $verb in
    export | check-export | withdraw) [[ $slot == "$owner" ]] || refuse "$verb runs on the owner, vol-$owner" ;;
    *) [[ $slot == c ]] || refuse "$verb runs on vol-c" ;;
  esac
  derive_names
  guard_guest
  guard_proof
  case $verb in
    export) verb_export ;;
    check-export) verb_check_export ;;
    withdraw) verb_withdraw ;;
    attach) verb_attach ;;
    check-attach) verb_check_attach ;;
    detach) verb_detach ;;
  esac
  [[ $out_done == 1 ]] || fail 'no result'
}

if [[ ${CVLEXP_LIB:-} != 1 ]]; then main "$@"; fi
