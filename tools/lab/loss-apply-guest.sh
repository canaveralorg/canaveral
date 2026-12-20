#!/bin/bash
# Streamed to an owned phase1 control guest by tools/lab/loss-apply.mjs. See
# docs/lab.md#apply-a-lab-loss-timing-profile. It places the measured-lab
# loss timing envelope where a managed control daemon installed with
# lab_loss_timing_profile reads it at startup, and restarts that daemon.
#
# inspect reads only. place writes only /run/canaveral-lab/loss-timing.json,
# through a temporary file in the same root-owned directory, and creates
# that directory when it is absent. restart restarts only
# canaveral-core.service, and only the invocation the Mac inspected. Every
# operation first checks the owner stamp, boot, identity, the active managed
# installation and its opt-in, and refuses a foreign directory or file.
# It never prints the profile or its evidence: only versions and digests.
# shellcheck disable=SC2016 # jq expands its own variables.
set -euo pipefail
export LC_ALL=C
umask 077

owner=/opt/canaveral-lab-managed/owner
marker=/etc/canaveral-lab-guest
state=/var/lib/canaveral-core
config=/etc/canaveral-core/config.json
manifest=/var/lib/.canaveral-core-install.json
daemon=/usr/lib/canaveral-core/canaverald
unit=canaveral-core.service
account=canaveral-core
proc=/proc
directory=/run/canaveral-lab
file=$directory/loss-timing.json
variable=CANAVERAL_CORE_LOSS_TIMING_PROFILE
load_wait=30
root_owner=0:0

die() { printf 'lab apply-timing: %s\n' "$1" >&2; exit 1; }
pause() { sleep 1; }
field() { sed -n "s/^$1=//p" <<< "$2"; }
exists() { [[ -e $1 || -L $1 ]]; }
sha() { sha256sum -- "$1" | cut -d' ' -f1; }
ownership() { stat -c '%u %g %a %h' -- "$1"; }

# The slot, boot and replica identity the Mac's receipt names.
verify_slot() {
  local boot
  [[ -f $marker && -f $owner && ! -L $owner ]] || die 'expected a managed, provisioned phase1 lab guest'
  jq -e --arg pin "$pin" --arg name "$name" --arg address "$address" \
    '.build_sha256 == $pin and .guest == $name and .address == $address' "$owner" >/dev/null ||
    die 'the guest is not the deployed slot, address or build'
  boot=$(cat "$proc/sys/kernel/random/boot_id")
  [[ $boot == "$expected_boot" ]] || die 'the guest booted again since the deployment receipt'
  runuser -u "$account" -- jq -e --arg installation "$installation" --arg node "$node" \
    '.installationId == $installation and .nodeId == $node' "$state/identity.json" >/dev/null ||
    die 'the replica identity differs from the deployment receipt'
}

# The installer's own record: an active managed control replica opted into
# lab_loss_timing_profile, with its configuration unchanged since install and
# no other route to a timing profile.
verify_installation() {
  [[ -f $manifest && ! -L $manifest && $(stat -c %u -- "$manifest") == "${root_owner%%:*}" ]] ||
    die 'expected the managed installation record'
  jq -e '.active == true and .operation == null and
    .deployment.network.lab_loss_timing_profile == true and .deployment.network.replication_bind != null and
    (.deployment.network | has("loss_timing_profile") | not)' "$manifest" >/dev/null ||
    die 'the active managed installation is not a control replica opted into lab_loss_timing_profile'
  [[ -f $config && ! -L $config ]] || die 'expected the managed daemon configuration'
  jq -e --arg digest "$(sha "$config")" '.config_sha256 == $digest' "$manifest" >/dev/null ||
    die 'the daemon configuration differs from the managed installation record'
  jq -e '.control == true and .lab_loss_timing_profile == true and (has("loss_timing_profile") | not)' \
    "$config" >/dev/null || die 'the daemon configuration is not opted into lab_loss_timing_profile'
}

# The managed unit, its executable and no profile from the environment.
# Prints the current invocation ID.
verify_unit() {
  local show pid exe environment
  show=$(systemctl show -p ActiveState -p FragmentPath -p DropInPaths -p MainPID -p InvocationID "$unit") ||
    die 'cannot read the daemon unit'
  [[ $(field ActiveState "$show") == active ]] || die 'the daemon unit is not active'
  [[ $(field FragmentPath "$show") == "/etc/systemd/system/$unit" && -z $(field DropInPaths "$show") ]] ||
    die 'the daemon unit is not the managed unit'
  pid=$(field MainPID "$show")
  [[ $pid =~ ^[1-9][0-9]*$ ]] || die 'the daemon has no main process'
  exe=$(readlink "$proc/$pid/exe") || exe=''
  [[ $exe == "$daemon" ]] || die 'the daemon process is not the managed executable'
  ! grep -qz "^$variable=" "$proc/$pid/environ" || die 'the daemon process sets a timing profile path'
  environment=$(systemctl show-environment) || die 'cannot read the service manager environment'
  ! grep -q "^$variable=" <<< "$environment" || die 'the service manager sets a timing profile path'
  [[ $(field InvocationID "$show") =~ ^[0-9a-f]{32}$ ]] || die 'the daemon unit has no invocation ID'
  field InvocationID "$show"
}

