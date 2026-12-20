# Sourced by lab after argument and Lima home validation.
# shellcheck shell=bash disable=SC2154

fault_stamp() { node -p 'new Date().toISOString()'; }

fault_guest() {
  local guest=$1 result=0 stamp
  shift
  stamp=$(fault_stamp) || return 1
  printf '%s %s %s begin\n' "$stamp" "$guest" "$1" >> "$evidence/run.log" || return 1
  # Use Lima's normal SSH transport even when the host sets a custom SSH alias.
  # shellcheck disable=SC2016 # SSH_CONNECTION comes from the guest's SSH session.
  SSH=ssh limactl shell --start=false --reconnect=false --workdir / "$guest" /bin/bash -c \
    'exec sudo -n /usr/bin/env "SSH_CONNECTION=${SSH_CONNECTION-}" /bin/bash -s -- "$@"' bash "$@" \
    < "$script_dir/fault-guest.sh" || result=$?
  stamp=$(fault_stamp) || return 1
  printf '%s %s %s end status=%s\n' "$stamp" "$guest" "$1" "$result" >> "$evidence/run.log" || return 1
  return "$result"
}

fault_shape() {
  local guest=$1 dir="$LIMA_HOME/$1" recorded_profile expected_role
  if [[ $profile == phase1 ]]; then
    expected_role=$(phase1_role "$guest") || return 1
    phase1_stamp "$dir" "$expected_role" || return 1
    shape_json phase1 true
  else
    recorded_profile=$(field profile "$dir/$owner_name")
    [[ $recorded_profile == default || $recorded_profile == cluster ]] || return 1
    shape_json "$recorded_profile" "$(field nested "$dir/$owner_name")"
  fi
}

fault_description() {
  local guest=$1 dir="$LIMA_HOME/$1" description expected violations
  owned "$dir" || die "instance is not owned by this harness: $guest"
  [[ $(state_of "$dir") == ready && -f $dir/$provisioned_name && ! -L $dir/$provisioned_name ]] ||
    die "fault requires a provisioned, ready guest: $guest"
  description=$(limactl list --json "$guest") || die "cannot describe guest: $guest"
  jq -se --arg guest "$guest" --arg dir "$dir" 'length == 1 and (.[0] |
    .name == $guest and .dir == $dir and .status == "Running" and .sshAddress == "127.0.0.1")' \
    <<< "$description" >/dev/null || die "fault requires a running guest with loopback SSH: $guest"
  expected=$(fault_shape "$guest") || die "invalid fault guest profile or slot: $guest"
  violations=$(effective_violations "$expected" <<< "$description") ||
    die "cannot check effective guest configuration: $guest"
  [[ -z $violations ]] || die "fault refuses $guest with altered effective configuration: ${violations//$'\n'/, }"
  printf '%s\n' "$description"
}

fault_interface() {
  jq -er '.config.networks[0].interface | select(type == "string" and test("^[A-Za-z0-9_][A-Za-z0-9_.-]{0,14}$"))' <<< "$1"
}

fault_stopped() {
  local attempt description
  for ((attempt=0; attempt<20; attempt++)); do
    description=$(limactl list --json "$name") || return 1
    if jq -se --arg name "$name" --arg dir "$instance" 'length == 1 and (.[0] |
      .name == $name and .dir == $dir and .status == "Stopped")' <<< "$description" >/dev/null; then
      return 0
    fi
    sleep 1
  done
  return 1
}

