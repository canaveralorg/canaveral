#!/bin/sh
# Install canaverald and the canaveral CLI from a published Canaveral release.
#
#   version=X.Y.Z  # Use the exact version, including any -rc.N suffix.
#   curl -fsSLo install.sh "https://github.com/seventwo-studio/canaveral/releases/download/v$version/install.sh" &&
#     sh install.sh --version "$version"
#   sh install.sh --uninstall-cli
#
# The script picks the archive for this machine, checks the keyless Sigstore
# signature over the release's SHA256SUMS with cosign, checks the archive
# against SHA256SUMS and runs the archive's own installer, `canaverald
# install`, as root. It embeds no version: without --version it installs the
# latest release. See docs/releasing.md.
#
# It then installs the archive's `canaveral` CLI, unchanged, as
# PREFIX/lib/canaveral-cli/canaveral and links PREFIX/bin/canaveral and the
# short form PREFIX/bin/cvl to it. PREFIX is /usr/local unless --prefix or
# CANAVERAL_PREFIX names another absolute directory. A rerun replaces the
# binary and keeps the links. The script never replaces what it did not
# install: before any change it refuses when one of those paths holds
# something else. --uninstall-cli removes only what it installed and leaves
# the service, which `canaverald uninstall` removes.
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
prefix=${CANAVERAL_PREFIX:-/usr/local}
version=
checksum_only=
uninstall_cli=
repository=seventwo-studio/canaveral
issuer=https://token.actions.githubusercontent.com
umask 022

usage() {
  echo 'Usage: install.sh [--version X.Y.Z[-rc.N]] [--checksum-only] [--prefix DIR]'
  echo '       install.sh --uninstall-cli [--prefix DIR]'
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
    --prefix)
      [ $# -ge 2 ] || fail '--prefix needs a value.'
      prefix=$2
      shift 2
      ;;
    --prefix=*)
      prefix=${1#--prefix=}
      shift
      ;;
    --uninstall-cli)
      uninstall_cli=1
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

if [ -n "$uninstall_cli" ] && { [ -n "$version" ] || [ -n "$checksum_only" ]; }; then
  fail '--uninstall-cli takes no --version or --checksum-only.'
fi
newline='
'
case $prefix in
  *"$newline"*) fail 'The prefix must not contain a newline.' ;;
  /*) ;;
  *) fail "The prefix $prefix is not an absolute directory." ;;
esac
while [ "${prefix%/}" != "$prefix" ]; do prefix=${prefix%/}; done
[ -n "$prefix" ] || fail 'The prefix must not be /.'
bin=$prefix/bin
cli_home=$prefix/lib/canaveral-cli
cli=$cli_home/canaveral
staged=$cli_home/.canaveral.new

if [ "${CANAVERAL_SUDO+set}" = set ]; then
  sudo=$CANAVERAL_SUDO
elif [ "$(id -u)" -eq 0 ]; then
  sudo=
else
  command -v sudo > /dev/null 2>&1 || fail 'Run as root or install sudo.'
  sudo=sudo
fi
as_root() {
  ${sudo:+"$sudo"} "$@"
}

# A command link is ours when it is a symbolic link to exactly $cli.
link_state() {
  if [ -L "$1" ]; then
    if [ "$(readlink "$1")" = "$cli" ]; then echo ours; else echo foreign; fi
  elif [ -e "$1" ]; then
    echo foreign
  else
    echo absent
  fi
}

# Owned by the account that installs it, writable by no one else.
private() {
  [ -n "$(find "$1" -prune -user "$owner" ! -perm -0020 ! -perm -0002 -print)" ]
}

# The CLI directory is ours when it holds nothing but the binary and its
# staged replacement, each a regular file, all private to the installer.
home_state() {
  if [ -L "$cli_home" ]; then
    echo foreign
  elif [ ! -e "$cli_home" ]; then
    echo absent
  elif [ ! -d "$cli_home" ] || ! private "$cli_home" ||
    [ -n "$(find "$cli_home" -mindepth 1 -maxdepth 1 ! -name canaveral ! -name .canaveral.new -print)" ]; then
    echo foreign
  else
    for file in "$cli" "$staged"; do
      if [ -L "$file" ] || { [ -e "$file" ] && { [ ! -f "$file" ] || ! private "$file"; }; }; then
        echo foreign
        return
      fi
    done
    echo ours
  fi
}

# Refuse before changing anything that this script did not install.
cli_preflight() {
  if [ -e "$bin" ] && [ ! -d "$bin" ]; then
    fail "$bin is not a directory. $1"
  fi
  for path in "$bin/canaveral" "$bin/cvl"; do
    [ "$(link_state "$path")" != foreign ] ||
      fail "$path exists and was not installed by this script. Remove it or choose another --prefix. $1"
  done
  [ "$(home_state)" != foreign ] ||
    fail "$cli_home exists and was not installed by this script. Remove it or choose another --prefix. $1"
}

cli_install() {
  as_root mkdir -p "$bin" "$cli_home"
  as_root chmod 0755 "$cli_home"
  as_root rm -f "$staged"
  as_root cp "$1" "$staged"
  as_root chmod 0755 "$staged"
  as_root mv -f "$staged" "$cli"
  for link in canaveral cvl; do
    [ "$(link_state "$bin/$link")" = ours ] || as_root ln -s "$cli" "$bin/$link"
  done
}

cli_uninstall() {
  for link in canaveral cvl; do
    case $(link_state "$bin/$link") in
      ours) as_root rm -f "$bin/$link" ;;
      foreign) printf 'install.sh: leaving %s, which this script did not install.\n' "$bin/$link" >&2 ;;
    esac
  done
  case $(home_state) in
    ours)
      as_root rm -f "$staged" "$cli"
      as_root rmdir "$cli_home"
      ;;
    foreign) printf 'install.sh: leaving %s, which this script did not install.\n' "$cli_home" >&2 ;;
  esac
}

find_owner() {
  # The account the root commands run as owns what they create.
  owner=$(as_root id -u) || fail 'Could not run a command as root.'
}

if [ -n "$uninstall_cli" ]; then
  find_owner
  cli_uninstall
  echo "Removed the Canaveral CLI from $prefix. The service stays installed; canaverald uninstall removes it."
  exit 0
fi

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
find_owner
cli_preflight 'Nothing was changed.'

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
[ -f "$work/$name/canaveral" ] && [ -x "$work/$name/canaveral" ] || fail "$archive holds no canaveral."

echo "Running the installer of Canaveral $version."
as_root "$work/$name/canaverald" install
cli_preflight 'The service is installed; rerun to install the CLI.'
cli_install "$work/$name/canaveral"
echo "Installed the Canaveral CLI as $bin/canaveral, with the short form $bin/cvl."
case :$PATH: in
  *:"$bin":*) ;;
  *) printf 'install.sh: %s is not on PATH. Add it to run canaveral and cvl.\n' "$bin" >&2 ;;
esac
