#!/usr/bin/env bash
# Run only in a dedicated Linux guest. A separate, non-recursive read-only
# mount at media is required. Never create it, scan it or change its owner.
set -euo pipefail
umask 077
export PATH=/opt/canaveral-container-runtime/bin:/usr/sbin:/usr/bin:/sbin:/bin
root=/srv/cvl-pilot
engine=/opt/canaveral-container-runtime
group=/sys/fs/cgroup/canaveral-pilot
namespace=org-00000000000000000000000000000001
service=cvl-pilot
marker=/etc/canaveral-lab-guest
guard() {
  [[ $EUID -eq 0 && $# -eq 1 && $1 == disposable-guest ]]
  [[ $(hostname) == lima-cvl-lab-jf || $(hostname) == lima-cvl-lab-vol-c || $(hostname) == lima-cvl-lab-db ]]
  [[ -f $marker && ! -L $marker && $(stat -c %u:%g:%a:%s "$marker") == 0:0:600:0 ]]
  [[ -d $root && $(realpath -e "$root") == "$root" && $(stat -c %u:%g:%a "$root") == 0:0:700 ]]
  cd "$root"
}

mount_flags() {
  local flags flag
  flags=$(findmnt -rnM "$root/$1" -o VFS-OPTIONS)
  for flag in "$2" nosuid nodev noexec; do
    [[ ,$flags, == *,"$flag",* ]] || { echo "Missing mount flag on $1." >&2; exit 1; }
  done
}

# These files are reserved for this lab. An existing image is never formatted,
# even if the previous setup failed between creating and mounting the file.
new_disk() {
  [[ ! -e $1.ext4 && ! -L $1.ext4 && ! -e $1 && ! -L $1 ]]
  mkdir "$1"
  (set -o noclobber; : >"$1.ext4")
  truncate -s "$2" "$1.ext4"
  mkfs.ext4 -q -m 0 "$1.ext4"
  mount -o "loop,nodev,nosuid,$3" "$1.ext4" "$1"
}

prepare() {
  [[ ! -e journal && ! -e config.toml && ! -e run && ! -e $group ]]
  mount_flags media ro
  (cd "$engine"; sha256sum --quiet --check binaries.sha256)
  if [[ $1 == local ]]; then
    new_disk config 3G noexec
    chown 65534:65534 config
    chmod 0700 config
  elif [[ $1 == attached ]]; then
    # Operator supplies an already formatted, single-writer filesystem.
    # Never format or chown an external volume.
    mount_flags config rw
    [[ $(stat -c %u:%g:%a config) == 65534:65534:700 ]]
  else
    exit 2
  fi
  new_disk images 8G exec
  chmod 0700 images
  # Jellyfin requires at least 2 GiB free in the cache. Use a separate,
  # bounded filesystem so transcodes never compete with the resident set.
  new_disk cache 4G noexec
  chown 65534:65534 cache
  chmod 0700 cache
  mkdir -m 700 journal run staging
  mkdir "$group"
  cat >config.toml <<CONFIG
version = 3
root = "$root/images"
state = "$root/run/engine"
disabled_plugins = ["io.containerd.cri.v1.images", "io.containerd.cri.v1.runtime", "io.containerd.nri.v1.nri"]
[grpc]
  address = "$root/run/containerd.sock"
CONFIG
  systemd-run --quiet --unit="$service-engine" --collect -p UMask=0022 \
    -E "PATH=$PATH" "$engine/bin/containerd" --config "$root/config.toml"
  local until_ready=$((SECONDS+30))
  until ctr --address "$root/run/containerd.sock" --timeout 2s version >/dev/null 2>&1; do
    (( SECONDS < until_ready )) || exit 1
    sleep 0.25
  done
  chmod 0600 run/containerd.sock
}

task() {
  ctr --address "$root/run/containerd.sock" --timeout 5s --namespace "$namespace" tasks ls |
    awk 'NR > 1 {n++; if ($1 ~ /^cvl-[0-9a-f]+$/ && $2 ~ /^[1-9][0-9]*$/ && $3 == "RUNNING") pid=$2}
         END {if(n != 1 || pid == "") exit 1; print pid}'
}

# Ask the runtime owner to contain its own task, including while it is
# still pulling or starting. Killing the parent could strand a live task.
cancel_start() {
  local generation=$1
  [[ $generation =~ ^[1-9][0-9]{0,8}$ ]] || return 1
  if [[ ! -e run/closed-$generation ]]; then
    mkdir "run/cancel-$generation" || [[ -d run/cancel-$generation ]]
    echo "Launch cancelled. Confirm the owner and task have stopped before releasing storage." >&2
  fi
}

start() {
  local generation=$1 image=$2
  [[ $generation =~ ^[1-9][0-9]{0,8}$ && $image =~ ^[a-z0-9./_-]+@sha256:[a-f0-9]{64}$ ]] || return 1
  [[ ! -e run/stop && ! -e run/running && ! -e run/closed-$generation && ! -e run/cancel-$generation ]] || return 1
  mount_flags config rw
  mount_flags cache rw
  mount_flags media ro
  mountpoint -q images
  [[ $(findmnt -rnM "$root/cache" -o FSTYPE) == ext4 ]]
  [[ $(stat -c %u:%g:%a replica) == 0:0:700 && ! -L replica ]]
  systemd-run --quiet --unit="$service-replica" --collect -p UMask=0077 \
    "$root/replica" serve "$generation" "$image"
  # shellcheck disable=SC2064 # Capture the validated number while start still owns it.
  trap "cancel_start $generation" EXIT
  local deadline=$((SECONDS+420))
  until [[ -f run/running ]]; do
    systemctl is-active --quiet "$service-replica" && (( SECONDS < deadline )) || exit 1
    sleep 0.5
  done
  [[ $(cat run/running) == "$generation" ]]
  # Inventory can say Running while Jellyfin is still migrating or its
  # startup check is failing. Readiness is an HTTP result on this task.
  local pid
  pid=$(task)
  grep -q '^0::/canaveral-pilot/r-' "/proc/$pid/cgroup"
  nsenter -t "$pid" -n ip link set lo up
  until healthy "$pid"; do
    [[ -f run/running && $(task) == "$pid" ]] && (( SECONDS < deadline )) || exit 1
    sleep 1
  done
  trap - EXIT
}

healthy() {
  local body
  body=$(nsenter -t "$1" -n curl --noproxy '*' -fs --max-time 4 http://127.0.0.1:8096/health) || return 1
  [[ $body == Healthy && $(task) == "$1" ]]
}

# The socket lives on the guest's loopback. Only the proxy joins the private
# network namespace of the one running task. No veth, route or public port.
listen() {
  local pid
  [[ -f run/running ]]
  pid=$(task)
  grep -q '^0::/canaveral-pilot/r-' "/proc/$pid/cgroup"
  healthy "$pid"
  [[ -z $(ss -H -tlpn "sport = :8096") ]]
  systemd-run --quiet --collect --unit="$service-http" --socket-property=ListenStream=127.0.0.1:8096 \
    -p "NetworkNamespacePath=/proc/$pid/ns/net" -p DynamicUser=yes -p NoNewPrivileges=yes \
    /usr/lib/systemd/systemd-socket-proxyd 127.0.0.1:8096
  [[ $(curl --noproxy '*' -fsS --max-time 8 http://127.0.0.1:8096/health) == Healthy ]]
}

stop() {
  [[ -f run/running && ! -e run/stop ]]
  local generation until_closed=$((SECONDS+90))
  generation=$(cat run/running)
  [[ $generation =~ ^[1-9][0-9]{0,8}$ ]]
  if systemctl is-active --quiet "$service-http.socket"; then systemctl stop "$service-http.socket"; fi
  if systemctl is-active --quiet "$service-http.service"; then systemctl stop "$service-http.service"; fi
  mkdir run/stop
  until [[ -f run/closed-$generation ]]; do
    (( SECONDS < until_closed )) || exit 1
    sleep 0.25
  done
  [[ ! -e run/running && ! -e run/stop ]]
}

guard "${1-}"
shift
case "$*" in
  'prepare local'|'prepare attached') prepare "$2" ;;
  'start '*) [[ $# == 3 ]]; start "$2" "$3" ;;
  listen) listen ;;
  stop) stop ;;
  task) task ;;
  *) echo 'Expected prepare local|attached, start GENERATION IMAGE, listen, task or stop.' >&2; exit 2 ;;
esac
