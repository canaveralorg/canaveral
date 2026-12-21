#!/usr/bin/env bash
# Compute half of the disposable DRBD + NVMe/TCP service rehearsal. The
# Mac inserts the pinned scripts below. This file alone cannot select a disk.
set -euo pipefail
umask 077
export PATH=/opt/canaveral-container-runtime/bin:/usr/sbin:/usr/bin:/sbin:/bin
fail() { echo "service guest refused: $*" >&2; exit 1; }
[[ $# == 5 && $2 =~ ^[0-9a-f]{16}$ && $3 == second &&
   $4 == disposable-lab-volume-guests && $5 =~ ^[ab]$ ]] || fail arguments
verb=$1 run=$2 owner=$5
[[ $EUID == 0 && $(hostname) == lima-cvl-lab-vol-c ]] || fail guest
marker=/etc/canaveral-lab-guest
[[ -f $marker && ! -L $marker && $(stat -c %u:%g:%a:%s "$marker") == 0:0:600:0 ]] || fail marker
# Serialize the entire compute verb with the DRBD and NVMe/TCP guards.
exec 8<"$marker"
flock -w 30 8 || fail busy
proof=/var/lib/cvl-drbd-proof
root=/srv/cvl-pilot
[[ -d $proof && $(realpath -e "$proof") == "$proof" && $(stat -c %u:%g:%a "$proof") == 0:0:700 &&
   -f $proof/id && $(cat "$proof/id") == "$run" && $(cat "$proof/mode") == service ]] || fail trial
