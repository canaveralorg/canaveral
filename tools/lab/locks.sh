# Sourced by lab after Lima home validation.
# shellcheck shell=bash disable=SC2154

lifecycle_lock="$LIMA_HOME/.canaveral-lab-lock"
active_lab_lock="$LIMA_HOME/.canaveral-lab-active"
held_lab_lock=

unlock_lab() {
  if [[ -n $held_lab_lock ]]; then rmdir "$held_lab_lock" 2>/dev/null || true; fi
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
    boot-probe|renewal-probe|move-probe)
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
