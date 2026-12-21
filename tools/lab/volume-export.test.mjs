// Offline tests for tools/lab/volume-export.sh, the opt-in NVMe over TCP export
// of the replicated lab volume. Nothing here starts Lima, a guest, a kernel
// module, DRBD or a network connection. Each fake guest is a temporary
// directory that stands in for the paths the script reads (sysfs, configfs,
// /proc, the proof directory), and a bash prelude replaces the few commands
// that ask the kernel (ip, wg, ss, drbdsetup, losetup, nvme, stat). The script
// runs unchanged on top: its guards, its configfs steps, its rollback and its
// JSON. The prelude models the kernel rules the script relies on: a port
// listens only while a subsystem is linked to it, configfs refuses to remove
// a non-empty or linked item, an enabled namespace holds the DRBD device open,
// and vol-c's nvme connect works only with exactly the owner's export.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import {
  appendFileSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, symlinkSync, unlinkSync, writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { after, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { confirmToken, labRunner } from './remote-volume.mjs';
import { checkAttachment, namesFor } from './volume-service.mjs';

const scriptPath = fileURLToPath(new URL('./volume-export.sh', import.meta.url));
const scriptText = readFileSync(scriptPath, 'utf8');
const run = '0123456789abcdef';
const roleOf = { a: 'target', b: 'first', c: 'second' };
const addressOf = { a: '10.77.0.1', b: '10.77.0.2', c: '10.77.0.3' };
const sectors = 6291160; // the DRBD volume on a 3 GiB loop file, less internal metadata
const scratch = [];
const scratchDir = prefix => { const dir = mkdtempSync(join(tmpdir(), prefix)); scratch.push(dir); return dir; };
after(() => { for (const dir of scratch) rmSync(dir, { recursive: true, force: true }); });

// ------------------------------------------------------------ fake kernel
// $\{ keeps bash parameter expansions out of JavaScript interpolation.
const prelude = `
is_root() { [[ ! -e $R/fake/not-root ]]; }
hostname() { cat "$R/fake/hostname"; }
uname() { cat "$R/fake/kernel"; }
flock() { [[ ! -e $R/fake/locked ]]; }
modprobe() { [[ ! -e $R/fake/no-modules ]]; }
bounded() { shift; "$@"; }
pause() { :; }
probe_meta() {
  local p=$R$1 v s
  v=$(awk -F'\\t' -v p="$1" '$1 == p { v = $2 } END { if (v != "") print v }' "$R/fake/meta")
  if [[ -n $v ]]; then printf '%s' "$v"; return; fi
  if [[ -L $p ]]; then printf 'symbolic link|0|0|777|1|0'
  elif [[ -d $p ]]; then printf 'directory|0|0|700|2|0'
  elif [[ -f $p ]]; then
    s=$(wc -c < "$p" | tr -d ' ')
    if [[ $s == 0 ]]; then printf 'regular empty file|0|0|600|1|0'; else printf 'regular file|0|0|600|1|%s' "$s"; fi
  fi
}
probe_devnum() { [[ -e $R$1 ]] || return 0; awk -F'\\t' -v p="$1" '$1 == p { print $2 }' "$R/fake/devnum"; }
ip() {
  case "$*" in
    '-o -4 addr show') cat "$R/fake/ip-addr" ;;
    '-d -o link show dev cvlvol0') cat "$R/fake/ip-link" ;;
    *) echo "unexpected ip $*" >&2; return 9 ;;
  esac
}
wg() {
  case "$*" in
    'show cvlvol0 listen-port') cat "$R/fake/wg-port" ;;
    'show cvlvol0 peers') cat "$R/fake/wg-peers" ;;
    *) echo "unexpected wg $*" >&2; return 9 ;;
  esac
}
losetup() { [[ "$*" == '-ln -O NAME,BACK-FILE' ]] || return 9; cat "$R/fake/losetup"; }
drbdsetup() {
  local open=false f
  for f in "$R"/sys/kernel/config/nvmet/subsystems/*/namespaces/*/enable; do
    if [[ -f $f && $(cat "$f") == 1 ]]; then open=true; fi
  done
  if [[ -e $R/fake/drbd-open ]]; then open=$(cat "$R/fake/drbd-open"); fi
  case "$*" in
    'status --json') jq -c --argjson open "$open" 'map(if .devices[0] then .devices[0].open = $open else . end)' "$R/fake/drbd.json" ;;
    "status $2 --json --verbose --statistics")
      jq -c --arg n "$2" --argjson open "$open" '[.[] | select(.name == $n) | .devices[0].open = $open]' "$R/fake/drbd.json" ;;
    "show $2") cat "$R/fake/drbd-show" ;;
    *) echo "unexpected drbdsetup $*" >&2; return 9 ;;
  esac
}
ss() {
  local p
  case "$*" in
    '-H -ltn')
      for p in "$R"/sys/kernel/config/nvmet/ports/*; do
        if [[ -d $p && -n $(ls -A "$p/subsystems") ]]; then
          printf 'LISTEN 0 128 %s:%s 0.0.0.0:*\\n' "$(cat "$p/addr_traddr")" "$(cat "$p/addr_trsvcid")"
        fi
      done
      cat "$R/fake/ss-listen" ;;
    '-H -tn') cat "$R/fake/ss-tcp" ;;
    *) echo "unexpected ss $*" >&2; return 9 ;;
  esac
}
nvme() {
  printf '%s\\n' "$*" >> "$R/fake/nvme.log"
  case $1 in
    version) printf 'nvme version 2.8 (git 2.8)\\nlibnvme version 1.8 (git 1.8)\\n' ;;
    connect) shift; fake_connect "$@" ;;
    disconnect) fake_disconnect "$2" ;;
    flush) [[ ! -e $R/fake/flush-fails ]] ;;
    *) return 9 ;;
  esac
}
# vol-c reaches only what the owner exported: the Node side writes it to fake/target.
fake_connect() {
  local t='' a='' s='' w='' n='' h='' i=''
  while (($#)); do
    case $1 in
      -t) t=$2; shift 2 ;; -a) a=$2; shift 2 ;; -s) s=$2; shift 2 ;; -w) w=$2; shift 2 ;;
      -n) n=$2; shift 2 ;; --hostnqn) h=$2; shift 2 ;; --hostid) i=$2; shift 2 ;; *) shift ;;
    esac
  done
  [[ -f $R/fake/target ]] || return 1
  local want_traddr want_nqn want_hostnqn uuid size lbs state=live cntlid=1 address='' foreign=''
  # shellcheck disable=SC1091
  source "$R/fake/target"
  if [[ $t != tcp || $a != "$want_traddr" || $s != 4420 || $n != "$want_nqn" || $h != "$want_hostnqn" ||
    $i != "$\{want_hostnqn##*:}" ]]; then
    echo 'Failed to write to /dev/nvme-fabrics: Input/output error' >&2
    return 1
  fi
  local c=$R/sys/class/nvme/nvme0 sub=$R/sys/class/nvme-subsystem/nvme-subsys0 b=$R/sys/block/nvme0n1
  mkdir -p "$c/nvme0c0n1" "$sub/nvme0n1" "$b/queue" "$b/holders"
  ln -s "$b" "$R/sys/class/block/nvme0n1"
  printf '%s\\n' "$n" > "$c/subsysnqn"; printf '%s\\n' "$h" > "$c/hostnqn"; printf '%s\\n' "$i" > "$c/hostid"
  printf 'tcp\\n' > "$c/transport"; printf '%s\\n' "$state" > "$c/state"; printf '%s\\n' "$cntlid" > "$c/cntlid"
  printf '%s\\n' "$\{address:-traddr=$a,trsvcid=$s,host_traddr=$w,src_addr=$w}" > "$c/address"
  printf '%s\\n' "$n" > "$sub/subsysnqn"
  printf '259:0\\n' > "$b/dev"; printf '%s\\n' "$size" > "$b/size"; printf '%s\\n' "$uuid" > "$b/uuid"
  printf '%s\\n' "$lbs" > "$b/queue/logical_block_size"
  : > "$R/dev/nvme0n1"
  printf '/dev/nvme0n1\\t259:0\\n' >> "$R/fake/devnum"
  printf 'ESTAB 0 0 %s:41000 %s:4420\\nESTAB 0 0 %s:41002 %s:4420\\n' "$w" "$a" "$w" "$a" >> "$R/fake/ss-tcp"
  if [[ -n $foreign ]]; then mkdir -p "$R/sys/class/nvme/nvme1"; printf 'nqn.foreign\\n' > "$R/sys/class/nvme/nvme1/subsysnqn"; fi
  echo 'connecting to device: nvme0'
}
fake_disconnect() {
  [[ $1 == --device=nvme* ]] || return 9
  local c=$\{1#--device=}
  [[ -d $R/sys/class/nvme/$c && $c == nvme0 ]] || return 1
  rm -rf "$R/sys/class/nvme/nvme0" "$R/sys/class/nvme-subsystem/nvme-subsys0" "$R/sys/block/nvme0n1" \\
    "$R/sys/class/block/nvme0n1" "$R/dev/nvme0n1"
  grep -v nvme0n1 "$R/fake/devnum" > "$R/fake/devnum.new" || true
  mv "$R/fake/devnum.new" "$R/fake/devnum"
  : > "$R/fake/ss-tcp"
}
cfs_mkdir() {
  mkdir -- "$R$1" || return 1
  case $1 in
    */subsystems/*/namespaces/*)
      printf '\\n' > "$R$1/device_path"; printf '0\\n' > "$R$1/enable"
      printf '00000000-0000-0000-0000-000000000000\\n' > "$R$1/device_uuid"
      printf '00000000-0000-0000-0000-000000000000\\n' > "$R$1/device_nguid" ;;
    */subsystems/*)
      mkdir "$R$1/namespaces" "$R$1/allowed_hosts"
      printf '1\\n' > "$R$1/attr_allow_any_host"; printf '65519\\n' > "$R$1/attr_cntlid_max" ;;
    */ports/*)
      mkdir "$R$1/subsystems"
      printf '\\n' > "$R$1/addr_adrfam"; printf '\\n' > "$R$1/addr_trtype"
      printf '\\n' > "$R$1/addr_traddr"; printf '\\n' > "$R$1/addr_trsvcid" ;;
  esac
}
# configfs refuses to remove a non-empty item or the target of a link.
cfs_rmdir() {
  local name=$\{1##*/}
  case $1 in
    */subsystems/*/namespaces/*) ;;
    */subsystems/*)
      [[ -z $(ls -A "$R$1/namespaces")$(ls -A "$R$1/allowed_hosts") ]] || return 1
      ! ls "$R"/sys/kernel/config/nvmet/ports/*/subsystems/"$name" > /dev/null 2>&1 || return 1 ;;
    */hosts/*) ! ls "$R"/sys/kernel/config/nvmet/subsystems/*/allowed_hosts/"$name" > /dev/null 2>&1 || return 1 ;;
    */ports/*) [[ -z $(ls -A "$R$1/subsystems") ]] || return 1 ;;
  esac
  rm -rf -- "$R$1"
}
[[ ! -f $R/fake/extra.sh ]] || source "$R/fake/extra.sh"
`;
const preludePath = join(scratchDir('cvl-vx-prelude-'), 'prelude.sh');
writeFileSync(preludePath, prelude);

// --------------------------------------------------------- fake guests
function drbdJson(slot, { primary = 'a', quorum = true, disk = {}, extra = false, peerRole = {} } = {}) {
  const id = { a: 0, b: 1, c: 2 };
  const role = s => peerRole[s] ?? (s === primary ? 'Primary' : 'Secondary');
  const diskOf = s => disk[s] ?? (s === 'c' ? 'Diskless' : 'UpToDate');
  const resource = {
    name: `cvl-${run}`, 'node-id': id[slot], role: role(slot),
    devices: [{ volume: 0, minor: 71, 'disk-state': diskOf(slot), quorum, open: false }],
    connections: ['a', 'b', 'c'].filter(s => s !== slot).map(s => ({
      'peer-node-id': id[s], name: `lima-cvl-lab-vol-${s}`, 'connection-state': 'Connected', 'peer-role': role(s),
      peer_devices: [{ volume: 0, 'peer-disk-state': diskOf(s), 'replication-state': 'Established' }],
    })),
  };
  return JSON.stringify(extra ? [resource, { name: 'other', devices: [] }] : [resource]);
}

function makeGuest(slot, options = {}) {
  const R = scratchDir(`cvl-vx-${slot}-`);
  const at = p => join(R, p);
  const put = (p, text) => { mkdirSync(dirname(at(p)), { recursive: true }); writeFileSync(at(p), text); };
  const dir = p => mkdirSync(at(p), { recursive: true });
  const proof = 'var/lib/cvl-drbd-proof';
  put('fake/hostname', `lima-cvl-lab-vol-${slot}\n`);
  put('fake/kernel', '6.8.0-147-generic\n');
  put('fake/meta', '');
  put('fake/devnum', '/dev/drbd71\t147:71\n');
  put('fake/ss-listen', '');
  put('fake/ss-tcp', '');
  put('fake/nvme.log', '');
  put('fake/ip-addr', [
    '1: lo    inet 127.0.0.1/8 scope host lo\\       valid_lft forever preferred_lft forever',
    '2: eth0    inet 192.168.5.15/24 metric 100 brd 192.168.5.255 scope global dynamic eth0\\       valid_lft 86000sec',
    `5: cvlvol0    inet ${addressOf[slot]}/24 scope global cvlvol0\\       valid_lft forever preferred_lft forever`,
  ].join('\n') + '\n');
  put('fake/ip-link', '5: cvlvol0: <POINTOPOINT,NOARP,UP,LOWER_UP> mtu 1420 qdisc noqueue state UNKNOWN mode DEFAULT ' +
    'group default qlen 1000\\    link/none  promiscuity 0 \\    wireguard addrgenmode none numtxqueues 1\n');
  put('fake/wg-port', '41963\n');
  put('fake/wg-peers', 'pEErOnE=\npEErTwO=\n');
  put('fake/drbd.json', drbdJson(slot, options));
  put('etc/canaveral-lab-guest', '');
  put('proc/sys/kernel/random/boot_id', '684f5cf7-9358-43b6-9f31-f309a968c901\n');
  put('proc/uptime', '401.25 378.77\n');
  put('sys/module/drbd/version', '9.3.4\n');
  put('sys/class/net/cvlvol0/ifalias', 'canaveral-storage-lab\n');
  put('sys/block/drbd71/dev', '147:71\n');
  put('sys/block/drbd71/size', `${sectors}\n`);
  dir('sys/block/drbd71/holders');
  dir('sys/class/block');
  symlinkSync(at('sys/block/drbd71'), at('sys/class/block/drbd71'));
  dir('sys/class/nvme');
  dir('sys/class/nvme-subsystem');
  put('dev/drbd71', '');
  put('proc/mounts', 'sysfs /sys sysfs rw 0 0\nconfigfs /sys/kernel/config configfs rw,nosuid,nodev,noexec,relatime 0 0\n');
  put('proc/swaps', 'Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n');
  put('proc/1/mountinfo', '22 1 252:1 / / rw,relatime shared:1 - ext4 /dev/vda1 rw\n');
  dir('proc/1/fd');
  symlinkSync('/dev/null', at('proc/1/fd/0'));
  put(`${proof}/id`, `${run}\n`);
  put(`${proof}/mode`, 'service\n');
  if (slot !== 'c') {
    put(`${proof}/disk`, 'sparse');
    put(`${proof}/loop`, '/dev/loop3\n');
    symlinkSync('/dev/loop3', at(`${proof}/backing`));
    put('dev/loop3', '');
    appendFileSync(at('fake/devnum'), '/dev/loop3\t7:3\n');
    appendFileSync(at('fake/meta'), `/${proof}/disk\tregular file|0|0|600|1|3221225472\n`);
    put('fake/losetup', `/dev/loop0 /var/lib/snapd/snaps/core22_1380.snap\n/dev/loop3 /${proof}/disk\n`);
    put('fake/drbd-show', [
      `resource "cvl-${run}" {`, '    _this_host {', '        node-id\t\t\t0;', '        volume 0 {',
      '            device\t\t\tminor 71;', `            disk\t\t\t"/${proof}/backing";`, '            meta-disk\t\t\tinternal;',
      '            disk {', '                discard-zeroes-if-aligned no;', '            }', '        }', '    }', '}',
    ].join('\n') + '\n');
    for (const d of ['hosts', 'subsystems', 'ports']) dir(`sys/kernel/config/nvmet/${d}`);
  }
  return {
    slot, R, at, put,
    meta: (path, value) => appendFileSync(at('fake/meta'), `${path}\t${value}\n`),
    drbd: opts => put('fake/drbd.json', drbdJson(slot, opts)),
    extra: bash => put('fake/extra.sh', bash),
    log: () => readFileSync(at('fake/nvme.log'), 'utf8'),
    ls: p => (existsSync(at(p)) ? readdirSync(at(p)).sort() : null),
    read: p => readFileSync(at(p), 'utf8').trim(),
  };
}

// One verb in one fake guest. Exactly one line of JSON, always.
function call(guest, verb, owner, { role = roleOf[guest.slot], argv } = {}) {
  const args = argv ?? [verb, run, role, confirmToken, owner];
  const child = spawnSync('bash', ['--noprofile', '--norc', '-c',
    'source "$CVLEXP_SCRIPT"; R=$CVLEXP_ROOT; source "$CVLEXP_PRELUDE"; main "$@"', 'cvl-remote-volume', ...args], {
    env: { PATH: process.env.PATH, CVLEXP_LIB: '1', CVLEXP_SCRIPT: scriptPath, CVLEXP_ROOT: guest.R, CVLEXP_PRELUDE: preludePath },
    encoding: 'utf8',
  });
  const lines = child.stdout.split('\n');
  assert.equal(lines.length, 2, `${verb} on ${guest.slot}: expected one line of JSON, got ${JSON.stringify(child.stdout)}; ${child.stderr}`);
  assert.equal(lines[1], '');
  const json = JSON.parse(lines[0]);
  return { code: child.status, json, stderr: child.stderr };
}
function ok(guest, verb, owner, opts) {
  const result = call(guest, verb, owner, opts);
  assert.equal(result.code, 0, `${verb} on ${guest.slot}: ${result.stderr}`);
  assert.equal(result.json.ok, true);
  assert.deepEqual([result.json.run, result.json.slot, result.json.verb, result.json.owner], [run, guest.slot, verb, owner]);
  return result.json;
}
function refused(guest, verb, owner, reason, opts) {
  const result = call(guest, verb, owner, opts);
  assert.equal(result.code, 2, `${verb} on ${guest.slot} should be refused: ${JSON.stringify(result.json)}`);
  assert.equal(result.json.ok, false);
  assert.equal(result.json.error, 'refused');
  assert.equal(result.json.rollback, 'none');
  assert.match(result.json.reason, reason);
  return result.json;
}
function failed(guest, verb, owner, reason) {
  const result = call(guest, verb, owner);
  assert.equal(result.code, 1, `${verb} on ${guest.slot} should fail: ${JSON.stringify(result.json)}`);
  assert.equal(result.json.ok, false);
  assert.equal(result.json.error, 'failed');
  assert.match(result.json.reason, reason);
  return result.json;
}
// What vol-c's kernel can reach: exactly the owner's published export.
function publish(c, exported, overrides = '') {
  c.put('fake/target', [
    `want_traddr=${exported.traddr}`, `want_nqn=${exported.subsystem_nqn}`, `want_hostnqn=${exported.host_nqn}`,
    `uuid=${exported.namespace_uuid}`, `size=${exported.size_bytes / 512}`, 'lbs=512', overrides,
  ].join('\n') + '\n');
}
const nvmetEmpty = g => ['hosts', 'subsystems', 'ports'].every(d => g.ls(`sys/kernel/config/nvmet/${d}`).length === 0);
const workGone = g => !existsSync(g.at('var/lib/cvl-drbd-proof/volume-export'));
function cluster(primary = 'a') {
  return { A: makeGuest('a', { primary }), B: makeGuest('b', { primary }), C: makeGuest('c', { primary }) };
}

// ------------------------------------------------------------------ static
test('volume export: the script parses and passes shellcheck', t => {
  assert.equal(spawnSync('bash', ['-n', scriptPath]).status, 0);
  const check = spawnSync('shellcheck', ['-x', scriptPath], { encoding: 'utf8' });
  if (!process.env.CI && check.error?.code === 'ENOENT') { t.skip('shellcheck is not installed'); return; }
  assert.ifError(check.error);
  assert.equal(check.status, 0, check.stdout);
});

test('volume export: it has no broad, data or host-affecting operations', () => {
  const code = scriptText.split('\n').filter(line => !line.trimStart().startsWith('#')).join('\n');
  for (const forbidden of [/\bmkfs/, /\bwipefs/, /\bmount\s/, /\bumount\b/, /\bdd\s/, /\bblockdev\b/, /\b(sg|f|cf)disk\b|\bparted\b/,
    /\bdrbdadm\b/, /drbdsetup (?!status|show)/, /disconnect-all/, /nvme disconnect (?!--device=)/, /\brm -[a-z]*r/, /\brm -rf/,
    /\biptables|\bnft\b|\bufw\b/, /\bip (-[a-z]+ )*(link|addr|route) (add|del|set|flush)/, /\bwg (set|setconf|syncconf|addconf)/,
    /\bsystemctl|\bsystemd-run/, /\bcurl\b|\bwget\b|\bapt(-get)?\b|\bsnap install/, /(^|[\s;&|(])(kill|pkill|killall)\s/, />>? ?"?\/dev\/(?!null\b)/,
    /losetup (?!-ln -O NAME,BACK-FILE)/, /--duplicate-connect|nvme connect -D/, /\bsudo\b/]) {
    assert.doesNotMatch(code, forbidden, String(forbidden));
  }
  for (const line of code.split('\n').filter(l => /nvme disconnect/.test(l))) assert.match(line, /--device="\$c(trl)?"/);
  assert.match(code, /readonly work=\/var\/lib\/cvl-drbd-proof\/volume-export$/m);
  assert.match(code, /^R=$/m);
});

test('volume export: names derive from the run and owner alone, as canonical UUIDs', () => {
  const lib = (runId, owner) => spawnSync('bash', ['-c',
    `source "${scriptPath}"; run=${runId} owner=${owner}; derive_names; printf '%s\\n' "$nqn" "$hostnqn" "$host_uuid" "$ns_uuid"`], {
    env: { PATH: process.env.PATH, CVLEXP_LIB: '1' }, encoding: 'utf8',
  });
  const seen = new Set();
  for (const runId of [run, 'fedcba9876543210']) {
    for (const owner of ['a', 'b']) {
      const out = lib(runId, owner);
      assert.equal(out.status, 0, out.stderr);
      const want = namesFor(runId, owner);
      assert.deepEqual(out.stdout.trim().split('\n'), [want.nqn, want.hostnqn, want.hostUuid, want.nsUuid]);
      for (const uuid of [want.hostUuid, want.nsUuid]) {
        assert.match(uuid, /^[0-9a-f]{8}-[0-9a-f]{4}-8[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
        assert.ok(!seen.has(uuid));
        seen.add(uuid);
      }
    }
  }
});

test('volume export: remote-volume labRunner passes exactly verb, run, role, token and owner', async () => {
  const dir = scratchDir('cvl-vx-lab-');
  const lab = join(dir, 'lab');
  // The stub drops `run GUEST --root --` and runs the rest, as the guest would.
  writeFileSync(lab, '#!/bin/sh\nprintf "%s\\n" "$2" > "$(dirname "$0")/guest"\nshift 4\nexec "$@"\n', { mode: 0o700 });
  const runner = labRunner({ lab, script: scriptText, run, env: { PATH: process.env.PATH } });
  const result = await runner({ role: 'second', verb: 'attach', args: ['b'], timeoutS: 30 });
  assert.equal(readFileSync(join(dir, 'guest'), 'utf8'), 'cvl-lab-vol-c\n');
  assert.equal(result.code, 2);
  const json = JSON.parse(result.stdout);
  assert.deepEqual([json.ok, json.run, json.slot, json.verb, json.owner, json.error], [false, run, 'c', 'attach', 'b', 'refused']);
  // Not root here, or (as root on a runner) not the lab guest: refused before any probe.
  assert.match(json.reason, /must run as root|this guest is not lima-cvl-lab-vol-c/);
});

test('volume export: arguments are refused before anything else', () => {
  const real = (...args) => spawnSync('bash', ['--noprofile', '--norc', '-c', scriptText, 'cvl-remote-volume', ...args], { encoding: 'utf8' });
  const cases = [
    [['export', run, 'target', confirmToken], /expected VERB RUN ROLE CONFIRM OWNER/, null],
    [['export', run, 'target', 'yes', 'a'], /opt-in token/, null],
    [['export', '0123', 'target', confirmToken, 'a'], /16 lowercase hex/, null],
    [['format', run, 'target', confirmToken, 'a'], /unknown verb/, run],
    [['export', run, 'host', confirmToken, 'a'], /unknown role/, run],
    [['export', run, 'target', confirmToken, 'c'], /owner is a or b/, run],
    [['export', run, 'target', confirmToken, 'b'], /runs on the owner, vol-b/, run],
    [['withdraw', run, 'second', confirmToken, 'a'], /runs on the owner, vol-a/, run],
    [['attach', run, 'target', confirmToken, 'a'], /runs on vol-c/, run],
    [['detach', run, 'first', confirmToken, 'b'], /runs on vol-c/, run],
  ];
  for (const [args, reason, runField] of cases) {
    const out = real(...args);
    assert.equal(out.status, 2, args.join(' '));
    const lines = out.stdout.split('\n');
    assert.equal(lines.length, 2);
    const json = JSON.parse(lines[0]);
    assert.equal(json.ok, false);
    assert.equal(json.error, 'refused');
    assert.equal(json.run, runField);
    assert.match(json.reason, reason);
    for (const key of ['run', 'slot', 'verb', 'owner']) assert.ok(key in json, key);
  }
});

// ---------------------------------------------------- the Jellyfin model
test('volume export: serve from A, detach, withdraw, fail over and serve the same volume from B', () => {
  const { A, B, C } = cluster('a');
  const a = namesFor(run, 'a');
  const b = namesFor(run, 'b');

  // A exports /dev/drbd71 to vol-c's derived host NQN only.
  const exported = ok(A, 'export', 'a');
  assert.deepEqual(exported, {
    ok: true, boot: '684f5cf7-9358-43b6-9f31-f309a968c901', uptime: '401.25', run, slot: 'a', verb: 'export', owner: 'a', subsystem_nqn: a.nqn, host_nqn: a.hostnqn, namespace_uuid: a.nsUuid,
    transport: 'tcp', traddr: '10.77.0.1', trsvcid: 4420, result: 'exported', device: '/dev/drbd71', device_numbers: '147:71',
    size_bytes: sectors * 512, namespace_id: 1, namespace_enabled: true, allow_any_host: false, allowed_hosts: [a.hostnqn],
    controller_limit: 1, listener: '10.77.0.1:4420', connected_peers: [],
    drbd: { resource: `cvl-${run}`, minor: 71, role: 'Primary', disk: 'UpToDate', quorum: true, open: true },
  });
  const sub = `sys/kernel/config/nvmet/subsystems/${a.nqn}`;
  assert.deepEqual(A.ls('sys/kernel/config/nvmet/hosts'), [a.hostnqn]);
  assert.deepEqual(A.ls(`${sub}/allowed_hosts`), [a.hostnqn]);
  assert.equal(A.read(`${sub}/attr_allow_any_host`), '0');
  assert.equal(A.read(`${sub}/attr_cntlid_max`), '1');
  assert.equal(A.read(`${sub}/namespaces/1/device_path`), '/dev/drbd71');
  assert.equal(A.read(`${sub}/namespaces/1/device_uuid`), a.nsUuid);
  assert.equal(A.read('sys/kernel/config/nvmet/ports/1/addr_traddr'), '10.77.0.1');
  assert.equal(A.read('var/lib/cvl-drbd-proof/volume-export/state').split('\n').find(l => l.startsWith('phase=')), 'phase=creating');
  assert.match(A.read('var/lib/cvl-drbd-proof/volume-export/state'), /phase=exported$/);
  assert.equal(ok(A, 'check-export', 'a').result, 'exported');
  refused(A, 'export', 'a', /exists; withdraw the earlier export first/);

  // vol-c attaches with the derived names, before any filesystem exists.
  publish(C, exported);
  const attached = ok(C, 'attach', 'a');
  assert.deepEqual(attached, {
    ok: true, boot: '684f5cf7-9358-43b6-9f31-f309a968c901', uptime: '401.25', run, slot: 'c', verb: 'attach', owner: 'a', subsystem_nqn: a.nqn, host_nqn: a.hostnqn, namespace_uuid: a.nsUuid,
    transport: 'tcp', traddr: '10.77.0.1', trsvcid: 4420, result: 'attached', controller: 'nvme0', controller_state: 'live',
    controller_id: 1, src_addr: '10.77.0.3', device: 'nvme0n1', size_bytes: sectors * 512, sectors, logical_block_bytes: 512,
    blocks: sectors, tcp_connections: 2, mounts: 0, users: 0,
    drbd: { resource: `cvl-${run}`, role: 'Secondary', disk: 'Diskless', owner_role: 'Primary', owner_disk: 'UpToDate', size_bytes: sectors * 512 },
  });
  assert.match(C.log(), new RegExp(`^connect -t tcp -a 10\\.77\\.0\\.1 -s 4420 -w 10\\.77\\.0\\.3 -n ${a.nqn.replace(/\./g, '\\.')} ` +
    `--hostnqn ${a.hostnqn.replace(/\./g, '\\.')} --hostid ${a.hostUuid} --nr-io-queues=1 `, 'm'));
  refused(C, 'attach', 'a', /already has an NVMe controller/);
  A.put('fake/ss-tcp', 'ESTAB 0 0 10.77.0.1:4420 10.77.0.3:41000\nESTAB 0 0 10.77.0.1:4420 10.77.0.3:41002\n');
  assert.deepEqual(ok(A, 'check-export', 'a').connected_peers, ['10.77.0.3']);

  // Jellyfin's config filesystem is mounted, here inside a container's mount namespace.
  C.put('proc/77/mountinfo', '901 880 259:0 / /config rw,relatime - ext4 /dev/nvme0n1 rw\n');
  const busy = ok(C, 'check-attach', 'a');
  assert.deepEqual([busy.mounts, busy.users, busy.device, busy.namespace_uuid], [1, 0, 'nvme0n1', a.nsUuid]);
  refused(C, 'detach', 'a', /in use \(mounts and users: 1 0\)/);
  rmSync(C.at('proc/77'), { recursive: true });
  mkdirSync(C.at('proc/78/fd'), { recursive: true });
  symlinkSync('/dev/nvme0n1', C.at('proc/78/fd/5'));
  refused(C, 'detach', 'a', /in use \(mounts and users: 0 1\)/);
  rmSync(C.at('proc/78'), { recursive: true });

  // A refuses to withdraw while vol-c is still connected.
  refused(A, 'withdraw', 'a', /still connected; detach on vol-c first/);
  const detached = ok(C, 'detach', 'a');
  assert.equal(detached.result, 'detached');
  assert.deepEqual(C.log().split('\n').slice(-3), ['flush /dev/nvme0n1', 'disconnect --device=nvme0', '']);
  assert.deepEqual(C.ls('sys/class/nvme'), []);
  assert.ok(workGone(C));
  A.put('fake/ss-tcp', '');
  const withdrawn = ok(A, 'withdraw', 'a');
  assert.deepEqual([withdrawn.result, withdrawn.listener, withdrawn.drbd.open], ['withdrawn', null, false]);
  assert.ok(nvmetEmpty(A));
  assert.ok(workGone(A));
  assert.equal(ok(A, 'withdraw', 'a').result, 'absent');
  assert.equal(ok(C, 'detach', 'a').result, 'absent');
  refused(A, 'check-export', 'a', /no export of this run/);

  // The operator demotes A and promotes B. B serves the same volume to vol-c.
  for (const g of [A, B, C]) g.drbd({ primary: 'b' });
  refused(A, 'export', 'a', /not Primary/);
  const fromB = ok(B, 'export', 'b');
  assert.deepEqual([fromB.subsystem_nqn, fromB.host_nqn, fromB.namespace_uuid, fromB.listener, fromB.size_bytes],
    [b.nqn, b.hostnqn, b.nsUuid, '10.77.0.2:4420', exported.size_bytes]);
  assert.notEqual(fromB.namespace_uuid, exported.namespace_uuid);
  publish(C, exported);
  refused(C, 'attach', 'a', /does not see a as the connected UpToDate Primary/);
  const viaB = (() => { publish(C, fromB); return ok(C, 'attach', 'b'); })();
  assert.deepEqual([viaB.traddr, viaB.namespace_uuid, viaB.host_nqn, viaB.size_bytes, viaB.device],
    ['10.77.0.2', b.nsUuid, b.hostnqn, attached.size_bytes, 'nvme0n1']);
  assert.equal(ok(C, 'check-attach', 'b').result, 'attached');
  refused(C, 'check-attach', 'a', /does not see a|belongs to another run/);
  assert.equal(ok(C, 'detach', 'b').result, 'detached');
  assert.equal(ok(B, 'withdraw', 'b').result, 'withdrawn');
  assert.ok(nvmetEmpty(B) && workGone(B) && workGone(C));

  // Grade the actual shell receipts. Changes to a single field must never
  // let the controller advance to the next storage operation.
  const state = {};
  const validate = (facts, changes, mounted = false) => {
    for (const patch of [{ ok: false }, { result: 'absent' }, { host_nqn: 'foreign' },
      { namespace_uuid: b.nsUuid === facts.namespace_uuid ? a.nsUuid : b.nsUuid }, ...changes]) {
      assert.throws(() => checkAttachment({ ...facts, ...patch }, { ...state }, mounted));
    }
    checkAttachment(facts, state, mounted);
  };
  validate(exported, [{ allow_any_host: true }, { controller_limit: 2 }, { allowed_hosts: [] },
    { drbd: { ...exported.drbd, quorum: false } }, { namespace_enabled: false }, { device: '/dev/drbd72' }]);
  validate(attached, [{ users: 1 }, { mounts: 1 }, { controller_state: 'dead' },
    { drbd: { ...attached.drbd, owner_disk: 'Outdated' } }, { sectors: attached.sectors - 1 }]);
  assert.throws(() => checkAttachment(withdrawn, { ...state }));
  assert.throws(() => checkAttachment(busy, { ...state }));
  validate(busy, [{ mounts: 0 }, { controller: 'nvme1' }, { device: 'nvme0n2' }], true);
  validate(detached, [{ controller: 'nvme1' }, { device: 'nvme1n1' }]);
  validate(withdrawn, [{ listener: exported.listener }, { drbd: { ...withdrawn.drbd, open: true } }]);
  validate(fromB, [{ size_bytes: fromB.size_bytes + 512 }, { traddr: exported.traddr }]);
  validate(viaB, [{ subsystem_nqn: a.nqn }]);
});

// ---------------------------------------------------------------- guards
test('volume export: every guest guard refuses without changing anything', () => {
  const guards = [
    ['root', g => g.put('fake/not-root', ''), /must run as root/],
    ['hostname', g => g.put('fake/hostname', 'lima-cvl-lab-vol-b\n'), /not lima-cvl-lab-vol-a/],
    ['marker', g => g.put('etc/canaveral-lab-guest', 'x'), /canaveral-lab-guest is not an empty root:root 0600/],
    ['marker mode', g => g.meta('/etc/canaveral-lab-guest', 'regular empty file|0|0|644|1|0'), /0600/],
    ['lock', g => g.put('fake/locked', ''), /holds this guest/],
    ['kernel', g => g.put('fake/kernel', '6.8.0-150-generic\n'), /kernel/],
    ['drbd', g => g.put('sys/module/drbd/version', '9.2.0\n'), /DRBD 9\.3\.4/],
    ['alias', g => g.put('sys/class/net/cvlvol0/ifalias', 'other\n'), /private volume link/],
    ['address', g => g.put('fake/ip-addr', `${readFileSync(g.at('fake/ip-addr'), 'utf8')}5: cvlvol0    inet 10.77.0.9/24 scope global\n`),
      /only address/],
    ['link', g => g.put('fake/ip-link', '5: cvlvol0: <POINTOPOINT,NOARP> mtu 1420 \\    wireguard addrgenmode none\n'), /up WireGuard/],
    ['transport', g => g.put('fake/wg-port', '51820\n'), /transport/],
    ['peers', g => g.put('fake/wg-peers', 'one=\n'), /exactly two peers/],
    ['other volume', g => mkdirSync(g.at('var/lib/canaveral-lab-volume'), { recursive: true }), /another volume rehearsal/],
    ['proof link', g => {
      rmSync(g.at('var/lib/cvl-drbd-proof'), { recursive: true });
      mkdirSync(g.at('var/lib/real-proof'));
      symlinkSync(g.at('var/lib/real-proof'), g.at('var/lib/cvl-drbd-proof'));
    }, /root-owned 0700 directory/],
    ['proof mode', g => g.meta('/var/lib/cvl-drbd-proof', 'directory|0|0|755|2|0'), /root-owned 0700/],
    ['id', g => g.put('var/lib/cvl-drbd-proof/id', 'fedcba9876543210\n'), /id does not name this run/],
    ['mode', g => g.put('var/lib/cvl-drbd-proof/mode', 'proof\n'), /mode is not service/],
    ['disk size', g => g.meta('/var/lib/cvl-drbd-proof/disk', 'regular file|0|0|600|1|134217728'), /private 3 GiB disk/],
    ['disk owner', g => g.meta('/var/lib/cvl-drbd-proof/disk', 'regular file|1000|0|600|1|3221225472'), /private 3 GiB disk/],
    ['loop node', g => g.put('var/lib/cvl-drbd-proof/loop', '/dev/vda\n'), /does not name a loop device/],
    ['backing', g => {
      // Node 24.11 on macOS leaves a dangling device link in place with rmSync.
      unlinkSync(g.at('var/lib/cvl-drbd-proof/backing'));
      symlinkSync('/dev/loop4', g.at('var/lib/cvl-drbd-proof/backing'));
    }, /backing does not link \/dev\/loop3/],
    ['second loop', g => g.put('fake/losetup', '/dev/loop3 /var/lib/cvl-drbd-proof/disk\n/dev/loop4 /var/lib/cvl-drbd-proof/disk\n'),
      /not backed by exactly/],
    ['drbd disk', g => g.put('fake/drbd-show', '        volume 0 {\n            disk\t\t\t"/dev/vdb";\n'), /not attached to/],
    ['other resource', g => g.drbd({ extra: true }), /only DRBD resource/],
    ['minor', g => g.put('fake/drbd.json', JSON.stringify(JSON.parse(readFileSync(g.at('fake/drbd.json'), 'utf8'))
      .map(r => ({ ...r, devices: [{ ...r.devices[0], minor: 70 }] })))), /minor 71/],
    ['device numbers', g => g.put('fake/devnum', '/dev/drbd71\t147:70\n/dev/loop3\t7:3\n'), /block device 147:71/],
    ['secondary', g => g.drbd({ primary: 'b' }), /not Primary, UpToDate and in quorum/],
    ['quorum', g => g.drbd({ quorum: false }), /in quorum/],
    ['outdated', g => g.drbd({ disk: { a: 'Outdated' } }), /UpToDate/],
    ['two primaries', g => g.drbd({ peerRole: { b: 'Primary' } }), /another DRBD node is Primary/],
    ['open', g => g.put('fake/drbd-open', 'true'), /open is true, expected false/],
    ['mounted', g => g.put('proc/9/mountinfo', '40 22 147:71 / /mnt rw - ext4 /dev/drbd71 rw\n'), /mounted/],
    ['loop mounted', g => g.put('proc/9/mountinfo', '40 22 7:3 / /mnt rw - ext4 /dev/loop3 rw\n'), /mounted/],
    ['holder', g => { mkdirSync(g.at('proc/9/fd'), { recursive: true }); symlinkSync('/dev/drbd71', g.at('proc/9/fd/3')); }, /holds/],
    ['stacked', g => mkdirSync(g.at('sys/block/drbd71/holders/dm-0')), /used by another device/],
    ['nvme host', g => mkdirSync(g.at('sys/class/nvme/nvme0')), /NVMe host controllers/],
    ['modules', g => g.put('fake/no-modules', ''), /nvmet-tcp cannot be loaded/],
    ['configfs', g => g.put('proc/mounts', 'sysfs /sys sysfs rw 0 0\n'), /configfs is not mounted/],
    ['foreign subsystem', g => mkdirSync(g.at('sys/kernel/config/nvmet/subsystems/nqn.other')), /already has subsystems/],
    ['foreign port', g => mkdirSync(g.at('sys/kernel/config/nvmet/ports/2')), /already has ports/],
    ['listener', g => g.put('fake/ss-listen', 'LISTEN 0 128 0.0.0.0:4420 0.0.0.0:*\n'), /already listens on port 4420/],
  ];
  for (const [name, breakIt, reason] of guards) {
    const g = makeGuest('a');
    breakIt(g);
    refused(g, 'export', 'a', reason);
    assert.ok(nvmetEmpty(g) || name.startsWith('foreign'), name);
    assert.ok(workGone(g), name);
    assert.equal(g.log(), '', name);
  }
});

test('volume export: vol-c guards refuse before any connect', () => {
  const exported = (() => { const A = makeGuest('a'); return ok(A, 'export', 'a'); })();
  const guards = [
    ['disk on c', c => c.put('var/lib/cvl-drbd-proof/disk', ''), /must be diskless/],
    ['c primary', c => c.drbd({ peerRole: { c: 'Primary' } }), /Secondary, Diskless and closed/],
    ['c attached disk', c => c.drbd({ disk: { c: 'UpToDate' } }), /Secondary, Diskless/],
    ['c open', c => c.put('fake/drbd-open', 'true'), /closed/],
    ['c mounts drbd', c => c.put('proc/9/mountinfo', '40 22 147:71 / /mnt rw - ext4 /dev/drbd71 rw\n'), /in use on vol-c/],
    ['owner secondary', c => c.drbd({ primary: 'b' }), /does not see a as the connected UpToDate Primary/],
    ['owner disconnected', c => c.put('fake/drbd.json', readFileSync(c.at('fake/drbd.json'), 'utf8').replace(/"Connected"/, '"Connecting"')),
      /connected UpToDate Primary/],
    ['previous controller', c => mkdirSync(c.at('sys/class/nvme/nvme3')), /already has an NVMe controller/],
    ['previous subsystem', c => mkdirSync(c.at('sys/class/nvme-subsystem/nvme-subsys3')), /already has an NVMe controller/],
    ['previous connection', c => c.put('fake/ss-tcp', 'ESTAB 0 0 10.77.0.3:41000 10.77.0.1:4420\n'), /already has a connection/],
    ['c exports', c => mkdirSync(c.at('sys/kernel/config/nvmet/subsystems/nqn.x'), { recursive: true }), /exports NVMe subsystems/],
    ['nvme-cli', c => c.extra('nvme() { [[ $1 == version ]] && echo "nvme version 2.6"; }'), /nvme-cli 2\.8/],
    ['leftover state', c => mkdirSync(c.at('var/lib/cvl-drbd-proof/volume-export')), /detach the earlier attachment first/],
  ];
  for (const [name, breakIt, reason] of guards) {
    const c = makeGuest('c');
    publish(c, exported);
    breakIt(c);
    refused(c, 'attach', 'a', reason);
    assert.doesNotMatch(c.log(), /connect/, name);
    if (name !== 'leftover state') assert.ok(workGone(c), name);
  }
});

// -------------------------------------------------------------- rollback
test('volume export: a failed export rolls back exactly what it made', () => {
  const g = makeGuest('a');
  g.extra('cfg_write() { if [[ $1 == */enable && $2 == 1 ]]; then return 1; fi; printf "%s\\n" "$2" > "$R$1"; }');
  const result = failed(g, 'export', 'a', /unexpected error/);
  assert.equal(result.rollback, 'clean');
  assert.ok(nvmetEmpty(g) && workGone(g));

  const h = makeGuest('a');
  h.put('fake/drbd-open', 'false'); // the namespace never takes the device
  assert.equal(failed(h, 'export', 'a', /does not hold \/dev\/drbd71 open/).rollback, 'clean');
  assert.ok(nvmetEmpty(h) && workGone(h));

  const i = makeGuest('a');
  i.extra('cfs_rmdir() { return 1; }\ncfg_write() { if [[ $1 == */addr_trsvcid ]]; then return 1; fi; printf "%s\\n" "$2" > "$R$1"; }');
  assert.equal(failed(i, 'export', 'a', /unexpected error/).rollback, 'residue');
  assert.ok(!workGone(i));
});

test('volume export: a wrong or surprising attachment is rolled back by exact controller', () => {
  const faults = [
    ['wrong namespace', 'uuid=00000000-0000-4000-8000-000000000001', /derived namespace UUID/],
    ['wrong size', `size=${sectors - 8}`, /not the size of/],
    ['second controller id', 'cntlid=2', /single controller/],
    ['unbound source', 'address=traddr=10.77.0.1,trsvcid=4420,src_addr=10.77.0.3', /not bound to 10\.77\.0\.3/],
    ['other source', 'address=traddr=10.77.0.1,trsvcid=4420,host_traddr=10.77.0.3,src_addr=10.77.0.2', /does not leave from/],
    ['not live', 'state=connecting', /did not become live/],
  ];
  for (const [name, override, reason] of faults) {
    const A = makeGuest('a');
    const C = makeGuest('c');
    publish(C, ok(A, 'export', 'a'), override);
    assert.equal(failed(C, 'attach', 'a', reason).rollback, 'clean', name);
    assert.match(C.log(), /^disconnect --device=nvme0$/m, name);
    assert.deepEqual(C.ls('sys/class/nvme'), [], name);
    assert.ok(workGone(C), name);
  }

  const A = makeGuest('a');
  const C = makeGuest('c');
  publish(C, ok(A, 'export', 'a'), 'foreign=1');
  assert.equal(failed(C, 'attach', 'a', /controller other than this attachment/).rollback, 'clean');
  assert.deepEqual(C.ls('sys/class/nvme'), ['nvme1']); // never ours, never touched
  assert.doesNotMatch(C.log(), /nvme1/);

  const D = makeGuest('c');
  publish(D, { ...ok(makeGuest('b', { primary: 'b' }), 'export', 'b'), traddr: '10.77.0.2' });
  assert.equal(failed(D, 'attach', 'a', /nvme connect failed/).rollback, 'clean'); // the a names are not exported
  assert.doesNotMatch(D.log(), /disconnect/);
});

// ------------------------------------------------------------ withdrawal
test('volume export: withdraw and check-export touch only an exact, owned export', () => {
  const g = makeGuest('a');
  const a = namesFor(run, 'a');
  ok(g, 'export', 'a');
  mkdirSync(g.at('sys/kernel/config/nvmet/hosts/nqn.2014-08.org.nvmexpress:uuid:other'));
  refused(g, 'check-export', 'a', /entries that are not this export: host/);
  refused(g, 'withdraw', 'a', /entries that are not this export: host/);
  assert.deepEqual(g.ls(`sys/kernel/config/nvmet/subsystems/${a.nqn}/allowed_hosts`), [a.hostnqn]);
  rmSync(g.at('sys/kernel/config/nvmet/hosts/nqn.2014-08.org.nvmexpress:uuid:other'), { recursive: true });

  writeFileSync(g.at('var/lib/cvl-drbd-proof/volume-export/notes'), 'x');
  refused(g, 'withdraw', 'a', /files this tool did not make/);
  rmSync(g.at('var/lib/cvl-drbd-proof/volume-export/notes'));

  unlinkSync(g.at(`sys/kernel/config/nvmet/ports/1/subsystems/${a.nqn}`));
  refused(g, 'withdraw', 'a', /not complete; it changed outside this tool/);
  symlinkSync(g.at(`sys/kernel/config/nvmet/subsystems/${a.nqn}`), g.at(`sys/kernel/config/nvmet/ports/1/subsystems/${a.nqn}`));

  g.put('fake/ss-tcp', 'ESTAB 0 0 10.77.0.1:4420 10.77.0.9:5000\n');
  failed(g, 'check-export', 'a', /a host other than vol-c is connected: 10\.77\.0\.9/);
  refused(g, 'withdraw', 'a', /still connected/);
  g.put('fake/ss-tcp', '');
  assert.equal(ok(g, 'withdraw', 'a').result, 'withdrawn');
  assert.ok(nvmetEmpty(g) && workGone(g));

  // An export this tool did not make is never removed.
  const h = makeGuest('a');
  mkdirSync(h.at('sys/kernel/config/nvmet/subsystems/nqn.someone-else'));
  refused(h, 'withdraw', 'a', /without this run's state/);
  assert.deepEqual(h.ls('sys/kernel/config/nvmet/subsystems'), ['nqn.someone-else']);

  // State that names another owner or run is not this export.
  const i = makeGuest('a');
  ok(i, 'export', 'a');
  i.put('var/lib/cvl-drbd-proof/volume-export/state',
    readFileSync(i.at('var/lib/cvl-drbd-proof/volume-export/state'), 'utf8').replace(/^owner=a$/m, 'owner=b'));
  refused(i, 'withdraw', 'a', /belongs to another run, owner or verb \(owner\)/);
  refused(i, 'check-export', 'a', /belongs to another run/);
});

test('volume export: detach is orderly and exclusive', () => {
  const setup = () => {
    const A = makeGuest('a');
    const C = makeGuest('c');
    publish(C, ok(A, 'export', 'a'));
    ok(C, 'attach', 'a');
    return C;
  };
  const notLive = setup();
  notLive.put('sys/class/nvme/nvme0/state', 'connecting\n');
  refused(notLive, 'detach', 'a', /not live; an unconfirmed path is left/);
  failed(notLive, 'check-attach', 'a', /nvme0 is not live/);
  assert.doesNotMatch(notLive.log(), /disconnect|flush/);

  const flush = setup();
  flush.put('fake/flush-fails', '');
  failed(flush, 'detach', 'a', /could not be flushed/);
  assert.doesNotMatch(flush.log(), /disconnect/);
  assert.deepEqual(flush.ls('sys/class/nvme'), ['nvme0']);
  assert.ok(!workGone(flush));

  const foreign = setup();
  mkdirSync(foreign.at('sys/class/nvme/nvme1'));
  refused(foreign, 'detach', 'a', /controllers other than this run's nvme0/);
  assert.doesNotMatch(foreign.log(), /disconnect/);

  const partition = setup();
  mkdirSync(partition.at('sys/block/nvme0n1/nvme0n1p1'));
  symlinkSync(partition.at('sys/block/nvme0n1/nvme0n1p1'), partition.at('sys/class/block/nvme0n1p1'));
  writeFileSync(partition.at('sys/block/nvme0n1/nvme0n1p1/dev'), '259:1\n');
  partition.put('proc/50/mountinfo', '70 22 259:1 / /config rw - ext4 /dev/nvme0n1p1 rw\n');
  refused(partition, 'detach', 'a', /in use \(mounts and users: 1 0\)/);
  partition.put('proc/50/mountinfo', '');
  mkdirSync(partition.at('sys/block/nvme0n1/nvme0n1p1/holders/dm-1'), { recursive: true });
  refused(partition, 'detach', 'a', /in use \(mounts and users: 0 1\)/);

  const gone = setup();
  rmSync(gone.at('var/lib/cvl-drbd-proof/volume-export'), { recursive: true });
  refused(gone, 'detach', 'a', /without this run's state; leaving it alone/);
  assert.deepEqual(gone.ls('sys/class/nvme'), ['nvme0']);
});
