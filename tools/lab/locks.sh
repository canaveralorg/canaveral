# Sourced by lab after Lima home validation.
# shellcheck shell=bash disable=SC2154
#
# D125: checkouts from before the cvl-lab- prefix use the same names for the
# lifecycle lock, the probe reservation, the partition guard and group cut
# reservations, whose pair list drops the guest prefix. These locks name no
# guest, so their origin cannot be told; they keep excluding each other's
# operations in a shared home. This checkout labels its cuts cvl, and
# fault-heal signals only those. Pair and fault locks name their guests.

lifecycle_lock="$LIMA_HOME/.canaveral-lab-lock"
active_lab_lock="$LIMA_HOME/.canaveral-lab-active"
held_lab_lock=
held_partition_guard=

unlock_lab() {
  if [[ -n $held_lab_lock ]]; then
    if [[ $held_lab_lock == "$active_lab_lock-cut-"* ]]; then
      [[ -n $held_partition_guard ]] || lock_partition_guard
      rm -f -- "$held_lab_lock/heal" "$held_lab_lock/evidence"
    fi
    rmdir "$held_lab_lock" 2>/dev/null || true
  fi
  unlock_partition_guard
}

unlock_partition_guard() {
  if [[ -n $held_partition_guard ]]; then
    rmdir "$held_partition_guard"
    held_partition_guard=
  fi
}

lock_partition_guard() {
  local guard="$LIMA_HOME/.canaveral-lab-partitions" attempt
  for ((attempt=0; attempt<100; attempt++)); do
    if mkdir "$guard" 2>/dev/null; then
      held_partition_guard=$guard
      # On Bash 5.2, a bare return in an EXIT trap can propagate the
      # interrupted exit status and stop cleanup under errexit.
      return 0
    fi
    sleep 0.02
  done
  die "partition reservations are busy (if none is changing, remove $guard)"
}

check_partition_pair() {
  local from=$1 to=$2 lock phase_pair="-${1#cvl-lab-}.${2#cvl-lab-}-"
  for lock in "$active_lab_lock-partition-$from.$to" "$active_lab_lock-cut-"*.*"$phase_pair"*; do
    if [[ -e $lock || -L $lock ]]; then
      die "another partition-$from.$to operation is active"
    fi
  done
}

lock_partition() {
  lock_partition_guard
  check_partition_pair "$1" "$2"
  lock_lab_operation "partition-$1.$2"
  unlock_partition_guard
}

lock_lab_operation() {
  local lock="$active_lab_lock-$1"
  mkdir "$lock" 2>/dev/null ||
    die "another $1 operation is active (if none is, remove $lock)"
  held_lab_lock=$lock
  # Register before checking for lifecycle changes. The lifecycle command
  # takes its lock before checking the registrations, so neither can pass
  # its check while the other is already operating.
  [[ ! -e $lifecycle_lock && ! -L $lifecycle_lock ]] ||
    die "another lab lifecycle command is active (if none is, remove $lifecycle_lock)"
}

lock_lifecycle() {
  local active
  case $verb in
    boot-probe|renewal-probe|maintenance-probe|move-probe)
      # Probes reserve the lab against lifecycle mutations and other probes
      # while allowing operator-injected faults on their guests.
      lock_lab_operation probe
      return
      ;;
  esac
  mkdir "$lifecycle_lock" 2>/dev/null ||
    die "another lab lifecycle command is active (if none is, remove $lifecycle_lock)"
  held_lab_lock=$lifecycle_lock
  for active in "$active_lab_lock"-*; do
    if [[ -e $active || -L $active ]]; then
      die "a lab fault or probe is active (if none is, remove $active)"
    fi
  done
}
