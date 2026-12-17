#!/usr/bin/env bash
# Run only on a disposable Linux CI runner.
set -euo pipefail
if [[ ${RUNNER_ENVIRONMENT:-} != github-hosted ]]; then
  echo 'Run this service check on a disposable GitHub-hosted runner.' >&2
  exit 1
fi
if [[ $(ps -p 1 -o comm=) != systemd || ! -e /sys/fs/cgroup/cgroup.controllers ]]; then
  echo 'The hosted supervisor check requires systemd with cgroup v2.' >&2
  exit 1
fi
binary=$(realpath "$1")
fixture=$(realpath "$2")
service=canaveral-supervisor.service
unit=/run/systemd/system/$service
installed=/usr/lib/canaveral-core/canaveral-supervisor
state=/var/lib/canaveral-supervisor
journal_file=$(find "$fixture" -maxdepth 1 -type f -name '*.json')
[[ -f $journal_file && ! -e $installed && ! -e $unit && ! -e $state ]]
if sudo test -c /dev/kvm; then
  echo 'This hosted runner exposes /dev/kvm.'
else
  echo 'This hosted runner has no /dev/kvm.'
fi
generation=$(cat "$fixture/generation")
scope=canaveral-vm-$generation.scope
scope_state=/sys/fs/cgroup/canaveral.slice/canaveral-vm.slice/$scope/cgroup.events
cleanup() {
  sudo systemctl stop "$service" "$scope" >/dev/null 2>&1 || true
  sudo rm -f "$unit" "$installed"
  sudo rm -rf "$state"
  sudo systemctl daemon-reload
}
trap cleanup EXIT
for account in canaveral-core canaveral-supervisor; do
  id "$account" >/dev/null 2>&1 || sudo useradd --system --user-group "$account"
done
sudo install -D -m 755 "$binary" "$installed"
sudo install -m 644 "$fixture/$service" "$unit"
sudo systemctl daemon-reload

populate_scope() {
  sudo systemd-run --scope --slice=canaveral-vm.slice --unit="$scope" /usr/bin/sleep 120 &
  for _ in {1..100}; do
    if [[ -f $scope_state ]] && grep -Fxq 'populated 1' "$scope_state"; then return; fi
    sleep 0.05
  done
  grep -Fxq 'populated 1' "$scope_state"
}
assert_empty_scope() {
  if [[ -f $scope_state ]]; then
    grep -Fxq 'populated 0' "$scope_state"
  fi
}
sudo systemctl start "$service"
populate_scope
sudo systemctl restart "$service"
sudo systemctl is-active --quiet "$service"
assert_empty_scope
echo 'Supervisor service restart fenced the populated VM scope.'

sudo systemctl stop "$service"
sudo install -d -o canaveral-supervisor -g canaveral-supervisor -m 700 "$state" "$state/sessions"
record="$state/sessions/$(basename "$journal_file")"
sudo install -o canaveral-supervisor -g canaveral-supervisor -m 600 "$journal_file" "$record"
populate_scope
sudo systemctl start "$service"
sudo systemctl is-active --quiet "$service"
assert_empty_scope
sudo jq -e --arg generation "$generation" \
  '.state == "stopped" and .exact.execution.executionGeneration == $generation' "$record"
echo 'Supervisor startup fenced the pre-existing scope and journaled its exact stop.'
