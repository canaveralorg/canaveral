#!/bin/bash
# Streamed as root into one disposable, exclusive Linux ARM64 lab guest by the
# steps in tools/lab/service-upgrade.md. It rehearses a 0.10.0-rc.1
# single-voter container host upgrading to a newer canaverald: the daemon
# first, then the host executor. Every step runs the same guard: a Lima VM
# whose hostname names the guest, the root-owned /etc/canaveral-lab-guest
# marker and, after stage, this helper's own claim for the same guest and boot.
#
# Each release is staged as two verified binaries: canaverald for serve, the
# local status, the mesh worker and the host executor, and the separate
# operator CLI canaveral for setup, login and every API operation. The helper
# never sends an operator command to canaverald.
#
# The helper owns exactly what it creates: /var/lib/canaveral-upgrade-lab,
# the transient units canaveral-upgrade-lab-{containerd,mesh,serve,executor},
# the cgroup /sys/fs/cgroup/canaveral-upgrade-lab, the mesh namespace cnvupg
# with its host link, the root cgroup controllers it had to enable and the
# listed sysctls it changed, whose values it records at stage before anything
# changes. preflight and stage refuse a guest that already holds any of these,
# an installed canaveral-core, a running canaverald or containerd, another
# mesh namespace, or addresses and routes in the ranges it uses. cleanup stops
# and removes only those objects, restores what it changed, and reports any
# other Canaveral object it sees without touching it. Every command that could
# block runs under a timeout. Evidence is JSON on standard output with no
# session, token or password.
# shellcheck disable=SC2016 # jq expands its own variables.
set -euo pipefail
export LC_ALL=C
umask 077
# Ambient CANAVERAL_* variables would choose another profile, origin, CA or
# configuration; every path and origin below is explicit.
for name in $(compgen -e); do
  if [[ $name == CANAVERAL_* ]]; then unset "$name"; fi
done

marker=/etc/canaveral-lab-guest
root=/var/lib/canaveral-upgrade-lab
lab_source=/opt/canaveral-lab/source
runtime=/opt/canaveral-container-runtime
cgroup=/sys/fs/cgroup/canaveral-upgrade-lab
cgroup_root=/sys/fs/cgroup
netns_dir=/run/netns
mesh_state=/run/canaveral-mesh
proc=/proc
installer_paths="/var/lib/canaveral-core /etc/canaveral-core /usr/lib/canaveral-core /run/canaveral-core"
unit_prefix=canaveral-upgrade-lab
netns=cnvupg
host_link=cnvupg-host
mesh_endpoint=198.18.124.1
mesh_gateway=169.254.241.1
mesh_peer=198.18.124.2
api_port=18080
replication_port=18444
enrolment_port=18443
mesh_port=51820
range_base=10.84.0.0
old_version='canaverald 0.10.0-rc.1'
old_cli_version='canaveral 0.10.0-rc.1'
schema=canaveral-lab-service-upgrade/v1
image_ref=registry-1.docker.io/library/busybox@sha256:f6a95d611e0a8780fabdb2aec43e31275b2720dfefa3e41b16835bfc42454478
uuid_re='^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
phases='rc1-ready daemon-upgraded executor-restarted'
# The executor names a project bridge and its tables cb + 12 hex digits,
# and its host veth cv + 12 hex digits. A matching name is never ownership.
project_link_re='^c[bv][0-9a-f]{12}(@[^ ]+)?$'
table_re='cnv|cvl|canaveral|^table (bridge|inet) cb[0-9a-f]{12}$'
# The only sysctls the helper may change. The first three must exist.
sysctl_keys='net.ipv4.ip_forward net.ipv4.conf.all.rp_filter net.ipv4.conf.default.rp_filter net.bridge.bridge-nf-call-iptables'
# Bounded waits, in attempts one second apart (two for service readiness).
short_wait=30
start_wait=60
gate_wait=90
ready_wait=90
# Watch messages read, one per CLI call, to find the old permit's stop.
watch_reads=64
# Bounds, in seconds, for one command that could otherwise block.
cli_timeout=60
probe_timeout=10
unit_timeout=45
unit_stop_seconds=30
provision_timeout=180
umount_timeout=30
node_dir=$root/node
state=$node_dir/state
rundir=$node_dir/runtime
serve_config=$root/serve-config.json
operator=$root/operator
host=$root/host
queue=$host/queue
socket=$host/run/containerd.sock

die() { printf 'service-upgrade: %s\n' "$*" >&2; exit 1; }
note() { printf 'service-upgrade: %s\n' "$*" >&2; }

usage() {
  cat <<'HELP'
Usage: bash -s -- STEP GUEST [ARG...] < tools/lab/service-upgrade-guest.sh
Run each step as guest root through tools/lab/lab run GUEST --root.

  preflight GUEST              read-only checks; refuses unmanaged state
  stage GUEST OLD_DAEMON OLD_DAEMON_SHA256 OLD_CLI OLD_CLI_SHA256 OLD_BUILD
              NEW_DAEMON NEW_DAEMON_SHA256 NEW_CLI NEW_CLI_SHA256 NEW_BUILD
                               record the sysctls, claim the guest and copy
                               both releases' verified canaverald and canaveral
  start-control GUEST          start the 0.10.0-rc.1 sole voter, control only
  mesh-up GUEST --dry-run      print the mesh and forwarding plan; required first
  mesh-up GUEST --acknowledge-host-forwarding
                               apply the reviewed sysctls, prepare the mesh
                               namespace and start its worker
  tenant GUEST                 create the organisation, project, node settings,
                               image catalogue and service spec
  host-prepare GUEST           containerd, image cache, cgroup and executor config
  start-host GUEST             restart serve as control and host, start executor
  create-service GUEST         create the service and wait for Ready
  snapshot GUEST PHASE         read-only evidence: rc1-ready, daemon-upgraded
                               or executor-restarted
  upgrade-daemon GUEST         replace serve with the new binary only
  restart-executor GUEST       replace the host executor with the new binary
  cleanup GUEST                stop, remove and restore what this helper owns
HELP
}

# ---- guard ---------------------------------------------------------------

boot_id() {
  local boot
  boot=$(cat "$proc/sys/kernel/random/boot_id")
  [[ $boot =~ $uuid_re ]] || die 'unexpected boot ID'
  printf '%s\n' "$boot"
}

# Proof that this is a disposable lab guest, before anything is read or
# changed: ARM64 Linux in a VM, root, the provisioned marker owned by root
# with mode 0600, the Lima hostname for exactly this guest and the synced
# lab source tree.
guard() {
  local virt
  [[ $guest =~ ^cvl-lab-[a-z0-9]([a-z0-9-]{0,22}[a-z0-9])?$ ]] || die 'GUEST must be a cvl-lab-* lab guest name; finish a cnv-lab-* guest with the older checkout that created it'
  [[ $(uname -s) == Linux && $(uname -m) == aarch64 ]] || die 'requires a Linux ARM64 guest'
  [[ $EUID == 0 ]] || die 'run as guest root: tools/lab/lab run GUEST --root -- bash -s -- ...'
  [[ -f $marker && ! -L $marker && $(stat -c '%u %a' -- "$marker") == '0 600' ]] ||
    die "missing the root-owned 0600 disposable guest marker $marker"
  virt=$(systemd-detect-virt --vm 2>/dev/null || true)
  [[ -n $virt && $virt != none ]] || die 'systemd-detect-virt reports no virtual machine'
  [[ $(cat "$proc/sys/kernel/hostname") == "lima-$guest" ]] || die "the hostname is not lima-$guest"
  [[ -d $lab_source && ! -L $lab_source ]] || die "missing the synced lab source $lab_source"
}

# This helper's own claim, for this guest and, unless cleanup asks for any,
# this boot. A reboot leaves nothing running that the steps could continue.
load_claim() {
  [[ -d $root && ! -L $root && $(stat -c '%u %a' -- "$root") == '0 700' ]] ||
    die "no helper claim at $root: run stage first"
  [[ -f $root/claim.json && ! -L $root/claim.json ]] || die 'the helper claim file is missing'
  jq -e --arg schema "$schema" --arg guest "$guest" '.schema == $schema and .guest == $guest' \
    "$root/claim.json" >/dev/null || die "the helper claim belongs to another guest"
  if [[ ${1:-} != any-boot ]]; then
    [[ $(jq -r .boot_id "$root/claim.json") == "$(boot_id)" ]] ||
      die 'the guest booted again since stage; only cleanup runs now'
  fi
}

claim() { jq -er "$1" "$root/claim.json"; }

