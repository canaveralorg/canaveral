#!/bin/bash
# Runs as root inside the disposable guest that boot.sh boots.
set -euo pipefail
umask 077
trap 'systemctl --no-block poweroff' EXIT
kind=$(cat /root/trial/kind)
# An unprivileged identity without an account of its own: nobody:nogroup.
user=65534
as_user() { setpriv --reuid="$user" --regid="$user" --clear-groups "$@"; }

# The agent serves one channel on standard input and output. It starts only as
# the unprivileged user it is given and on a workspace that is its own mount,
# and first writes its generation as eight bytes. It ends when its input does.
# When the trial carries the session probe, the check is a protocol session:
# the probe starts the agent, reads its generation, takes its advertisement,
# asks one files.stat and sees the agent exit cleanly. Without it, the check
# reads the generation only.
echo agent > /root/trial/result
workspace=/run/trial-workspace
mkdir "$workspace"
mount -t tmpfs -o "nosuid,nodev,size=16m,mode=0700,uid=$user,gid=$user" tmpfs "$workspace"
target=$(cat /proc/sys/kernel/random/uuid)
if [[ -x /root/trial/session-probe ]]; then
  # /root is private and /run can be mounted noexec. Install the probe on
  # the disposable overlay alongside the executable tools.
  probe=/usr/local/libexec/canaveral-trial/session-probe
  install -D -m 0755 /root/trial/session-probe "$probe"
  as_user "$probe" /usr/sbin/canaveral-agent "$workspace" "$user" "$user" "$target"
else
  generation=$(sleep 2 | as_user /usr/sbin/canaveral-agent "$workspace" "$user" "$user" "$target" | od -An -tx1 -N8 | tr -d ' \n')
  [[ $generation =~ ^[0-9a-f]{16}$ ]]
fi

if [[ $kind == browser ]]; then
  for engine in chromium firefox webkit; do
    echo "$engine" > /root/trial/result
    home=/run/trial-$engine
    install -d -o "$user" -g "$user" "$home"
    (cd "$home" && as_user env HOME="$home" PLAYWRIGHT_BROWSERS_PATH=/opt/browsers \
      /usr/local/bin/node /opt/playwright/trial.mjs "$engine" "$home/page.png")
    cp "$home/page.png" "/root/trial/$engine.png"
  done
fi
echo passed > /root/trial/result
