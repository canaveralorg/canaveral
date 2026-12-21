#!/usr/bin/env bash
# A private single-project acceptance test. Only use in the dedicated lab guest.
set -euo pipefail
umask 077
export PATH=/opt/canaveral-lab/bin:/usr/sbin:/usr/bin:/sbin:/bin
marker=/etc/canaveral-lab-guest
[[ $EUID == 0 && $# == 2 && $1 == disposable-guest && $(hostname) == lima-cvl-lab-db ]]
[[ -f $marker && ! -L $marker && $(stat -c %u:%g:%a:%s "$marker") == 0:0:600:0 ]]
exec 8<"$marker"
flock -w 10 8

state=/var/lib/cvl-watchlist-control
bin=/opt/canaveral-lab/target/debug
src=/opt/canaveral-lab/source/tools/lab
image=registry-1.docker.io/library/node@sha256:d7c0d0e26a08caae4633b9be54935402065f0fa12746fbeabc4ce59a2e19c365
api=http://127.0.0.1:18088
cli() { "$state/canaveral" --output json --api "$api" --session-file "$state/session" "$@"; }
uuid() { cat /proc/sys/kernel/random/uuid; }
db() { cli database --organisation "$org" --project "$project" "$@"; }
app() { cli permanent --organisation "$org" --project "$project" service "$@"; }
pilot() { bash "$src/directory-replica.sh" disposable-guest "$@"; }

if [[ $2 == init ]]; then
  mkdir -m 700 "$state"
  cd "$state"
  install -m 700 "$bin"/{canaveral,canaverald} .
  echo '{}' >config.json
  systemd-run --quiet --collect --unit=cvl-watchlist-control -p UMask=0077 \
    -E "HOME=$state" -p StandardOutput=null -p StandardError=journal "$state/canaverald" --output json serve --bind 127.0.0.1:18088 \
    --config "$state/config.json" --state-dir "$state/state" --runtime-dir "$state/run" --control true --host false
  until [[ -s state/operator-setup.token ]] && curl --noproxy '*' -s -o /dev/null "$api"; do
    (( SECONDS < 60 )) || exit 1
    sleep 0.25
  done
  openssl rand -base64 36 >password
  account=$(cli setup --credential-file state/operator-setup.token --password-file password \
    --display-name "Watchlist pilot" | jq -er .id)
  echo "$account" >account
  cli login "$account" --password-file password >/dev/null
  org=$(uuid) project=$(uuid) service=$(uuid) pg=$(uuid) localdb=$(uuid) node=$(uuid)
  printf '%s\n' "$org $project $service $pg $localdb" >identities
  cli org create watchlist --id "$org" --self-owner >/dev/null
  cli project --organisation "$org" create screening-room --id "$project" >/dev/null
  jq -n --arg node "$node" '
    {schemaVersion:1,name:"screening-room",workload:{kind:"service",config:{
     architecture:"aarch64",replicas:1,containers:[{name:"server",image:{id:$node},
     command:["/usr/local/bin/node"],args:["/media/app.mjs"],
     resources:{cpuMillicores:250,memoryBytes:268435456,diskBytes:67108864,gpuMemoryBytes:0},
     ports:[{name:"http",port:8096}],healthCheck:null,
     restartPolicy:"never",volumes:[],secrets:[]}]}}}' >spec.json
  app create "$service" --spec "$state/spec.json" >/dev/null
  db create "$pg" --name library --engine postgresql >/dev/null
  db create "$localdb" --name queue --engine sqlite >/dev/null
  for id in "$pg" "$localdb"; do
    db connect "$id" --version 1 --service "$service" >/dev/null
  done
  echo 'Created the service and both database bindings.'
  exit
fi
[[ $(realpath -e "$state") == "$state" && $(stat -c %u:%g:%a "$state") == 0:0:700 ]]
cd "$state"
read -r org project service pg localdb <identities
verify() {
  cmp -s identities prepared || [[ ! -e prepared ]] || return 1
  app show "$service" | jq -e --arg id "$service" --slurpfile spec spec.json \
    '.id==$id and .spec==$spec[0] and .state=="desired"' >/dev/null || return 1
  db list | jq -e --arg pg "$pg" --arg localdb "$localdb" --arg service "$service" '
    .nextCursor==null and (.items|length)==2 and
    all(.items[]; .serviceId==$service) and
    any(.items[]; .id==$pg and .spec=={name:"library",engine:"postgresql"}) and
    any(.items[]; .id==$localdb and .spec=={name:"queue",engine:"sqlite"})' >/dev/null
}
start() {
  cmp -s identities prepared
  verify
  local generation=0
  if [[ -f generation ]]; then generation=$(cat generation); fi
  [[ $generation =~ ^[0-9]{1,8}$ ]]
  ((generation+=1))
  echo "$generation" >generation
  pilot start "$generation" "$image"
  if ! verify || ! pilot listen; then pilot stop; exit 1; fi
  echo "Ready on guest loopback, generation $generation."
}

# Check the actual service and both bindings before admitting a generation.
# On any mismatch or read failure, contain the task through its owner. A
# missing control reply never permits a new launch or a disk replacement.
reconcile() {
  local running=/srv/cvl-pilot/run/running
  if verify; then
    if [[ ! -f $running ]]; then start; fi
  elif [[ -f $running ]]; then
    pilot stop
  fi
}
case $2 in
  login) cli login "$(cat account)" --password-file password >/dev/null ;;
  check) verify; echo 'Both bindings match the service.' ;;
  prepare)
    verify
    bash "$src/watchlist/setup.sh" disposable-guest
    pilot prepare local
    cp identities prepared
    ;;
  start) start ;;
  reconcile) reconcile ;;
  watch)
    # Keep the root worker independent of future source syncs in the guest.
    verify
    cmp -s identities prepared
    mkdir -m 700 worker
    install -m 700 "$src/directory-replica.sh" worker/
    install -m 700 "$src/watchlist/control.sh" worker/
    systemd-run --quiet --unit=cvl-watchlist-bindings --on-active=1s --on-unit-inactive=15s \
      --timer-property=AccuracySec=1s -E "HOME=$state" --working-directory="$state" \
      /bin/bash "$state/worker/control.sh" disposable-guest tick
    ;;
  tick)
    src=$state/worker
    reconcile
    ;;
  disconnect)
    verify
    version=$(db show "$pg" | jq -er .version)
    db disconnect "$pg" --version "$version" >/dev/null
    ;;
  connect)
    version=$(db show "$pg" | jq -er 'select(.serviceId==null) | .version')
    db connect "$pg" --version "$version" --service "$service" >/dev/null
    ;;
  stop) pilot stop ;;
  *) exit 2 ;;
esac