# ---- small helpers ---------------------------------------------------------

unit() { printf '%s-%s\n' "$unit_prefix" "$1"; }
active() { systemctl is-active --quiet "$(unit "$1")"; }
daemon_bin() { printf '%s/bin/%s/canaverald\n' "$root" "$1"; }
cli_bin() { printf '%s/bin/%s/canaveral\n' "$root" "$1"; }
sha() { sha256sum -- "$1" | cut -d' ' -f1; }
now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
new_uuid() { cat "$proc/sys/kernel/random/uuid"; }

retry() {
  local tries=$1 pause=$2 i
  shift 2
  for ((i = 0; i < tries; i++)); do
    if "$@"; then return 0; fi
    sleep "$pause"
  done
  return 1
}

# Every unit is transient, collected after it stops, and killed by systemd
# when a stop takes longer than unit_stop_seconds.
start_unit() {
  local name=$1
  shift
  if active "$name"; then die "$(unit "$name") is already running"; fi
  timeout "$unit_timeout" systemd-run --quiet --collect --unit="$(unit "$name")" \
    "--property=TimeoutStopSec=$unit_stop_seconds" "$@" >/dev/null ||
    die "could not start $(unit "$name")"
}

stop_unit() {
  local name=$1
  if active "$name"; then timeout "$unit_timeout" systemctl stop "$(unit "$name")" || true; fi
  retry "$short_wait" 1 inactive "$name"
}
inactive() { ! active "$1"; }

# Cleanup only: SIGKILL every process of one helper unit that would not stop.
force_stop_unit() {
  local name=$1
  stop_unit "$name" && return 0
  timeout "$probe_timeout" systemctl kill --signal=SIGKILL "$(unit "$name")" || true
  retry "$short_wait" 1 inactive "$name"
}

main_pid() {
  local pid
  pid=$(systemctl show -p MainPID --value "$(unit "$1")" 2>/dev/null || true)
  if [[ $pid =~ ^[1-9][0-9]*$ ]] && active "$1"; then printf '%s\n' "$pid"; else printf '0\n'; fi
}

# Field 22 of /proc/PID/stat: the start time in clock ticks after boot. With
# the boot ID it names one process even if the PID is reused.
start_ticks() {
  local line rest
  line=$(cat "$proc/$1/stat" 2>/dev/null) || { printf 'null\n'; return; }
  rest=${line##*) }
  # shellcheck disable=SC2086 # Split the remaining fields on purpose.
  set -- $rest
  [[ ${20:-} =~ ^[0-9]+$ ]] && printf '%s\n' "${20}" || printf 'null\n'
}

release_of() {
  case $1 in
    "$(claim .builds.old.sha256)") printf 'old\n' ;;
    "$(claim .builds.new.sha256)") printf 'new\n' ;;
    *) printf 'unknown\n' ;;
  esac
}

# A unit's process: PID, start ticks, executable digest and which staged
# release that digest is.
identity() {
  local pid start digest=null release=null
  pid=$(main_pid "$1")
  if [[ $pid == 0 ]]; then
    jq -n --arg unit "$(unit "$1")" '{unit:$unit,active:false,pid:null,start_ticks:null,exe_sha256:null,release:null}'
    return
  fi
  start=$(start_ticks "$pid")
  if digest=$(sha "$proc/$pid/exe" 2>/dev/null); then release=$(release_of "$digest"); else digest=null; fi
  jq -n --arg unit "$(unit "$1")" --argjson pid "$pid" --argjson start "$start" \
    --arg digest "$digest" --arg release "$release" '
    {unit:$unit,active:true,pid:$pid,start_ticks:$start,
     exe_sha256:(if $digest == "null" then null else $digest end),
     release:(if $release == "null" then null else $release end)}'
}

# PID and start ticks only, or null when the unit is not running.
process_sample() {
  local pid
  pid=$(main_pid "$1")
  if [[ $pid == 0 ]]; then printf 'null\n'; return; fi
  jq -cn --argjson pid "$pid" --argjson start "$(start_ticks "$pid")" '{pid:$pid,start_ticks:$start}'
}

running_release() {
  local pid digest
  pid=$(main_pid serve)
  [[ $pid != 0 ]] || { printf 'old\n'; return; }
  digest=$(sha "$proc/$pid/exe") || die 'cannot read the serve executable'
  release_of "$digest"
}

# The operator CLI of the release serve runs: never canaverald.
cli() {
  local release
  release=$(running_release)
  [[ $release == old || $release == new ]] || die 'serve runs an executable this helper did not stage'
  timeout "$cli_timeout" "$(cli_bin "$release")" --output json --api "http://127.0.0.1:$api_port" \
    --session-file "$operator/session.json" "$@"
}

local_status() {
  timeout "$probe_timeout" "$(daemon_bin "$(running_release)")" --output json status --local --system \
    --config "$serve_config" --state-dir "$state" --runtime-dir "$rundir"
}
daemon_running() { local_status 2>/dev/null | jq -e '.daemonRunning == true' >/dev/null; }
gate_open() { local_status 2>/dev/null | jq -e '.mesh.gate == "open"' >/dev/null; }

ids() { jq -er "$1" "$root/ids.json"; }
namespace() { local org; org=$(ids .organisation); printf 'org-%s\n' "${org//-/}"; }
ctr_ns() { timeout "$probe_timeout" "$runtime/bin/ctr" --address "$socket" --namespace "$(namespace)" "$@"; }

eth0_address() {
  ip -4 -o addr show dev eth0 scope global | awk 'NR == 1 {sub(/\/.*/, "", $4); print $4}'
}
default_gateway() { ip -4 route show default | awk 'NR == 1 && $2 == "via" {print $3}'; }

# ---- sysctls -----------------------------------------------------------------

sysctl_target() { case $1 in net.ipv4.ip_forward) printf '1\n' ;; *) printf '0\n' ;; esac; }

# stage records every listed sysctl before any step changes one.
record_sysctl() {
  local key value
  for key in $sysctl_keys; do
    if value=$(sysctl -n "$key" 2>/dev/null); then
      [[ $value =~ ^[0-9]+$ ]] || die "unexpected value for $key"
      printf '%s=%s\n' "$key" "$value"
    else
      printf '%s=absent\n' "$key"
    fi
  done >"$root/sysctl.before"
}

# Whether every listed sysctl holds its recorded (before) or planned (target)
# value. A key that was absent at stage must still be absent.
sysctl_matches() {
  local mode=$1 key value want current
  while IFS='=' read -r key value <&3; do
    if [[ $value == absent ]]; then
      if sysctl -n "$key" >/dev/null 2>&1; then return 1; fi
      continue
    fi
    if [[ $mode == before ]]; then want=$value; else want=$(sysctl_target "$key"); fi
    current=$(sysctl -n "$key" 2>/dev/null) || return 1
    [[ $current == "$want" ]] || return 1
  done 3<"$root/sysctl.before"
}

sysctl_plan() {
  local key value target
  while IFS='=' read -r key value <&3; do
    target=$(sysctl_target "$key")
    if [[ $value == absent ]]; then printf 'helper sysctl %s: absent at stage, left alone\n' "$key"
    elif [[ $value == "$target" ]]; then printf 'helper sysctl %s: already %s, left alone\n' "$key" "$value"
    else printf 'helper sysctl %s: %s -> %s, restored by cleanup\n' "$key" "$value" "$target"
    fi
  done 3<"$root/sysctl.before"
}

# Change only listed keys that differ from their target, naming each one in
# sysctl.applied before it changes so cleanup restores exactly those.
apply_sysctl() {
  local key value target
  : >"$root/sysctl.applied"
  while IFS='=' read -r key value <&3; do
    [[ $value != absent ]] || continue
    target=$(sysctl_target "$key")
    [[ $value != "$target" ]] || continue
    printf '%s\n' "$key" >>"$root/sysctl.applied"
    sysctl -qw "$key=$target" || die "could not set $key; run cleanup"
  done 3<"$root/sysctl.before"
  sysctl_matches target || die 'the forwarding sysctls did not take their planned values; run cleanup'
}

# ---- preflight -------------------------------------------------------------

refusals=()
refuse() { refusals+=("$1"); }

