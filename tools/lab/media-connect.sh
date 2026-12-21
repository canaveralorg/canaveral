#!/usr/bin/env bash
# Owner's SSH command for the private pilot. No public socket, persistent
# access token, password in the terminal, or API credential on the Mac.
set -euo pipefail
export PATH=/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin
export LIMA_HOME="${CANAVERAL_LAB_HOME:-$HOME/.cvl-jf}"
[[ $# == 0 && -d $LIMA_HOME && ! -L $LIMA_HOME && -O $LIMA_HOME ]] || exit 2
if ! [[ -t 0 ]]; then
  echo 'Use ssh -t for interactive access.' >&2
  exit 2
fi
[[ $(curl --noproxy '*' -fsS --max-time 5 http://127.0.0.1:18096/health) == Healthy ]]
echo 'Open http://127.0.0.1:8096/web/ and choose Quick Connect.'
echo 'Enter the six digits shown in your browser here, or press Return if already signed in.'
IFS= read -rs code
echo
if [[ -n $code ]]; then
  [[ $code =~ ^[0-9]{6}$ ]] || { echo 'Expected six digits.' >&2; exit 2; }
  printf '%s\n' "$code" | limactl --tty=false shell --workdir / cvl-lab-jf \
    sudo -n -- /srv/cvl-pilot/node /srv/cvl-pilot/media-playback.mjs authorize disposable-guest
fi
unset code
echo 'Keep this connection open while watching. Press Return to disconnect.'
IFS= read -r _
