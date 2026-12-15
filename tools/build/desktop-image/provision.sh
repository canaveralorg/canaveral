#!/bin/sh
# Runs inside the build container. Installs a credential-free XFCE/TigerVNC base
# around the Canaveral agent. Accounts, SSH keys and the agent's identity belong
# to an instance, so the image holds none.
set -eu
export PATH=/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin DEBIAN_FRONTEND=noninteractive
# Use the same signed Debian archive snapshot on every build.
rm -f /etc/apt/sources.list.d/*.sources /etc/apt/sources.list.d/*.list
echo 'deb [check-valid-until=no] https://snapshot.debian.org/archive/debian/20261002T000000Z/ trixie main' >/etc/apt/sources.list
policy=/usr/sbin/policy-rc.d
if [ -e "$policy" ] || [ -L "$policy" ]; then mv "$policy" "$policy.desktop-build"; fi
printf '#!/bin/sh\nexit 101\n' > "$policy"
chmod 0755 "$policy"
apt-get update
# The desktop session, and the SSH and VNC servers behind the standard-protocol
# fallback, installed with recommends.
apt-get install -y curl openssh-server xfce4 xfce4-terminal tigervnc-standalone-server dbus-x11 at-spi2-core x11-utils scrot
# The agent must load against this image's libraries. Without arguments it
# refuses to start and exits with 1; a loader failure exits with 127.
status=0; /usr/sbin/canaveral-agent </dev/null >/dev/null 2>&1 || status=$?
[ "$status" -eq 1 ] || { echo "canaveral-agent does not run in this image: exit $status" >&2; exit 1; }
for binary in /usr/bin/Xtigervnc /usr/bin/xfce4-session /usr/bin/xfce4-terminal /usr/bin/xdpyinfo /usr/bin/dbus-run-session /usr/bin/scrot /usr/sbin/sshd /usr/bin/cloud-init; do
  [ -x "$binary" ] || { echo "Missing desktop binary: $binary" >&2; exit 1; }
done
ls /usr/lib/*/libatspi.so.0 >/dev/null
# Smoke-start the X server on a private display.
/usr/bin/Xtigervnc :9 -geometry 1440x900 -depth 24 -SecurityTypes None -localhost yes &
server=$!
ready=false
for _ in $(seq 1 50); do
  if xdpyinfo -display :9 >/dev/null 2>&1; then ready=true; break; fi
  sleep 0.2
done
kill "$server" 2>/dev/null || true; wait "$server" || true
rm -rf /tmp/.X11-unix /tmp/.X9-lock
[ "$ready" = true ] || { echo "Xtigervnc did not start" >&2; exit 1; }
# No display manager or console login. Nothing in the image starts a desktop
# session or the agent: both need an identity that only an instance has.
if [ -e /etc/systemd/system/display-manager.service ]; then rm /etc/systemd/system/display-manager.service; fi
systemctl set-default multi-user.target
# Keep the snapshot indexes, so a VM installs further packages at these versions.
apt-get clean
rm "$policy"
if [ -e "$policy.desktop-build" ] || [ -L "$policy.desktop-build" ]; then mv "$policy.desktop-build" "$policy"; fi
# Shared identities would let one instance impersonate another.
rm -f /etc/ssh/ssh_host_*
: > /etc/machine-id
if [ -f /var/lib/dbus/machine-id ] && [ ! -L /var/lib/dbus/machine-id ]; then rm /var/lib/dbus/machine-id; fi
