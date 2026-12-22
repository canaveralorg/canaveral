# shellcheck shell=sh
# Steps shared by the lab scenarios. Source after lib.sh, with $node set.
# shellcheck disable=SC2154,SC2034 # node comes from the scenario, reboot_off goes to it

step() { printf '\n== %s\n' "$*"; }
die() { echo "FAIL: $*" >&2; exit 1; }

# Run a shell line on the node, print its output, and fail unless both the
# serial round trip and the command succeed. The output starts at a marker
# on its own line; booted() turns the console's echo off.
run() {
  run_off=$(log_size "$node"); run_tag="__done_$(date +%s%N)"
  node_send "$node" "echo; echo begin$run_tag; $1; echo $run_tag rc=\$?" || return 1
  node_wait "$node" "^$run_tag rc=" "$run_off" "${2:-120}" || return 1
  run_out=$(node_log "$node" "$run_off" | sed -n "/^begin$run_tag\$/,/^$run_tag rc=/p")
  printf '%s\n' "$run_out" | sed '1d;$d'
  printf '%s\n' "$run_out" | tail -n 1 | grep -q "^$run_tag rc=0\$"
}
expect() { # expect "description" "output" "pattern"
  printf '%s\n' "$2" | grep -a -q -- "$3" || die "$1: expected '$3' in:
$2"
  echo "ok: $1"
}
# Wait for release VERSION to pass its probe after byte OFFSET, then for the shell.
# It turns the echo off: a busy console prints it late, in the middle of output.
booted() {
  node_wait "$node" "canaveral-health: OK release $1" "$2" 900 || die "release $1 did not pass its probe"
  booted_end=$(( $(date +%s) + 120 ))
  until run "stty -echo" 10 >/dev/null 2>&1; do
    [ "$(date +%s)" -lt "$booted_end" ] || die "no shell on release $1"
    sleep 3
  done
}
update() {
  update_out=$(run "/usr/lib/systemd/systemd-sysupdate --verify=no update" 900) || die "sysupdate failed:
$update_out"
  printf "%s\n" "$update_out" | grep -a "Successfully installed" || die "sysupdate installed nothing"
}
reboot_node() { reboot_off=$(log_size "$node"); node_send "$node" "systemctl reboot"; }
