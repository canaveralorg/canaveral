#!/bin/bash
# Streamed to a running, owned phase1 guest. Inspect the staged files in place.
set -euo pipefail
export LC_ALL=C

die() { printf 'lab deploy preflight: %s\n' "$1" >&2; exit 1; }
[[ $# == 1 && $1 =~ ^[0-9a-f]{64}$ ]] || die 'expected a build digest'
[[ $(uname -s) == Linux && $(uname -m) == aarch64 ]] || die 'requires a Linux ARM64 guest'

pin=$1
runtime="$PWD/runtimes/$pin"
for path in "$PWD/runtimes" "$runtime"; do
  [[ -d $path && -O $path && ! -L $path && $(stat -c %a "$path") == 700 ]] ||
    die 'expected a private staged runtime'
done

verify() {
  local file=$1 size=$2 expected=$3 actual
  [[ -f $file && -O $file && ! -L $file && $(stat -c %s -- "$file") == "$size" ]] ||
    die "invalid staged ${file##*/}"
  actual=$(sha256sum -- "$file") || die "cannot hash ${file##*/}"
  [[ ${actual%% *} == "$expected" ]] || die "digest mismatch for ${file##*/}"
}

manifest="$runtime/phase1.json"
[[ -f $manifest && ! -L $manifest ]] || die 'missing staged phase1.json'
size=$(stat -c %s -- "$manifest")
((size > 0 && size <= 65536)) || die 'invalid staged phase1.json size'
verify "$manifest" "$size" "$pin"

# The Mac validates the inventory of this exact manifest before dispatch.
inventory=$(jq -er '.binaries[] | [.name, .size, .sha256] | @tsv' "$manifest")
while IFS=$'\t' read -r name size expected; do
  [[ $name =~ ^(canaverald|canaveral|qemu-helper|qemu-native|vm-supervisor)$ && -x $runtime/$name ]] ||
    die 'invalid staged executable'
  verify "$runtime/$name" "$size" "$expected"
done <<< "$inventory"

jq -cn --arg pin "$pin" '{build_sha256:$pin}'
