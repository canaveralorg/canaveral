#!/usr/bin/env bash
# A fresh, dedicated, single-tenant Linux lab guest. No credentials in argv.
set -euo pipefail
umask 022
export PATH=/opt/canaveral-lab/bin:/usr/sbin:/usr/bin:/sbin:/bin
marker=/etc/canaveral-lab-guest
[[ $EUID == 0 && $* == disposable-guest && $(hostname) == lima-cvl-lab-db ]]
[[ -f $marker && ! -L $marker && $(stat -c %u:%g:%a:%s "$marker") == 0:0:600:0 ]]
[[ $(id -nu 65534) == nobody && -z $(pg_lsclusters -h) ]]
root=/srv/cvl-pilot
app=/opt/cvl-watchlist
pg=/usr/lib/postgresql/16/bin
data=/var/lib/postgresql/cvl-watchlist
unit=/run/systemd/system/cvl-watchlist.service
src=/opt/canaveral-lab/source/tools/lab/watchlist
for path in "$root" "$app" "$data" "$unit"; do
  [[ ! -e $path && ! -L $path ]] || exit 1
done
mkdir -m 700 "$root"
install -m 700 /opt/canaveral-lab/target/debug/examples/directory-replica "$root/replica"
mkdir -m 755 "$app" "$root/media"
install -m 644 "$src"/{index.html,app.mjs,api.mjs,store.mjs,package.json,package-lock.json} "$app"
npm --prefix "$app" ci --omit=dev --ignore-scripts --no-audit --no-fund
install -d -o postgres -g postgres -m 755 "$app/socket"
mount --bind "$app" "$root/media"
mount -o remount,bind,ro,noexec,nodev,nosuid "$root/media"

# Keep PostgreSQL on its own bounded filesystem. The pilot owner creates
# the independent SQLite filesystem at config on prepare.
mkdir -m 700 "$data"
(umask 077; set -C; : >"$root/database.ext4")
truncate -s 2G "$root/database.ext4"
mkfs.ext4 -qm 0 "$root/database.ext4"
mount -o loop,nodev,nosuid,noexec "$root/database.ext4" "$data"
chown postgres:postgres "$data"
chmod 700 "$data"
runuser -u postgres -- "$pg/initdb" -D "$data/pg" --auth-local=peer --auth-host=reject --locale=C --encoding=UTF8
printf '%s\n' 'local all postgres peer' 'local watchlist watchlist peer map=app' > "$data/pg/pg_hba.conf"
echo 'app nobody watchlist' > "$data/pg/pg_ident.conf"
cat >> "$data/pg/postgresql.conf" <<SQL
listen_addresses = ''
unix_socket_directories = '$app/socket'
SQL
cat > "$unit" <<UNIT
[Unit]
ConditionPathIsMountPoint=$data
[Service]
User=postgres
ExecStart=$pg/postgres -D $data/pg
KillSignal=SIGINT
Restart=on-failure
UNIT
systemctl daemon-reload
systemctl start cvl-watchlist
until "$pg/pg_isready" -h "$app/socket" -U postgres -q; do
  (( SECONDS < 90 )) || exit 1
  sleep 0.2
done
admin() { runuser -u postgres -- "$pg/psql" -X -h "$app/socket" -v ON_ERROR_STOP=1 "$@"; }
admin -c 'CREATE ROLE watchlist LOGIN'
admin -c 'CREATE DATABASE watchlist'
admin -d watchlist < "$src/schema.sql"
setpriv --reuid=65534 --regid=65534 --clear-groups "$pg/psql" -X -h "$app/socket" -U watchlist -d watchlist -c 'SELECT count(*) FROM changes'
