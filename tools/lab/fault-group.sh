# Sourced by lab after argument and Lima home validation.
# shellcheck shell=bash disable=SC2154

group_started=()
group_children=()
group_actions=()
group_witnesses=()
group_id=
group_evidence=
group_ready=false

group_topology() {
  jq -se --arg from "$1" --arg to "$2" --arg mode "$3" '
    def uuid: type == "string" and test("^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$") and
      . != "00000000-0000-0000-0000-000000000000";
    def port: type == "number" and . == floor and . >= 1 and . <= 65535;
    def ipv4: type == "string" and test("^(0|[1-9][0-9]{0,2})(\\.(0|[1-9][0-9]{0,2})){3}$") and
      (split(".") | map(tonumber) | .[0] > 0 and .[0] != 127 and .[0] < 224 and all(.[]; . <= 255));
    def link: type == "string" and test("^[a-zA-Z0-9][a-zA-Z0-9_-]{0,14}$") and . != "lo";
    def unique_values: length == (unique | length);
    ($from | split(",")) as $actors | ($to | split(",")) as $peers |
    ($actors + $peers) as $selected |
    if length != 1 then error("expected one deployment record") else .[0] end |
    if .status == "blocked" and .phase == "preflight"
    then error("lab deploy preflight contains no live endpoints; use fault-topology.json from the formed cluster")
    else . end |
    select(.status == "deployed" and (.installation_id | uuid) and (.guests | type == "array")) |
    {installation_id, guests: [.guests[] | {guest, expected_role, node_id, management_ipv4, raft_port,
      mesh: (.mesh | {namespace, host_link, interface, endpoint, port})}]} |
    select((.guests | map(.guest) | unique_values) and (.guests | map(.node_id) | unique_values) and
      (.guests | map(.management_ipv4, .mesh.endpoint) | unique_values)) |
    select(all(.guests[];
      (.guest | type == "string" and test("^cvl-lab-(c[1-4]|h[12])$")) and
      (.node_id | uuid) and (.management_ipv4 | ipv4 and startswith("192.168.104.")) and
      (if (.guest | startswith("cvl-lab-c")) then .expected_role == "control" and (.raft_port | port)
       else .expected_role == "host" and .raft_port == null end) and
      (.mesh.namespace | type == "string" and test("^[a-zA-Z0-9][a-zA-Z0-9_-]{0,47}$")) and
      (.mesh.host_link | link) and (.mesh.interface | link) and
      (.mesh.endpoint | ipv4 and (startswith("192.168.104.") | not)) and (.mesh.port | port))) |
    .guests |= map(select(.guest as $guest | $selected | index($guest))) |
    select((.guests | length) == ($selected | length) and
      ($mode != "raft-requests-one-way" or all(.guests[]; .expected_role == "control")))
  ' "$4"
}

launch_group_guest() {
  local evidence=$group_evidence
  group_actions+=("$1 $2")
  fault_guest "$@" >> "$evidence/$1.log" 2>&1 &
  group_children+=("$!")
}

wait_group_guests() {
  local deadline=$((SECONDS + $1)) index pid stamp status=0
  for index in "${!group_children[@]}"; do
    pid=${group_children[index]}
    while kill -0 "$pid" 2>/dev/null && (( SECONDS < deadline )); do sleep 0.1; done
    if kill -0 "$pid" 2>/dev/null; then
      # Job control puts the wrapper, limactl and SSH in the same process
      # group. Killing only the wrapper would leave SSH behind.
      kill -KILL -- "-$pid" 2>/dev/null || true
      stamp=$(fault_stamp) || stamp=timestamp_unavailable
      printf '%s %s timed_out\n' "$stamp" "${group_actions[index]}" >> "$group_evidence/run.log"
      printf 'lab: %s timed out; terminated local SSH job\n' "${group_actions[index]}" >&2
      status=1
    else
      wait "$pid" || status=1
    fi
  done
  group_children=()
  group_actions=()
  return "$status"
}

stop_group_fault() {
  local guest stamp status=0
  local evidence=$group_evidence
  wait_group_guests 3 || status=1
  # The host lists actors before sending start. Stop is safe even if a
  # submission failed or the sender lost its connection after submission.
  for guest in ${group_started[@]+"${group_started[@]}"}; do
    launch_group_guest "$guest" group-stop "$group_id"
  done
  wait_group_guests 20 || status=1
  for guest in ${group_started[@]+"${group_started[@]}"}; do
    if grep -q "id=$group_id ready$" "$evidence/$guest.log" &&
       ! grep -q "id=$group_id cleanup_finished$" "$evidence/$guest.log"; then
      status=1
    fi
  done
  group_started=()
  if $group_ready; then
    for guest in "${group_witnesses[@]}"; do
      launch_group_guest "$guest" mark "$group_id" peer_finished
    done
    wait_group_guests 10 || status=1
    group_ready=false
  fi
  if [[ -n $evidence && -f $evidence/run.log ]]; then
    stamp=$(fault_stamp) || return 1
    printf 'finished=%s\ncleanup_status=%s\n' "$stamp" "$status" >> "$evidence/run.log"
    group_evidence=
  fi
  return "$status"
}

