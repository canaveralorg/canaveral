#!/bin/bash
# Debian 13 ARM64 builder only. Never install or start a system PostgreSQL service.
set -euo pipefail
set +x
umask 077
export LC_ALL=C
tools=/usr/lib/postgresql/17/bin
[[ $EUID != 0 && $(uname -m) == aarch64 && -x $tools/psql ]]
if [[ $1 == build ]]; then
    out=$(realpath "$2")
    stage=$(mktemp -d "$out/pg-build.XXXXXXXX")
    trap 'rm -rf -- "$stage"' EXIT
    cd "$stage"
    # Use the builder's signed Debian package indexes. The registry pins the
    # resulting layer, including the shared libraries from this same builder.
    version=$(dpkg-query -W -f='${Version}' postgresql-client-17)
    apt-get download "postgresql-17=$version"
    dpkg-deb -x postgresql-17_*_arm64.deb package
    pg=package$tools/postgres
    "$pg" --version
    install -D -m755 "$pg" "root$tools/postgres"
    # Keep core encodings, dictionaries and named time zones. Optional
    # extensions and LLVM are outside this small server profile.
    modules=package/usr/lib/postgresql/17/lib
    install -m644 -Dt root/usr/lib/postgresql/17/lib "$modules"/{plpgsql,dict_snowball,*_and_*}.so
    mkdir -p root/usr/share/postgresql/17
    cp -R package/usr/share/postgresql/17/{timezonesets,tsearch_data} root/usr/share/postgresql/17/
    mkdir root/usr/share/zoneinfo
    for zone in /usr/share/zoneinfo/*; do
        case ${zone##*/} in posix|right|localtime) continue ;; esac
        cp -RL "$zone" root/usr/share/zoneinfo/
    done
    ldd "$pg" > libraries
    if grep -q 'not found' libraries; then echo 'Missing PostgreSQL runtime libraries' >&2; exit 1; fi
    while read -r lib; do
        [[ $lib == /lib/* || $lib == /usr/lib/* ]]
        install -D -m755 "$lib" "root$lib"
    done < <(awk '$3 ~ /^\// {print $3} $1 ~ /^\// {print $1}' libraries)
    # Debian paths are absolute. No database or credentials go into this image.
    tar -C root --format=ustar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner \
        --mode='u+rwX,go+rX,go-w' -cf postgres lib usr
    mv -T postgres "$out/postgres"
    mv -T postgresql-17_*_arm64.deb "$out/postgres.deb"
    exit
fi
[[ $1 == init && $# == 2 && ! -e data.raw && ! -e pgpass ]]
dpkg-deb -x "$2/postgres.deb" pg-tools
bin=$PWD/pg-tools$tools
mkdir data
pgdata=$PWD/data/pgdata
"$bin/initdb" -D "$pgdata" -U canaveral_admin --auth-local=peer --auth-host=scram-sha-256 \
    --no-locale --encoding=UTF8 --data-checksums --set=timezone=UTC --set=log_timezone=UTC >/dev/null
# Create a non-admin login offline, with its own random password. The only
# network access is via the private lab route. No admin login over TCP.
password=$(openssl rand -hex 32)
printf '192.168.76.2:9000:%s:trial:%s\n' postgres "$password" >pgpass
printf '192.168.76.2:9000:%s:trial:%s\n' restored "$password" >>pgpass
"$bin/postgres" --single -D "$pgdata" -c exit_on_error=on -c password_encryption=scram-sha-256 \
    postgres >/dev/null 2>&1 <<SQL
CREATE ROLE trial LOGIN PASSWORD '$password';
GRANT CREATE ON SCHEMA public TO trial;
CREATE DATABASE restored OWNER trial;
SQL
unset password
# This isolated installation's first node owns the first project /26.
printf '%s\n' 'host postgres,restored trial 10.128.0.0/26 scram-sha-256' >"$pgdata/pg_hba.conf"
install -m755 "$bin/pg_controldata" disk/pg_controldata
truncate -s 512M data.raw
# Only change ownership inside the disposable ext4 image.
fakeroot bash -ec '
    chown -R 65534:65534 data
    /usr/sbin/mkfs.ext4 -q -U "$1" -L cnv-data -d data data.raw
' pg "$(cat disk/data.uuid)"
echo 'Initialized PostgreSQL 17 with checksums and a private application login'