# The directory, when it exists, is root's own 0755 directory and not a link.
directory_state() {
  if ! exists "$directory"; then echo absent; return; fi
  [[ -d $directory && ! -L $directory && $(stat -c '%u %g %a' -- "$directory") == "${root_owner/:/ } 755" ]] ||
    die 'refusing a foreign /run/canaveral-lab'
  echo trusted
}

# absent, current (exactly this envelope), stale (an envelope for another
# installation) or older (this installation, a lower version). Anything else
# is foreign or would replace a newer or conflicting profile, and is refused.
file_state() {
  local found
  if ! exists "$file"; then echo absent; return; fi
  [[ -f $file && ! -L $file && $(ownership "$file") == "${root_owner/:/ } 644 1" ]] ||
    die 'refusing a foreign loss-timing.json'
  if [[ $(sha "$file") == "$envelope_sha" ]]; then echo current; return; fi
  found=$(jq -er --arg installation "$installation" --argjson version "$version" '
    select(type == "object" and (keys == ["installationId", "profile"]) and (.installationId | type) == "string" and
      (.profile | type) == "object" and .profile.provenance == "measured-lab" and (.profile.version | type) == "number") |
    if .installationId != $installation then "stale"
    elif .profile.version < $version then "older"
    elif .profile.version == $version then "conflict"
    else "newer" end' "$file" 2>/dev/null) || die 'refusing a foreign loss-timing.json'
  case $found in
    stale|older) echo "$found" ;;
    conflict) die 'loss-timing.json holds a different profile with the same version' ;;
    *) die 'loss-timing.json holds a newer profile version' ;;
  esac
}