# Read-only. Unmanaged state and missing prerequisites each add a refusal.
inspect_guest() {
  local claimed=${1:-unclaimed} path tool listing address gateway key
  if [[ $claimed == unclaimed ]] && [[ -e $root || -L $root ]]; then
    refuse "$root already exists; run cleanup for its claim or use a fresh guest"
  fi
  for path in $installer_paths; do
    if [[ -e $path || -L $path ]]; then refuse "an installed Canaveral exists at $path"; fi
  done
  listing=$(systemctl list-units --all --plain --no-legend "$unit_prefix-*" 'canaveral*' 2>/dev/null || true)
  if [[ -n $listing ]]; then refuse 'systemd already knows a canaveral unit'; fi
  listing=$(systemctl list-unit-files --no-legend 'canaveral*' 2>/dev/null || true)
  if [[ -n $listing ]]; then refuse 'a canaveral unit file is installed'; fi
  for tool in canaverald canaveral containerd containerd-shim-runc-v2 runc; do
    # Linux keeps only 15 characters of a process name, which pgrep -x matches.
    if pgrep -x "${tool:0:15}" >/dev/null 2>&1; then refuse "a $tool process is running"; fi
  done
  for path in "$netns_dir/$netns" "$netns_dir/cnv-mesh" "$netns_dir/cvl-mesh" "$mesh_state/$netns" "$cgroup"; do
    if [[ -e $path || -L $path ]]; then refuse "$path already exists"; fi
  done
  # The guest is exclusive: no other mesh namespace may share its forwarding.
  if [[ -d $mesh_state ]] && compgen -G "$mesh_state/*" >/dev/null; then
    refuse "$mesh_state already holds a mesh namespace; use an exclusive guest"
  fi
  for path in "$host_link" cnv-mesh-host cvl-mesh-host; do
    if ip link show dev "$path" >/dev/null 2>&1; then refuse "the link $path already exists"; fi
  done
  listing=$(ip -4 -o addr show 2>/dev/null || true)
  if grep -Eq ' (198\.18\.124|10\.84\.0)\.' <<<"$listing"; then refuse 'an address in 198.18.124.0/24 or 10.84.0.0/24 exists'; fi
  listing=$(ip -4 route show table all 2>/dev/null || true)
  if grep -Eq '(^| )(198\.18\.124|10\.84\.0)\.' <<<"$listing"; then refuse 'a route in 198.18.124.0/24 or 10.84.0.0/24 exists'; fi
  listing=$(ip -o link show 2>/dev/null | awk -F': ' '{print $2}' || true)
  if grep -Eq "$project_link_re" <<<"$listing"; then refuse 'a project network link exists'; fi
  listing=$(nft list tables 2>/dev/null || true)
  if grep -Eiq "$table_re" <<<"$listing"; then refuse 'a Canaveral nftables table exists'; fi
  listing=$(ss -Hltnu 2>/dev/null | awk '{print $5}' || true)
  if grep -Eq ":($api_port|$replication_port|$enrolment_port|$mesh_port)\$" <<<"$listing"; then
    refuse "a listener already uses port $api_port, $replication_port, $enrolment_port or $mesh_port"
  fi
  for tool in jq curl ip nft nsenter conntrack mkfs.ext4 mount umount mountpoint findmnt truncate \
    systemd-run systemctl busybox sha256sum ss pgrep sysctl timeout flock; do
    command -v "$tool" >/dev/null 2>&1 || refuse "missing $tool"
  done
  for key in net.ipv4.ip_forward net.ipv4.conf.all.rp_filter net.ipv4.conf.default.rp_filter; do
    sysctl -n "$key" >/dev/null 2>&1 || refuse "cannot read $key"
  done
  if command -v busybox >/dev/null 2>&1; then
    listing=$(busybox --list 2>/dev/null || true)
    grep -qx nslookup <<<"$listing" || refuse 'busybox lacks nslookup'
    grep -qx wget <<<"$listing" || refuse 'busybox lacks wget'
  fi
  for tool in containerd ctr containerd-shim-runc-v2 runc; do
    [[ -x $runtime/bin/$tool && ! -L $runtime/bin/$tool ]] || refuse "missing $runtime/bin/$tool from lab container-runtime"
  done
  if [[ -f $runtime/binaries.sha256 ]]; then
    (cd "$runtime" && sha256sum --check --quiet --strict binaries.sha256 >/dev/null 2>&1) ||
      refuse "the runtime binaries differ from $runtime/binaries.sha256"
  else
    refuse "missing $runtime/binaries.sha256"
  fi
  grep -Eqx '[0-9]+\.[0-9]+\.[0-9]+' "$runtime/version" 2>/dev/null || refuse "missing $runtime/version"
  for path in provision-linux.sh linux-links.sh; do
    [[ -f $lab_source/tools/lab/mesh/$path ]] || refuse "missing tools/lab/mesh/$path in $lab_source"
  done
  listing=$(cat "$cgroup_root/cgroup.controllers" 2>/dev/null || true)
  for tool in cpu memory pids; do
    grep -qw "$tool" <<<"$listing" || refuse "cgroup v2 lacks the $tool controller"
  done
  address=$(eth0_address || true)
  [[ $address =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ ]] || refuse 'eth0 has no IPv4 address'
  gateway=$(default_gateway || true)
  [[ $gateway =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ ]] || refuse 'no IPv4 default gateway'
}

