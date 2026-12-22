# shellcheck shell=sh
# Steps shared by the lab scenarios. Source after lib.sh, with $node set.
# shellcheck disable=SC2154,SC2034 # node comes from the scenario, reboot_off goes to it

step() { printf '\n== %s\n' "$*"; }
die() { echo "FAIL: $*" >&2; exit 1; }

# Run a shell line on the node, print its output, and fail unless both the
# serial round trip and the command succeed. The output starts at a marker
# on its own line; booted() turns the console's echo off. The console sometimes
# loses a line, so one that does not start is sent again, after Ctrl-U clears
# what did arrive. The shell remembers the tag and never runs a line twice.
run() {
  run_off=$(log_size "$node"); run_tag="__done_$(date +%s%N)"
  run_line="[ \"\$lab\" = $run_tag ] || { lab=$run_tag; echo; echo begin$run_tag; $1; echo $run_tag rc=\$?; }"
  node_send "$node" "$run_line" || return 1
  if ! node_wait "$node" "^begin$run_tag\$" "$run_off" 20 2>/dev/null; then
    echo "note: the console lost a line, sending it again" >&2
    node_send "$node" "$(printf '\025')$run_line" || return 1
  fi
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
# Wait until systemd-boot's entry for release VERSION is marked good. A busy
# console can lose the message about it, so ask systemd.
blessed() {
  run "for _ in \$(seq 60); do systemctl -q is-active systemd-bless-boot.service && break; sleep 1; done; systemctl is-active systemd-bless-boot.service" 90 ||
    die "release $1 was not blessed"
}
update() {
  update_out=$(run "/usr/lib/systemd/systemd-sysupdate --verify=no update" 900) || die "sysupdate failed:
$update_out"
  printf "%s\n" "$update_out" | grep -a "Successfully installed" || die "sysupdate installed nothing"
}
# Run a shell line that ends the shell it is typed in, once that has answered.
later() { run "(sleep 3; $1) & true" >/dev/null || die "the node did not take: $1"; }
reboot_node() { reboot_off=$(log_size "$node"); later "systemctl reboot"; }

# What a node in the RAM layout says about itself, and the checks shared by the
# boots that keep nothing.
# shellcheck disable=SC2016 # the node expands these
ram_facts='findmnt -n -r -o SOURCE,FSTYPE,OPTIONS /; findmnt -n -r -o SOURCE,FSTYPE,OPTIONS /var; grep IMAGE_VERSION /usr/lib/os-release; echo core: $(systemctl is-active canaveral-core); echo disks: $(ls /sys/block | grep -v ^loop); echo mounted: $(findmnt -n -r -o SOURCE | grep -E "^/dev/(vd|sd|nvme)"); free -m'
in_memory() { # in_memory VERSION OUTPUT
  expect "release $1 runs" "$2" "^IMAGE_VERSION=\"$1\"\$"
  expect "root is a read-only erofs in memory" "$2" '^/dev/loop[0-9]* erofs ro'
  expect "/var is in memory" "$2" '^tmpfs tmpfs rw'
  expect "no disk is mounted" "$2" '^mounted:$'
  expect "canaverald runs" "$2" '^core: active$'
}
power_off() {
  run "systemctl poweroff" 20 >/dev/null 2>&1 || true
  node_wait "$node" "reboot: Power down" 0 "${1:-120}" || die "the node did not power off"
}