# The service has no connection to the private deployment or its NAS. No
# externally supplied directory, device, unit name or image is accepted.
image=registry-1.docker.io/jellyfin/jellyfin@sha256:c9f6c6d162f8eedc7344a7c66fb4a2f1fe5c871322794ba477a38ca04add9405
if [[ $owner == a ]]; then generation=1; else generation=2; fi
report() {
  jq -nc --arg run "$run" --arg verb "$verb" --arg owner "$owner" --arg boot "$(cat /proc/sys/kernel/random/boot_id)" \
    --arg uptime "$(cut -d' ' -f1 /proc/uptime)" --arg result "$1" \
    '{run:$run,verb:$verb,owner:$owner,slot:"c",boot:$boot,uptime:$uptime,result:$result}'
}
private() {
  [[ -d $root && $(realpath -e "$root") == "$root" && $(stat -c %u:%g:%a "$root") == 0:0:700 &&
    -f $root/trial && ! -L $root/trial && $(cat "$root/trial") == "$run" ]] || fail root
  cd "$root"
}
stage() {
  [[ $owner == a && ! -e $root && ! -L $root && $(realpath -e /srv) == /srv ]] || fail 'existing pilot'
  [[ ! -e /sys/fs/cgroup/canaveral-pilot && -z $(ss -H -tlpn "sport = :8096") ]] || fail 'existing cgroup or listener'
  for unit in cvl-pilot-engine cvl-pilot-replica; do
    [[ $(systemctl show -p LoadState --value "$unit") == not-found ]] || fail 'existing unit'
  done
  [[ $(df -m --output=avail /srv | tail -1) -gt 5500 ]] || fail capacity
  mkdir -m 700 "$root"
  cd "$root"
  printf '%s\n' "$run" >trial
  install -m 700 /opt/canaveral-lab/target/debug/examples/directory-replica replica
  install -m 700 /opt/canaveral-lab/bin/node node
  install -m 600 /opt/canaveral-lab/source/tools/lab/media-playback.mjs media-playback.mjs
  node_path="$root/node"
  "$node_path" --check media-playback.mjs
  mkdir -m 755 media config stock stock/movies 'stock/movies/Canaveral (2026)'
  # A full-length deterministic library item without external content.
  local item='stock/movies/Canaveral (2026)/Canaveral (2026).mkv'
  ffmpeg -nostdin -loglevel error -n -f lavfi -i testsrc2=size=640x360:rate=12 \
    -f lavfi -i sine=frequency=440:sample_rate=44100 -t 20 -threads 2 -c:v libx264 -preset veryfast \
    -pix_fmt yuv420p -g 24 -crf 27 -c:a aac -b:a 64k sample.mkv
  ffmpeg -nostdin -loglevel error -n -stream_loop 92 -i sample.mkv -c copy "$item"
  rm sample.mkv
  [[ $(stat -c %s "$item") -gt 33554432 ]] || fail 'sample too small'
  chmod 0444 "$item"
  mount --bind stock media
  mount -o remount,bind,ro,nosuid,nodev,noexec media
  local replica_sha media_sha
  replica_sha=$(sha256sum replica | cut -d' ' -f1)
  media_sha=$(sha256sum media-playback.mjs | cut -d' ' -f1)
  report staged | jq -c --arg replica "$replica_sha" --arg media "$media_sha" \
    '. + {replica_sha256:$replica,media_sha256:$media}'
}
pilot() {
  bash -s -- disposable-guest "$@" <<'PILOT'
# DIRECTORY_REPLICA
PILOT
}
check_device() {
  bash -s -- check-attach "$run" second disposable-lab-volume-guests "$owner" <<'EXPORT'
# VOLUME_EXPORT
EXPORT
}
identify() {
  local attachment node
  attachment=$(check_device)
  node=$(jq -er --arg run "$run" --arg owner "$owner" '
    select(.ok == true and .result == "attached" and .run == $run and .slot == "c" and
      .verb == "check-attach" and .owner == $owner) | .device' <<<"$attachment")
  [[ $node =~ ^nvme[0-9]+n[0-9]+$ && -b /dev/$node && ! -L /dev/$node ]] || fail namespace
  device=/dev/$node
  local size
  size=$(blockdev --getsize64 "$device")
  [[ $size -gt 3000000000 && $size -lt 3221225472 && $(blockdev --getro "$device") == 0 ]] || fail geometry
  [[ -z $(ls -A "/sys/block/$node/holders") ]] || fail held
}
mounted() {
  identify
  [[ $(findmnt -rnM "$root/config" -o SOURCE) == "$device" &&
     $(findmnt -rnM "$root/config" -o FSTYPE) == ext4 &&
     $(findmnt -rnM "$root/config" -o UUID) == "$(cat filesystem)" ]] || fail mount
  [[ $(stat -c %u:%g:%a config) == 65534:65534:700 ]] || fail owner
}
mount_volume() {
  identify
  [[ ! -e run/running && ! -e run/stop && -d config && ! -L config && -z $(ls -A config) ]] || fail 'config or replica busy'
  if mountpoint -q config || findmnt -rnS "$device" >/dev/null; then fail busy; fi
  if [[ $owner == a ]]; then
    # Both storage nodes have already checked every byte of the new files.
    # Require blank initial bytes and no existing signature on the exact
    # namespace too. A partial format must never cause a second format.
    [[ ! -e filesystem && ! -L filesystem && ! -e run ]] || fail reused
    local signatures uuid
    signatures=$(wipefs --no-act --noheadings "$device")
    [[ -z $signatures ]] || fail 'existing signature'
    cmp -n 8388608 "$device" /dev/zero || fail 'non-empty volume'
    uuid=$(cat /proc/sys/kernel/random/uuid)
    (set -C; echo "$uuid" >filesystem)
    mkfs.ext4 -q -U "$uuid" -E nodiscard,lazy_itable_init=0,lazy_journal_init=0 -m 0 "$device"
  else
    [[ -f filesystem && -f run/closed-1 && ! -e run/closed-2 && -f private/view ]] || fail 'first workload incomplete'
    e2fsck -fn "$device" >&2
  fi
  [[ $(blkid -p -s TYPE -o value "$device") == ext4 && $(blkid -p -s UUID -o value "$device") == "$(cat filesystem)" ]] ||
    fail 'different filesystem'
  mount -t ext4 -o rw,nodev,nosuid,noexec "$device" config
  if [[ $owner == a ]]; then
    chown 65534:65534 config
    chmod 0700 config
  fi
  mounted
  if [[ $owner == a ]]; then pilot prepare attached; fi
  report mounted
}
idle() {
  [[ ! -e run/running && ! -e run/stop && -e run/closed-$generation ]] || fail 'missing replica destruction proof'
  if systemctl is-active --quiet cvl-pilot-replica.service; then fail 'service still running'; fi
  local inventory
  inventory=$(ctr --address "$root/run/containerd.sock" --timeout 5s \
    --namespace org-00000000000000000000000000000001 tasks ls -q)
  [[ -z $inventory ]] || fail 'workload remains'
}
media() {
  local pid
  [[ $(cat run/running) == "$generation" ]] || fail 'unexpected generation'
  pid=$(pilot task)
  grep -q '^0::/canaveral-pilot/r-' "/proc/$pid/cgroup" || fail 'unexpected task cgroup'
  nsenter -t "$pid" -n "$root/node" "$root/media-playback.mjs" "$1" disposable-guest
}
verify_guest() {
  local pid
  pid=$(pilot task)
  [[ $(cat run/running) == "$generation" && $(cat "task-$generation") == "$pid" ]] || fail 'task or generation changed'
  [[ $(stat -Lc %d:%i "/proc/$pid/root/config") == "$(stat -c %d:%i config)" ]] || fail 'wrong configuration directory'
  [[ $(stat -Lc %d:%i "/proc/$pid/root/media") == "$(stat -c %d:%i media)" ]] || fail 'wrong media directory'
  [[ $(awk '/^Uid:/ {print $2}' "/proc/$pid/status") == 65534 ]] || fail 'unexpected task identity'
  awk '$5=="/media" && $6 ~ /^ro,/ {media++}
       $5=="/config" && $6 ~ /^rw,/ {config++}
       $5=="/" && $6 ~ /^ro,/ {root++}
       END {exit !(media==1 && config==1 && root==1)}' "/proc/$pid/mountinfo" || fail 'unexpected task mounts'
}
start() {
  mounted
  [[ ! -e task-$generation && ! -e run/closed-$generation ]] || fail 'generation already used'
  pilot start "$generation" "$image"
  pilot task >"task-$generation"
  verify_guest
  if [[ $owner == a ]]; then
    media init >&2
    media movies >&2
    local until_scanned=$((SECONDS+240))
    until [[ $(media status) == 'health=Healthy admin=verified movies=1 episodes=0' ]]; do
      (( SECONDS < until_scanned )) || fail 'library incomplete'
      sleep 3
    done
  else
    [[ $(media status) == 'health=Healthy admin=verified movies=1 episodes=0' ]] || fail 'missing library'
  fi
  verify_guest
  report healthy
}
stop() {
  mounted
  verify_guest
  pilot stop
  idle
  sync -f config
  umount config
  if mountpoint -q config || findmnt -rnS "$device" >/dev/null; then fail mounted; fi
  report unmounted
}
retire() {
  [[ $owner == b && -f run/closed-1 && -f run/closed-2 && -f private/view ]] || fail 'incomplete retirement evidence'
  idle
  [[ -z $(ls -A /sys/class/nvme) && -z $(ls -A config) ]] || fail 'namespace or config remains'
  if mountpoint -q config; then fail 'still mounted'; fi
  local pid proc=/opt/canaveral-container-runtime/bin/containerd
  pid=$(systemctl show -p MainPID --value cvl-pilot-engine.service)
  [[ $pid =~ ^[1-9][0-9]*$ && $(readlink "/proc/$pid/exe") == "$proc" ]] || fail 'engine identity changed'
  systemctl stop cvl-pilot-engine.service
  if [[ -d /proc/$pid ]]; then fail 'engine still present'; fi
  # The only local writable mounts are the image cache and transcodes.
  local path loop
  for path in images cache; do
    loop=$(findmnt -rnM "$root/$path" -o SOURCE)
    [[ $loop =~ ^/dev/loop[0-9]+$ && $(losetup -ln -O BACK-FILE "$loop") == "$root/$path.ext4" ]] || fail 'foreign mount'
    umount "$path"
  done
  [[ $(stat -c %d:%i stock) == "$(stat -c %d:%i media)" ]] || fail 'media binding changed'
  umount media
  local mounts
  mounts=$(findmnt -rn -o TARGET)
  if grep -Eq '^/srv/cvl-pilot(/|$)' <<<"$mounts"; then fail 'unexpected mount'; fi
  [[ -z $(losetup -j "$root/images.ext4") && -z $(losetup -j "$root/cache.ext4") ]] || fail 'loop devices remain'
  rmdir /sys/fs/cgroup/canaveral-pilot
  # This is the generated-media guest only. Preserve the guard and never
  # traverse or clean an unrecognised directory.
  rmdir config images cache media
  rm -- replica node media-playback.mjs config.toml cache.ext4 images.ext4 task-1 task-2 filesystem
  for path in run journal private stock staging; do
    [[ -d $path && ! -L $path && $(realpath -e "$path") == "$root/$path" ]] || fail 'unexpected state directory'
    find "$path" -xdev -depth -delete
  done
  [[ $(ls -A) == trial ]] || fail 'unexpected files'
  rm -- trial
  cd /
  rmdir "$root"
  report clean
}
if [[ $verb == stage ]]; then stage; exit; fi
private
case $verb in
  mount) mount_volume ;;
  start) start ;;
  probe)
    mounted
    verify_guest
    if [[ $owner == a ]]; then media play >&2; else media resume >&2; fi
    media transcode >&2
    sync -f config
    verify_guest
    report played ;;
  verify)
    mounted; verify_guest
    [[ $(media status) == 'health=Healthy admin=verified movies=1 episodes=0' ]] || fail 'expected library unavailable'
    report healthy ;;
  stop) stop ;;
  retire) retire ;;
  *) fail operation ;;
esac
