#!/bin/sh
# Install canaverald and the canaveral CLI from a published Canaveral release.
#
#   version=X.Y.Z  # Use the exact version, including any -rc.N suffix.
#   curl -fsSLo install.sh "https://github.com/canaveralorg/canaveral/releases/download/v$version/install.sh" &&
#     sh install.sh --version "$version"
#   sh install.sh --uninstall-cli
#
# The script picks the archive for this machine, checks the keyless Sigstore
# signature over the release's SHA256SUMS with cosign, checks the archive
# against SHA256SUMS and runs the archive's own installer, `canaverald
# install`, as root. Without --version, it installs the latest release.
#
# It then installs the archive's `canaveral` CLI, unchanged, as
# PREFIX/lib/canaveral-cli/canaveral and links PREFIX/bin/canaveral and the
# short form PREFIX/bin/cvl to it. PREFIX is /usr/local unless --prefix or
# CANAVERAL_PREFIX names another absolute directory. A rerun replaces the
# binary only when it differs and keeps the links. The script never replaces
# what it did not install: a marker file in PREFIX/lib/canaveral-cli records
# that it made the directory and the digest of the binary it put there, and
# before any change it refuses when one of those paths holds something else,
# PREFIX/bin or PREFIX/lib is a symbolic link, or the directory is writable by
# anyone but its owner. --uninstall-cli removes only what it installed and
# leaves the service, which `canaverald uninstall` removes.
#
# The signature must come from the release workflow at the release tag, under
# the repository owner that signed that release. --checksum-only skips it when
# cosign is not available: the checksums then prove the download is intact,
# not who made it.
#
# CANAVERAL_RELEASES_URL replaces the releases address, for a mirror or a test
# server. CANAVERAL_SUDO names the command that gains root; set it empty when
# already root or to run the installer without one.
set -eu

releases=${CANAVERAL_RELEASES_URL:-https://github.com/canaveralorg/canaveral/releases}
prefix=${CANAVERAL_PREFIX:-/usr/local}
version=
checksum_only=
uninstall_cli=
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
lib=$prefix/lib
cli_home=$lib/canaveral-cli
cli=$cli_home/canaveral
staged=$cli_home/.canaveral.new
# The marker proves that this script made the CLI directory and names the
# binaries it put there. Its staged copy replaces it in one rename.
marker=$cli_home/.canaveral-install-sh
marker_staged=$marker.new
marker_format='canaveral-install-sh 1'
system=$(uname -s)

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

# The SHA-256 of a file, or a failure when it cannot be read.
if command -v sha256sum > /dev/null 2>&1; then
  digest_tool='sha256sum'
elif command -v shasum > /dev/null 2>&1; then
  digest_tool='shasum -a 256'
else
  digest_tool=
fi
digest() {
  [ -n "$digest_tool" ] || return 1
  # shellcheck disable=SC2086 # The tool and its arguments split on purpose.
  sum=$($digest_tool < "$1") || return 1
  sum=${sum%% *}
  is_digest "$sum" || return 1
  printf '%s\n' "$sum"
}
is_digest() {
  case $1 in *[!0-9a-f]* | '') return 1 ;; esac
  [ ${#1} -eq 64 ]
}

warn() {
  printf 'install.sh: %s\n' "$*" >&2
}

# Fails unless the path is owned by the account that installs, writable by
# no one else and carries no access control list. Anything that cannot be
# checked fails.
owned() {
  found=$(find "$1" -prune -user "$owner" -print) || return 1
  [ -n "$found" ]
}
private() {
  found=$(find "$1" -prune -user "$owner" ! -perm -0020 ! -perm -0002 -print) || return 1
  [ -n "$found" ] && ! has_acl "$1"
}
# Succeeds when the path has an access control list, or when that cannot be
# read. macOS shows an ACL as extra lines of `ls -lde`; elsewhere `ls -ld`
# marks one with a + after the mode.
has_acl() {
  if [ "$system" = Darwin ]; then
    listing=$(ls -lde "$1") || return 0
    case $listing in *"$newline"*) return 0 ;; esac
  else
    listing=$(ls -ld "$1") || return 0
    case ${listing%% *} in *+) return 0 ;; esac
  fi
  return 1
}

