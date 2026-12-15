#!/usr/bin/env bash
# Sign the macOS release binaries with a Developer ID Application certificate
# and notarise them. The sign-macos job of the release candidate workflow runs
# this before `cli.mjs describe`, which then records `developer-id`. See
# docs/core/releasing.md.
#
#   script/release/sign-macos.sh <binary>...
#
# It reads the credentials from the environment and never prints them:
#   MACOS_DEVELOPER_ID_P12       the certificate and key, PKCS#12, base64
#   MACOS_DEVELOPER_ID_PASSWORD  the password of the PKCS#12 file
#   NOTARY_KEY_P8                App Store Connect API key, the .p8 text
#   NOTARY_KEY_ID                its key id
#   NOTARY_ISSUER                its issuer id
#
# SECURITY_BIN, CODESIGN_BIN, XCRUN_BIN and DITTO_BIN replace the tools, for
# the test. Bare Mach-O binaries cannot be stapled, so Gatekeeper checks the
# notarisation online the first time a binary runs.
set -euo pipefail

SECURITY_BIN=${SECURITY_BIN:-/usr/bin/security}
CODESIGN_BIN=${CODESIGN_BIN:-/usr/bin/codesign}
XCRUN_BIN=${XCRUN_BIN:-/usr/bin/xcrun}
DITTO_BIN=${DITTO_BIN:-/usr/bin/ditto}

fail() {
  printf 'sign-macos.sh: %s\n' "$*" >&2
  exit 1
}

[ $# -ge 1 ] || fail 'Usage: sign-macos.sh <binary>...'
missing=()
for name in MACOS_DEVELOPER_ID_P12 MACOS_DEVELOPER_ID_PASSWORD NOTARY_KEY_P8 NOTARY_KEY_ID NOTARY_ISSUER; do
  [ -n "${!name:-}" ] || missing+=("$name")
done
[ ${#missing[@]} -eq 0 ] || fail "Missing ${missing[*]}. Add them to the release-signing environment."
for binary in "$@"; do
  [ -f "$binary" ] || fail "No binary at $binary."
done

umask 077
work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/sign-macos.XXXXXX")
keychain=$work/signing.keychain-db
cleanup() {
  "$SECURITY_BIN" delete-keychain "$keychain" > /dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

# A temporary keychain with a random password holds the certificate for this run only.
keychain_password=$(LC_ALL=C tr -dc 'A-Za-z0-9' < /dev/urandom | head -c 32 || true)
[ ${#keychain_password} -eq 32 ] || fail 'Could not make a keychain password.'
printf '%s' "$MACOS_DEVELOPER_ID_P12" | base64 --decode > "$work/developer-id.p12" ||
  fail 'MACOS_DEVELOPER_ID_P12 is not base64.'
printf '%s\n' "$NOTARY_KEY_P8" > "$work/notary.p8"

"$SECURITY_BIN" create-keychain -p "$keychain_password" "$keychain"
"$SECURITY_BIN" set-keychain-settings -lut 3600 "$keychain"
"$SECURITY_BIN" unlock-keychain -p "$keychain_password" "$keychain"
"$SECURITY_BIN" import "$work/developer-id.p12" -k "$keychain" -f pkcs12 \
  -P "$MACOS_DEVELOPER_ID_PASSWORD" -T "$CODESIGN_BIN" > /dev/null
"$SECURITY_BIN" set-key-partition-list -S apple-tool:,apple: -s -k "$keychain_password" "$keychain" > /dev/null
identity=$("$SECURITY_BIN" find-identity -v -p codesigning "$keychain" |
  awk '/"Developer ID Application: / { print $2; exit }')
[ -n "$identity" ] || fail 'The certificate holds no Developer ID Application identity.'

# Hardened runtime and a secure timestamp, both required for notarisation.
"$CODESIGN_BIN" --force --options runtime --timestamp --keychain "$keychain" --sign "$identity" "$@"
for binary in "$@"; do
  "$CODESIGN_BIN" --verify --strict --verbose=2 "$binary"
done

mkdir "$work/notarise"
cp "$@" "$work/notarise/"
"$DITTO_BIN" -c -k "$work/notarise" "$work/canaveral-macos.zip"
"$XCRUN_BIN" notarytool submit "$work/canaveral-macos.zip" --key "$work/notary.p8" \
  --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER" --wait --output-format json > "$work/notary.json" ||
  fail 'notarytool submit failed.'
status=$(sed -n 's/.*"status"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$work/notary.json" | head -n 1)
[ "$status" = Accepted ] ||
  fail "Notarisation ended with status ${status:-unknown}, not Accepted. Read the log with xcrun notarytool log."
echo "Signed with Developer ID and notarised: $*"
