#!/usr/bin/env bash
# Sign and notarise staged release binaries in the macOS Keychain session.
#
#   tools/release/sign-macos.sh <canaverald> <canaveral>
#
# MACOS_SIGNING_IDENTITY is the SHA-1 fingerprint of a Developer ID Application
# identity. MACOS_NOTARY_PROFILE is a stored notarytool Keychain profile.
# MACOS_SIGNING_KEYCHAIN and MACOS_NOTARY_KEYCHAIN optionally select Keychains
# for those lookups. The caller makes the Keychains accessible before running.
# Signing changes the input files in place. Bare Mach-O binaries cannot be stapled.
set -euo pipefail

SECURITY_BIN=${SECURITY_BIN:-/usr/bin/security}
CODESIGN_BIN=${CODESIGN_BIN:-/usr/bin/codesign}
XCRUN_BIN=${XCRUN_BIN:-/usr/bin/xcrun}
DITTO_BIN=${DITTO_BIN:-/usr/bin/ditto}

fail() {
  printf 'sign-macos.sh: %s\n' "$*" >&2
  exit 1
}

[ $# -eq 2 ] || fail 'Usage: sign-macos.sh <canaverald> <canaveral>'
case "${1##*/}:${2##*/}" in
  canaverald:canaveral|canaveral:canaverald) ;;
  *) fail 'Pass one canaverald and one canaveral binary.' ;;
esac
for binary in "$@"; do
  [ -f "$binary" ] && [ ! -L "$binary" ] && [ -s "$binary" ] && [ -x "$binary" ] ||
    fail "Expected a non-empty executable file at $binary."
done
[ ! "$1" -ef "$2" ] || fail 'The two binaries must be distinct files.'
# Use absolute operands so a relative path cannot be parsed as a tool option.
case "$1" in /*) ;; *) set -- "$PWD/$1" "$2" ;; esac
case "$2" in /*) ;; *) set -- "$1" "$PWD/$2" ;; esac

identity=${MACOS_SIGNING_IDENTITY:-}
[[ "$identity" =~ ^[[:xdigit:]]{40}$ ]] ||
  fail 'Set MACOS_SIGNING_IDENTITY to a Developer ID Application certificate SHA-1 fingerprint.'
profile=${MACOS_NOTARY_PROFILE:-}
[ -n "$profile" ] || fail 'Set MACOS_NOTARY_PROFILE to a stored notarytool Keychain profile.'

lookup=(find-identity -v -p codesigning)
sign=(--force --options runtime --timestamp --sign "$identity")
if [ -n "${MACOS_SIGNING_KEYCHAIN:-}" ]; then
  lookup+=("$MACOS_SIGNING_KEYCHAIN")
  sign+=(--keychain "$MACOS_SIGNING_KEYCHAIN")
fi
identities=$("$SECURITY_BIN" "${lookup[@]}") ||
  fail 'Could not list valid code signing identities.'
printf '%s\n' "$identities" |
  awk -v fingerprint="$identity" '
    toupper($2) == toupper(fingerprint) && $0 ~ /^[[:space:]]*[0-9]+\)[[:space:]]+[[:xdigit:]]+[[:space:]]+"Developer ID Application: / { found = 1 }
    END { exit !found }
  ' || fail 'The configured Developer ID Application identity is unavailable.'

"$CODESIGN_BIN" "${sign[@]}" "$@"
requirement="anchor apple generic and certificate leaf = H\"$identity\""
for binary in "$@"; do
  "$CODESIGN_BIN" --verify --strict --verbose=2 -R "$requirement" "$binary"
done

umask 077
work=$(mktemp -d "${TMPDIR:-/tmp}/sign-macos.XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir "$work/notarise"
cp "$@" "$work/notarise/"
archive=$work/canaveral-macos.zip
"$DITTO_BIN" -c -k "$work/notarise" "$archive"

notary=(notarytool submit "$archive" --keychain-profile "$profile" --wait --output-format json)
if [ -n "${MACOS_NOTARY_KEYCHAIN:-}" ]; then
  notary+=(--keychain "$MACOS_NOTARY_KEYCHAIN")
fi
"$XCRUN_BIN" "${notary[@]}" > "$work/notary.json" ||
  fail 'notarytool submit failed.'
node -e 'const { status, id } = JSON.parse(require("node:fs").readFileSync(0, "utf8")); if (status !== "Accepted" || typeof id !== "string" || !/^[a-zA-Z0-9-]+$/.test(id)) process.exit(1); console.log("Accepted submission ID", id);' \
  < "$work/notary.json" 2>/dev/null ||
  fail 'Notarisation did not report an Accepted status with a submission ID.'
printf 'Signed with Developer ID and notarised both release binaries.\n'