# Reads the marker into $recorded, the digests a binary of ours may have.
# Fails on anything but the format line and at most two digest lines.
read_marker() {
  recorded='' lines=0
  while IFS= read -r line; do
    lines=$((lines + 1))
    if [ "$lines" -eq 1 ]; then
      [ "$line" = "$marker_format" ] || return 1
      continue
    fi
    [ "$lines" -le 3 ] || return 1
    case $line in
      'sha256 '*) is_digest "${line#sha256 }" || return 1 ;;
      *) return 1 ;;
    esac
    recorded="$recorded ${line#sha256 }"
  done < "$marker" || return 1
  [ "$lines" -ge 1 ]
}
recorded_has() {
  case "$recorded " in *" $1 "*) return 0 ;; esac
  return 1
}

# Sets $home to what the CLI directory is:
#   absent   nothing is there
#   partial  a private directory an interrupted first run left, holding at
#            most the staged marker
#   ours     a private directory with this script's marker, holding only the
#            binary the marker names, its staged copy and the staged marker,
#            each a private regular file
#   foreign  anything else, including anything that could not be checked
# and $installed to the digest of the binary when it is ours.
check_home() {
  home=foreign recorded='' installed=''
  if [ -L "$lib" ] || [ -L "$cli_home" ]; then return 0; fi
  if [ ! -e "$cli_home" ]; then
    [ -e "$lib" ] && [ ! -d "$lib" ] || home=absent
    return 0
  fi
  [ -d "$cli_home" ] && private "$cli_home" || return 0
  extra=$(find "$cli_home" -mindepth 1 -maxdepth 1 ! -name canaveral ! -name .canaveral.new \
    ! -name .canaveral-install-sh ! -name .canaveral-install-sh.new -print) || return 0
  [ -z "$extra" ] || return 0
  for file in "$cli" "$staged" "$marker" "$marker_staged"; do
    if [ -L "$file" ]; then return 0; fi
    if [ -e "$file" ]; then [ -f "$file" ] && private "$file" || return 0; fi
  done
  if [ ! -e "$marker" ]; then
    [ -e "$cli" ] || [ -e "$staged" ] || home=partial
    return 0
  fi
  read_marker || return 0
  if [ -e "$cli" ]; then
    installed=$(digest "$cli") || return 0
    recorded_has "$installed" || return 0
  fi
  home=ours
}

# A command link is ours when it is a symbolic link to exactly $cli and the
# CLI directory is not someone else's. Uses $home from check_home.
link_state() {
  if [ -L "$1" ]; then
    target=$(readlink "$1") || { echo foreign; return; }
    if [ "$target" = "$cli" ] && [ "$home" != foreign ]; then echo ours; else echo foreign; fi
  elif [ -e "$1" ]; then
    echo foreign
  else
    echo absent
  fi
}

# Refuse before changing anything that this script did not install.
cli_preflight() {
  for dir in "$bin" "$lib"; do
    [ ! -L "$dir" ] || fail "$dir is a symbolic link. The script installs the CLI only into real directories. $1"
    if [ -e "$dir" ] && [ ! -d "$dir" ]; then
      fail "$dir is not a directory. $1"
    fi
  done
  check_home
  [ "$home" != foreign ] ||
    fail "$cli_home exists and was not installed by this script. Remove it or choose another --prefix. $1"
  for path in "$bin/canaveral" "$bin/cvl"; do
    [ "$(link_state "$path")" != foreign ] ||
      fail "$path exists and was not installed by this script. Remove it or choose another --prefix. $1"
  done
}

# Creates each missing directory down to $1 with mode 0755, whatever the
# umask of the command that gains root, and checks what it made.
make_dir() {
  [ ! -d "$1" ] || return 0
  [ ! -e "$1" ] && [ ! -L "$1" ] || fail "$1 is not a directory. The service is installed; rerun to install the CLI."
  make_dir "$(dirname "$1")"
  as_root mkdir "$1"
  if [ -L "$1" ] || [ ! -d "$1" ] || ! owned "$1"; then fail "$1 changed while it was created."; fi
  as_root chmod 0755 "$1"
}