run_fault() {
  local peer=$1 mode=$2 evidence=$3 seconds=${4:-0} selector=${5:-}
  local actor_description peer_description id stamp status=0
  local actor_interface='' peer_interface='' actor_ip='' peer_ip=''
  local unit='' binary=''

  command -v node >/dev/null || die 'fault timestamps require Node.js'
  if [[ $mode == partition* ]]; then
    # Reserve the ordered pair. Each cut owns its own nftables table.
    lock_partition "$name" "$peer"
  else
    lock_lab_operation "fault-$name"
  fi
  if [[ $mode == daemon-* ]]; then
    unit=${CANAVERAL_LAB_FAULT_DAEMON_UNIT:-canaveral-core.service}
    binary=${CANAVERAL_LAB_FAULT_DAEMON_BINARY:-/usr/lib/canaveral-core/canaverald}
  fi
  actor_description=$(fault_description "$name") || exit 1
  peer_description=$(fault_description "$peer") || exit 1
  id=$(od -An -N16 -tx1 /dev/urandom | tr -d ' \n')
  [[ $id =~ ^[0-9a-f]{32}$ ]] || die 'cannot generate a fault identifier'
  stamp=$(fault_stamp) || die 'cannot record fault start time'
  umask 077
  mkdir -- "$evidence" || die 'evidence directory must be new'
  printf 'id=%s\nmode=%s\nactor=%s\npeer=%s\nseconds=%s\nstarted=%s\n' \
    "$id" "$mode" "$name" "$peer" "$seconds" "$stamp" > "$evidence/run.log"
  if [[ $mode == vm-pause-managed ]]; then printf 'selector=%s\n' "$selector" >> "$evidence/run.log"; fi
  printf 'lab: fault evidence in %s\n' "$evidence" >&2

  if [[ $mode == partition* ]]; then
    actor_interface=$(fault_interface "$actor_description") || die "cannot identify user-v2 interface for $name"
    peer_interface=$(fault_interface "$peer_description") || die "cannot identify user-v2 interface for $peer"
    actor_ip=$(fault_guest "$name" address "$actor_interface" 2>> "$evidence/actor.log") || die 'cannot identify actor address; see actor.log'
    peer_ip=$(fault_guest "$peer" address "$peer_interface" 2>> "$evidence/peer.log") || die 'cannot identify peer address; see peer.log'
    [[ $actor_ip =~ ^192\.168\.104\.[0-9]{1,3}$ && $peer_ip =~ ^192\.168\.104\.[0-9]{1,3}$ && $actor_ip != "$peer_ip" ]] ||
      die 'fault requires distinct user-v2 IPv4 addresses'
    fault_guest "$peer" route "$peer_interface" "$peer_ip" "$actor_ip" >> "$evidence/peer.log" 2>&1 ||
      die 'peer route did not pass preflight; see peer.log'
    printf 'actor_address=%s\npeer_address=%s\n' "$actor_ip" "$peer_ip" >> "$evidence/run.log"
  fi

  fault_guest "$name" mark "$id" actor_ready >> "$evidence/actor.log" 2>&1 || die 'cannot record actor readiness; see actor.log'
  fault_guest "$peer" mark "$id" peer_ready >> "$evidence/peer.log" 2>&1 || die 'cannot record peer readiness; see peer.log'
  if [[ $mode == vm-pause-managed ]]; then
    fault_guest "$name" apply "$id" "$mode" "$seconds" '' '' '' '' '' "$selector" "$name" \
      >> "$evidence/actor.log" 2>&1 || status=$?
  else
    fault_guest "$name" apply "$id" "$mode" "$seconds" "$actor_interface" "$actor_ip" "$peer_ip" \
      "$unit" "$binary" >> "$evidence/actor.log" 2>&1 || status=$?
  fi
  if [[ $mode == guest-power-off && $status == 0 ]]; then
    if fault_stopped; then
      if stamp=$(fault_stamp); then
        printf 'stopped=%s\n' "$stamp" >> "$evidence/run.log"
      else
        status=1
      fi
    else
      printf 'lab: Lima did not confirm the requested power-off\n' >> "$evidence/run.log"
      status=1
    fi
  fi
  fault_guest "$peer" mark "$id" peer_finished >> "$evidence/peer.log" 2>&1 || status=1
  stamp=$(fault_stamp) || die 'cannot record fault finish time'
  printf 'finished=%s\nstatus=%s\n' "$stamp" "$status" >> "$evidence/run.log"
  (( status == 0 )) || die 'fault or evidence collection failed; check the evidence logs'
}
