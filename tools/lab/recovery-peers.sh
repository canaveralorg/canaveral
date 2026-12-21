#!/usr/bin/env bash
# Two disposable, already running default-profile guests. The only input
# is the store library test executable built on b. Never use live stores.
set -euo pipefail
umask 077
[[ $# == 1 && -z ${CANAVERAL_LAB_PROFILE:-} &&
   $1 =~ ^/opt/canaveral-lab/target/debug/deps/canaveral_store-[0-9a-f]{16}$ ]] || {
  echo 'usage: recovery-peers.sh STORE_TEST_IN_CVL_LAB_B (default profile)' >&2
  exit 2
}
lab=$(cd "$(dirname "$0")" && pwd -P)/lab
lower() { "$lab" run cvl-lab-b -- "$@"; }
higher() { "$lab" run cvl-lab-a -- "$@"; }
storage() {
  "$1" bash -ec '
    set -o pipefail
    [[ $UID != 0 && $(hostname) == lima-cvl-lab-"$1" && -f /etc/canaveral-lab-guest ]]
    address=$(ip -j -4 addr show dev eth0 | jq -er "
      [.[].addr_info[] | select(.scope == \"global\") | .local]
      | select(length == 1) | first")
    [[ $address =~ ^192\.168\.104\.([0-9]+)$ && ${BASH_REMATCH[1]} -gt 0 &&
       ${BASH_REMATCH[1]} -lt 255 ]]
    printf "%s %s\n" "$address" "$(mktemp -d /tmp/cvl-peer.XXXXXXXX)"
  ' guest "$2"
}
log=$(mktemp -d "${TMPDIR:-/tmp}/cvl-peers.XXXXXXXX")
clean_side() {
  [[ $2 =~ ^/tmp/cvl-peer\.[[:alnum:]]{8}$ ]] || return 1
  "$1" bash -ec '[[ -d $1 && -O $1 && ! -L $1 ]] && rm -rf -- "$1"' guest "$2"
}
cleanup() {
  local status=$?
  if [[ -n ${left:-} ]]; then clean_side lower "$left" || status=1; fi
  if [[ -n ${right:-} ]]; then clean_side higher "$right" || status=1; fi
  rm -rf -- "$log"
  exit "$status"
}
trap cleanup EXIT
read -r low left < <(storage lower b)
read -r high right < <(storage higher a)
[[ $low != "$high" && $left =~ ^/tmp/cvl-peer\.[[:alnum:]]{8}$ &&
   $right =~ ^/tmp/cvl-peer\.[[:alnum:]]{8}$ ]]
id=recovery::tests::publish::peer_exchange_lab
lower bash -ec '
  [[ -f $1 && -x $1 && ! -L $1 ]]
  install -m 0500 "$1" "$2/test"
  cd "$2"
  CANAVERAL_LAB_PREPARE_DIR="$2/pair" timeout -k 5 90 ./test \
    --ignored --exact "$3::lab_prepare" --nocapture --test-threads=2 >prepare.log
  grep -Fx "LAB prepared fixtures=2" prepare.log
  grep -q "^test result: ok\. 1 passed; 0 failed;" prepare.log
' guest "$1" "$left" "$id"

# Neither test key is saved on the Mac. Remove the other side's material
# from the generating guest before starting either claimant.
lower tar -C "$left" -cf - test pair/higher |
  higher tar --no-same-owner -C "$right" -xf -
lower rm -r -- "$left/pair/higher"
digest=$(lower sha256sum "$left/test" | cut -d' ' -f1)
[[ $digest =~ ^[0-9a-f]{64}$ && $(higher sha256sum "$right/test" | cut -d' ' -f1) == "$digest" ]]
echo "store test sha256 $digest"

# Kill only the worker this guest process created, on its flushed marker. A
# timeout, ordinary exit or unrelated kill fails. Uses the caller's `args`
# (environment and timeout) and `test` (the store test command).
kill_higher() {
  local marker=$1 event=$2
  higher "${args[@]}" node --input-type=module - "$marker" "$event" "${test[@]}" <<'NODE'
import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { once } from 'node:events';
const [marker, event, command, ...rest] = process.argv.slice(2);
const child = spawn(command, rest, { stdio: ['ignore', 'pipe', 'ignore'] });
const exit = once(child, 'close');
let killed = false;
for await (const line of createInterface({ input: child.stdout })) {
  if (line.startsWith('LAB ')) console.log(line);
  if (line === marker && !killed) {
    killed = child.kill('SIGKILL');
  }
}
const [code, signal] = await exit;
if (!killed || signal !== 'SIGKILL' || code !== null) process.exit(1);
console.log('LAB higher ' + event + ' utc=' + Date.now() / 1000);
NODE
}

worker() {
  local role=$1 stage=$2 dir=$3 bind=$4 peer=$5
  local args=(env CANAVERAL_LAB_DIR="$dir/pair/$role" CANAVERAL_LAB_PHASE="$stage"
    CANAVERAL_LAB_BIND="$bind:21846" CANAVERAL_LAB_PEER="$peer:21846" timeout -k 5 180)
  local test=("$dir/test" --exact --ignored "$id::lab_worker" --nocapture --test-threads=2)
  if [[ $role == higher && $stage == claim ]]; then
    kill_higher 'LAB-MARKER higher-converted-durable' killed-after-conversion
  elif [[ $role == higher && $stage == restart ]]; then
    # Printed only after the lower side durably recorded the higher receipt
    # and the higher side confirmed that exact receipt over the channel.
    kill_higher 'LAB-MARKER higher-receipt-confirmed' killed-after-confirmation
  else
    "$role" "${args[@]}" "${test[@]}" >"$log/$role-$stage" || return 1
    grep -E '^LAB ' "$log/$role-$stage" || return 1
    grep -q '^test result: ok\. 1 passed; 0 failed;' "$log/$role-$stage"
  fi
}

both() {
  local pid status=0
  worker higher "$1" "$right" "$high" "$low" >"$log/higher" &
  pid=$!
  worker lower "$1" "$left" "$low" "$high" >"$log/lower" || status=1
  wait "$pid" || status=1
  cat "$log/lower" "$log/higher"
  return "$status"
}
both claim
worker higher export "$right" "$high" "$low"
higher cat "$right/pair/higher/export.db" |
  lower bash -ec 'umask 077; set -C; cat >"$1"' guest "$left/pair/lower/selected.db"
both restart
grep -q '^LAB lower receipt-confirmed ' "$log/lower"
grep -q '^LAB lower lower-published-verified ' "$log/lower"
grep -q '^LAB higher receipt-confirmed ' "$log/higher"
grep -q '^LAB higher higher-cannot-publish ' "$log/higher"
grep -q '^LAB higher killed-after-confirmation ' "$log/higher"
# Fresh processes after that second death, before the return; no network.
both reopen
grep -q '^LAB lower winner-restarted ' "$log/lower"
grep -q '^LAB higher higher-cannot-help ' "$log/higher"
both return
grep -q '^LAB lower return-verified ' "$log/lower"
grep -q '^LAB higher own-store-unchanged ' "$log/higher"
grep -q '^LAB higher returned ' "$log/higher"
