# Service payload of tools/lab/managed-volume.mjs, run by BusyBox sh.
# Arguments: stage, run, and after the seed stage the value the seed wrote.
# Only the seed stage writes that value, and only on an empty volume.
# Flush with fsync: the container's seccomp rules refuse sync(2), and BusyBox
# `sync` reports success even then.
set -u
data=/data
mounts=/proc/self/mountinfo
kernel=/proc/sys/kernel/random
trap 'exit 0' TERM

stage=$1 run=$2 expected=${3-} device=
boot=$(cat "$kernel/boot_id")
instance=$(cat "$kernel/uuid")
file=$data/value

say() {
  printf '{"probe":"managed-volume","run":"%s","stage":"%s","status":"%s","boot":"%s","instance":"%s","device":"%s"%s}\n' \
    "$run" "$stage" "$1" "$boot" "$instance" "$device" "${2-}"
}
hold() {
  while sleep 3600 & wait $!; do :; done
  exit "$1"
}
refuse() {
  say refused ",\"reason\":\"$1\""
  hold 3
}
is_id() {
  case $1 in *[!0-9a-f-]*) return 1 ;; esac
  [ "${#1}" -eq 36 ]
}
read_value() {
  [ -f "$file" ] && [ ! -L "$file" ] || refuse missing
  magic='' owner='' value='' rest=''
  { IFS= read -r magic && IFS= read -r owner && IFS= read -r value &&
    ! IFS= read -r rest && [ -z "$rest" ]; } <"$file" || refuse corrupt
  [ "$magic" = managed-volume-1 ] && is_id "$value" || refuse corrupt
  [ "$owner" = "$run" ] || refuse wrong-run
}

# A managed local volume is a whole ext4 filesystem on a loop device (major 7).
device=$(awk '$5 == "/data" {
    found++
    split($0, half, " - ")
    split(half[2], filesystem, " ")
    options = "," $6 ","
    good = $3 ~ /^7:[0-9]+$/ && $4 == "/" && filesystem[1] == "ext4" &&
      options ~ /,rw,/ && options ~ /,nosuid,/ && options ~ /,nodev,/ && options ~ /,noexec,/
    number = $3
  }
  END { if (found != 1 || !good) exit 1; print number }' "$mounts") || refuse not-a-volume

case $stage in
  seed)
    names=$(ls -A "$data") || refuse unreadable
    case $names in '' | lost+found) ;; *) refuse not-fresh ;; esac
    new=$(cat "$kernel/uuid")
    { printf 'managed-volume-1\n%s\n%s\n' "$run" "$new" >"$file.new" &&
      fsync "$file.new" && mv "$file.new" "$file" && fsync "$data"; } || refuse write-failed
    read_value
    [ "$value" = "$new" ] || refuse changed
    say seeded ",\"value\":\"$value\""
    ;;
  restart | revision)
    read_value
    [ "$value" = "$expected" ] || refuse changed
    fields=",\"value\":\"$value\""
    if [ "$stage" = restart ]; then
      mark=$data/restart
      if [ ! -e "$mark" ]; then
        # Exit once, so that Canaveral restarts the container.
        { printf '%s %s\n' "$instance" "$boot" >"$mark" && fsync "$mark" && fsync "$data"; } || refuse write-failed
        say restarting "$fields"
        sleep 30 &
        wait $!
        exit 1
      fi
      IFS=' ' read -r previous booted <"$mark" && is_id "$previous" && is_id "$booted" ||
        refuse corrupt
      fields="$fields,\"previous\":\"$previous\",\"previousBoot\":\"$booted\""
    fi
    say read "$fields"
    ;;
  *) refuse unknown-stage ;;
esac
hold 0
