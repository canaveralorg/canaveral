#!/usr/bin/env bash
# Run only on a disposable Linux CI runner. Use the actual installed service
# entry points and a scope with a real process in the VM slice.
set -euo pipefail
if [[ ${RUNNER_ENVIRONMENT:-} != github-hosted ]]; then
  echo 'Run this service check on a disposable GitHub-hosted runner.' >&2
  exit 1
fi
binary=$(realpath "$1")
service=canaveral-supervisor-ci.service
unit=/run/systemd/system/$service
generation=$(cat /proc/sys/kernel/random/uuid)
scope=canaveral-vm-$generation.scope
scope_state=/sys/fs/cgroup/canaveral.slice/canaveral-vm.slice/$scope/cgroup.events
if [[ $(ps -p 1 -o comm=) != systemd || ! -e /sys/fs/cgroup/cgroup.controllers ]]; then
  echo 'Systemd restart test unavailable: runner lacks systemd with cgroup v2.'
  exit 0
fi
cleanup() {
  sudo systemctl stop "$service" "$scope" >/dev/null 2>&1 || true
  sudo rm -f "$unit"
  sudo systemctl daemon-reload
}
trap cleanup EXIT
for account in canaveral-core canaveral-supervisor; do
  id "$account" >/dev/null 2>&1 || sudo useradd --system --user-group "$account"
done
sudo tee "$unit" >/dev/null <<UNIT
[Service]
Type=notify
User=canaveral-supervisor
NotifyAccess=main
ExecStart=+"$binary" --vm-supervisor-service
ExecStopPost=+"$binary" --vm-supervisor-fence
TimeoutStartSec=15s
KillMode=control-group
StateDirectory=canaveral-supervisor
StateDirectoryMode=0700
RuntimeDirectory=canaveral-supervisor
RuntimeDirectoryMode=0711
UNIT
sudo systemctl daemon-reload
sudo systemctl start "$service"
sudo systemd-run --scope --slice=canaveral-vm.slice --unit="$scope" /usr/bin/sleep 120 &
for _ in {1..100}; do
  if [[ -f $scope_state ]] && grep -Fxq 'populated 1' "$scope_state"; then break; fi
  sleep 0.05
done
grep -Fxq 'populated 1' "$scope_state"
sudo systemctl restart "$service"
sudo systemctl is-active --quiet "$service"
if [[ -f $scope_state ]]; then
  grep -Fxq 'populated 0' "$scope_state"
fi
echo 'Supervisor service restart fenced the populated VM scope.'
