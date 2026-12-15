#!/bin/sh
# Runs inside the build container. Installs the browsers, the Playwright release
# that drives them and the Canaveral agent. No service starts a browser.
set -eu
export PATH=/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin DEBIAN_FRONTEND=noninteractive
# Use the same signed Debian archive snapshot on every build.
rm -f /etc/apt/sources.list.d/*.sources /etc/apt/sources.list.d/*.list
echo 'deb [check-valid-until=no] https://snapshot.debian.org/archive/debian/20261002T000000Z/ trixie main' >/etc/apt/sources.list
policy=/usr/sbin/policy-rc.d
if [ -e "$policy" ] || [ -L "$policy" ]; then mv "$policy" "$policy.browser-build"; fi
printf '#!/bin/sh\nexit 101\n' > "$policy"
chmod 0755 "$policy"
apt-get update
apt-get install -y xz-utils curl unzip
# The agent must load against this image's libraries. Without arguments it
# refuses to start and exits with 1; a loader failure exits with 127.
status=0; /usr/sbin/canaveral-agent </dev/null >/dev/null 2>&1 || status=$?
[ "$status" -eq 1 ] || { echo "canaveral-agent does not run in this image: exit $status" >&2; exit 1; }
tar xJf /opt/playwright/node.tar.xz --strip-components=1 -C /usr/local
rm /opt/playwright/node.tar.xz
cd /opt/playwright
npm ci --omit=dev --ignore-scripts --no-audit --no-fund
export PLAYWRIGHT_BROWSERS_PATH=/opt/browsers
node_modules/.bin/playwright-core install-deps chromium firefox webkit
while read -r digest directory url; do
  curl --fail --silent --show-error --location --retry 2 "$url" -o /tmp/browser.zip
  echo "$digest  /tmp/browser.zip" | sha256sum -c -
  mkdir -p "$PLAYWRIGHT_BROWSERS_PATH/$directory"
  unzip -q /tmp/browser.zip -d "$PLAYWRIGHT_BROWSERS_PATH/$directory"
  touch "$PLAYWRIGHT_BROWSERS_PATH/$directory/INSTALLATION_COMPLETE"
  rm /tmp/browser.zip
done < browsers.lock
node --input-type=module -e "import {chromium,firefox,webkit} from 'playwright-core'; import {accessSync,constants} from 'node:fs'; for(const b of [chromium,firefox,webkit]) accessSync(b.executablePath(),constants.X_OK)"
apt-get clean
rm "$policy"
if [ -e "$policy.browser-build" ] || [ -L "$policy.browser-build" ]; then mv "$policy.browser-build" "$policy"; fi
