#!/bin/bash
# Streamed to an owned phase1 guest. Only the installed mesh helper runs at boot.
# shellcheck disable=SC2016 # jq expands its own variables.
set -euo pipefail
export LC_ALL=C
umask 077

die() { printf 'lab deploy: %s\n' "$1" >&2; exit 1; }
base=/opt/canaveral-lab-managed
state=/var/lib/canaveral-core
operator="$state/lab-operator"
run=/run/canaveral-core
daemon=/usr/lib/canaveral-core/canaverald
unit=canaveral-core.service
worker=canaveral-lab-mesh.service
account=canaveral-core
namespace=cvl-mesh
pins=/run/canaveral-lab-mesh-bpf
mesh_marker="/run/canaveral-mesh/$namespace"
config=/etc/canaveral-core/config.json
lab_marker=/etc/canaveral-lab-guest
# The daemon reads a lab timing profile from this fixed path. The lab never
# writes it here; reset removes only a profile for the installation it purges.
lab_profile_dir=/run/canaveral-lab
lab_profile="$lab_profile_dir/loss-timing.json"
# The two static settings that provisioning gives a new phase1 guest, the
# netplan file they extend, and the boot-scoped routes of the deployed mesh.
networkd_settings=/etc/systemd/networkd.conf.d/canaveral-mesh.conf
networkd_uplink=/etc/systemd/network/10-netplan-eth0.network.d/keep-dhcp.conf
uplink_network=/run/systemd/network/10-netplan-eth0.network
peer_routes_dir="$uplink_network.d"
peer_routes="$peer_routes_dir/90-cvl-peer-routes.conf"
as_daemon() { runuser -u "$account" -- "$@"; }
daemon_group() { id -g "$account"; }

provision_mesh() {
  local mode=$1 topology="$base/mesh.json" installation node mesh_endpoint peers peer
  local -a route
  installation=$(jq -er .installation "$topology") || die 'invalid mesh installation'
  node=$(jq -er .node "$topology") || die 'invalid mesh node'
  mesh_endpoint=$(jq -er .endpoint "$topology") || die 'invalid mesh endpoint'
  peers=$(jq -er '.peers[]' "$topology") || die 'invalid mesh peers'
  route=(--namespace "$namespace" --host-link cvl-mesh-host --gateway 169.254.241.1
    --installation "$installation" --node "$node" --endpoint "$mesh_endpoint")
  while IFS= read -r peer; do route+=(--peer "$peer"); done <<< "$peers"
  if [[ $mode == prepare ]]; then route+=(--acknowledge-host-forwarding); fi
  bash "$base/provision-linux.sh" "$mode" "${route[@]}"
}

