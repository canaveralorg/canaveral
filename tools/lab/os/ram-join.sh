#!/bin/sh
# Can a machine without a disk keep its place in a cluster? Run inside the lab
# VM after ram-scenario.sh's release 1 is built.
#   1. a diskless machine boots over the network and joins with a one-time token
#   2. a second machine cannot join with that token, or with the same serial
#      number while the first is online
#   3. the first loses power, boots again with nothing, and rejoins as the same
#      node with its next incarnation
# The control daemon runs in the lab VM. offer() stands in for a boot server,
# and handing the token over plain HTTP stands in for its delivery: the design
# of both is still open. Joining, tokens and incarnations are canaverald's own.
set -eu
CANAVERAL_OS_RELEASES=${CANAVERAL_OS_RELEASES:-${CANAVERAL_OS_WORK:-$HOME/canaveral-os}/releases-buildroot-arm64-ram}
. "$(dirname "$0")/lib.sh"
node=join-1
. "$(dirname "$0")/steps.sh"
serial=LAB-PI-1
offer_port=8081
ctl=$work/control
core=$(ls -d "$work"/buildroot-output/canaveral_aarch64/build/canaveral-core-[0-9]*)
# A member reports every 15 seconds. Missing four reports counts as offline.
offline_after=60

control_stop() {
  for pid in "$ctl"/*.pid; do
    if [ -f "$pid" ]; then kill "$(cat "$pid")" 2>/dev/null || true; rm -f "$pid"; fi
  done
}
cleanup() { node_stop join-1; node_stop join-2; control_stop; }
trap cleanup EXIT
trap 'exit 130' INT TERM
cli() { HOME=$ctl "$core/canaveral" --api http://127.0.0.1:8090 --output json "$@"; }
members() { cli node list | jq -c '.items[] | select(.cluster.roles.control | not)'; }

control_start() {
  control_stop; rm -rf "$ctl"; mkdir -p "$ctl/www"; chmod 700 "$ctl"
  # canaverald refuses a state directory under a group-writable one.
  chmod go-w "$work"
  busybox httpd -f -p "127.0.0.1:$offer_port" -h "$ctl/www" & echo $! > "$ctl/httpd.pid"
  "$core/canaverald" serve --state-dir "$ctl/state" --runtime-dir "$ctl/run" \
    --bind 127.0.0.1:8090 --origin http://127.0.0.1:8090 \
    --enrolment-bind 127.0.0.1:9443 --enrolment-advertise 10.0.2.2:9443 > "$ctl/log" 2>&1 &
  echo $! > "$ctl/daemon.pid"
  for _ in $(seq 30); do [ -f "$ctl/state/operator-setup.token" ] && cli status >/dev/null 2>&1 && break; sleep 1; done
  (umask 077; head -c 24 /dev/urandom | base64 > "$ctl/password")
  account=$(cli setup --display-name Lab --credential-file "$ctl/state/operator-setup.token" --password-file "$ctl/password" | jq -r .id)
  cli login "$account" --password-file "$ctl/password" >/dev/null
}

# The boot server's decision for SERIAL: refuse while its node is online, else
# retire the old incarnation and publish a fresh one-time token. It returns 3
# only for a refusal; any other failure ends the test.
offer() {
  known=$(cat "$ctl/node-$1" 2>/dev/null || true); offer_args=
  if [ -n "$known" ]; then
    record=$(cli node show "$known") || die "cannot read node $known"
    age=$(( $(date +%s) - $(printf '%s' "$record" | jq .inventory.health.reportedAt) ))
    if [ "$age" -lt "$offline_after" ]; then echo "refused: $1 reported $age s ago"; return 3; fi
    incarnation=$(printf '%s' "$record" | jq .cluster.incarnation)
    cli node remove "$known" --version "$(printf '%s' "$record" | jq .version)" --force >/dev/null || die "cannot remove node $known"
    offer_args="--node-id $known --previous-incarnation $incarnation"
  fi
  token=$(cli join-token create --name "$1" --ttl-seconds 300) || die "no join token"
  token=$(printf "%s" "$token" | jq -r .joinString)
  case $token in cnv1.?*) ;; *) die "the join token is empty" ;; esac
  (umask 022; printf "%s\n" "$token" > "$ctl/www/offer")
}

boot() { # boot NODE: a machine with the serial number and no disk
  node=$1; dir=$(node_dir "$node"); node_stop "$node"; sleep 1
  rm -rf "$dir"; mkdir -p "$dir"; cp /usr/share/AAVMF/AAVMF_VARS.fd "$dir/vars.fd"
  node_start_network "$node" "$releases/1" canaveral-ram-net_1.efi -smbios "type=1,serial=$serial"
  booted 1 0
  # shellcheck disable=SC2016 # the node expands it
  out=$(run 'cat /sys/class/dmi/id/product_serial; echo disks: $(ls /sys/block | grep -v ^loop)')
  expect "$node reports its serial number" "$out" "^$serial\$"
  expect "$node has no disk" "$out" '^disks:$'
}
join() { # join [ARGS]: the node fetches the offer and joins with it
  run "systemctl stop canaveral-core; umask 077; mkdir -p /var/lib/member && wget -q -O /run/offer http://10.0.2.2:$offer_port/offer && /usr/lib/canaveral-core/canaverald join --offer-file /run/offer --state-dir /var/lib/member $*"
}
member_online() { # member_online INCARNATION: wait for a fresh report
  since=$(date +%s)
  for _ in $(seq 45); do
    record=$(members | jq -c "select(.cluster.state == \"active\" and .cluster.incarnation == $1 and .inventory.health.reportedAt >= $since)")
    [ -n "$record" ] && return 0
    sleep 2
  done
  members; tail -n 5 "$ctl/log"; die "no report from incarnation $1"
}
serve='systemd-run --quiet --setenv=HOME=/root --unit=canaveral-member /usr/lib/canaveral-core/canaverald serve --state-dir /var/lib/member'

control_start

step "1. a diskless machine joins"
boot join-1
offer "$serial" || die "no offer for a new machine"
join || die "join failed"
run "$serve" || die "the member did not start"
member_online 1
id=$(printf '%s' "$record" | jq -r .id); echo "$id" > "$ctl/node-$serial"
printf '%s\n' "$record" | jq -c '{id, state: .cluster.state, incarnation: .cluster.incarnation, memory: .inventory.memoryBytes, cpus: .inventory.logicalCpus}'

step "2. a second machine cannot take its place"
boot join-2
if out=$(join); then die "a used token was accepted"; fi
printf '%s\n' "$out"
expect "canaverald refuses the used token" "$out" 'invalid_credentials'
code=0; out=$(offer "$serial") || code=$?
[ "$code" -eq 3 ] || die "expected a refusal while the node is online, got status $code: $out"
echo "ok: $out"
[ "$(members | wc -l)" -eq 1 ] || die "the second machine became a node"
node_stop join-2

step "3. power loss, then back as the same node"
node_stop join-1
waited=$(date +%s)
while :; do
  code=0; offer "$serial" || code=$?
  [ "$code" -eq 0 ] && break
  [ "$code" -eq 3 ] || die "the boot server failed"
  [ "$(( $(date +%s) - waited ))" -lt 180 ] || die "the serial number is still refused after 180 s"
  sleep 10
done
echo "ok: offered again $(( $(date +%s) - waited )) s after the power loss"
boot join-1
join "$offer_args" || die "rejoin failed"
run "$serve" || die "the member did not start"
member_online 2
[ "$(printf '%s' "$record" | jq -r .id)" = "$id" ] || die "it came back as another node"
echo "ok: the same node $id, incarnation 2"
[ "$(members | wc -l)" -eq 1 ] || die "the cluster has a leftover node"
step "PASS"
