#!/bin/sh
set -eu
umask 077

fail() { printf '%s\n' "$*" >&2; exit 1; }
identity=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)/ensure-identity
test -f "$identity" || fail 'ensure-identity is missing'
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
trap 'exit 1' HUP INT TERM
cd "$tmp"
cat > sync <<'SYNC'
#!/bin/sh
set -eu
test "$#" -eq 2 && test "$1" = -f && test "$2" = . || exit 1
test -s node.key && test -s node.pem || exit 1
: > sync.called
test ! -f sync.fail
SYNC
chmod +x sync
export PATH="$PWD:$PATH" LC_ALL=C

run_identity() {
    rm -f sync.called
    sh "$identity" "$1" >/dev/null 2>&1
}
check_identity() {
    test -f sync.called || fail 'startup skipped sync -f .'
    openssl pkey -in node.key -pubout -out key.pub
    openssl x509 -in node.pem -pubkey -noout > cert.pub
    cmp -s key.pub cert.pub || fail 'certificate and key do not match'
    openssl verify -trusted node.pem -verify_ip "$1" node.pem >/dev/null
}

first=192.0.2.10
second=192.0.2.11
run_identity "$first" || fail 'first startup failed'
check_identity "$first"
cp key.pub original.pub
cp node.pem original.pem
run_identity "$first" || fail 'same-address startup failed'
check_identity "$first"
cmp -s node.pem original.pem || fail 'same-address startup replaced certificate'
run_identity "$second" || fail 'changed-address startup failed'
check_identity "$second"
cmp -s key.pub original.pub || fail 'changed address replaced key'
cmp -s node.pem original.pem && fail 'changed address reused certificate'
rm node.key
run_identity "$second" || fail 'startup with missing key failed'
check_identity "$second"
cmp -s key.pub original.pub && fail 'missing key was not replaced'

touch sync.fail
for attempt in first retry; do
    run_identity "$first" && fail "startup ($attempt) succeeded despite sync failure"
    test -f sync.called || fail "startup ($attempt) failed before sync"
done
rm sync.fail
run_identity "$first" || fail 'startup did not recover after sync succeeded'
check_identity "$first"