print_refusals() {
  local check=$1 json='[]' reason
  if [[ ${#refusals[@]} -gt 0 ]]; then
    for reason in "${refusals[@]}"; do json=$(jq -c --arg r "$reason" '. + [$r]' <<<"$json"); done
  fi
  jq -n --arg schema "$schema" --arg check "$check" --arg guest "$guest" --arg boot "$(boot_id)" \
    --argjson refusals "$json" '{schema:$schema,check:$check,guest:$guest,boot_id:$boot,
      ok:($refusals | length == 0),refusals:$refusals}'
  [[ ${#refusals[@]} == 0 ]]
}

step_preflight() {
  inspect_guest
  print_refusals preflight || exit 1
}

# ---- stage -----------------------------------------------------------------

copy_binary() { # source digest release name
  local source=$1 digest=$2 release=$3 name=$4 target part
  [[ -f $source && ! -L $source ]] || die "$source is not a regular file"
  target=$root/bin/$release/$name
  part=$target.part
  install -d -m 0700 "$root/bin/$release"
  cp -- "$source" "$part"
  chmod 0755 "$part"
  [[ $(sha "$part") == "$digest" ]] || { rm -f -- "$part"; die "the $release $name digest differs from $digest"; }
  mv -f -- "$part" "$target"
}

# Offline: the help of BINARY [SUBCOMMAND...] names every FLAG.
require_flags() { # label binary "subcommand words" flag...
  local label=$1 bin=$2 sub=$3 help flag
  local -a words
  read -ra words <<<"$sub"
  shift 3
  help=$(timeout "$probe_timeout" "$bin" ${words[@]+"${words[@]}"} --help 2>&1) ||
    die "$label ${sub:+$sub }--help failed"
  for flag in "$@"; do
    grep -Eq -- "(^|[[:space:],])$flag([[:space:]=,]|\$)" <<<"$help" ||
      die "$label ${sub:+$sub }lacks $flag"
  done
}

# Each release's daemon accepts the flags the helper passes and refuses
# operator commands; its CLI carries those operator commands.
verify_release() {
  local release=$1 daemon cli
  daemon=$(daemon_bin "$release")
  cli=$(cli_bin "$release")
  require_flags "the $release canaverald" "$daemon" serve --system --config --state-dir --runtime-dir \
    --node-name --bind --replication-bind --enrolment-bind --mesh-advertise --control --host \
    --ordinary-renewal --registry-imports
  require_flags "the $release canaverald" "$daemon" status --local --system --config --state-dir --runtime-dir
  require_flags "the $release canaverald" "$daemon" mesh-worker --socket --bpffs --adapter-runtime \
    --inside --outside --underlay
  require_flags "the $release canaverald" "$daemon" host-executor --state-dir --queue --config
  if timeout "$probe_timeout" "$daemon" setup --help >/dev/null 2>&1; then
    die "the $release canaverald accepts setup; stage the operator CLI separately"
  fi
  require_flags "the $release canaveral" "$cli" '' --output --api --session-file
  require_flags "the $release canaveral" "$cli" setup --credential-file --password-file --display-name
  require_flags "the $release canaveral" "$cli" login --password-file
  require_flags "the $release canaveral" "$cli" 'org create' --id --self-owner
  require_flags "the $release canaveral" "$cli" 'project create' --id
  require_flags "the $release canaveral" "$cli" 'node update' --version --roles-file --tenancy-file --budgets-file
  require_flags "the $release canaveral" "$cli" permanent --organisation --project
  require_flags "the $release canaveral" "$cli" 'permanent service create' --spec
  # Only the new CLI reads the watch, at the executor restart.
  [[ $release != new ]] || require_flags "the $release canaveral" "$cli" 'permanent service watch' --cursor
}

step_stage() {
  [[ $# == 10 ]] ||
    die 'stage needs OLD_DAEMON OLD_DAEMON_SHA256 OLD_CLI OLD_CLI_SHA256 OLD_BUILD NEW_DAEMON NEW_DAEMON_SHA256 NEW_CLI NEW_CLI_SHA256 NEW_BUILD'
  local old_bin=$1 old_sha=$2 old_cli=$3 old_cli_sha=$4 old_build=$5
  local new_bin=$6 new_sha=$7 new_cli=$8 new_cli_sha=$9 new_build=${10}
  local old_v new_v old_cv new_cv address gateway mesh usage type_a=false digest
  for digest in "$old_sha" "$old_cli_sha" "$new_sha" "$new_cli_sha"; do
    [[ $digest =~ ^[0-9a-f]{64}$ ]] || die 'expected four SHA-256 digests'
  done
  [[ $(printf '%s\n' "$old_sha" "$old_cli_sha" "$new_sha" "$new_cli_sha" | sort -u | grep -c .) == 4 ]] ||
    die 'expected four different SHA-256 digests'
  [[ $old_build =~ ^[0-9a-f]{7,40}$ && $new_build =~ ^[0-9a-f]{7,40}$ && $old_build != "$new_build" ]] ||
    die 'expected two different hexadecimal build IDs'
  [[ $old_bin == /* && $new_bin == /* && $old_cli == /* && $new_cli == /* ]] || die 'binary paths must be absolute'
  inspect_guest
  if [[ ${#refusals[@]} -gt 0 ]]; then print_refusals stage; exit 1; fi
  address=$(eth0_address)
  gateway=$(default_gateway)
  mesh=$(sha "$lab_source/tools/lab/mesh/provision-linux.sh")
  usage=$(timeout "$probe_timeout" busybox nslookup --help 2>&1 || true)
  if grep -q -- '-type=' <<<"$usage"; then type_a=true; fi
  # The claim exists before anything else, so cleanup can always find it,
  # and the sysctls are recorded before any step changes one.
  mkdir -m 0700 -- "$root" || die "could not create $root"
  jq -n --arg schema "$schema" --arg guest "$guest" --arg boot "$(boot_id)" --arg at "$(now)" \
    --arg old_build "$old_build" --arg old_sha "$old_sha" --arg old_cli "$old_cli_sha" \
    --arg new_build "$new_build" --arg new_sha "$new_sha" --arg new_cli "$new_cli_sha" \
    --arg address "$address" --arg gateway "$gateway" --arg mesh "$mesh" --argjson type_a "$type_a" '
    {schema:$schema,guest:$guest,boot_id:$boot,created_at:$at,address:$address,gateway:$gateway,
     mesh_script_sha256:$mesh,busybox:{nslookup_type_a:$type_a},
     builds:{old:{build:$old_build,sha256:$old_sha,version:null,cli_sha256:$old_cli,cli_version:null},
             new:{build:$new_build,sha256:$new_sha,version:null,cli_sha256:$new_cli,cli_version:null}}}' \
    >"$root/claim.json"
  record_sysctl
  copy_binary "$old_bin" "$old_sha" old canaverald
  copy_binary "$old_cli" "$old_cli_sha" old canaveral
  copy_binary "$new_bin" "$new_sha" new canaverald
  copy_binary "$new_cli" "$new_cli_sha" new canaveral
  old_v=$(timeout "$probe_timeout" "$(daemon_bin old)" --version) || die 'the old canaverald does not run'
  new_v=$(timeout "$probe_timeout" "$(daemon_bin new)" --version) || die 'the new canaverald does not run'
  old_cv=$(timeout "$probe_timeout" "$(cli_bin old)" --version) || die 'the old canaveral does not run'
  new_cv=$(timeout "$probe_timeout" "$(cli_bin new)" --version) || die 'the new canaveral does not run'
  [[ $old_v == "$old_version" ]] || die "the old canaverald reports '$old_v', not '$old_version'"
  [[ $old_cv == "$old_cli_version" ]] || die "the old canaveral reports '$old_cv', not '$old_cli_version'"
  [[ $new_v =~ ^canaverald\ [0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ && $new_v != "$old_v" ]] ||
    die "the new canaverald reports '$new_v'"
  [[ $new_cv == "canaveral ${new_v#canaverald }" ]] ||
    die "the new canaveral reports '$new_cv', not the new canaverald's version"
  verify_release old
  verify_release new
  jq --arg old "$old_v" --arg new "$new_v" --arg old_cli "$old_cv" --arg new_cli "$new_cv" '
    .builds.old.version = $old | .builds.new.version = $new |
    .builds.old.cli_version = $old_cli | .builds.new.cli_version = $new_cli' \
    "$root/claim.json" >"$root/claim.json.next"
  mv -f -- "$root/claim.json.next" "$root/claim.json"
  jq '{schema,guest,boot_id,builds,busybox}' "$root/claim.json"
}

# ---- formation ---------------------------------------------------------------

# --system keeps HOME and XDG paths out of serve; the explicit configuration
# file and directories keep it out of the installer's paths.
serve_args() { # control|host
  local -a args
  args=(--output json serve --system --config "$serve_config" --state-dir "$state" --runtime-dir "$rundir"
    --node-name "$guest" --bind "127.0.0.1:$api_port" --replication-bind "127.0.0.1:$replication_port"
    --enrolment-bind "$(claim .address):$enrolment_port" --mesh-advertise "$mesh_endpoint:$mesh_port")
  if [[ $1 == host ]]; then
    args+=(--control true --host true --ordinary-renewal true --registry-imports "$root/imports.json")
  fi
  printf '%s\n' "${args[@]}"
}

start_serve() { # release, mode
  local release=$1 mode=$2 line
  local -a args env
  args=()
  while IFS= read -r line; do args+=("$line"); done < <(serve_args "$mode")
  env=(--setenv=HOME=/root --property=UMask=0077)
  if [[ $mode == host ]]; then env+=("--setenv=CANAVERAL_HOST_EXECUTOR_QUEUE=$queue"); fi
  start_unit serve "${env[@]}" -- "$(daemon_bin "$release")" "${args[@]}"
}

step_start_control() {
  load_claim
  [[ ! -e $node_dir ]] || die "$node_dir already exists"
  [[ $(eth0_address) == "$(claim .address)" ]] || die 'the eth0 address changed since stage'
  install -d -m 0700 "$node_dir" "$state" "$rundir" "$operator"
  printf '{}\n' >"$serve_config"
  start_serve old control
  retry "$start_wait" 1 daemon_running || die 'serve did not report a running daemon'
  retry "$short_wait" 1 test -f "$state/operator-setup.token" || die 'serve wrote no operator setup credential'
  head -c 36 /dev/urandom | base64 | tr -d '\n' >"$operator/password"
  cli setup --credential-file "$state/operator-setup.token" --password-file "$operator/password" \
    --display-name 'Service upgrade rehearsal operator' >"$operator/account.json" ||
    die 'operator setup failed'
  cli login "$(jq -er .id "$operator/account.json")" --password-file "$operator/password" >/dev/null ||
    die 'operator login failed'
  jq '{installation:.installationId,node:.nodeId}' "$state/identity.json"
}

mesh_args() {
  local installation node
  installation=$(jq -er .installationId "$state/identity.json")
  node=$(jq -er .nodeId "$state/identity.json")
  [[ $installation =~ $uuid_re && $node =~ $uuid_re ]] || die 'unexpected installation or node ID'
  printf '%s\n' --namespace "$netns" --host-link "$host_link" --installation "$installation" --node "$node" \
    --endpoint "$mesh_endpoint" --gateway "$mesh_gateway" --peer "$mesh_peer=$(claim .gateway)"
}

provision_mesh() { # prepare|teardown, extra flags...
  local mode=$1 line
  local -a args
  shift
  args=()
  while IFS= read -r line; do args+=("$line"); done < "$root/mesh.args"
  timeout "$provision_timeout" bash "$lab_source/tools/lab/mesh/provision-linux.sh" "$mode" "$@" "${args[@]}"
}

# What the dry run showed: the provisioner, its arguments and the recorded
# sysctls. mesh-up applies nothing unless all three are unchanged.
mesh_review() {
  printf '%s\n' "$(sha "$lab_source/tools/lab/mesh/provision-linux.sh")" "$(sha "$root/mesh.args")" \
    "$(sha "$root/sysctl.before")"
}

step_mesh_up() {
  load_claim
  [[ $# == 1 ]] || die 'mesh-up needs --dry-run first, then --acknowledge-host-forwarding'
  [[ $(sha "$lab_source/tools/lab/mesh/provision-linux.sh") == "$(claim .mesh_script_sha256)" ]] ||
    die 'the mesh provisioner changed since stage'
  active serve || die 'start-control first'
  [[ ! -e $root/sysctl.applied ]] || die 'mesh-up already changed the sysctls; run cleanup'
  [[ -f $root/mesh.args ]] || mesh_args >"$root/mesh.args"
  case $1 in
    --dry-run)
      local output
      output=$(provision_mesh prepare --dry-run) || die 'the mesh dry run failed'
      printf '%s\n' "$output"
      sysctl_plan
      mesh_review >"$root/mesh.reviewed"
      ;;
    --acknowledge-host-forwarding)
      if active mesh; then die "$(unit mesh) is already running"; fi
      [[ -f $root/mesh.reviewed ]] || die 'run mesh-up --dry-run and review its plan first'
      [[ $(mesh_review) == "$(cat "$root/mesh.reviewed")" ]] ||
        die 'the mesh plan changed since the dry run; run mesh-up --dry-run again'
      sysctl_matches before || die 'a listed sysctl changed since stage; destroy the guest'
      # The provisioner requires forwarding before it prepares anything.
      apply_sysctl
      : >"$root/mesh.prepared"
      provision_mesh prepare --acknowledge-host-forwarding >&2 || die 'the mesh prepare failed; run cleanup'
      install -d -m 0700 "$state/mesh-adapter" "$rundir/mesh-bpffs"
      mountpoint -q "$rundir/mesh-bpffs" || mount -t bpf -o mode=0700 bpf "$rundir/mesh-bpffs"
      start_unit mesh -p "NetworkNamespacePath=$netns_dir/$netns" \
        -p 'AmbientCapabilities=CAP_NET_ADMIN CAP_BPF' -p 'CapabilityBoundingSet=CAP_NET_ADMIN CAP_BPF' \
        -- "$(daemon_bin old)" --output json mesh-worker --socket "$rundir/mesh.sock" --bpffs "$rundir/mesh-bpffs" \
        --adapter-runtime "$state/mesh-adapter" --inside g-in --outside g-out --underlay mesh-lan
      retry "$short_wait" 1 test -S "$rundir/mesh.sock" || die 'the mesh worker opened no socket'
      identity mesh
      ;;
    *) die "unknown mesh-up option $1" ;;
  esac
}

step_tenant() {
  load_claim
  active serve || die 'start-control first'
  [[ ! -e $root/ids.json ]] || die 'tenant already ran'
  local org project service image node version base
  org=$(new_uuid) project=$(new_uuid) service=$(new_uuid) image=$(new_uuid)
  node=$(jq -er .nodeId "$state/identity.json")
  cli org create upgrade-lab --id "$org" --self-owner >/dev/null || die 'org create failed'
  cli project --organisation "$org" create web --id "$project" >/dev/null || die 'project create failed'
  base="http://127.0.0.1:$api_port/api/v1/organisations/$org/projects/$project"
  auth() { jq -r '"header = \"Authorization: Bearer " + .token + "\""' "$operator/session.json"; }
  curl --fail --silent --show-error --max-time 30 --config <(auth) "$base/ephemeral-policy" |
    jq '.imageSources = ["registry"]' >"$operator/registry-policy.json" || die 'reading the project policy failed'
  curl --fail --silent --show-error --max-time 30 --config <(auth) -X PUT -H 'Content-Type: application/json' \
    -H "Operation-Id: $(new_uuid)" --data-binary @"$operator/registry-policy.json" \
    "$base/ephemeral-policy" >/dev/null || die 'allowing registry images failed'
  printf '%s\n' '{"control":true,"host":["container"]}' >"$operator/roles.json"
  jq -n --arg org "$org" '{kind:"dedicated",organisationId:$org}' >"$operator/tenancy.json"
  jq -n '{cpuMillicores:0,memoryBytes:0,diskBytes:0,gpuMemoryBytes:0} as $zero |
    {permanent:($zero + {cpuMillicores:1000,memoryBytes:1073741824,diskBytes:536870912}),
     ephemeral:$zero,headroom:$zero,failoverReserve:null}' >"$operator/budgets.json"
  version=$(cli node show "$node" | jq -er .version) || die 'node show failed'
  cli node update "$node" --version "$version" --roles-file "$operator/roles.json" \
    --tenancy-file "$operator/tenancy.json" --budgets-file "$operator/budgets.json" >/dev/null ||
    die 'node update failed'
  jq -n --arg org "$org" --arg project "$project" --arg image "$image" --arg ref "$image_ref" \
    '[{project:{organisationId:$org,projectId:$project},imageId:$image,reference:$ref}]' >"$root/imports.json"
  jq -n --arg image "$image" '
    {schemaVersion:1,name:"upgrade-web",workload:{kind:"service",config:{
     architecture:"aarch64",replicas:1,containers:[{name:"web",image:{id:$image},
     command:["/bin/httpd"],args:["-f","-p","8080","-h","/etc"],
     resources:{cpuMillicores:250,memoryBytes:33554432,diskBytes:8388608,gpuMemoryBytes:0},
     ports:[{name:"http",port:8080}],healthCheck:{port:"http",intervalSeconds:5,
     timeoutSeconds:1,successThreshold:2,failureThreshold:1},
     restartPolicy:"never",volumes:[],secrets:[]}]}}}' >"$root/spec.json"
  jq -n --arg org "$org" --arg project "$project" --arg service "$service" --arg image "$image" \
    --arg node "$node" '{organisation:$org,project:$project,service:$service,image:$image,node:$node}' \
    >"$root/ids.json"
  cat "$root/ids.json"
}

tool_pin() {
  local path
  path=$(readlink -f -- "$1") || die "cannot resolve $1"
  jq -n --arg path "$path" --arg sha "$(sha "$path")" '{path:$path,sha256:$sha}'
}

containerd_ready() { timeout "$probe_timeout" "$runtime/bin/ctr" --address "$socket" --timeout 1s version >/dev/null 2>&1; }

# Enable only the root cgroup controllers that are not enabled yet, and name
# them first so cleanup disables exactly those.
enable_controllers() {
  local enabled controller
  local -a missing=()
  enabled=$(cat "$cgroup_root/cgroup.subtree_control") || die 'cannot read the root cgroup subtree controllers'
  for controller in cpu memory pids; do
    grep -qw "$controller" <<<"$enabled" || missing+=("$controller")
  done
  [[ ${#missing[@]} -gt 0 ]] || return 0
  printf '%s\n' "${missing[@]}" >"$root/cgroup.enabled"
  for controller in "${missing[@]}"; do
    printf '+%s\n' "$controller" >"$cgroup_root/cgroup.subtree_control" ||
      die "could not enable the $controller controller; run cleanup"
  done
}

step_host_prepare() {
  load_claim
  [[ -f $root/ids.json ]] || die 'run tenant first'
  if [[ ! -f $root/mesh.prepared ]] || ! active mesh; then die 'run mesh-up first'; fi
  [[ ! -e $host ]] || die "$host already exists"
  sysctl_matches target || die 'the forwarding sysctls changed since mesh-up'
  local org
  org=$(ids .organisation)
  install -d -m 0700 "$host" "$host/run" "$host/state" "$host/images" "$queue"
  enable_controllers
  mkdir -- "$cgroup"
  truncate -s 512M "$host/cache.ext4"
  mkfs.ext4 -q "$host/cache.ext4"
  mount -o loop,nodev,nosuid "$host/cache.ext4" "$host/images"
  chmod 0700 "$host/images"
  cat >"$host/containerd.toml" <<EOF
version = 3
root = "$host/images"
state = "$host/state"
disabled_plugins = ["io.containerd.cri.v1.images", "io.containerd.cri.v1.runtime", "io.containerd.nri.v1.nri"]
[grpc]
  address = "$socket"
EOF
  start_unit containerd --property=UMask=0022 --setenv=PATH="$runtime/bin:/usr/sbin:/usr/bin:/sbin:/bin" \
    -- "$runtime/bin/containerd" --config "$host/containerd.toml"
  retry "$short_wait" 1 containerd_ready || die 'the private containerd did not answer'
  chmod 0600 "$socket"
  jq -n --arg org "$org" --arg host "$host" --arg version "$(cat "$runtime/version")" --arg cgroup "$cgroup" \
    --arg base "$range_base" \
    --argjson ctr "$(tool_pin "$runtime/bin/ctr")" --argjson shim "$(tool_pin "$runtime/bin/containerd-shim-runc-v2")" \
    --argjson runc "$(tool_pin "$runtime/bin/runc")" --argjson ip "$(tool_pin "$(command -v ip)")" \
    --argjson nft "$(tool_pin "$(command -v nft)")" --argjson nsenter "$(tool_pin "$(command -v nsenter)")" \
    --argjson conntrack "$(tool_pin "$(command -v conntrack)")" '
    {organisation:$org,runtimeRoot:($host+"/runtime"),networkRoot:($host+"/network"),
     registryStaging:($host+"/registry-staging"),imageRoot:($host+"/images"),
     containerdSocket:($host+"/run/containerd.sock"),containerdVersion:$version,
     cgroupParent:$cgroup,cpuMillis:1000,memoryBytes:268435456,processLimit:64,
     imageCacheBytes:536870912,imageBytes:134217728,
     range:{base:$base,prefix:24,project_prefix:28},
     ctr:$ctr,shim:$shim,runc:$runc,ip:$ip,nft:$nft,nsenter:$nsenter,conntrack:$conntrack}' \
    >"$host/executor.json"
  identity containerd
}

start_executor() {
  start_unit executor --setenv=HOME=/root -- "$(daemon_bin "$1")" host-executor --state-dir "$state" \
    --queue "$queue" --config "$host/executor.json"
}

step_start_host() {
  load_claim
  if ! active serve || ! active mesh || ! active containerd; then die 'run start-control, mesh-up and host-prepare first'; fi
  [[ -f $host/executor.json && -f $root/imports.json ]] || die 'run tenant and host-prepare first'
  [[ $(running_release) == old ]] || die 'serve is not the old release'
  if active executor; then die "$(unit executor) is already running"; fi
  [[ $(eth0_address) == "$(claim .address)" ]] || die 'the eth0 address changed since stage'
  stop_unit serve || die 'serve did not stop'
  start_serve old host
  retry "$start_wait" 1 test -f "$state/node-enrolment.json" || die 'serve saved no node enrolment'
  retry "$gate_wait" 1 gate_open || die 'the mesh gate did not open'
  start_executor old
  retry "$short_wait" 1 active executor || die 'the host executor did not stay running'
  jq -n --argjson serve "$(identity serve)" --argjson executor "$(identity executor)" '{serve:$serve,executor:$executor}'
}

service_view() {
  cli permanent --organisation "$(ids .organisation)" --project "$(ids .project)" service show "$(ids .service)" |
    jq -c '{id,generation,state,
      observed:[.observed[]? | {permitId,replica,generation,sequence,state,exits,restarts,stopEvidence}],
      conditions:[.conditions[]? | {type,reason}],
      placement:[.replicaSteps[]? | {replica,state:.remotePlacement.state,nodeId:(.remotePlacement.nodeId // null)}]}'
}
service_watch() { # [--cursor CURSOR]
  cli permanent --organisation "$(ids .organisation)" --project "$(ids .project)" service watch "$@"
}
service_ready() { service_view 2>/dev/null | jq -e 'any(.observed[]; .state == "ready")' >/dev/null; }

step_create_service() {
  load_claim
  active executor || die 'run start-host first'
  [[ ! -e $root/service.created ]] || die 'the service was already created'
  : >"$root/service.created"
  cli permanent --organisation "$(ids .organisation)" --project "$(ids .project)" \
    service create "$(ids .service)" --spec "$root/spec.json" >/dev/null || die 'service create failed'
  retry "$ready_wait" 2 service_ready || die 'the service did not reach Ready'
  service_view
}

# ---- evidence ----------------------------------------------------------------

# TASK PID per running task. Fails, rather than reporting no task, when the
# private containerd cannot be read.
running_tasks() {
  local listing
  listing=$(ctr_ns tasks list 2>/dev/null) || return 1
  [[ ${listing%%$'\n'*} == TASK* ]] || return 1
  awk 'NR > 1 && $3 == "RUNNING" {print $1, $2}' <<<"$listing"
}

lines_json() { jq -R . | jq -sc 'map(select(length > 0))'; }

# One containerd listing as JSON lines, or null when it cannot be read.
ctr_lines() { # header|plain, ctr arguments...
  local shape=$1 listing
  shift
  listing=$(ctr_ns "$@" 2>/dev/null) || { printf 'null\n'; return; }
  if [[ $shape == header ]]; then
    [[ ${listing%%$'\n'*} == [A-Z]* ]] || { printf 'null\n'; return; }
    awk 'NR > 1 {print $1}' <<<"$listing" | lines_json
  else
    lines_json <<<"$listing"
  fi
}

ctr_tasks_json() {
  local listing
  listing=$(ctr_ns tasks list 2>/dev/null) || { printf 'null\n'; return; }
  [[ ${listing%%$'\n'*} == TASK* ]] || { printf 'null\n'; return; }
  awk 'NR > 1 {print $1 " " $2 " " $3}' <<<"$listing" |
    jq -Rsc 'split("\n") | map(select(length > 0) | split(" ") | {id:.[0],pid:(.[1] | tonumber? // null),status:.[2]})'
}

inventory() {
  local containers tasks snapshots cgroups
  containers=$(ctr_lines plain containers list -q)
  tasks=$(ctr_tasks_json)
  snapshots=$(ctr_lines header snapshots ls)
  cgroups=$(member_cgroups | sort | lines_json)
  jq -n --arg ns "$(namespace)" --argjson containers "$containers" --argjson tasks "$tasks" \
    --argjson snapshots "$snapshots" --argjson cgroups "$cgroups" '
    def prefixes: if . == null then null
      else map(capture("^(?<p>cnv|cvl)-").p // "other") | group_by(.) | map({(.[0]):length}) | add // {} end;
    {namespace:$ns,containers:$containers,tasks:$tasks,snapshots:$snapshots,member_cgroups:$cgroups,
     read_errors:([["containers",$containers],["tasks",$tasks],["snapshots",$snapshots]] |
       map(select(.[1] == null) | .[0])),
     prefixes:{containers:($containers | prefixes),
       tasks:(if $tasks == null then null else ($tasks | map(.id) | prefixes) end),
       snapshots:($snapshots | prefixes),member_cgroups:($cgroups | map(split("/") | last) | prefixes)}}'
}

# Answers for NAME from the task's network namespace through its resolver.
# With -type=a, where this BusyBox supports it, only the A record is asked.
dns_query() {
  local pid=$1 server=$2 name=$3 type_a=$4 output status=0 rcode addresses query=default
  local -a lookup=(busybox nslookup)
  if [[ $type_a == true ]]; then lookup+=(-type=a); query=a; fi
  output=$(timeout 8 nsenter --target "$pid" --net -- "${lookup[@]}" "$name" "$server" 2>&1) || status=$?
  addresses=$(awk '/^Name:/ {named = 1; next} named && /^Address:[ \t]+[0-9.]+$/ {print $2}' <<<"$output" | lines_json)
  # Without -type=a BusyBox asks for A and AAAA; an A answer counts whatever AAAA returned.
  if [[ $(jq length <<<"$addresses") -gt 0 ]]; then rcode=noerror
  elif grep -q NXDOMAIN <<<"$output"; then rcode=nxdomain
  elif grep -q SERVFAIL <<<"$output"; then rcode=servfail
  elif grep -Eq 'timed out|no servers could be reached' <<<"$output" || [[ $status == 124 ]]; then rcode='timeout'
  elif [[ $status == 0 ]]; then rcode=noanswer
  else rcode=error
  fi
  jq -n --arg name "$name" --arg query "$query" --arg rcode "$rcode" --argjson addresses "$addresses" \
    '{name:$name,query:$query,rcode:$rcode,addresses:$addresses}'
}

task_view() {
  local id=$1 pid=$2 start cgroup_path address resolv nameserver search service http=failed type_a
  start=$(start_ticks "$pid")
  cgroup_path=$(awk -F: '$1 == "0" {print $3; exit}' "$proc/$pid/cgroup" 2>/dev/null || true)
  address=$(timeout 8 nsenter --target "$pid" --net -- ip -4 -o addr show scope global 2>/dev/null |
    awk 'NR == 1 {sub(/\/.*/, "", $4); print $4}' || true)
  resolv=$(cat "$proc/$pid/root/etc/resolv.conf" 2>/dev/null || true)
  nameserver=$(awk '$1 == "nameserver" {print $2; exit}' <<<"$resolv")
  search=$(awk '$1 == "search" {$1 = ""; sub(/^ /, ""); print; exit}' <<<"$resolv")
  service=$(ids .service)
  type_a=$(jq -r '.busybox.nslookup_type_a == true' "$root/claim.json")
  local cnv='null' cvl='null'
  if [[ -n $nameserver ]]; then
    cnv=$(dns_query "$pid" "$nameserver" "svc-$service.cnv" "$type_a")
    cvl=$(dns_query "$pid" "$nameserver" "svc-$service.cvl" "$type_a")
  fi
  if [[ -n $address ]] &&
    timeout 8 nsenter --target "$pid" --net -- busybox wget -q -T 3 -O /dev/null "http://$address:8080/passwd" >/dev/null 2>&1; then
    http=ok
  fi
  jq -n --arg id "$id" --argjson pid "$pid" --argjson start "$start" --arg cgroup "$cgroup_path" \
    --arg address "$address" --arg nameserver "$nameserver" --arg search "$search" \
    --argjson cnv "$cnv" --argjson cvl "$cvl" --arg http "$http" '
    def blank: if . == "" then null else . end;
    {id:$id,prefix:($id | capture("^(?<p>cnv|cvl)-").p // "other"),pid:$pid,start_ticks:$start,
     cgroup:($cgroup | blank),address:($address | blank),
     resolver:{nameserver:($nameserver | blank),search:($search | blank)},
     dns:{cnv:$cnv,cvl:$cvl},http:$http}'
}

# Member cgroups below the replica cgroups of the helper's executor cgroup,
# as REPLICA/OBJECT.
member_cgroups() {
  local path
  for path in "$cgroup"/*/cnv-* "$cgroup"/*/cvl-*; do
    if [[ -d $path && ! -L $path ]]; then printf '%s\n' "${path#"$cgroup"/}"; fi
  done
}

# The first eight bytes of the executor's container journal: CNVREPL4 as
# 0.10.0-rc.1 wrote it, CNVREPL5 once the new executor stored it.
journal_envelope() {
  local path found='' count=0
  for path in "$host/runtime/.replicas" "$host/runtime"/*/.replicas "$host/runtime"/*/*/.replicas; do
    if [[ -f $path && ! -L $path ]]; then found=$path count=$((count + 1)); fi
  done
  if [[ $count == 1 ]]; then
    head -c 8 -- "$found" | LC_ALL=C tr -dc 'A-Z0-9' | grep -Ex 'CNVREPL[0-9]' || printf 'unknown\n'
  else
    printf 'null\n'
  fi
}

queue_permits() {
  local path name
  for path in "$queue"/*-intent.json; do
    name=${path##*/}
    if [[ -f $path && $name =~ ^([0-9]+)-intent\.json$ ]]; then printf '%s\n' "${BASH_REMATCH[1]}"; fi
  done | sort -n | jq -R 'tonumber' | jq -sc .
}

step_snapshot() {
  load_claim
  local phase=${1:-} known=false p tasks task='null' count service gate envelope
  for p in $phases; do [[ $phase == "$p" ]] && known=true; done
  [[ $known == true ]] || die "PHASE must be one of: $phases"
  [[ -f $root/ids.json ]] || die 'run tenant first'
  # An unreadable task list is unknown, not zero tasks.
  if tasks=$(running_tasks); then count=$(grep -c . <<<"$tasks" || true); else count=null; fi
  if [[ $count == 1 ]]; then
    # shellcheck disable=SC2086 # TASK and PID.
    task=$(task_view $tasks)
  fi
  service=$(service_view 2>/dev/null || printf 'null')
  gate=$(local_status 2>/dev/null | jq -c '{daemonRunning,gate:(.mesh.gate // null)}' || printf 'null')
  envelope=$(journal_envelope)
  jq -n --arg schema "$schema" --arg phase "$phase" --arg guest "$guest" --arg boot "$(boot_id)" --arg at "$(now)" \
    --argjson builds "$(claim .builds)" --argjson ids "$(cat "$root/ids.json")" \
    --argjson serve "$(identity serve)" --argjson executor "$(identity executor)" \
    --argjson mesh "$(identity mesh)" --argjson containerd "$(identity containerd)" \
    --argjson status "$gate" --argjson service "$service" --argjson permits "$(queue_permits)" \
    --arg envelope "$envelope" --argjson inventory "$(inventory)" --argjson running "${count:-null}" \
    --argjson task "$task" '
    {schema:$schema,kind:"snapshot",phase:$phase,guest:$guest,boot_id:$boot,taken_at:$at,builds:$builds,
     ids:$ids,serve:$serve,executor:$executor,mesh:$mesh,containerd:$containerd,local_status:$status,
     service:$service,queue_permits:$permits,
     journal_envelope:(if $envelope == "null" then null else $envelope end),
     inventory:$inventory,running_tasks:$running,task:$task}'
}

# One sample of the processes an upgrade step must or must not disturb: the
# task, the host executor, containerd and the mesh worker, each by PID and
# start ticks. task_read is error when containerd could not be read.
sample() {
  local tasks task_id='' task_pid=0 task_start=null task_read=ok service
  if tasks=$(running_tasks); then
    if [[ $(grep -c . <<<"$tasks" || true) == 1 ]]; then
      read -r task_id task_pid <<<"$tasks"
      task_start=$(start_ticks "$task_pid")
    fi
  else
    task_read=error
  fi
  service=$(service_view 2>/dev/null || printf 'null')
  jq -cn --arg at "$(now)" --arg task "$task_id" --argjson pid "$task_pid" --argjson start "$task_start" \
    --arg task_read "$task_read" --argjson executor "$(process_sample executor)" \
    --argjson containerd "$(process_sample containerd)" --argjson mesh "$(process_sample mesh)" \
    --argjson service "$service" --arg serve "$(systemctl is-active "$(unit serve)" 2>/dev/null || true)" '
    {at:$at,serve:$serve,task_read:$task_read,
     task:(if $task == "" then null else {id:$task,pid:$pid,start_ticks:$start} end),
     executor:$executor,containerd:$containerd,mesh:$mesh,
     observed:(if $service == null then null else $service.observed end)}'
}

units_now() {
  jq -n --argjson serve "$(identity serve)" --argjson executor "$(identity executor)" \
    --argjson containerd "$(identity containerd)" --argjson mesh "$(identity mesh)" \
    '{serve:$serve,executor:$executor,containerd:$containerd,mesh:$mesh}'
}

transition() { # kind, before, after, samples file, [watch proof]
  jq -n --arg schema "$schema" --arg kind "$1" --arg guest "$guest" --arg boot "$(boot_id)" \
    --argjson before "$2" --argjson after "$3" --slurpfile samples "$4" --argjson watch "${5:-null}" '
    {schema:$schema,kind:$kind,guest:$guest,boot_id:$boot,before:$before,after:$after,samples:$samples} +
    (if $watch == null then {} else {watch:$watch} end)'
}

step_upgrade_daemon() {
  load_claim
  local before after samples i tasks
  if ! active executor || ! active serve || ! active containerd || ! active mesh; then die 'run start-host first'; fi
  [[ $(running_release) == old ]] || die 'serve already runs another release'
  [[ $(identity executor | jq -r .release) == old ]] || die 'the host executor is not the old release'
  tasks=$(running_tasks) || die 'cannot read the containerd task list'
  [[ $(grep -c . <<<"$tasks" || true) == 1 ]] || die 'expected exactly one running task'
  samples=$(mktemp "$root/daemon-samples.XXXXXX")
  before=$(jq -n --argjson units "$(units_now)" --argjson sample "$(sample)" '$units + {sample:$sample}')
  # Only serve changes: the same unit, arguments and environment, new binary.
  stop_unit serve || die 'serve did not stop'
  sample >>"$samples"
  start_serve new host
  for ((i = 0; i < gate_wait; i++)); do
    sample >>"$samples"
    if gate_open; then break; fi
    sleep 1
  done
  gate_open || die 'the mesh gate did not reopen under the new daemon'
  retry "$ready_wait" 2 service_ready || die 'the service did not report Ready under the new daemon'
  sample >>"$samples"
  after=$(units_now)
  transition daemon-transition "$before" "$after" "$samples"
  rm -f -- "$samples"
}

new_permit_ready() { # old permit
  local view tasks
  view=$(service_view 2>/dev/null) || return 1
  jq -e --argjson old "$1" 'any(.observed[]; .permitId != $old and .state == "ready")' <<<"$view" >/dev/null || return 1
  tasks=$(running_tasks) || return 1
  grep -q '^cvl-' <<<"$tasks"
}

# The old permit in the service changes committed after CURSOR, read one message
# at a time until the watch is caught up. These are historical changes, not
# polls. Only the typed fields below leave the guest: no message, spec or cursor.
watched_stop() { # cursor, old permit
  local cursor=$1 permit=$2 service message found observations='' end=limit i
  service=$(ids .service)
  for ((i = 0; i < watch_reads; i++)); do
    if ! message=$(service_watch --cursor "$cursor" 2>/dev/null) ||
      ! cursor=$(jq -er '.cursor | strings' <<<"$message"); then end=read_failed; break; fi
    if jq -e '.type == "checkpoint"' <<<"$message" >/dev/null; then end=checkpoint; break; fi
    found=$(jq -c --arg service "$service" --argjson permit "$permit" '
      select(.type == "upsert" and .subject.kind == "service" and .subject.id == $service and .resource.id == $service) |
      .subject as $subject | .resource as $resource | $resource.observed[]? | select(.permitId == $permit) |
      {organisation:$subject.organisationId,project:$subject.projectId,service:$subject.id,
       generation:$resource.generation,observedGeneration:.generation,permitId,replica,state,exits,stopEvidence}' \
      <<<"$message") || { end=read_failed; break; }
    observations+=$found$'\n'
  done
  [[ $end == checkpoint ]] || note "the watch was not read to its checkpoint: $end"
  jq -sc --arg end "$end" '{source:"watch",end:$end,observations:.}' <<<"$observations"
}

step_restart_executor() {
  load_claim
  local before after samples old_permit checkpoint cursor watch i ready=false
  if ! active executor || ! active serve; then die 'run start-host first'; fi
  [[ $(running_release) == new ]] || die 'upgrade the daemon first'
  [[ $(identity executor | jq -r .release) == old ]] || die 'the host executor is not the old release'
  old_permit=$(service_view | jq -er '[.observed[] | select(.state == "ready") | .permitId] |
    if length == 1 then .[0] else error("expected one ready permit") end') || die 'expected one ready permit'
  samples=$(mktemp "$root/executor-samples.XXXXXX")
  before=$(jq -n --argjson units "$(units_now)" --argjson permit "$old_permit" --argjson sample "$(sample)" \
    '$units + {permit:$permit,sample:$sample}')
  # The new daemon serves; the old executor has not stopped yet.
  if ! checkpoint=$(service_watch 2>/dev/null) ||
    ! cursor=$(jq -er 'select(.type == "checkpoint") | .cursor | strings' <<<"$checkpoint"); then
    die 'could not take a watch checkpoint; the executor was not stopped'
  fi
  stop_unit executor || die 'the host executor did not stop'
  sample >>"$samples"
  start_executor new
  for ((i = 0; i < ready_wait; i++)); do
    sample >>"$samples"
    if new_permit_ready "$old_permit"; then ready=true; break; fi
    sleep 2
  done
  [[ $ready == true ]] || die 'no new permit reached Ready with a cvl- task'
  sample >>"$samples"
  watch=$(watched_stop "$cursor" "$old_permit")
  after=$(units_now)
  transition executor-transition "$before" "$after" "$samples" "$watch"
  rm -f -- "$samples"
}

# ---- cleanup -----------------------------------------------------------------

failures=()
step_cleanup() {
  load_claim any-boot
  local name mounts target leftovers key value controller same_boot=false
  # A reboot already reset the controllers and sysctls; only the boot that
  # changed them restores them.
  if [[ $(jq -r .boot_id "$root/claim.json") == "$(boot_id)" ]]; then same_boot=true; fi
  for name in executor serve mesh containerd; do
    force_stop_unit "$name" || failures+=("$(unit "$name") did not stop")
  done
  if [[ -d $cgroup ]]; then
    # The helper's own cgroup: kill every workload left in it, then remove
    # the empty tree from the bottom up.
    printf '1\n' >"$cgroup/cgroup.kill" 2>/dev/null || true
    retry "$short_wait" 1 grep -qx 'populated 0' "$cgroup/cgroup.events" || failures+=("$cgroup is still populated")
    find "$cgroup" -mindepth 1 -depth -type d -exec rmdir -- {} \; 2>/dev/null || true
    rmdir -- "$cgroup" 2>/dev/null || failures+=("could not remove $cgroup")
  fi
  if [[ $same_boot == true && -f $root/cgroup.enabled ]]; then
    while IFS= read -r controller <&3; do
      [[ -n $controller ]] || continue
      printf -- '-%s\n' "$controller" >"$cgroup_root/cgroup.subtree_control" 2>/dev/null ||
        failures+=("could not disable the $controller controller this helper enabled")
    done 3<"$root/cgroup.enabled"
  fi
  if [[ -f $root/mesh.prepared && -f $root/mesh.args ]]; then
    provision_mesh teardown >&2 || failures+=('the mesh teardown failed')
  fi
  # Unmount everything beneath the helper's root, deepest first.
  mounts=$(findmnt -rn -o TARGET 2>/dev/null | awk -v root="$root" 'index($0, root "/") == 1' | sort -r || true)
  while IFS= read -r target; do
    [[ -n $target ]] || continue
    timeout "$umount_timeout" umount -- "$target" || timeout "$umount_timeout" umount -l -- "$target" ||
      failures+=("could not unmount $target")
  done <<<"$mounts"
  # Restore exactly the sysctls this helper changed, to their stage values.
  if [[ $same_boot == true && -f $root/sysctl.applied ]]; then
    while IFS= read -r key <&3; do
      [[ -n $key ]] || continue
      value=$(awk -F= -v key="$key" '$1 == key {print $2}' "$root/sysctl.before")
      if [[ $value =~ ^[0-9]+$ ]] && sysctl -qw "$key=$value" &&
        [[ $(sysctl -n "$key" 2>/dev/null) == "$value" ]]; then
        continue
      fi
      failures+=("could not restore $key to ${value:-its stage value}")
    done 3<"$root/sysctl.applied"
  fi
  mounts=$(findmnt -rn -o TARGET 2>/dev/null | awk -v root="$root" 'index($0, root) == 1' || true)
  if [[ -n $mounts ]]; then
    failures+=("mounts remain under $root")
  elif [[ ${#failures[@]} -gt 0 ]]; then
    failures+=("kept $root for another cleanup")
  else
    rm -rf --one-file-system -- "$root" || failures+=("could not remove $root")
  fi
  leftovers=$( {
    ip -o link show 2>/dev/null | awk -F': ' '{print $2}' |
      grep -E "^(cnv|cvl)|$project_link_re" | sed 's/^/link /' || true
    ip netns list 2>/dev/null | awk '{print "netns " $1}' | grep -E ' (cnv|cvl)' || true
    nft list tables 2>/dev/null | grep -Ei "$table_re" | sed 's/^/nft /' || true
  } | lines_json)
  local failed='[]' reason
  if [[ ${#failures[@]} -gt 0 ]]; then
    for reason in "${failures[@]}"; do failed=$(jq -c --arg r "$reason" '. + [$r]' <<<"$failed"); done
  fi
  jq -n --arg schema "$schema" --arg guest "$guest" --argjson failures "$failed" --argjson leftovers "$leftovers" '
    {schema:$schema,check:"cleanup",guest:$guest,ok:($failures | length == 0),failures:$failures,
     not_owned_leftovers:$leftovers}'
  [[ ${#failures[@]} == 0 ]]
}

# ---- dispatch ----------------------------------------------------------------

main() {
  if [[ $# == 1 && $1 == --help ]]; then usage; exit 0; fi
  [[ $# -ge 2 ]] || { usage >&2; exit 2; }
  local step=$1
  guest=$2
  shift 2
  guard
  case $step in
    preflight) [[ $# == 0 ]] || die 'preflight takes no arguments'; step_preflight ;;
    stage) step_stage "$@" ;;
    start-control) step_start_control ;;
    mesh-up) step_mesh_up "$@" ;;
    tenant) step_tenant ;;
    host-prepare) step_host_prepare ;;
    start-host) step_start_host ;;
    create-service) step_create_service ;;
    snapshot) step_snapshot "$@" ;;
    upgrade-daemon) step_upgrade_daemon ;;
    restart-executor) step_restart_executor ;;
    cleanup) step_cleanup ;;
    *) usage >&2; exit 2 ;;
  esac
}

guest=
if [[ -z ${BASH_SOURCE[0]:-} || ${BASH_SOURCE[0]} == "$0" ]]; then main "$@"; fi
