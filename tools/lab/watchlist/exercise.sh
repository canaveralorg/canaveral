#!/usr/bin/env bash
# Before the first user connects. Require a pristine, dedicated pilot.
set -euo pipefail
umask 077
marker=/etc/canaveral-lab-guest
[[ $EUID == 0 && $* == disposable-guest && $(hostname) == lima-cvl-lab-db ]]
[[ -f $marker && ! -L $marker && $(stat -c %u:%g:%a:%s "$marker") == 0:0:600:0 ]]
control() { bash /opt/canaveral-lab/source/tools/lab/watchlist/control.sh disposable-guest "$1"; }
sql() { runuser -u postgres -- psql -XAt -v ON_ERROR_STOP=1 -h /opt/cvl-watchlist/socket -d watchlist -c "$1"; }
localdb() { sqlite3 -readonly /srv/cvl-pilot/config/watchlist.sqlite "$1"; }
request() { curl --noproxy '*' -fsS --max-time 10 -H 'X-Watchlist: 1' -H 'Content-Type: application/json' "http://127.0.0.1:8096/api/$1" "${@:2}"; }
await_list() {
  local until_ready=$((SECONDS + 30))
  until request list | jq -e "$1" >/dev/null; do
    (( SECONDS < until_ready )) || exit 1
    sleep 0.5
  done
}
control check
[[ $(sql 'SHOW listen_addresses') == '' && $(sql 'SELECT count(*) FROM changes') == 0 ]]
await_list '.online and .pending == 0 and .items == []'
[[ $(localdb 'SELECT count(*) FROM outbox') == 0 ]]
before=$(cat /srv/cvl-pilot/run/running)
id=$(request items -d '{"title":"First screening"}' | jq -er '.items[0].id')
created=("$id")
await_list '.online and .pending == 0'
[[ $(sql 'SELECT count(*) FROM changes') == 1 ]]
trap 'systemctl start cvl-watchlist' EXIT
systemctl stop cvl-watchlist
await_list '.online == false'
request "items/$id" -X PATCH -d '{"watched":true}' >/dev/null
for i in {1..9}; do
  created+=("$(request items -d "{\"title\":\"Screening $i\"}" |
    jq -er --arg name "Screening $i" '.items[] | select(.title==$name) | .id')")
done
await_list '.pending == 10 and (.items|length)==10'
[[ $(localdb 'SELECT count(*) FROM outbox') == 10 ]]
echo 'Ten offline edits committed to SQLite.'
control stop
control start
[[ $(cat /srv/cvl-pilot/run/running) -gt $before ]]
await_list '.online == false and .pending == 10'
request list | jq -e --arg id "$id" 'any(.items[]; .id==$id and .watched)' >/dev/null
systemctl start cvl-watchlist
trap - EXIT
await_list '.online and .pending == 0 and (.items|length)==10'
[[ $(sql 'SELECT count(*), count(distinct event), count(distinct item) FROM changes') == '11|11|10' ]]
[[ $(sql "SELECT count(*) FROM changes WHERE body->>'watched' = 'true'") == 1 ]]
[[ $(localdb 'PRAGMA integrity_check') == ok ]]
echo 'PostgreSQL received all eleven distinct events. SQLite integrity checked.'
# Remove only the ten synthetic items, with no other writer in this guest.
for item in "${created[@]}"; do
  request "items/$item" -X DELETE >/dev/null
done
await_list '.online and .pending == 0 and .items == []'
[[ $(sql 'SELECT count(*) FROM changes') == 21 ]]
echo 'All trial items removed through the service.'
