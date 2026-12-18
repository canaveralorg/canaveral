#!/bin/bash
# Streamed to an owned phase1 guest. Only the installed mesh helper runs at boot.
# shellcheck disable=SC2016 # jq expands its own variables.
set -euo pipefail
export LC_ALL=C
umask 077

die() { printf 'lab deploy: %s\n' "$1" >&2; exit 1; }
base=/opt/canaveral-lab-managed
state=/var/lib/canaveral-core
run=/run/canaveral-core
daemon=/usr/lib/canaveral-core/canaverald
unit=canaveral-core.service
worker=canaveral-lab-mesh.service
account=canaveral-core
namespace=cnv-mesh
pins=/run/canaveral-lab-mesh-bpf
as_daemon() { runuser -u "$account" -- "$@"; }

mesh_worker() {
  local topology="$base/mesh.json" peer
  local -a route
  route=(--namespace "$namespace" --host-link cnv-mesh-host --gateway 169.254.241.1
    --installation "$(jq -er .installation "$topology")" --node "$(jq -er .node "$topology")"
    --endpoint "$(jq -er .endpoint "$topology")")
  while read -r peer; do route+=(--peer "$peer"); done < <(jq -er '.peers[]' "$topology")
  # Only the disposable lab guest forwards traffic here.
  sysctl -qw net.ipv4.ip_forward=1
  bash "$base/provision-linux.sh" prepare --acknowledge-host-forwarding "${route[@]}"
  install -d -m 0700 -o "$account" -g "$account" "$state/mesh-adapter" "$pins"
  mountpoint -q "$pins" || mount -t bpf -o mode=0700 bpf "$pins"
  chown "$account:$account" "$pins"
  exec ip netns exec "$namespace" setpriv --reuid "$account" --regid "$account" --clear-groups \
    --bounding-set=-all,+net_admin,+bpf --inh-caps=-all,+net_admin,+bpf --ambient-caps=-all,+net_admin,+bpf \
    "$daemon" mesh-worker --socket "$run/mesh.sock" --bpffs "$pins" --adapter-runtime "$state/mesh-adapter" \
    --inside g-in --outside g-out --underlay mesh-lan
}