exists() { [[ -e $1 || -L $1 ]]; }
lab_marker_present() {
  [[ -f $lab_marker && ! -L $lab_marker && $(stat -c '%u:%a' -- "$lab_marker") == 0:* ]]
}
holds() { [[ -f $1 && ! -L $1 && $(cat "$1") == "$2" ]]; }
# Guests of other profiles, and guests provisioned before these settings, never
# get peer routes.
peer_route_guest() {
  lab_marker_present &&
    holds "$networkd_settings" $'[Network]\nManageForeignRoutes=yes\nManageForeignRoutingPolicyRules=no' &&
    holds "$networkd_uplink" $'[Network]\nKeepConfiguration=dhcp' &&
    [[ -f $uplink_network && ! -L $uplink_network ]]
}
# Prints the networkd routes of the deployed mesh peers. Every value matches a
# closed pattern first, so no other text from mesh.json reaches the file.
render_peer_routes() {
  local topology="$base/mesh.json" installation node own peers peer
  local uuid='^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$'
  local pair='^198\.18\.124\.[1-6]=192\.168\.104\.([1-9]|[1-9][0-9]|1[0-9][0-9]|2[0-4][0-9]|25[0-4])$'
  [[ -f $topology && ! -L $topology ]] || return 1
  installation=$(jq -er '.installation | strings' "$topology") || return 1
  node=$(jq -er '.node | strings' "$topology") || return 1
  own=$(jq -er '.endpoint | strings' "$topology") || return 1
  peers=$(jq -er '.peers[]' "$topology" | sort) || return 1
  [[ $installation =~ $uuid && $node =~ $uuid && $own =~ ^198\.18\.124\.[1-6]$ ]] || return 1
  printf '# canaveral-lab phase1 peer routes; owner canaveral/%s/%s\n' "$installation" "$node"
  while IFS= read -r peer; do
    [[ $peer =~ $pair && ${peer%%=*} != "$own" ]] || return 1
    printf '[Route]\nDestination=%s/32\nGateway=%s\nProtocol=99\n' "${peer%%=*}" "${peer#*=}"
  done <<< "$peers"
}
# Whether the published file is exactly the root-owned one rendered in $1.
owned_peer_routes() {
  [[ -d $peer_routes_dir && ! -L $peer_routes_dir && $(stat -c '%u:%a' -- "$peer_routes_dir") == 0:755 &&
    -f $peer_routes && ! -L $peer_routes && $(stat -c '%u:%a' -- "$peer_routes") == 0:644 ]] &&
    printf '%s\n' "$1" | cmp -s - "$peer_routes"
}
# Lets the next networkd start keep the mesh peer routes. Nothing here reloads
# or restarts networkd.
publish_peer_routes() (
  local content expected active hop hops parent="${peer_routes_dir%/*}"
  local root_only='^0:[0-7]?[0-7][0145][0145]$'
  if ! peer_route_guest; then
    printf 'lab deploy: no persistent peer routes without the phase1 networkd settings\n' >&2
    return 0
  fi
  content=$(render_peer_routes) || die 'invalid mesh peer route topology'
  # The same lines the provisioner records in its ownership marker.
  expected=$(jq -er '"canaveral/\(.installation)/\(.node)", "cvl-mesh-host", .endpoint,
    "169.254.241.1", (.peers | sort[])' "$base/mesh.json") || die 'invalid mesh peer route topology'
  [[ -f $mesh_marker && ! -L $mesh_marker && $(stat -c '%u:%a' -- "$mesh_marker") == 0:600 &&
    $(cat "$mesh_marker") == "$expected" ]] || die 'peer routes require the owned mesh marker'
  # Provisioning can precede deployment by days. Make sure networkd still
  # manages the interface the routes use with exactly this netplan file.
  active=$(networkctl status eth0 --no-pager --full --lines=0 | sed -n 's/^ *Network File: //p') ||
    die 'cannot inspect the current eth0 network file'
  [[ $active == "$uplink_network" ]] || die 'eth0 network file changed since provisioning'
  hops=$(jq -er '.peers[] | split("=")[1]' "$base/mesh.json") || die 'cannot read peer next hops'
  while IFS= read -r hop; do
    ip -j -4 route get "$hop" |
      jq -e 'length == 1 and (.[0] | .dev == "eth0" and .gateway == null and (.type // "unicast") == "unicast")' >/dev/null ||
      die 'mesh peer next hop is not directly reachable on eth0'
  done <<< "$hops"
  [[ -d $parent && ! -L $parent && $(stat -c '%u:%a' -- "$parent") =~ $root_only ]] ||
    die 'unexpected networkd runtime directory'
  if ! exists "$peer_routes_dir"; then mkdir -m 0755 -- "$peer_routes_dir"; fi
  [[ -d $peer_routes_dir && ! -L $peer_routes_dir && $(stat -c '%u:%a' -- "$peer_routes_dir") == 0:755 ]] ||
    die 'unexpected peer route directory'
  if exists "$peer_routes"; then
    owned_peer_routes "$content" || die 'refusing to replace foreign peer routes'
    return 0
  fi
  # networkd reads only *.conf, so it never sees the temporary file. The link
  # publishes a complete file and never replaces one.
  temporary=$(mktemp "$peer_routes_dir/.cvl-peer-routes.XXXXXXXX")
  trap 'rm -f -- "$temporary"' EXIT
  printf '%s\n' "$content" > "$temporary"
  chmod 0644 "$temporary"
  ln -T "$temporary" "$peer_routes"
)
check_peer_routes() {
  local content
  { content=$(render_peer_routes) && owned_peer_routes "$content"; } ||
    die 'reset refuses foreign peer routes'
}
# Only reset calls this, after mesh teardown: a reload drops the peer routes
# that networkd configured. A retry can find the file gone but still loaded.
forget_peer_routes() {
  local status
  if exists "$peer_routes"; then
    check_peer_routes
    rm -f -- "$peer_routes"
    routes_removed=true
  fi
  status=$(networkctl status eth0 --no-pager --full --lines=0) || die 'cannot inspect eth0'
  if [[ $status == *"$peer_routes"* ]]; then
    networkctl reload || die 'networkd did not forget the peer routes'
  fi
}

mesh_worker() {
  local group
  # Only the disposable lab guest forwards traffic here.
  sysctl -qw net.ipv4.ip_forward=1
  provision_mesh prepare
  publish_peer_routes
  group=$(daemon_group)
  install -d -m 0700 -o "$account" -g "$group" "$state/mesh-adapter" "$pins"
  mountpoint -q "$pins" || mount -t bpf -o mode=0700 bpf "$pins"
  chown "$account:$group" "$pins"
  exec ip netns exec "$namespace" setpriv --reuid "$account" --regid "$group" --clear-groups \
    --bounding-set=-all,+net_admin,+bpf --inh-caps=-all,+net_admin,+bpf --ambient-caps=-all,+net_admin,+bpf \
    "$daemon" mesh-worker --socket "$run/mesh.sock" --bpffs "$pins" --adapter-runtime "$state/mesh-adapter" \
    --inside g-in --outside g-out --underlay mesh-lan
}

if [[ $# == 1 && $1 == mesh-worker && $EUID == 0 ]]; then mesh_worker; fi
privileged=false
if [[ ${1:-} == --privileged && $EUID == 0 ]]; then privileged=true; shift; fi
[[ $# -ge 4 && $1 =~ ^[0-9a-f]{64}$ && $2 =~ ^cvl-lab-(c[1-4]|h[12])$ &&
  $3 =~ ^198\.18\.124\.[1-6]$ ]] || die 'expected a build digest and phase1 slot'
[[ $(uname -s) == Linux && $(uname -m) == aarch64 ]] || die 'requires a Linux ARM64 guest'
pin=$1 name=$2 endpoint=$3 operation=$4
shift 4
# Each slot keeps its mesh endpoint in every topology: c1..c4 use .1 to .4,
# h1 uses .5 and h2 uses .6.
case $name in
  cvl-lab-c?) slot_endpoint=198.18.124.${name#cvl-lab-c} ;;
  cvl-lab-h1) slot_endpoint=198.18.124.5 ;;
  cvl-lab-h2) slot_endpoint=198.18.124.6 ;;
esac
[[ $endpoint == "$slot_endpoint" ]] || die 'the mesh endpoint differs from the slot'
runtime="$PWD/runtimes/$pin"
manifest="$runtime/phase1.json"

verify_staged() {
  local path name size expected inventory
  for path in "$PWD/runtimes" "$runtime"; do
    [[ -d $path && -O $path && ! -L $path && $(stat -c %a "$path") == 700 ]] ||
      die 'expected a private staged runtime'
  done

  [[ -f $manifest && ! -L $manifest ]] || die 'missing staged phase1.json'
  size=$(stat -c %s -- "$manifest")
  ((size > 0 && size <= 65536)) || die 'invalid staged phase1.json size'
  verify "$manifest" "$size" "$pin"

  # The Mac validates the inventory of this exact manifest before dispatch.
  inventory=$(jq -er '.binaries[] | [.name, .size, .sha256] | @tsv' "$manifest")
  while IFS=$'\t' read -r name size expected; do
    [[ $name =~ ^(canaverald|canaveral|qemu-helper|qemu-native|vm-supervisor)$ && -x $runtime/$name ]] ||
      die 'invalid staged executable'
    verify "$runtime/$name" "$size" "$expected"
  done <<< "$inventory"
}
verify() {
  local file=$1 size=$2 expected=$3 actual
  [[ -f $file && -O $file && ! -L $file && $(stat -c %s -- "$file") == "$size" ]] ||
    die "invalid staged ${file##*/}"
  actual=$(sha256sum -- "$file") || die "cannot hash ${file##*/}"
  [[ ${actual%% *} == "$expected" ]] || die "digest mismatch for ${file##*/}"
}

if ! $privileged; then
  if [[ $operation == inspect ]]; then verify_staged; fi
  exec sudo -n -- /bin/bash -c "$BASH_EXECUTION_STRING" phase1-deploy-guest \
    --privileged "$pin" "$name" "$endpoint" "$operation" "$@"
fi

previous_pin=
if [[ ${1:-} == --from=* ]]; then
  previous_pin=${1#--from=}
  [[ $previous_pin =~ ^[0-9a-f]{64}$ && $previous_pin != "$pin" ]] || die 'invalid previous build pin'
  shift
fi

ordinary_renewal=false
protected_host_failover=false
loss_timing_lab=false
lab_raft_cuts=false
lab_loss_timing_profile=false
while [[ ${1:-} == --* ]]; do
  case "$1" in
    --ordinary-renewal) [[ $name == cvl-lab-c[1-4] ]] || die 'renewal requires control'; ordinary_renewal=true ;;
    --protected-host-failover) [[ $name == cvl-lab-c1 ]] || die 'failover requires the seed'; protected_host_failover=true ;;
    --lab-loss-timing) [[ $name == cvl-lab-c1 ]] || die 'lab loss timing requires the seed'; loss_timing_lab=true ;;
    --lab-raft-cuts) [[ $name == cvl-lab-c[1-4] ]] || die 'lab Raft cuts require control'; lab_raft_cuts=true ;;
    --lab-loss-profile)
      [[ $name == cvl-lab-c[1-4] ]] || die 'the lab loss timing profile requires control'
      lab_loss_timing_profile=true
      ;;
    *) die 'unknown deployment option' ;;
  esac
  shift
done
# Every control service reads the profile; only the seed commits the policy
# that lets a measured-lab profile authorize loss.
if $lab_loss_timing_profile; then
  $ordinary_renewal || die 'the lab loss timing profile requires ordinary renewal'
  if [[ $name == cvl-lab-c1 ]] && ! { $loss_timing_lab && $protected_host_failover; }; then
    die 'the lab loss timing profile requires lab loss timing and protected host failover'
  fi
fi

jq_object() { jq -cn "$@"; }