run_group_fault() {
  local from=$1 to=$2 mode=$3 topology=$4 evidence=$5 seconds=$6
  local actor peer guest pairs=- record description iface row target stamp semantics status=0
  local -a actors peers all own_args
  [[ -f $topology && -r $topology ]] || die 'expected a deployment topology file'
  IFS=, read -ra actors <<< "$from"
  IFS=, read -ra peers <<< "$to"
  all=("${actors[@]}" "${peers[@]}")
  record=$(group_topology "$from" "$to" "$mode" "$topology") ||
    die 'invalid deployment topology, repeated slot, or unsupported cut targets'
  group_id=$(od -An -N16 -tx1 /dev/urandom | tr -d ' \n')
  [[ $group_id =~ ^[0-9a-f]{32}$ ]] || die 'cannot generate a fault identifier'
  lock_partition_guard
  for actor in "${actors[@]}"; do
    for peer in "${peers[@]}"; do
      check_partition_pair "$actor" "$peer"
      pairs+="${actor#cvl-lab-}.${peer#cvl-lab-}-"
      if [[ $mode == paths ]]; then
        check_partition_pair "$peer" "$actor"
        pairs+="${peer#cvl-lab-}.${actor#cvl-lab-}-"
      fi
    done
  done
  # Publish every reservation together. The guard covers the overlap check
  # and publication for both the group and the original pair command. The
  # pair list drops the guest prefix, so cuts of the older cnv-lab- checkout
  # look the same and still exclude these pairs; the cvl label marks this
  # checkout's cut, the only kind fault-heal signals (D125).
  lock_lab_operation "cut-$group_id.cvl$pairs"
  unlock_partition_guard

  command -v node >/dev/null || die 'fault timestamps require Node.js'
  umask 077
  mkdir -- "$evidence" || die 'evidence directory must be new'
  evidence=$(cd -- "$evidence" && pwd -P)
  [[ $evidence != *$'\n'* ]] || die 'evidence path must not contain a newline'
  group_evidence=$evidence
  # Put each background guest call in its own local process group.
  set -m
  printf '%s\n' "$evidence" > "$held_lab_lock/evidence"
  printf '%s\n' "$record" > "$evidence/topology.json"
  case $mode in
    paths) semantics='bidirectional user-v2 IPv4 and routed WireGuard UDP, including the recorded Raft TCP listeners' ;;
    paths-one-way) semantics='actor-to-peer packets on user-v2 IPv4 and routed WireGuard UDP; TCP and WireGuard may lose both directions' ;;
    raft-requests-one-way) semantics='suppress actor-to-peer requests before transmission; peer-to-actor requests, their replies, and bidirectional keepalives pass on the shared session' ;;
  esac
  stamp=$(fault_stamp) || die 'cannot record fault start time'
  printf 'id=%s\nmode=%s\nfrom=%s\nto=%s\nseconds=%s\nstarted=%s\nsemantics=%s\n' \
    "$group_id" "$mode" "$from" "$to" "$seconds" "$stamp" "$semantics" > "$evidence/run.log"
  if [[ $mode == raft-requests-one-way ]]; then
    local request_frames=Append,Vote,Progress,ActiveLeafPin,Barrier,Propose,MeshReadBack,Voters,SnapshotBegin,SnapshotChunk,SnapshotFinish
    local response_frames=Vote,Append,Boundary,Progress,ActiveLeafPin,Outcome,Voters,Snapshot,Unit,Refused,Deferred,MissingHistory,Failed
    printf 'actor_to_peer_suppressed_requests=%s\npeer_to_actor_passing_requests=%s\nbidirectional_passing_responses=%s\nbidirectional_passing_control_frame=Keepalive\n' \
      "$request_frames" "$request_frames" "$response_frames" >> "$evidence/run.log"
  fi
  printf 'lab: fault %s evidence in %s\n' "$group_id" "$evidence" >&2

  # Verify all owned targets before opening a single guest shell.
  local -a interfaces=()
  for guest in "${all[@]}"; do
    description=$(fault_description "$guest") || exit 1
    iface=$(fault_interface "$description") || die "cannot identify user-v2 interface for $guest"
    interfaces+=("$iface")
  done

  local index=0 installation
  installation=$(jq -er .installation_id <<< "$record") || exit 1
  for guest in "${all[@]}"; do
    row=$(jq -er --arg guest "$guest" '
      .guests[] | select(.guest == $guest) |
      [.node_id, .management_ipv4, (.raft_port // 0), .mesh.namespace, .mesh.host_link, .mesh.interface,
       .mesh.endpoint, .mesh.port] | @tsv
    ' <<< "$record") || exit 1
    IFS=$'\t' read -ra own_args <<< "$row"
    launch_group_guest "$guest" group-check "$group_id" "$mode" "${interfaces[index]}" "$installation" "${own_args[@]}" \
      "${CANAVERAL_LAB_FAULT_DAEMON_UNIT:-canaveral-core.service}" \
      "${CANAVERAL_LAB_FAULT_DAEMON_BINARY:-/usr/lib/canaveral-core/canaverald}"
    index=$((index + 1))
  done
  wait_group_guests 20 || die 'deployment preflight failed; see the guest logs'
  for guest in "${all[@]}"; do
    launch_group_guest "$guest" mark "$group_id" peer_ready
  done
  wait_group_guests 10 || die 'cannot record guest readiness; see the guest logs'
  group_witnesses=("${all[@]}")
  group_ready=true

  index=0
  local -a plans=()
  for guest in "${all[@]}"; do
    local other=$to
    if (( index >= ${#actors[@]} )); then other=$from; fi
    # Short tabular plan, validated once on the host and again in the guest.
    target=$(jq -er --arg actor "$guest" --arg to "$other" '
      (.guests[] | select(.guest == $actor) |
       [.management_ipv4, (.raft_port // 0), .mesh.host_link, .mesh.endpoint, .mesh.port, .mesh.namespace, .mesh.interface] | @tsv),
      (.guests[] | select(.guest as $guest | ($to | split(",")) | index($guest)) |
       [.node_id, .management_ipv4, (.raft_port // 0), .mesh.endpoint, .mesh.port] | @tsv)
    ' <<< "$record") || exit 1
    plans+=("$target")
    launch_group_guest "$guest" group-routes "$group_id" "${interfaces[index]}" "$installation" "$target"
    index=$((index + 1))
  done
  wait_group_guests 20 || die 'cut routes did not pass preflight; see the guest logs'

  index=0
  for actor in "${actors[@]}"; do
    [[ ! -e $held_lab_lock/heal ]] || break
    group_started+=("$actor")
    launch_group_guest "$actor" group-start "$group_id" "$mode" "$seconds" "${interfaces[index]}" "$installation" "${plans[index]}"
    index=$((index + 1))
  done
  wait_group_guests 20 || status=1
  if (( status == 0 )); then
    # Guest deadlines start on injection. The host can request earlier cleanup.
    local deadline=$((SECONDS + seconds + 1))
    while [[ ! -e $held_lab_lock/heal ]] && (( SECONDS < deadline )); do sleep 0.1; done
    if [[ -e $held_lab_lock/heal ]]; then
      stamp=$(fault_stamp) || status=1
      printf 'heal_requested=%s\n' "$stamp" >> "$evidence/run.log"
    fi
  fi
  stop_group_fault || status=1
  printf 'status=%s\n' "$status" >> "$evidence/run.log"
  (( status == 0 )) || die 'group cut or evidence collection failed; check the evidence logs'
}

heal_group_fault() {
  local id=$1 lock evidence deadline
  lock_partition_guard
  for lock in "$active_lab_lock-cut-$id".*; do
    [[ -e $lock || -L $lock ]] || die "no active group cut with ID $id"
    # A cut without the cvl label may belong to the older cnv-lab- checkout,
    # which uses the same reservation names. Never write into it.
    [[ $lock == "$active_lab_lock-cut-$id.cvl-"* ]] ||
      die "cut $id has no cvl label of this checkout and was not signalled: heal it with the checkout that started it."
    [[ -d $lock && ! -L $lock && -f $lock/evidence ]] || die "no active group cut with ID $id"
    IFS= read -r evidence < "$lock/evidence" || die "cannot locate evidence for $id"
    : > "$lock/heal"
    break
  done
  unlock_partition_guard
  deadline=$((SECONDS + 60))
  while [[ -d $lock ]] && (( SECONDS < deadline )); do sleep 0.1; done
  [[ ! -d $lock ]] || die "timed out waiting for $id to heal; see $evidence"
  grep -qx 'status=0' "$evidence/run.log" || die "cut $id did not confirm recovery; see $evidence"
  printf 'lab: healed %s; evidence in %s\n' "$id" "$evidence"
}