if [[ $# == 1 && $1 == mesh-worker && $EUID == 0 ]]; then mesh_worker; fi
privileged=false
if [[ ${1:-} == --privileged && $EUID == 0 ]]; then privileged=true; shift; fi
[[ $# -ge 4 && $1 =~ ^[0-9a-f]{64}$ && $2 =~ ^cnv-lab-(c[1-4]|h[12])$ &&
  $3 =~ ^198\.18\.124\.[1-6]$ ]] || die 'expected a build digest and phase1 slot'
[[ $(uname -s) == Linux && $(uname -m) == aarch64 ]] || die 'requires a Linux ARM64 guest'
pin=$1 name=$2 endpoint=$3 operation=$4
shift 4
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

jq_object() { jq -cn "$@"; }
address=$(ip -j -4 addr show scope global | jq -er '
  [.[].addr_info[].local | select(startswith("192.168.104."))]
  | select(length == 1) | .[0]') || die 'expected one management address on the pinned Lima network'
api="127.0.0.1:740${endpoint##*.}"
raft="$address:7101"
enrolment="$address:7444"
mode=host-join
if [[ $name == cnv-lab-c1 ]]; then mode=bootstrap
elif [[ $name == cnv-lab-c* ]]; then mode=control-join
fi
stamp=$(jq_object --arg pin "$pin" --arg name "$name" --arg address "$address" \
  '{build_sha256:$pin, guest:$name, address:$address}')
exists() { [[ -e $1 || -L $1 ]]; }
if exists "$base"; then
  [[ ! -L $base && $(stat -c '%u:%a' "$base") == 0:755 && ! -L $base/owner &&
    $(cat "$base/owner") == "$stamp" ]] || die 'deployment owner, address or build pin differs'
else
  for path in "$state" "$daemon" /etc/canaveral-core /var/lib/.canaveral-core-install.json "/etc/systemd/system/$unit"; do
    ! exists "$path" || die 'guest already has an unmanaged installation or belongs to a different cluster'
  done
fi

if exists "$daemon"; then
  read -r actual _ < <(sha256sum -- "$daemon")
  [[ $actual == "$(jq -er '.binaries[] | select(.name == "canaverald").sha256' "$manifest")" ]] ||
    die 'installed daemon differs from the requested build'
fi

identify() {
  local file=$1
  if ! exists "$file"; then printf 'null\n'; return; fi
  as_daemon jq -ce '{installation_id,node_id,epoch,replicated,phase:.phase.state}' "$file"
}
replica=$(identify "$state/identity.json")
member=$(identify "$state/node-enrolment.json")
if [[ $replica != null ]]; then
  jq -e --arg mode "$mode" '.replicated == true and $mode != "host-join"' <<< "$replica" >/dev/null ||
    die 'guest already holds an unexpected control store'
fi

network=$(jq_object --arg mesh "$endpoint:51820" --arg mode "$mode" --arg api "$api" \
  --arg raft "$raft" --arg enrolment "$enrolment" '
  {mesh_advertise:$mesh} + if $mode == "host-join" then {}
    else {bind:$api,replication_bind:$raft,enrolment_bind:$enrolment} end')
installed() {
  local active fragment pid
  active=$(systemctl show -p ActiveState --value "$unit")
  if [[ $active == active ]]; then
    fragment=$(systemctl show -p FragmentPath --value "$unit")
    pid=$(systemctl show -p MainPID --value "$unit")
    [[ $fragment == "/etc/systemd/system/$unit" && $(readlink "/proc/$pid/exe") == "$daemon" ]] ||
      die 'unexpected active daemon unit or executable'
    jq -e --argjson expected "$network" '. as $config | all($expected | to_entries[]; $config[.key] == .value)' \
      /etc/canaveral-core/config.json >/dev/null || die 'managed network settings differ from the lab topology'
  fi
  printf '%s\n' "$active"
}
claim() {
  if ! exists "$base"; then
    install -d -m 0755 "$base"
    printf '%s\n' "$stamp" > "$base/owner"
  fi
}
install_daemon() {
  claim
  "$runtime/canaverald" install --mode "$mode" --network-config "$network" "$@" >&2
}
local_status() {
  as_daemon "$daemon" --output json status --local --system
}
operator="$state/lab-operator"
cli() {
  as_daemon "$base/canaveral" --output json --api "http://$api" --session-file "$operator/session.json" "$@"
}
operator_setup() (
  if [[ -f $operator/session.json ]]; then return; fi
  install -m 0755 "$runtime/canaveral" "$base/canaveral"
  install -d -m 0700 -o "$account" -g "$account" "$operator"
  # The CLI consumes private credential files. Keep this temporary one in /run.
  local scratch id
  scratch=$(mktemp -d "$run/lab-setup.XXXXXXXX")
  trap 'rm -rf -- "$scratch"' EXIT
  chown "$account:$account" "$scratch"
  as_daemon sh -c 'umask 077; openssl rand -base64 36 > "$1"' sh "$scratch/password"
  id=$(cli setup --credential-file "$state/operator-setup.token" --password-file "$scratch/password" \
    --display-name "Phase 1 lab operator" | jq -er .id)
  cli login "$id" --password-file "$scratch/password" >/dev/null
)
with_request() (
  local request
  request=$(mktemp "$operator/request.XXXXXXXX") || exit
  trap 'rm -f -- "$request"' EXIT
  cat > "$request" && chown "$account:$account" "$request" || exit
  cli "$@" "$request"
)

case "$operation" in
  inspect)
    jq_object --arg pin "$pin" --arg address "$address" --arg boot "$(cat /proc/sys/kernel/random/boot_id)" \
      --arg active "$(installed)" --argjson replica "$replica" --argjson member "$member" '
      {build_sha256:$pin,address:$address,boot_id:$boot,active:($active == "active"),
       identity:($replica // $member),replicated:($replica != null),pending:($member.phase == "pending")}'
    ;;
  status)
    service=$(installed)
    if [[ $service == active ]]; then
      local_status | jq -c --arg service "$service" --arg boot "$(cat /proc/sys/kernel/random/boot_id)" \
        '. + {service_state:$service,boot_id:$boot}'
    else
      jq_object --arg service "$service" '{service_state:$service}'
    fi
    ;;
  stage) install_daemon --stage; echo '{}' ;;
  install) install_daemon; echo '{}' ;;
  operator) operator_setup; echo '{}' ;;
  offer)
    jq_object --arg guest "$1" '{control:false,host:(if $guest | startswith("cnv-lab-h") then ["vm"] else [] end)}' |
      with_request join-token create --name "$1" --roles-file | jq -ce '{joinString}'
    ;;
  join)
    jq -er .joinString | as_daemon "$daemon" --output json join --system --name "$name" |
      jq -ce '{installationId,nodeId}'
    ;;
  grant-control)
    node=$(cli node show "$1")
    if ! jq -e .cluster.roles.control <<< "$node" >/dev/null; then
      printf '%s\n' '{"control":true,"host":[]}' |
        with_request node update "$1" --version "$(jq -er .version <<< "$node")" --roles-file >/dev/null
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
  membership)
    # The CLI emits API error codes on stderr. Only retry temporary blockers.
    if output=$(with_request --operation-id "$1" node membership 2>&1); then
      jq -ce '{position}' <<< "$output"
    elif jq -e '(.apiCode // .code) | IN("control_checkpoint_required","control_leader_required",
      "operation_conflict","unavailable","network_error","outcome_unknown")' <<< "$output" >/dev/null 2>&1; then
      echo '{"retry":true}'
    else
      die 'the daemon refused the membership request'
    fi
    ;;
  roster)
    if set=$(cli node control-set 2>&1); then
      cli node list | jq -ce --argjson set "$set" '
        {controlSet:$set,nodes:[.items[] | {id,state:.cluster.state,roles:.cluster.roles}]}'
    elif jq -e '.code | IN("unavailable","network_error")' <<< "$set" >/dev/null 2>&1; then
      echo '{}'
    else
      die 'could not read the control roster with the lab operator session'
    fi
    ;;
  mesh)
    [[ -f $base/owner ]] || die 'install the managed daemon before preparing mesh'
    mesh_input=$(cat)
    topology=$(jq -ce --arg endpoint "$endpoint" 'del(.scripts) + {endpoint:$endpoint}' <<< "$mesh_input")
    if exists "$base/mesh.json"; then
      [[ $(cat "$base/mesh.json") == "$topology" ]] || die 'mesh topology differs from the deployed guest'
    else
      for script in provision-linux.sh linux-links.sh; do
        jq -er --arg script "$script" '.scripts[$script]' <<< "$mesh_input" | base64 -d > "$base/$script"
      done
      printf '%s\n' "$BASH_EXECUTION_STRING" > "$base/deploy.sh"
      [[ ! -L /etc/systemd/system/$worker ]] || die 'unexpected mesh worker unit'
      cat > "/etc/systemd/system/$worker" <<EOF
[Unit]
After=network-online.target $unit
Wants=network-online.target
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
    addresses=$(jq -er 'select(length == 5 and all(.[];test("^[0-9a-f:]+$"))) | .[]')
    while read -r peer; do
      ip netns exec "$namespace" ping -6 -n -I cnvwg0 -c 1 -W 2 "$peer" >/dev/null
    done <<< "$addresses"
    echo '{}'
    ;;
  *) die 'unknown deploy operation' ;;
esac