# Replaces the marker in one rename. Its digests follow the format line.
write_marker() {
  { printf '%s\n' "$marker_format"; for sum in "$@"; do printf 'sha256 %s\n' "$sum"; done; } > "$work/marker"
  [ ! -e "$marker_staged" ] && [ ! -L "$marker_staged" ] || as_root rm -f "$marker_staged"
  as_root cp "$work/marker" "$marker_staged"
  as_root chmod 0644 "$marker_staged"
  as_root mv -f "$marker_staged" "$marker"
}

cli_install() {
  new=$(digest "$1") || fail "Could not read $1."
  make_dir "$bin"
  make_dir "$lib"
  for dir in "$bin" "$lib"; do
    [ ! -L "$dir" ] && [ -d "$dir" ] || fail "$dir is not a real directory."
  done
  check_home
  if [ "$home" = absent ]; then
    as_root mkdir "$cli_home"
    if [ -L "$cli_home" ] || [ ! -d "$cli_home" ] || ! owned "$cli_home"; then fail "$cli_home changed while it was created."; fi
    as_root chmod 0755 "$cli_home"
    # A directory inherits an ACL from its parent; the staging directory keeps none.
    if has_acl "$cli_home"; then
      if [ "$system" = Darwin ]; then
        as_root chmod -N "$cli_home" || true
      elif command -v setfacl > /dev/null 2>&1; then
        as_root setfacl -b "$cli_home" || true
      fi
      ! has_acl "$cli_home" || fail "$cli_home inherited an access control list that the script could not remove."
    fi
    check_home
  fi
  case $home in
    ours) ;;
    # An interrupted first run may have stopped before the mode was set.
    partial) [ -n "$(find "$cli_home" -prune -perm 0755 -print)" ] || as_root chmod 0755 "$cli_home" ;;
    *) fail "$cli_home exists and was not installed by this script. Remove it or choose another --prefix." ;;
  esac
  if [ "$installed" = "$new" ]; then
    # The same binary: leave it, and drop what an interrupted run left.
    [ "$recorded" = " $new" ] || write_marker "$new"
  else
    # The marker names the new binary before the staged copy exists, so an
    # interrupted run leaves a directory that is still ours.
    pending="${installed:+ $installed} $new"
    [ "$recorded" = "$pending" ] || write_marker ${installed:+"$installed"} "$new"
    [ ! -e "$staged" ] && [ ! -L "$staged" ] || as_root rm -f "$staged"
    as_root cp "$1" "$staged"
    as_root chmod 0755 "$staged"
    if [ -L "$staged" ] || [ ! -f "$staged" ] || ! private "$staged" || [ "$(digest "$staged")" != "$new" ]; then
      fail "The staged copy $staged does not match the archive."
    fi
    as_root mv -f "$staged" "$cli"
    [ -z "$installed" ] || write_marker "$new"
  fi
  for file in "$staged" "$marker_staged"; do
    [ ! -e "$file" ] && [ ! -L "$file" ] || as_root rm -f "$file"
  done
  for link in canaveral cvl; do
    case $(link_state "$bin/$link") in
      ours) ;;
      absent) as_root ln -s "$cli" "$bin/$link" ;;
      *) fail "$bin/$link exists and was not installed by this script. Remove it or choose another --prefix." ;;
    esac
  done
}

# Removes the links before the binary and the marker last, so an
# interrupted removal is still ours to finish.
cli_uninstall() {
  check_home
  if [ -L "$bin" ]; then
    warn "leaving $bin/canaveral and $bin/cvl: $bin is a symbolic link."
  else
    for link in canaveral cvl; do
      case $(link_state "$bin/$link") in
        ours) as_root rm -f "$bin/$link" ;;
        foreign) warn "leaving $bin/$link, which this script did not install." ;;
      esac
    done
  fi
  case $home in
    ours | partial)
      as_root rm -f "$cli" "$staged" "$marker_staged"
      as_root rm -f "$marker"
      as_root rmdir "$cli_home"
      ;;
    foreign) warn "leaving $cli_home, which this script did not install." ;;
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
[ -n "$digest_tool" ] || fail 'sha256sum or shasum is required.'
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
  # RC1 is the only core release signed before the repository transfer.
  case $version in
    0.10.0-rc.1) repository=seventwo-studio/canaveral ;;
    *) repository=canaveralorg/canaveral ;;
  esac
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
