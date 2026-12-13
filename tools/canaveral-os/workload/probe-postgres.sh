#!/bin/bash
# Client side of the private PostgreSQL route, outside the workload. The
# launcher supplies ./pgpass; ./postgres.receipt carries proof across a cold boot.
set -euo pipefail
set +x
umask 077
[[ $# == 1 && ( $1 == deploy || $1 == verify ) ]] || { echo 'usage: probe-postgres.sh deploy|verify' >&2; exit 2; }
stage=credentials
trap 'if (( $? != 0 )); then echo "postgres probe failed at $stage" >&2; fi' EXIT
[[ -f pgpass && ! -L pgpass && $(stat -c %a pgpass) == 600 ]] || exit 1

# This route exists only inside the private network namespace. The source and
# the recovery database have separate names and share one non-admin login.
client() {
    local db=$1
    shift
    env -i PATH="$PATH" HOME="$PWD" LC_ALL=C PGPASSFILE="$PWD/pgpass" \
        PGHOST=192.168.76.2 PGPORT=9000 PGUSER=trial PGDATABASE="$db" \
        PGCONNECT_TIMEOUT=3 PGGSSENCMODE=disable PGSSLMODE=disable \
        timeout -k 2 "${QUERY_TIMEOUT:-15}" "$@" -w 2>/dev/null
}
query() {
    client "${database:-postgres}" psql -X -q -A -t -v ON_ERROR_STOP=1 -f -
}
database=postgres
fresh() {
    local value
    read -r value </proc/sys/kernel/random/uuid
    printf '%s\n' "$value"
}
# Every query call is a new connection.
rows() {
    query <<SQL
SELECT (SELECT count(*) FROM public.canaveral_probe WHERE value = '$1'),
       (SELECT count(*) FROM public.canaveral_probe WHERE value = '$2');
SQL
}
# Writes are single attempts: an uncertain commit is never replayed.
commit() {
    query <<SQL
SET synchronous_commit = on;
INSERT INTO public.canaveral_probe (value) VALUES ('$1');
SQL
}

if [[ $1 == verify ]]; then
    stage=receipt
    uuid='[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}'
    read -r committed rolled previous < postgres.receipt
    [[ $committed =~ ^$uuid$ && $rolled =~ ^$uuid$ && $previous =~ ^[0-9]+\.[0-9]+$ ]] || exit 1
else
    # A failed deploy must not leave an earlier receipt for verify to accept.
    rm -f postgres.receipt
fi

stage=readiness
deadline=$((SECONDS + 120))
until [[ $(QUERY_TIMEOUT=5 query <<< 'SELECT 1;') == 1 ]]; do
    (( SECONDS < deadline )) || exit 1
    sleep 1
done

stage=server
server=$(query <<'SQL'
SELECT current_setting('server_version_num')::int, current_setting('fsync'),
       extract(epoch FROM pg_postmaster_start_time());
SQL
)
IFS='|' read -r version fsync started <<< "$server"
[[ $version =~ ^17[0-9]{4}$ && $fsync == on && $started =~ ^[0-9]+\.[0-9]+$ ]] || exit 1
stage=profile
[[ $(query <<'SQL'
SELECT current_user = 'trial' AND NOT rolsuper AND NOT rolcreatedb AND NOT rolcreaterole
 AND current_setting('data_checksums') = 'on'
 AND current_setting('synchronous_commit') = 'on'
 AND current_setting('full_page_writes') = 'on'
 AND current_setting('max_connections') = '10'
 AND pg_size_bytes(current_setting('shared_buffers')) = 16777216
 AND NOT pg_is_in_recovery()
FROM pg_roles WHERE rolname = current_user;
SQL
) == t ]] || exit 1
echo "PostgreSQL 17 (server_version_num $version) with fsync, checksums and a non-admin login"

compatibility() {
    stage=compatibility
    local result
    result=$(query <<'SQL'
SET TIME ZONE 'Europe/Amsterdam';
SET client_encoding = 'LATIN1';
CREATE TEMP TABLE documents (id int, body text);
CREATE INDEX documents_idx ON documents (id);
INSERT INTO documents VALUES (1, 'running tests');
SELECT current_setting('TimeZone') = 'Europe/Amsterdam' AND
       to_tsvector('english', body) @@ to_tsquery('english', 'run') FROM documents;
TRUNCATE documents;
DROP TABLE documents;
SQL
) || exit 1
    [[ $result == t ]] || exit 1
    echo 'Named time zone, LATIN1, full-text search and indexed table operations passed'
}

if [[ $1 == verify ]]; then
    stage=restart
    [[ $started != "$previous" ]] || exit 1
    stage=recovery
    [[ $(rows "$committed" "$rolled") == '1|0' ]] || exit 1
    echo 'After a server restart the committed row is present and the rolled-back row is absent'
    compatibility
    stage='write'
    again=$(fresh)
    commit "$again"
    stage='read'
    [[ $(rows "$again" "$rolled") == '1|0' ]] || exit 1
    echo 'A new committed row was read back on a new connection'
    stage=restore
    [[ -s postgres.dump && ! -L postgres.dump && $(stat -c %a postgres.dump) == 600 ]] || exit 1
    [[ $(database=restored query <<< "SELECT to_regclass('public.canaveral_probe') IS NULL;") == t ]] || exit 1
    client restored pg_restore --single-transaction --exit-on-error --no-owner --no-privileges \
        --dbname=restored < postgres.dump
    [[ $(database=restored rows "$committed" "$rolled") == '1|0' ]] || exit 1
    [[ $(database=restored rows "$again" "$rolled") == '0|0' ]] || exit 1
    echo 'Restored the original backup to a separate database without the later write'
    exit 0
fi

compatibility
stage=schema
query <<< 'CREATE TABLE IF NOT EXISTS public.canaveral_probe (value uuid PRIMARY KEY);' >/dev/null
stage='write'
committed=$(fresh)
rolled=$(fresh)
commit "$committed"
stage=rollback
inside=$(query <<SQL
BEGIN;
INSERT INTO public.canaveral_probe (value) VALUES ('$rolled');
SELECT count(*) FROM public.canaveral_probe WHERE value = '$rolled';
ROLLBACK;
SQL
)
[[ $inside == 1 ]] || exit 1
stage=reconnect
[[ $(rows "$committed" "$rolled") == '1|0' ]] || exit 1
stage=backup
client postgres pg_dump --format=custom --no-owner --no-privileges --dbname=postgres > postgres.dump
[[ -s postgres.dump ]] || exit 1
stage=receipt
printf '%s %s %s\n' "$committed" "$rolled" "$started" > postgres.receipt
echo 'On a new connection the committed row is present and the rolled-back row is absent'
