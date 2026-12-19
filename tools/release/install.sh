#!/bin/sh
# Install canaverald from a published Canaveral release.
#
#   version=X.Y.Z  # Use the exact version, including any -rc.N suffix.
#   curl -fsSLo install.sh "https://github.com/seventwo-studio/canaveral/releases/download/v$version/install.sh" &&
#     sh install.sh --version "$version"
#
# The script picks the archive for this machine, checks the keyless Sigstore
# signature over the release's SHA256SUMS with cosign, checks the archive
# against SHA256SUMS and runs the archive's own installer, `canaverald
# install`, as root. It embeds no version: without --version it installs the
# latest release. See docs/releasing.md.
#
# The signature must come from the release workflow of
# seventwo-studio/canaveral at the release tag. --checksum-only skips it when
# cosign is not available: the checksums then prove the download is intact,
# not who made it.
#
# CANAVERAL_RELEASES_URL replaces the releases address, for a mirror or a test
# server. CANAVERAL_SUDO names the command that gains root; set it empty when
# already root or to run the installer without one.
set -eu

releases=${CANAVERAL_RELEASES_URL:-https://github.com/seventwo-studio/canaveral/releases}
version=
checksum_only=
repository=seventwo-studio/canaveral
issuer=https://token.actions.githubusercontent.com

usage() {
  echo 'Usage: install.sh [--version X.Y.Z[-rc.N]] [--checksum-only]'
}

fail() {
  printf 'install.sh: %s\n' "$*" >&2
  exit 1
}

while [ $# -gt 0 ]; do
  case $1 in
    --version)
      [ $# -ge 2 ] || fail '--version needs a value.'
      version=$2
      shift 2
      ;;
    --version=*)
      version=${1#--version=}
      shift
      ;;
    --checksum-only)
      checksum_only=1
      shift
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      usage >&2
      fail "Unknown argument $1."
      ;;
  esac
done

system=$(uname -s)
machine=$(uname -m)
case $system in
  Linux) os=linux ;;
  Darwin) os=macos ;;
  *) fail "Canaveral has no release for $system." ;;
esac
case $machine in
  x86_64 | amd64) arch=x86_64 ;;
  aarch64 | arm64) arch=arm64 ;;
  *) fail "Canaveral has no release for $machine processors." ;;
esac
target=$os-$arch
case $target in
  linux-x86_64 | linux-arm64 | macos-arm64) ;;
  *) fail "Canaveral has no release for $system on $machine." ;;
esac

command -v curl > /dev/null 2>&1 || fail 'curl is required.'
command -v tar > /dev/null 2>&1 || fail 'tar is required.'
if command -v sha256sum > /dev/null 2>&1; then
  digest() { sha256sum "$1" | cut -d ' ' -f 1; }
elif command -v shasum > /dev/null 2>&1; then
  digest() { shasum -a 256 "$1" | cut -d ' ' -f 1; }
else
  fail 'sha256sum or shasum is required.'
fi
if [ -n "$checksum_only" ]; then
  echo 'install.sh: warning: --checksum-only skips the signature. The checksums prove the download is intact, not who made it.' >&2
elif ! command -v cosign > /dev/null 2>&1; then
  fail 'cosign is required to check the release signature: see https://docs.sigstore.dev/cosign/system_config/installation/. Use --checksum-only to install without it; the checksums then prove integrity, not origin.'
fi

# Never follow a redirect from an https address to plain http.
case $releases in
  https://*) protocols='=https' ;;
  *) protocols='=http,https' ;;
esac
fetch() {
  curl --fail --silent --show-error --location --retry 3 --proto "$protocols" --proto-redir "$protocols" "$@"
}

if [ -z "$version" ]; then
  # The latest release redirects to its tag page, .../releases/tag/vX.Y.Z.
  location=$(fetch --head --output /dev/null --write-out '%{url_effective}' "$releases/latest") ||
    fail "Could not find the latest release at $releases/latest."
  tag=${location##*/}
  case $tag in
    v*) version=${tag#v} ;;
    *) fail "The latest release resolved to $location, which names no tag." ;;
  esac
fi
case $version in
  "" | *[!0-9a-z.-]*) fail "Version $version is not X.Y.Z or X.Y.Z-rc.N." ;;
esac
printf '%s\n' "$version" | grep -Eqx '(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-rc\.[1-9][0-9]*)?' ||
  fail "Version $version is not X.Y.Z or X.Y.Z-rc.N."

name=canaveral-$version-$target
archive=$name.tar.gz
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM

download=$releases/download/v$version
echo "Downloading Canaveral $version for $target."
fetch --output "$work/SHA256SUMS" "$download/SHA256SUMS" || fail "Could not download SHA256SUMS of release $version."
if [ -z "$checksum_only" ]; then
  fetch --output "$work/SHA256SUMS.sigstore.json" "$download/SHA256SUMS.sigstore.json" ||
    fail "Could not download SHA256SUMS.sigstore.json of release $version."
  # Only the release workflow at the release tag signs a release.
  cosign verify-blob --bundle "$work/SHA256SUMS.sigstore.json" \
    --certificate-identity "https://github.com/$repository/.github/workflows/release.yaml@refs/tags/v$version" \
    --certificate-oidc-issuer "$issuer" "$work/SHA256SUMS" > /dev/null ||
    fail "The signature over SHA256SUMS of release $version does not verify as the release workflow of $repository at tag v$version."
  echo "SHA256SUMS of release $version is signed by the release workflow at tag v$version."
fi
fetch --output "$work/$archive" "$download/$archive" || fail "Could not download $archive."

listed=$(awk -v file="$archive" 'NF == 2 && $2 == file { count++ } END { print count + 0 }' "$work/SHA256SUMS")
[ "$listed" -eq 1 ] || fail "SHA256SUMS of release $version lists $archive $listed times."
expected=$(awk -v file="$archive" 'NF == 2 && $2 == file { print $1 }' "$work/SHA256SUMS")
printf '%s\n' "$expected" | grep -Eqx '[0-9a-f]{64}' || fail "SHA256SUMS of release $version has an invalid digest for $archive."
actual=$(digest "$work/$archive")
[ "$actual" = "$expected" ] || fail "$archive does not match SHA256SUMS: expected $expected, got $actual."

tar -xzf "$work/$archive" -C "$work"
[ -f "$work/$name/canaverald" ] && [ -x "$work/$name/canaverald" ] || fail "$archive holds no canaverald."

if [ "${CANAVERAL_SUDO+set}" = set ]; then
  sudo=$CANAVERAL_SUDO
elif [ "$(id -u)" -eq 0 ]; then
  sudo=
else
  command -v sudo > /dev/null 2>&1 || fail 'Run as root or install sudo.'
  sudo=sudo
fi
echo "Running the installer of Canaveral $version."
${sudo:+"$sudo"} "$work/$name/canaverald" install