read_management_address() {
  address=$(ip -j -4 addr show scope global | jq -er '
    [.[].addr_info[].local | select(startswith("192.168.104."))]
    | select(length == 1) | .[0]') || die 'expected one management address on the pinned Lima network'
}

verify_installed_cli() {
  local path=$1 actual expected inventory
  shift
  [[ -f $path && ! -L $path && $(stat -c '%u:%a' -- "$path") == 0:755 ]] ||
    die 'unexpected managed CLI file'
  actual=$(sha256sum -- "$path")
  for inventory in "$@"; do
    expected=$(jq -er '.binaries[] | select(.name == "canaveral").sha256' "$inventory") ||
      die 'missing staged CLI digest'
    if [[ $expected =~ ^[0-9a-f]{64}$ && $expected == "${actual%% *}" ]]; then return; fi
  done
  die 'managed CLI digest differs'
}

remove_build_scratch() {
  local path
  for path in "$base".build.*; do
    [[ ${path#"$base".build.} =~ ^[a-zA-Z0-9]{8}$ && -d $path && ! -L $path &&
      $(stat -c '%u:%a' -- "$path") == 0:700 ]] || continue
    rm -rf -- "$path"
    removed+=("$path")
  done
}

# Whether the transient lab timing profile belongs to the installation that
# reset purges: a root-owned regular file, not a link, in the root-owned lab
# directory, neither writable by group or other, that names the replicated
# installation still recorded in this guest's control store. A file for any
# other installation, or one reset cannot attribute, stays where it is.
owned_lab_profile() {
  local installation size private='^0:[0-7]?[0-7][0145][0145]$'
  [[ -f $state/identity.json && ! -L $state/identity.json ]] || return 1
  installation=$(jq -er 'select(.replicated == true) | .installationId | strings' "$state/identity.json" 2>/dev/null) ||
    return 1
  [[ -d $lab_profile_dir && ! -L $lab_profile_dir && $(stat -c '%u:%a' -- "$lab_profile_dir") =~ $private &&
    -f $lab_profile && ! -L $lab_profile && $(stat -c '%u:%a' -- "$lab_profile") =~ $private ]] || return 1
  size=$(stat -c %s -- "$lab_profile") || return 1
  [[ $size =~ ^[0-9]+$ && $size -le 1048576 ]] || return 1
  jq -e --arg installation "$installation" '.installationId == $installation' "$lab_profile" >/dev/null 2>&1
}

reset_deployment() (
  local unit_path="/etc/systemd/system/$worker" enabled_path="/etc/systemd/system/$unit.wants/$worker"
  local build reset_manifest size expected path address actual routes_removed=false
  local removed=()
  [[ $# == 0 ]] || die 'reset takes no guest arguments'
  if ! exists "$base"; then
    for path in "$mesh_marker" "$state" "$daemon" /etc/canaveral-core /var/lib/.canaveral-core-install.json       "/etc/systemd/system/$unit" "$unit_path" "$enabled_path" "$peer_routes"; do
      ! exists "$path" || die 'reset refuses an unmanaged installation'
    done
    remove_build_scratch
    jq_object --args '$ARGS.positional | {installer_purged:false, removed:.}' ${removed[@]+"${removed[@]}"}
    return
  fi
  [[ ! -L $base && $(stat -c '%u:%a' "$base") == 0:755 && -f $base/owner && ! -L $base/owner ]] ||
    die 'reset requires a managed deployment owner'
  read_management_address
  build=$(jq -er --arg name "$name" --arg address "$address" \
    'select(.guest == $name and .address == $address) | .build_sha256' "$base/owner") ||
    die 'deployment owner or address differs'
  [[ $build =~ ^[0-9a-f]{64}$ ]] || die 'invalid reset build pin'
  # Use a verified snapshot of the owner's staged installer so a retry can
  # finish even after purge has removed the installed daemon executable.
  reset_manifest="$PWD/runtimes/$build/phase1.json"
  temp=$(mktemp -d)
  trap 'rm -rf -- "${temp:?}"' EXIT
  [[ -f $reset_manifest && ! -L $reset_manifest ]] || die 'missing staged reset manifest'
  size=$(stat -c %s -- "$reset_manifest") || die 'could not stat staged reset manifest'
  [[ $size =~ ^[0-9]+$ && $size -le 65536 ]] || die 'invalid staged reset manifest size'
  cp -- "$reset_manifest" "$temp/phase1.json"
  [[ $(sha256sum -- "$temp/phase1.json") == "$build "* ]] || die 'staged reset manifest digest differs'
  for path in "$base"/* "$base"/.[!.]* "$base"/..?*; do
    exists "$path" || continue
    case ${path##*/} in
      owner|mesh.json|deploy.sh|provision-linux.sh|linux-links.sh)
        [[ -f $path && ! -L $path ]] || die 'unexpected managed file'
        removed+=("$path")
        ;;
      canaveral)
        verify_installed_cli "$path" "$temp/phase1.json"
        removed+=("$path")
        ;;
      *) die 'unexpected content in the managed directory' ;;
    esac
  done
  if exists "$unit_path"; then
    [[ -f $unit_path && ! -L $unit_path ]] || die 'unexpected mesh worker unit'
    grep -Fxq "ExecStart=/bin/bash $base/deploy.sh mesh-worker" "$unit_path" ||
      die 'unexpected mesh worker unit'
    removed+=("$unit_path")
  fi
  if exists "$enabled_path"; then
    [[ -L $enabled_path && $(readlink "$enabled_path") == "$unit_path" ]] ||
      die 'unexpected mesh worker enablement'
    removed+=("$enabled_path")
  fi
  # Refuse a foreign route file before anything changes.
  if exists "$peer_routes"; then check_peer_routes; fi

  expected=$(jq -er '.binaries[] | select(.name == "canaverald").sha256' "$temp/phase1.json")
  [[ $expected =~ ^[0-9a-f]{64}$ && -f ${reset_manifest%/*}/canaverald ]] || die 'missing staged reset installer'
  cp -- "${reset_manifest%/*}/canaverald" "$temp/canaverald"
  [[ $(sha256sum -- "$temp/canaverald") == "$expected "* ]] || die 'staged reset installer digest differs'
  chmod 700 "$temp/canaverald"
  # Remove the installation's own profile while its identity still names it,
  # so a retry after a failed purge cannot leave it behind unattributed.
  if owned_lab_profile; then
    rm -f -- "$lab_profile"
    removed+=("$lab_profile")
  fi
  if exists "$unit_path"; then systemctl stop "$worker"; fi
  if exists "$mesh_marker"; then
    # The systemd stop drains the worker cgroup. The provisioner validates
    # the marker and refuses any remaining namespace processes.
    for path in mesh.json provision-linux.sh linux-links.sh; do
      [[ -f $base/$path && $(stat -c '%u:%a' -- "$base/$path") == 0:600 ]] ||
        die 'missing or unexpected staged mesh topology files'
    done
    provision_mesh teardown >&2
  fi
  # A retry may have unlinked the file just before a failed reload.
  # Older guests never published one and need no networkctl inspection.
  if [[ -f $base/mesh.json ]] && { exists "$peer_routes" || peer_route_guest; }; then
    forget_peer_routes
  fi
  "$temp/canaverald" uninstall --purge-all-state-without-confirmation >&2
  rm -f -- "${removed[@]}"
  if $routes_removed; then removed+=("$peer_routes"); fi
  rmdir -- "$base"
  remove_build_scratch
  systemctl daemon-reload
  jq_object --args '$ARGS.positional | {installer_purged:true, removed:.}' "${removed[@]}" "$base"
)

if [[ $operation == reset ]]; then
  reset_deployment "$@"
  exit
fi
# A spare control slot outside the requested topology. Report whether it
# holds anything a deployment or an installer would have left.
if [[ $operation == vacant ]]; then
  [[ $# == 0 && $name == cvl-lab-c[2-4] ]] || die 'vacancy applies only to a spare control slot'
  vacant=true
  for path in "$base" "$mesh_marker" "$state" "$daemon" /etc/canaveral-core /var/lib/.canaveral-core-install.json \
    "/etc/systemd/system/$unit" "/etc/systemd/system/$worker"; do
    if exists "$path"; then vacant=false; fi
  done
  jq_object --argjson vacant "$vacant" '{vacant:$vacant}'
  exit
fi
read_management_address
api="127.0.0.1:740${endpoint##*.}"
raft="$address:7101"
enrolment="$address:7444"
mode=host-join
if [[ $name == cvl-lab-c1 ]]; then mode=bootstrap
elif [[ $name == cvl-lab-c* ]]; then mode=control-join
fi
owner_stamp() {
  jq_object --arg pin "$1" --arg name "$name" --arg address "$address" \
    '{build_sha256:$pin, guest:$name, address:$address}'
}
stamp=$(owner_stamp "$pin")
replacing_build=false
if exists "$base"; then
  [[ ! -L $base && $(stat -c '%u:%a' "$base") == 0:755 && ! -L $base/owner &&
    -f $base/owner ]] || die 'deployment owner, address or build pin differs'
  recorded=$(cat "$base/owner")
  if [[ $recorded != "$stamp" ]]; then
    [[ -n $previous_pin && $recorded == "$(owner_stamp "$previous_pin")" ]] ||
      die 'deployment owner, address or build pin differs'
    ! exists "$base/mesh.json" || die 'a build change can only resume a deployment before mesh provisioning'
    previous_manifest="$PWD/runtimes/$previous_pin/phase1.json"
    [[ -f $previous_manifest && ! -L $previous_manifest &&
      $(stat -c %s -- "$previous_manifest") -le 65536 ]] || die 'missing staged previous build manifest'
    read -r previous_digest _ < <(sha256sum -- "$previous_manifest")
    [[ $previous_digest == "$previous_pin" ]] || die 'previous build manifest digest differs'
    previous_binary=$(jq -er '.binaries[] | select(.name == "canaverald").sha256' "$previous_manifest")
    [[ $previous_binary =~ ^[0-9a-f]{64}$ ]] || die 'invalid previous daemon digest'
    replacing_build=true
  fi
else
  for path in "$state" "$daemon" /etc/canaveral-core /var/lib/.canaveral-core-install.json "/etc/systemd/system/$unit"; do
    ! exists "$path" || die 'guest already has an unmanaged installation or belongs to a different cluster'
  done
fi

if exists "$daemon"; then
  read -r actual _ < <(sha256sum -- "$daemon")
  [[ $actual == "$(jq -er '.binaries[] | select(.name == "canaverald").sha256' "$manifest")" ||
    ( $replacing_build == true && $actual == "$previous_binary" ) ]] ||
    die 'installed daemon differs from the requested build'
fi

identify() {
  local file=$1 fields=$2
  if ! exists "$file"; then printf 'null\n'; return; fi
  as_daemon jq -ce "$fields" "$file"
}
replica=$(identify "$state/identity.json" '{installation_id:.installationId,node_id:.nodeId,epoch,replicated}')
member=$(identify "$state/node-enrolment.json" '{installation_id,node_id,phase:.phase.state}')
if [[ $replica != null ]]; then
  jq -e --arg mode "$mode" '.replicated == true and $mode != "host-join"' <<< "$replica" >/dev/null ||
    die 'guest already holds an unexpected control store'
fi

network=$(jq_object --arg mesh "$endpoint:51820" --arg mode "$mode" --arg api "$api" \
  --arg raft "$raft" --arg enrolment "$enrolment" \
  --argjson renewal "$ordinary_renewal" --argjson failover "$protected_host_failover" \
  --argjson lab "$loss_timing_lab" --argjson cuts "$lab_raft_cuts" --argjson profile "$lab_loss_timing_profile" '
  {mesh_advertise:$mesh} + if $mode == "host-join" then {}
    else {bind:$api,replication_bind:$raft,enrolment_bind:$enrolment} end
  + (if $renewal then {ordinary_renewal:true} else {} end)
  + (if $failover then {protected_host_failover:true} else {} end)
  + (if $lab then {loss_timing_lab:true} else {} end)
  + (if $cuts then {lab_raft_cuts:true} else {} end)
  + (if $profile then {lab_loss_timing_profile:true} else {} end)')
requested_lab=$(jq_object --argjson cuts "$lab_raft_cuts" --argjson profile "$lab_loss_timing_profile" \
  '{lab_raft_cuts:$cuts,lab_loss_timing_profile:$profile}')
# The lab control settings an installed configuration records. The installer
# accepts only true, so anything else is refused rather than read as false.
installed_lab_settings() {
  jq -ce 'objects as $config | ["lab_raft_cuts", "lab_loss_timing_profile"] |
    select(all(.[]; . as $key | ($config | has($key) | not) or $config[$key] == true)) |
    map(. as $key | {key: $key, value: ($config | has($key))}) | from_entries' \
    "$config" 2>/dev/null || die 'invalid managed lab control settings'
}
# Other lab tools inspect a deployment without its options, so only stage and
# install refuse here. Deploy compares the inspected settings before any change.
# The installer fixes the settings, and an upgrade or retry must keep them.
check_lab_settings() {
  local settings
  if { $lab_raft_cuts || $lab_loss_timing_profile; } && ! lab_marker_present; then
    die 'lab control settings require the lab guest marker'
  fi
  if ! exists "$config"; then return; fi
  settings=$(installed_lab_settings)
  if [[ $settings != "$requested_lab" ]]; then
    die 'managed lab control settings differ from the deployment; deploy with the settings it was installed with or reset first'
  fi
}
installed() {
  local active fragment pid
  active=$(systemctl show -p ActiveState --value "$unit")
  if [[ $active == active ]]; then
    fragment=$(systemctl show -p FragmentPath --value "$unit")
    pid=$(systemctl show -p MainPID --value "$unit")
    [[ $fragment == "/etc/systemd/system/$unit" && $(readlink "/proc/$pid/exe") == "$daemon" ]] ||
      die 'unexpected active daemon unit or executable'
    jq -e --argjson expected "$network" '. as $config | all($expected | to_entries[]; $config[.key] == .value)' \
      "$config" >/dev/null || die 'managed network settings differ from the lab topology'
  fi
  printf '%s\n' "$active"
}
claim() {
  if ! exists "$base"; then
    install -d -m 0755 "$base"
    printf '%s\n' "$stamp" > "$base/owner"
  fi
}
install_daemon() (
  check_lab_settings
  swap_cli=false
  if $replacing_build && [[ $name == cvl-lab-c1 ]] && exists "$base/canaveral"; then
    [[ $(sha256sum -- "$manifest") == "$pin "* ]] || die 'staged manifest digest differs'
    verify_installed_cli "$base/canaveral" "$previous_manifest" "$manifest"
    swap_cli=true
  fi
  claim
  "$runtime/canaverald" install --mode "$mode" --network-config "$network" "$@" >&2
  if $replacing_build; then
    scratch=$(mktemp -d "$base.build.XXXXXXXX")
    trap 'rm -rf -- "$scratch"' EXIT
    if $swap_cli; then
      install -m 0755 "$runtime/canaveral" "$scratch/canaveral"
      verify_installed_cli "$scratch/canaveral" "$manifest"
      # An absent CLI is recoverable by operator setup and accepted by reset.
      rm -- "$base/canaveral"
    fi
    printf '%s\n' "$stamp" > "$scratch/owner"
    mv -T -- "$scratch/owner" "$base/owner"
    if exists "$scratch/canaveral"; then
      mv -T -- "$scratch/canaveral" "$base/canaveral"
    fi
  fi
)
local_status() {
  as_daemon "$daemon" --output json status --local --system
}
cli() {
  as_daemon "$base/canaveral" --output json --api "http://$api" --session-file "$operator/session.json" "$@"
}
setup_account_id() {
  # Match the SDK's setup_account_id so we can record the login ID before
  # redemption consumes the credential, even if its response is lost.
  local hash variant
  hash=$({ printf 'canaveral/account/v1\0'; tr -d '\r\n' < "$1" | openssl dgst -sha256 -binary; } |
    sha256sum) || return
  printf -v variant '%x' "$(( (16#${hash:16:1} & 3) | 8 ))"
  printf '%s-%s-8%s-%s%s-%s\n' "${hash:0:8}" "${hash:8:4}" "${hash:13:3}" \
    "$variant" "${hash:17:3}" "${hash:20:12}"
}
# $1 is the lab's recovery public key. Its private key stays on the
# operator's Mac (D124).
operator_setup() (
  local setup="$state/operator-setup.token" password="$operator/password" account_file="$operator/account-id" id group
  group=$(daemon_group)
  if ! exists "$base/canaveral"; then install -m 0755 "$runtime/canaveral" "$base/canaveral"; fi
  install -d -m 0700 -o "$account" -g "$group" "$operator"
  if exists "$account_file"; then
    [[ -s $password ]] || die 'lab operator password is missing'
    id=$(as_daemon cat "$account_file")
    if cli login "$id" --password-file "$password" >/dev/null 2>&1; then
      operator_recovery_key "$1"
      return
    fi
  else
    [[ -f $setup ]] || die 'lab operator setup credential is missing'
    if ! exists "$password"; then
      as_daemon sh -ec '
        umask 077
        scratch=$(mktemp "$1/password.XXXXXXXX")
        trap '\''rm -f -- "$scratch"'\'' EXIT
        openssl rand -base64 36 > "$scratch"
        mv -T -- "$scratch" "$1/password"
      ' sh "$operator"
    fi
    id=$(setup_account_id "$setup")
    # The account ID is public, but only the service account writes here.
    printf '%s\n' "$id" | as_daemon sh -ec '
      umask 077
      scratch=$(mktemp "$1/account.XXXXXXXX")
      trap '\''rm -f -- "$scratch"'\'' EXIT
      cat > "$scratch"
      mv -T -- "$scratch" "$1/account-id"
    ' sh "$operator"
  fi
  if [[ -f $setup ]]; then
    # Even a failed command may have committed the redemption. Test sign-in.
    # Setup registers the public key; its warnings stay visible.
    # A base64url public key can begin with a dash. Keep it attached to
    # the option on both registration paths so clap never parses it as a flag.
    cli setup --credential-file "$setup" --password-file "$password" \
      --display-name "Phase 1 lab operator" --recovery-public-key="$1" >/dev/null || true
  fi
  cli login "$id" --password-file "$password" >/dev/null 2>&1 ||
    die 'could not sign in as the lab operator'
  operator_recovery_key "$1"
)
# Registers the lab's recovery public key ($1) when the installation has no
# key, and reports the registered fingerprint. The lab compares it with the
# key it keeps on the Mac, so an installation with another key fails there.
operator_recovery_key() {
  local registered
  if ! registered=$(cli recovery-key show 2>/dev/null | jq -er .fingerprint); then
    cli recovery-key create --public-key="$1" >/dev/null ||
      die 'could not register the installation recovery key'
    registered=$(cli recovery-key show | jq -er .fingerprint) ||
      die 'the installation recovery key is not registered'
  fi
  [[ $registered =~ ^sha256:[0-9a-f]{64}$ ]] || die 'unexpected registered recovery key fingerprint'
  jq -cn --arg fingerprint "$registered" '{fingerprint:$fingerprint}'
}
with_request() (
  local request group
  group=$(daemon_group) || exit
  request=$(mktemp "$operator/request.XXXXXXXX") || exit
  trap 'rm -f -- "$request"' EXIT
  cat > "$request" && chown "$account:$group" "$request" || exit
  cli "$@" "$request"
)
cli_error() {
  # Warnings may precede the CLI's one-line JSON error on stderr.
  jq -Rrse 'split("\n") | map(fromjson? | objects | (.apiCode // .code) | strings) | last // empty'
}

provision_vm_placement() (
  local supervisor=canaveral-supervisor directory=/var/lib/canaveral-supervisor
  local service=canaveral-supervisor.service kernel initrd media file group changed=false
  [[ $name == cvl-lab-h[12] && $(installed) == active ]] ||
    die 'VM placement requires an active VM host'
  [[ -d $directory && ! -L $directory && $(stat -c '%U:%a' "$directory") == "$supervisor:700" ]] ||
    die 'expected the private supervisor state directory'
  group=$(id -g "$supervisor") || die 'could not resolve the supervisor primary group'
  scratch=$(mktemp -d /var/lib/.canaveral-lab-vm.XXXXXXXX)
  trap 'rm -rf -- "${scratch:?}"' EXIT
  head -c 204472321 > "$scratch/transfer.json"
  [[ $(stat -c %s "$scratch/transfer.json") -le 204472320 ]] || die 'VM media transfer exceeds the limit'
  kernel=$(jq -er '.kernel_sha256 | select(test("^[a-f0-9]{64}$"))' "$scratch/transfer.json")
  initrd=$(jq -er '.initrd_sha256 | select(test("^[a-f0-9]{64}$"))' "$scratch/transfer.json")
  mkdir "$scratch/media"
  jq -er .kernel "$scratch/transfer.json" | base64 -d > "$scratch/media/Image"
  jq -er .initrd "$scratch/transfer.json" | base64 -d > "$scratch/media/initrd"
  head -c 1048576 /dev/zero > "$scratch/media/base.raw"
  verify "$scratch/media/Image" "$(stat -c %s "$scratch/media/Image")" "$kernel"
  verify "$scratch/media/initrd" "$(stat -c %s "$scratch/media/initrd")" "$initrd"
  media="$directory/lab-media-$kernel-$initrd"
  as_daemon "$daemon" --output json vm-placement --system |
    jq -ce --arg media "$media" --arg base "$(sha256sum "$scratch/media/base.raw" | cut -d' ' -f1)" \
      --slurpfile request "$scratch/transfer.json" '
      def pin(
        $file; $hex
      ):
        {path:($media + "/" + $file),
         digest:[$hex | scan("[0-9a-f]{2}") | explode |
           map(if . < 58 then . - 48 else . - 87 end) | .[0] * 16 + .[1]]};
      $request[0] as $input |
      .images = [{project:$input.project,id:$input.image,media:{
        architecture:"aarch64",disk:pin("base.raw"; $base),
        kernel:pin("Image"; $input.kernel_sha256),initrd:pin("initrd"; $input.initrd_sha256),
        command_line:"console=ttyAMA0 rdinit=/init"}}]' > "$scratch/placement.json"
  if exists "$media"; then
    [[ -d $media && ! -L $media ]] || die 'invalid provisioned VM media directory'
    for file in Image initrd base.raw; do
      [[ -f $media/$file && ! -L $media/$file ]] || die 'missing provisioned VM media'
      cmp -s "$media/$file" "$scratch/media/$file" ||
        die 'existing VM media differs from the verified input'
    done
  else
    chown -R "$supervisor:$group" "$scratch/media"
    chmod 0400 "$scratch/media/"*
    mv -T -- "$scratch/media" "$media"
  fi
  if ! cmp -s "$scratch/placement.json" "$directory/placement.json"; then
    chown "$supervisor:$group" "$scratch/placement.json"
    mv -T -- "$scratch/placement.json" "$directory/placement.json"
    changed=true
  fi
  if $changed || ! systemctl is-active --quiet "$service"; then
    systemctl restart "$service"
  fi
  systemctl is-active --quiet "$service"
  jq -ce '{host,image_pins,roster_loaded}' "$directory/placement-status.json"
)

# A control voter that started as a learner holds no renewal roster pin. Its
# daemon pins the settled roster only at startup, so restart the managed
# service once, and only while this voter has no pin, follows a known leader
# that is not itself, and nothing here could hold a workload.
renewal_restart() {
  local status node decision service
  if [[ $name != cvl-lab-c[1-4] ]] || ! $ordinary_renewal; then
    die 'renewal pin preparation requires a control voter with ordinary renewal'
  fi
  [[ $(installed) == active ]] || die 'renewal pin preparation requires the active managed service'
  jq -e '.replicated == true' <<< "$replica" >/dev/null 2>&1 ||
    die 'renewal pin preparation requires a replicated control store'
  node=$(jq -er .node_id <<< "$replica") || die 'invalid control identity'
  for service in canaveral-supervisor.service canaveral-host-executor.service; do
    ! systemctl is-active --quiet "$service" || die 'refusing to restart a guest that runs a workload service'
  done
  if [[ -f /sys/fs/cgroup/canaveral.slice/cgroup.events ]] &&
    grep -Fxq 'populated 1' /sys/fs/cgroup/canaveral.slice/cgroup.events; then
    die 'refusing to restart a guest that holds workloads'
  fi
  status=$(local_status) || die 'could not read the local control status'
  decision=$(jq -er --arg node "$node" '
    if .renewalRosterPin != null then "pinned"
    elif .raftLeader.status != "known" then "leaderless"
    elif .raftLeader.nodeId == $node then "leader"
    else "restart" end' <<< "$status") || die 'invalid local control status'
  case $decision in
    pinned) jq_object '{restarted:false}' ;;
    leaderless) die 'refusing to restart a voter without a known leader' ;;
    leader) die 'refusing to restart the Raft leader' ;;
    restart)
      systemctl restart "$unit"
      systemctl is-active --quiet "$unit" || die 'the restarted service is not active'
      jq_object '{restarted:true}'
      ;;
  esac
}

# Reports the lab control settings the running managed service actually has.
# The Raft cut setting must agree in the configuration, the unit file, the
# loaded unit and the running daemon's environment; the profile setting lives
# only in the configuration. Only the two booleans leave the guest, never the
# unit environment or any other value.
lab_controls() {
  local settings cuts pid environment unit_file="/etc/systemd/system/$unit" mentions exact loaded=false running=false
  [[ $# == 0 ]] || die 'lab-controls takes no arguments'
  [[ $(installed) == active ]] || die 'lab control verification requires the active managed service'
  settings=$(installed_lab_settings)
  cuts=$(jq -r .lab_raft_cuts <<< "$settings")
  [[ -f $unit_file && ! -L $unit_file ]] || die 'unexpected managed unit file'
  mentions=$(grep -c CANAVERAL_LAB_RAFT_CUTS -- "$unit_file" || true)
  exact=$(grep -Fxc Environment=CANAVERAL_LAB_RAFT_CUTS=1 -- "$unit_file" || true)
  environment=$(systemctl show -p Environment --value "$unit") || die 'could not read the managed unit environment'
  if grep -Fxq CANAVERAL_LAB_RAFT_CUTS=1 <<< "${environment// /$'\n'}"; then loaded=true; fi
  pid=$(systemctl show -p MainPID --value "$unit")
  [[ $pid =~ ^[1-9][0-9]*$ ]] || die 'unexpected managed daemon process'
  if grep -zFxq CANAVERAL_LAB_RAFT_CUTS=1 -- "/proc/$pid/environ"; then running=true; fi
  if [[ $cuts == true ]]; then
    if ! [[ $mentions == 1 && $exact == 1 && $loaded == true && $running == true ]]; then
      die 'the managed service does not run with the installed lab Raft cut setting'
    fi
  elif [[ $mentions != 0 || $loaded == true || $running == true ]]; then
    die 'the managed service runs with a lab Raft cut setting the installation does not record'
  fi
  if [[ $settings != '{"lab_raft_cuts":false,"lab_loss_timing_profile":false}' ]] && ! lab_marker_present; then
    die 'lab control settings require the lab guest marker'
  fi
  printf '%s\n' "$settings"
}

proof4_clock() {
  local settings tick frequency daemons
  settings=$(adjtimex --print)
  tick=$(awk '$1 == "tick:" {print $2}' <<< "$settings")
  frequency=$(awk '$1 == "frequency:" {print $2}' <<< "$settings")
  daemons=$(ps -e -o comm= | jq -Rsc 'split("\n") | map(select(test(
    "^(systemd-timesyn(c|cd)?|chronyd?|ntpd?|ntpsec|openntpd|ptp4l|phc2sys|timemaster|ts2phc)$"))) |
    map(if startswith("systemd-timesyn") then "systemd-timesyncd" else . end) | unique')
  node -e '
    const { readFileSync: read } = require("node:fs");
    const boot = read("/proc/sys/kernel/random/boot_id", "utf8").trim();
    const monotonic = process.hrtime.bigint();
    const [seconds, fraction] = read("/proc/uptime", "utf8").split(" ")[0].split(".");
    const realtime = Date.now();
    const after = process.hrtime.bigint();
    console.log(JSON.stringify({ boot, monotonic_ns: String(monotonic),
      boottime_ns: String(BigInt(seconds + fraction) * 10000000n),
      realtime_ns: String(BigInt(realtime) * 1000000n), monotonic_after_ns: String(after),
      discipline: {tick_us: Number(process.argv[1]), frequency_scaled_ppm: Number(process.argv[2]),
        time_daemons: JSON.parse(process.argv[3])} }));
  ' "$tick" "$frequency" "$daemons"
}

proof4_cut() (
  local id=$1 mode=$2 peer table cleanup before after
  shift 2
  [[ $id =~ ^[0-9a-f]{32}$ ]] || die 'invalid proof 4 fault ID'
  case $mode in
    host) [[ $name == cvl-lab-h[12] && $# == 1 ]] || die 'expected one retained host control endpoint' ;;
    raft) [[ $name == cvl-lab-c[1-4] && $# == 3 ]] || die 'expected three Raft peers' ;;
    *) die 'unknown proof 4 cut' ;;
  esac
  for peer in "$@"; do
    [[ $peer =~ ^192\.168\.104\.([1-9][0-9]{0,2})$ && ${peer##*.} -lt 255 && $peer != "$address" ]] ||
      die 'invalid proof 4 fault peer'
  done
  table="cnv_proof4_$id"
  cleanup="canaveral-lab-proof4-$id"
  # Register timed cleanup before installing any rule. Only this run's table
  # is touched, including when the management connection closes.
  systemd-run --quiet --collect --unit="$cleanup" --on-active=240s --timer-property=AccuracySec=1s \
    /usr/sbin/nft delete table inet "$table"
  before=$(proof4_clock)
  {
    printf 'add table inet %s\n' "$table"
    printf 'add chain inet %s out { type filter hook output priority -5; policy accept; }\n' "$table"
    case $mode in
      host)
        printf 'add rule inet %s out ip daddr != %s tcp dport 7444 counter drop\n' "$table" "$1"
        printf 'add rule inet %s out meta nfproto ipv6 tcp dport 7444 counter drop\n' "$table"
        ;;
      raft)
        printf 'add chain inet %s in { type filter hook input priority -5; policy accept; }\n' "$table"
        for peer in "$@"; do
          printf 'add rule inet %s out ip daddr %s tcp sport 7101 counter drop\n' "$table" "$peer"
          printf 'add rule inet %s out ip daddr %s tcp dport 7101 counter drop\n' "$table" "$peer"
          printf 'add rule inet %s in ip saddr %s tcp sport 7101 counter drop\n' "$table" "$peer"
          printf 'add rule inet %s in ip saddr %s tcp dport 7101 counter drop\n' "$table" "$peer"
        done
        ;;
    esac
  } | nft -f -
  after=$(proof4_clock)
  jq_object --argjson before "$before" --argjson after "$after" '{before:$before,after:$after}'
)

# Read-only systemd identity of one managed unit for the host-loss proofs.
# Only these validated properties leave the guest: no environment, command
# line or journal text.
host_loss_unit() {
  systemctl show --property=ActiveState,SubState,InvocationID,MainPID,NRestarts,FreezerState,ExecMainStartTimestampMonotonic \
    -- "$1" | jq -Rsce '
    [split("\n")[] | select(length > 0) | capture("^(?<key>[A-Za-z]+)=(?<value>.*)$")] | from_entries |
    {active: (.ActiveState | select(type == "string" and test("^[a-z-]{1,32}$"))),
     sub: (.SubState | select(type == "string" and test("^[a-z-]{1,32}$"))),
     invocation: (.InvocationID | select(type == "string") |
       if . == "" then null else select(test("^[0-9a-f]{32}$")) end),
     main_pid: (.MainPID | select(type == "string" and test("^[0-9]{1,10}$")) | tonumber),
     restarts: (.NRestarts | select(type == "string" and test("^[0-9]{1,10}$")) | tonumber),
     freezer: (.FreezerState | select(type == "string" and test("^[a-z-]{1,32}$"))),
     started_monotonic_us: (.ExecMainStartTimestampMonotonic | select(type == "string" and test("^[0-9]{1,20}$")))}'
}

case "$operation" in
  host-loss-units)
    [[ $# == 0 ]] || die 'host-loss-units takes no arguments'
    core=$(host_loss_unit "$unit") || die 'unexpected daemon unit properties'
    supervisor=null
    if [[ $name == cvl-lab-h[12] ]]; then
      supervisor=$(host_loss_unit canaveral-supervisor.service) || die 'unexpected supervisor unit properties'
    fi
    realtime=$(date -u +%s%N)
    [[ $realtime =~ ^[1-9][0-9]{18}$ ]] || die 'unexpected guest wall clock'
    jq_object --arg boot "$(cat /proc/sys/kernel/random/boot_id)" --arg realtime "$realtime" \
      --argjson core "$core" --argjson supervisor "$supervisor" \
      '{boot_id:$boot, realtime_ns:$realtime, core:$core, supervisor:$supervisor}'
    ;;
  inspect)
    service=$(installed)
    # The peer endpoints of a provisioned mesh, so the Mac can refuse a
    # different topology before it changes membership.
    mesh_endpoints=null
    if exists "$base/mesh.json"; then
      mesh_endpoints=$(jq -ce '[.peers[] | split("=")[0]] | sort' "$base/mesh.json") ||
        die 'invalid deployed mesh topology'
    fi
    # The lab control settings of an installed configuration, so the Mac can
    # refuse a deployment that requests others before it changes anything.
    lab_settings=null
    if exists "$config"; then lab_settings=$(installed_lab_settings); fi
    lab_guest=false
    if lab_marker_present; then lab_guest=true; fi
    jq_object --arg pin "$pin" --arg address "$address" --arg boot "$(cat /proc/sys/kernel/random/boot_id)" \
      --arg active "$service" --argjson replica "$replica" --argjson member "$member" \
      --argjson replacing "$replacing_build" --argjson mesh "$mesh_endpoints" --argjson lab "$lab_settings" \
      --argjson guest "$lab_guest" '
      {build_sha256:$pin,address:$address,boot_id:$boot,active:($active == "active"),
       identity:($replica // $member),replicated:($replica != null),pending:($member.phase == "pending"),
       replacing_build:$replacing,mesh_endpoints:$mesh,lab_settings:$lab,lab_guest:$guest}'
    ;;
  status)
    service=$(installed)
    if [[ $service == active ]]; then
      local_status | jq -c --arg service "$service" --arg boot "$(cat /proc/sys/kernel/random/boot_id)" \
        --argjson replica "$replica" --argjson member "$member" \
        '. + {service_state:$service,boot_id:$boot,
              identity:(($replica // $member) | if . then {installation_id,node_id} else null end)}'
    else
      jq_object --arg service "$service" '{service_state:$service}'
    fi
    ;;
  stage) install_daemon --stage; echo '{}' ;;
  install) install_daemon; echo '{}' ;;
  vm-placement) provision_vm_placement ;;
  lab-controls) lab_controls "$@" ;;
  renewal-restart) [[ $# == 0 ]] || die 'renewal pin preparation takes no arguments'; renewal_restart ;;
  proof4-clock) proof4_clock ;;
  proof4-cut) proof4_cut "$@" ;;
  proof4-rules)
    [[ $1 =~ ^[0-9a-f]{32}$ ]] || die 'invalid proof 4 fault ID'
    nft -j list table inet "cnv_proof4_$1"
    ;;
  proof4-heal)
    [[ $1 =~ ^[0-9a-f]{32}$ ]] || die 'invalid proof 4 fault ID'
    timer="canaveral-lab-proof4-$1.timer"
    timer_state=$(systemctl show -p LoadState --value "$timer")
    if [[ $timer_state != not-found ]]; then systemctl stop "$timer"; fi
    if nft list table inet "cnv_proof4_$1" >/dev/null 2>&1; then
      nft delete table inet "cnv_proof4_$1"
    fi
    echo '{}'
    ;;
  proof4-receipts)
    [[ $1 =~ ^[0-9a-f-]{36}$ && $2 =~ ^[0-9]{10}$ &&
      ( -z ${3:-} || $3 =~ ^[0-9a-f-]{36}$ ) ]] || die 'invalid receipt selector'
    journalctl -b -u "$unit" --since="@$2" -o cat --no-pager |
      jq -Rsc --arg workload "$1" --arg execution "${3:-}" '[split("\n")[] | fromjson? |
        select(.target == "canaveral::heartbeat_receipt") |
        .fields.receipt | fromjson | select(.workloadId == $workload and
          ($execution == "" or .executionId == $execution)) |
        {received, decided, stage, sender: {nodeId: .sender.nodeId}, workloadId, executionId,
         hostBootId, challenge, raftRoleSampledAfterDecision, raftTermSampledAfterDecision,
         outcome, reason, cause, grantDeadlineHostBootNs}]'
    ;;
  proof4-supervisor)
    [[ $1 =~ ^[0-9a-f-]{36}$ && $2 =~ ^[0-9]{10}$ ]] || die 'invalid supervisor evidence selector'
    journalctl -b -u canaveral-supervisor.service --since="@$2" -o cat --no-pager |
      jq -Rsc --arg execution "$1" '[split("\n")[] | fromjson? |
        select(.target == "canaveral::vm_placement_evidence") |
        .fields | select(.execution == $execution) | {execution, boot, deadline_ns, stopped_ns}]'
    ;;
  proof4-scope)
    [[ $name == cvl-lab-h[12] && $1 =~ ^[0-9a-f-]{36}$ ]] || die 'invalid execution scope'
    scope="/sys/fs/cgroup/canaveral.slice/canaveral-vm.slice/canaveral-vm-$1.scope"
    if [[ -f $scope/cgroup.events ]] && grep -Fxq 'populated 1' "$scope/cgroup.events"; then
      echo '{"populated":true}'
    else
      echo '{"populated":false}'
    fi
    ;;
  operator)
    recovery_public_key=$(jq -er '.publicKey | select(test("^[A-Za-z0-9_-]{43}$"))') ||
      die 'invalid lab recovery public key'
    operator_setup "$recovery_public_key"
    ;;
  offer)
    jq_object --arg guest "$1" '{control:false,host:(if $guest | startswith("cvl-lab-h") then ["vm"] else [] end)}' |
      with_request join-token create --name "$1" --roles-file 2>/dev/null | jq -ce '{joinString}' ||
      die 'could not issue an enrolment offer'
    ;;
  join)
    jq -er .joinString | as_daemon "$daemon" --output json join --system --name "$name" 2>/dev/null |
      jq -ce '{installationId,nodeId}' || die 'could not enrol the guest'
    ;;
  grant-control)
    node=$(cli node show "$1" 2>/dev/null) || die 'could not read the enrolled node'
    if ! jq -e .cluster.roles.control <<< "$node" >/dev/null; then
      printf '%s\n' '{"control":true,"host":[]}' |
        with_request node update "$1" --version "$(jq -er .version <<< "$node")" --roles-file >/dev/null 2>&1 ||
        die 'could not grant the control role'
    fi
    echo '{}'
    ;;
  request-control)
    as_daemon "$daemon" --output json control-request --system --replication-address "$raft" \
      --enrolment-address "$enrolment"
    ;;
  endpoints)
    jq_object --argjson identity "$replica" --arg api "$api" --arg raft "$raft" --arg enrolment "$enrolment" '
      {UpdateEndpoints:{identity:($identity | {installation_id,node_id,epoch,incarnation:1}),
        endpoints:{replication:[$raft],enrolment:[$enrolment],api:$api}}}'
    ;;
  membership|membership-receipt)
    response=$(mktemp "$run/lab-cli.XXXXXXXX")
    trap 'rm -f -- "$response"' EXIT
    if errors=$(with_request --operation-id "$1" node membership 3>&1 >"$response" 2>&3 3>&-); then
      jq -ce 'select(.withdrawn != true) | {position}' "$response" ||
        die 'the membership request was withdrawn or returned an invalid receipt'
    else
      code=$(cli_error <<< "$errors") || code=
      case "$code" in
        operation_conflict)
          if [[ $operation == membership-receipt ]]; then echo '{"missing":true}'; else echo '{"retry":true}'; fi ;;
        control_checkpoint_required|control_leader_required|control_quorum_unavailable|unavailable|network_error|outcome_unknown)
          echo '{"retry":true}' ;;
        *) die 'the daemon refused the membership request' ;;
      esac
    fi
    ;;
  roster)
    response=$(mktemp "$run/lab-cli.XXXXXXXX")
    trap 'rm -f -- "$response"' EXIT
    if errors=$(cli node control-set 3>&1 >"$response" 2>&3 3>&-); then
      control_set=$(cat "$response")
      if errors=$(cli node list 3>&1 >"$response" 2>&3 3>&-); then
        jq -ce --argjson set "$control_set" '
          {controlSet:$set,nodes:[.items[] | {id,state:.cluster.state,roles:.cluster.roles}]}' "$response"
        exit
      fi
    fi
    if [[ $(cli_error <<< "$errors") =~ ^(unavailable|network_error)$ ]]; then
      echo '{}'
    else
      die 'could not read the control roster with the lab operator session'
    fi
    ;;
  mesh)
    [[ -f $base/owner ]] || die 'install the managed daemon before preparing mesh'
    mesh_input=$(cat)
    # The peers and this slot must form one lab topology: c1..cN and both
    # hosts, each at its own endpoint, with distinct management addresses.
    topology=$(jq -ce --arg endpoint "$endpoint" '
      select((.peers | type) == "array" and all(.peers[]; type == "string" and
        test("^198\\.18\\.124\\.[1-6]=192\\.168\\.104\\.[0-9]{1,3}$"))) |
      ([.peers[] | split("=")[0]] + [$endpoint] | map(ltrimstr("198.18.124.") | tonumber) | sort) as $slots |
      select(($slots | length) >= 3 and ($slots | length) <= 6 and ($slots | unique | length) == ($slots | length) and
        $slots == [range(1; ($slots | length) - 1)] + [5, 6]) |
      select(([.peers[] | split("=")[1]] | unique | length) == (.peers | length)) |
      del(.scripts) + {endpoint:$endpoint}' <<< "$mesh_input") ||
      die 'mesh peers do not form a lab topology'
    if exists "$base/mesh.json"; then
      [[ $(cat "$base/mesh.json") == "$topology" ]] || die 'mesh topology differs from the deployed guest'
    else
      for script in provision-linux.sh linux-links.sh; do
        jq -er --arg script "$script" '.scripts[$script]' <<< "$mesh_input" | base64 -d > "$base/$script"
      done
      printf '%s\n' "$BASH_EXECUTION_STRING" > "$base/deploy.sh"
      [[ ! -L /etc/systemd/system/$worker ]] || die 'unexpected mesh worker unit'
      # The core unit owns the runtime directory containing mesh.sock.
      # PartOf propagates explicit restarts. On a crash, BindsTo with After
      # also stops a worker whose listening socket has been unlinked.
      cat > "/etc/systemd/system/$worker" <<EOF
[Unit]
After=network-online.target $unit
Wants=network-online.target
BindsTo=$unit
PartOf=$unit

[Service]
ExecStart=/bin/bash $base/deploy.sh mesh-worker
Restart=on-failure
RestartSec=2

[Install]
WantedBy=$unit
EOF
      systemctl daemon-reload
      printf '%s\n' "$topology" > "$base/mesh.json"
    fi
    systemctl is-enabled --quiet "$worker" || systemctl enable "$worker" >&2
    systemctl start "$worker"
    echo '{}'
    ;;
  ping)
    # One overlay address for each peer in this guest's deployed topology.
    peers=$(jq -er '.peers | length' "$base/mesh.json") || die 'ping requires a deployed mesh topology'
    addresses=$(jq -er --argjson peers "$peers" '
      select(length == $peers and (unique | length) == $peers and all(.[]; test("^[0-9a-f:]+$"))) | .[]') ||
      die 'expected one overlay address per mesh peer'
    while read -r peer; do
      ip netns exec "$namespace" ping -6 -n -I cnvwg0 -c 1 -W 2 "$peer" >/dev/null
    done <<< "$addresses"
    jq -Rnc '{reachable:[inputs]}' <<< "$addresses"
    ;;
  *) die 'unknown deploy operation' ;;
esac