# What the daemon logged at the start of one invocation. A daemon that ignores
# the file as stale logs that before it logs the profile as absent, so stale
# wins over the absent line.
loaded() {
  journalctl -b -u "$unit" "_SYSTEMD_INVOCATION_ID=$1" -o cat --no-pager |
    jq -Rsc '[split("\n")[] | fromjson? | objects | .fields | objects |
      select(.condition == "lab_loss_timing_profile_loaded" or .condition == "lab_loss_timing_profile_absent" or
        .condition == "lab_loss_timing_profile_stale")] |
      if any(.condition == "lab_loss_timing_profile_stale") then {state:"stale"} else
      last | if . == null then {state:"unknown"}
      elif .condition == "lab_loss_timing_profile_absent" then {state:"absent"}
      else {state:"loaded", version:(.version | tostring), digest:(.digest // null)} end end'
}

ours() {
  jq -e --arg version "$version" --arg digest "sha256:$profile_sha" \
    '.state == "loaded" and .version == $version and .digest == $digest' <<< "$1" >/dev/null
}

verify_all() {
  verify_slot
  verify_installation
  invocation=$(verify_unit) || exit 1
}

inspect() {
  local directory_now file_now
  verify_all
  directory_now=$(directory_state) || exit 1
  file_now=absent
  if [[ $directory_now == trusted ]]; then file_now=$(file_state) || exit 1; fi
  jq -cn --arg guest "$name" --arg invocation "$invocation" --arg directory "$directory_now" \
    --arg file "$file_now" --argjson loaded "$(loaded "$invocation")" '
    {guest:$guest, invocation:$invocation, directory:$directory, file:$file, loaded:$loaded}'
}

# Exactly the envelope the Mac computed: its length, digest, installation,
# version and a measured-lab profile with mesh drain bounds.
receive() {
  local length=$1 incoming=$2
  head -c "$length" > "$incoming"
  [[ $(stat -c %s -- "$incoming") == "$length" && $(sha "$incoming") == "$envelope_sha" ]] ||
    die 'the received envelope differs from the one the Mac sent'
  jq -e --arg installation "$installation" --argjson version "$version" '
    type == "object" and (keys == ["installationId", "profile"]) and .installationId == $installation and
    .profile.provenance == "measured-lab" and .profile.version == $version and
    (.profile.meshDrain | type) == "object"' "$incoming" >/dev/null ||
    die 'the envelope is not a measured-lab profile with mesh drain for this installation and version'
}

place() {
  local length=$1 directory_now file_now staged=''
  if [[ ! $length =~ ^[1-9][0-9]{0,6}$ ]] || ((length > 1048576)); then die 'invalid envelope length'; fi
  verify_all
  directory_now=$(directory_state) || exit 1
  if [[ $directory_now == absent ]]; then
    mkdir -m 0755 -- "$directory" || die 'cannot create /run/canaveral-lab'
    chown "$root_owner" "$directory"
    chmod 0755 "$directory"
    directory_now=$(directory_state) || exit 1
  fi
  file_now=$(file_state) || exit 1
  if [[ $file_now == current ]]; then
    head -c "$length" > /dev/null
    jq -cn '{placed:false, previous:"current"}'
    return
  fi
  # Root alone writes this directory, so the temporary name cannot be raced.
  staged=$(mktemp "$directory/.loss-timing.XXXXXXXX") || exit 1
  trap 'rm -f -- "$staged"' EXIT
  receive "$length" "$staged"
  chown "$root_owner" "$staged"
  chmod 0644 "$staged"
  sync -- "$staged"
  mv -fT -- "$staged" "$file"
  trap - EXIT
  sync -- "$directory"
  [[ $(file_state) == current ]] || die 'the placed envelope does not read back'
  jq -cn --arg previous "$file_now" '{placed:true, previous:$previous}'
}

restart() {
  local expected=$1 next='' report unit_state waited=0
  [[ $expected =~ ^[0-9a-f]{32}$ ]] || die 'restart takes the inspected invocation ID'
  verify_all
  [[ $invocation == "$expected" ]] || die 'the daemon restarted since the Mac inspected it'
  [[ $(directory_state) == trusted && $(file_state) == current ]] || die 'the envelope is not in place'
  systemctl restart "$unit"
  while :; do
    unit_state=$(systemctl show -p ActiveState --value "$unit")
    next=$(systemctl show -p InvocationID --value "$unit")
    if [[ $unit_state == active && $next =~ ^[0-9a-f]{32}$ && $next != "$expected" ]]; then
      report=$(loaded "$next") || exit 1
      if ours "$report"; then break; fi
      jq -e '.state != "stale"' <<< "$report" >/dev/null ||
        die 'the restarted daemon ignored the profile as stale: it names another installation'
      jq -e '.state == "unknown"' <<< "$report" >/dev/null ||
        die 'the restarted daemon did not load this profile'
    elif [[ $unit_state != activating && $unit_state != active ]]; then
      die 'the restarted daemon did not stay active'
    fi
    ((waited < load_wait)) || die 'the restarted daemon did not report loading this profile'
    waited=$((waited + 1))
    pause
  done
  [[ $(verify_unit) == "$next" ]] || die 'the daemon restarted again while loading the profile'
  jq -cn --arg invocation "$next" --argjson loaded "$report" '{restarted:true, invocation:$invocation, loaded:$loaded}'
}

loss_apply_main() {
  [[ $# -ge 10 ]] || die 'expected a build digest, control slot, address, operation and profile identity'
  pin=$1 name=$2 address=$3 operation=$4 installation=$5 node=$6 expected_boot=$7 version=$8
  envelope_sha=$9 profile_sha=${10}
  shift 10
  [[ $pin =~ ^[0-9a-f]{64}$ && $name =~ ^cvl-lab-c[1-4]$ && $address =~ ^192\.168\.104\.[0-9]{1,3}$ ]] ||
    die 'expected a build digest, control slot and management address'
  local id='^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$'
  [[ $installation =~ $id && $node =~ $id && $expected_boot =~ $id && $version =~ ^[1-9][0-9]{0,14}$ &&
    $envelope_sha =~ ^[0-9a-f]{64}$ && $profile_sha =~ ^[0-9a-f]{64}$ ]] || die 'invalid profile identity'
  case $operation in
    inspect) [[ $# == 0 ]] || die 'inspect takes no further arguments'; inspect ;;
    place) [[ $# == 1 ]] || die 'place takes the envelope length'; place "$1" ;;
    restart) [[ $# == 1 ]] || die 'restart takes the inspected invocation ID'; restart "$1" ;;
    *) die 'unknown apply-timing operation' ;;
  esac
}

# Streamed with bash -c: elevate once to write under /run and restart the
# unit. Sourcing the file permits offline tests of its functions.
if [[ -z ${BASH_SOURCE[0]:-} ]]; then
  if [[ ${1:-} == --privileged && $EUID == 0 ]]; then
    shift
    [[ $(uname -s) == Linux && -d /run/systemd/system ]] || die 'expected a systemd Linux guest'
    export PATH=/usr/sbin:/usr/bin:/sbin:/bin
    loss_apply_main "$@"
  else
    exec sudo -n -- /bin/bash -c "$BASH_EXECUTION_STRING" loss-apply-guest --privileged "$@"
  fi
fi
