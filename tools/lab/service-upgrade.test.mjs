// Offline tests for the service upgrade rehearsal. The guest helper runs
// against service-upgrade-fake.mjs beneath a temporary directory, with its
// absolute paths rewritten there: no Lima, guest, VM, unit, containerd, mesh,
// registry or network operation starts. The helper's PATH holds only the
// fake's stubs and an allowlist of platform tools, linked by absolute path;
// the platform tools that change files refuse any absolute path outside the
// fake guest. The grader reads the evidence the fake run produced and
// variations of it.
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import {
  accessSync, chmodSync, constants, existsSync, lstatSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, readlinkSync,
  realpathSync, rmSync, statSync, symlinkSync, writeFileSync,
} from 'node:fs';
import { delimiter, isAbsolute, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { CGROUP_PARENT, EXIT, FILES, credentialFindings, grade, gradeDirectory } from './service-upgrade.mjs';

const guestScript = fileURLToPath(new URL('./service-upgrade-guest.sh', import.meta.url));
const fake = fileURLToPath(new URL('./service-upgrade-fake.mjs', import.meta.url));
const grader = fileURLToPath(new URL('./service-upgrade.mjs', import.meta.url));
const GUEST = 'cvl-lab-u1';
const TOKEN = 'SESSION-TOKEN-must-never-leave-the-guest';
const sha = bytes => createHash('sha256').update(bytes).digest('hex');
const OLD_BUILD = '620fd775c';
const NEW_BUILD = 'a1b2c3d4e5f6';
const SYSCTL = { 'net.ipv4.ip_forward': '0', 'net.ipv4.conf.all.rp_filter': '2', 'net.ipv4.conf.default.rp_filter': '2' };
const SYSCTL_BEFORE = 'net.ipv4.ip_forward=0\nnet.ipv4.conf.all.rp_filter=2\nnet.ipv4.conf.default.rp_filter=2\n' +
  'net.bridge.bridge-nf-call-iptables=absent\n';
const OPERATOR_COMMANDS = ['setup', 'login', 'org', 'project', 'node', 'permanent'];
// Commands the fake answers.
const commands = ['uname', 'systemd-detect-virt', 'stat', 'systemd-run', 'systemctl', 'nsenter', 'ip', 'sha256sum',
  'pgrep', 'ss', 'nft', 'busybox', 'timeout', 'mount', 'umount', 'mountpoint', 'findmnt', 'sysctl', 'curl',
  'truncate', 'mkfs.ext4', 'conntrack', 'flock', 'sleep', 'fake-uuid', 'rmdir'];
// Platform tools the helper runs for real; they only read or print.
const readers = ['bash', 'cat', 'awk', 'grep', 'head', 'tr', 'base64', 'cut', 'date', 'sort', 'jq', 'readlink', 'sed'];
// Platform tools that change files: each runs behind a wrapper that refuses
// an absolute path outside the fake guest.
const writers = ['mkdir', 'install', 'cp', 'chmod', 'mv', 'rm', 'find', 'mktemp'];
// Absolute paths the rewritten helper may still name, each for a reason:
// the interpreter, the null device, the password source, the unit HOME and
// the container's own httpd, document root and PATH tail.
const STILL_ABSOLUTE = ['/bin/bash', '/dev/null', '/dev/urandom', '/root', '/bin/httpd', '/etc', '/sbin:/bin'];
assert.deepEqual(commands.filter(name => readers.includes(name) || writers.includes(name)), []);

// The first executable regular file named NAME on the test's own PATH,
// outside the fixture: never a stub and never the fixture itself.
const platformCache = new Map();
function platformTool(name, top) {
  if (!platformCache.has(name)) {
    let found = null;
    for (const directory of (process.env.PATH ?? '').split(delimiter)) {
      if (!isAbsolute(directory)) continue;
      const path = join(directory, name);
      try {
        accessSync(path, constants.X_OK);
        if (!statSync(path).isFile()) continue;
      } catch {
        continue;
      }
      found = path;
      break;
    }
    platformCache.set(name, found);
  }
  const path = platformCache.get(name);
  if (path === null) return null;
  for (const candidate of [path, realpathSync(path)]) {
    assert.ok(!candidate.startsWith(top + '/') && !/\/c(?:nv|vl)-upgrade-/.test(candidate), `${name} resolves into a fixture`);
  }
  return path;
}
const requiredTool = (name, top) => platformTool(name, top) ?? assert.fail(`the test needs ${name} on PATH`);

const wrapper = name => `#!/bin/sh\nexec "$FAKE_NODE" "$FAKE" ${name} "$@"\n`;
// The most frequent calls answer in sh; the rest go to the fake. A fast path
// names every platform tool it uses by absolute path, so no stub runs itself.
function shim(name, top) {
  const tool = tool => requiredTool(tool, top);
  const fastPaths = {
    sleep: 'exit 0',
    uname: 'case $1 in -s) echo Linux ;; *) echo "${FAKE_MACHINE:-aarch64}" ;; esac',
    'systemd-detect-virt': 'echo "${FAKE_VIRT:-kvm}"; [ "${FAKE_VIRT:-kvm}" != none ]',
    stat: `for p; do :; done
mode=$('${tool('stat')}' -c %a "$p" 2>/dev/null || '${tool('stat')}' -f %Lp "$p") || exit 1
echo "0 $mode"`,
    systemctl: `unit=; for a; do unit=$a; done
case $1 in
  is-active)
    if [ -s "$LAB_GUEST/.units/$unit" ]; then [ "$2" = --quiet ] || echo active; exit 0; fi
    [ "$2" = --quiet ] || echo inactive; exit 3 ;;
  show) if [ -s "$LAB_GUEST/.units/$unit" ]; then '${tool('cat')}' "$LAB_GUEST/.units/$unit"; echo; else echo 0; fi; exit 0 ;;
esac
exec "$FAKE_NODE" "$FAKE" systemctl "$@"`,
    // Only "timeout SECONDS COMMAND...", run without a bound; never itself.
    timeout: `case $1 in ''|*[!0-9]*) echo "timeout: unsupported duration $1" >&2; exit 125 ;; esac
shift
[ "$1" != timeout ] || exit 125
exec "$@"`,
  };
  const openssl = platformTool('openssl', top);
  if (openssl) {
    fastPaths.sha256sum = `[ "$1" = --check ] && exec "$FAKE_NODE" "$FAKE" sha256sum "$@"
[ "$1" = -- ] && shift
h=$('${openssl}' dgst -sha256 -r "$1" 2>/dev/null) || { echo "sha256sum: $1: No such file" >&2; exit 1; }
printf '%s  %s\\n' "\${h%% *}" "$1"`;
  }
  return fastPaths[name] ? `#!/bin/sh\n${fastPaths[name]}\n` : wrapper(name);
}

// A platform tool that writes, confined to the fake guest. rm drops
// --one-file-system, which the BSD rm lacks; the guest is one plain directory.
const confined = (name, path) => `#!/bin/sh
for arg; do
  case $arg in
    /*) case $arg in "$LAB_GUEST"/*) ;; *) echo "${name}: refusing $arg outside the fake guest" >&2; exit 97 ;; esac ;;
  esac
done
${name === 'rm' ? 'for arg; do shift; [ "$arg" = --one-file-system ] || set -- "$@" "$arg"; done\n' : ''}exec '${path}' "$@"
`;

// The fake mesh provisioner: forwarding must already be on for a prepare,
// while its dry run only reports the setting.
const provisioner = bash => `#!${bash}
mode=$1
shift
dry=false ack=false
for arg; do case $arg in --dry-run) dry=true ;; --acknowledge-host-forwarding) ack=true ;; esac; done
forwarding=$(sysctl -n net.ipv4.ip_forward) || exit 1
printf 'forwarding=%s %s %s\\n' "$forwarding" "$mode" "$*" >> "$LAB_GUEST/.provision"
if [ "$dry" = true ]; then printf 'Host IPv4 forwarding setting: %s\\n' "$forwarding"; exit 0; fi
if [ "$mode" = prepare ] && [ "$ack" = false ]; then echo 'mesh provisioning: pass --acknowledge-host-forwarding' >&2; exit 1; fi
if [ "$mode" = prepare ] && [ "$forwarding" != 1 ]; then
  echo 'mesh provisioning: host IPv4 forwarding must already be enabled' >&2
  exit 1
fi
`;

const rewrite = text => text
  .replaceAll('$EUID == 0', '0 == 0')
  .replaceAll('test -S ', 'test -e ')
  .replace(/new_uuid\(\) \{ [^}]*\}/, 'new_uuid() { fake-uuid; }')
  .replace(/^proc=\/proc$/m, 'proc=$LAB_GUEST/proc')
  .replaceAll(/^(short|start|gate|ready)_wait=\d+$/gm, '$1_wait=4')
  .replaceAll(/(?<![\w$])\/(etc|var|opt|sys|run|proc|usr)\//g, '$LAB_GUEST/$1/');
const absolutePaths = text => [...new Set([...text.matchAll(
  /(?<![\w$.-])\/(?:etc|var|opt|sys|run|proc|usr|root|bin|sbin|lib|lib64|home|tmp|dev|boot|srv|mnt|media|Library|Users|Volumes|private)\b[^\s"'`;)|]*/g,
)].map(match => match[0]))].sort();

// A provisioned lab guest: marker, Lima hostname, synced source with the mesh
// provisioner, the lab container runtime and both releases' staged inputs.
function guestWorld(t, overrides = {}) {
  const prefix = process.env.CANAVERAL_LAB_TEST_TMPDIR;
  const top = mkdtempSync(prefix ? `${prefix}/cvl-upgrade-${GUEST}.` : `/tmp/cvl-upgrade-${GUEST}.`);
  t.after(() => rmSync(top, { recursive: true, force: true }));
  const G = join(top, 'g');
  const bin = join(top, 'bin');
  const bash = requiredTool('bash', top);
  for (const dir of [bin, 'etc', 'proc/sys/kernel/random', 'opt/canaveral-lab/source/tools/lab/mesh',
    'opt/canaveral-container-runtime/bin', 'sys/fs/cgroup', 'run/netns', 'var/lib', 'usr/lib', 'inputs']) {
    mkdirSync(dir.startsWith('/') ? dir : join(G, dir), { recursive: true });
  }
  const write = (path, text, mode = 0o644) => { writeFileSync(join(G, path), text); chmodSync(join(G, path), mode); };
  write('etc/canaveral-lab-guest', '', 0o600);
  write('proc/sys/kernel/random/boot_id', '6f1c1a2e-0d7b-4c39-9a51-2c1f6a0b9d11\n');
  write('proc/sys/kernel/hostname', `lima-${GUEST}\n`);
  write('sys/fs/cgroup/cgroup.controllers', 'cpuset cpu io memory hugetlb pids rdma misc\n');
  write('sys/fs/cgroup/cgroup.subtree_control', overrides.subtree ?? 'cpuset cpu io memory pids\n');
  write('opt/canaveral-lab/source/tools/lab/mesh/linux-links.sh', '');
  write('opt/canaveral-lab/source/tools/lab/mesh/provision-linux.sh', provisioner(bash), 0o755);
  for (const tool of ['containerd', 'ctr', 'containerd-shim-runc-v2', 'runc']) {
    write(`opt/canaveral-container-runtime/bin/${tool}`, tool === 'ctr' ? wrapper('ctr') : `#!/bin/sh\n# ${tool}\n`, 0o755);
  }
  write('opt/canaveral-container-runtime/binaries.sha256', ['containerd', 'ctr', 'containerd-shim-runc-v2', 'runc']
    .map(tool => `${sha(readFileSync(join(G, 'opt/canaveral-container-runtime/bin', tool)))}  bin/${tool}`).join('\n') + '\n');
  write('opt/canaveral-container-runtime/version', '2.4.2\n');
  for (const release of ['old', 'new']) {
    write(`inputs/canaverald-${release}`, `#!/bin/sh\n# release ${release}\nexec "$FAKE_NODE" "$FAKE" canaverald ${release} "$@"\n`, 0o755);
    write(`inputs/canaveral-${release}`, `#!/bin/sh\n# release ${release} cli\nexec "$FAKE_NODE" "$FAKE" canaveral ${release} "$@"\n`, 0o755);
  }
  for (const name of commands) writeFileSync(join(bin, name), shim(name, top), { mode: 0o755 });
  for (const name of readers) symlinkSync(requiredTool(name, top), join(bin, name));
  for (const name of writers) writeFileSync(join(bin, name), confined(name, requiredTool(name, top)), { mode: 0o755 });
  writeFileSync(join(G, '.calls'), '');
  const { subtree, ...initial } = overrides;
  writeFileSync(join(G, '.world.json'), JSON.stringify({
    units: {}, tasks: [], containers: [], snapshots: [], mounts: [], nextPid: 1000, nextPermit: 41, sequence: 1,
    uuid: 0, gate: 'closed', installation: '11111111-1111-4111-8111-111111111111',
    node: '22222222-2222-4222-8222-222222222222', account: '33333333-3333-4333-8333-333333333333', token: TOKEN,
    sysctl: { ...SYSCTL }, ...initial,
  }));
  const script = join(top, 'service-upgrade-guest.sh');
  writeFileSync(script, rewrite(readFileSync(guestScript, 'utf8')));
  const inputs = Object.fromEntries(['old', 'new'].map(release => {
    const path = join(G, `inputs/canaverald-${release}`);
    const cli = join(G, `inputs/canaveral-${release}`);
    return [release, { path, sha256: sha(readFileSync(path)), cli, cliSha256: sha(readFileSync(cli)) }];
  }));
  const env = { PATH: bin, LAB_GUEST: G, FAKE: fake, FAKE_NODE: process.execPath, LC_ALL: 'C',
    ...(overrides.machine ? { FAKE_MACHINE: overrides.machine } : {}),
    ...(overrides.virt ? { FAKE_VIRT: overrides.virt } : {}) };
  const run = (step, ...rest) => {
    const result = spawnSync(bash, [script, step, GUEST, ...rest], { env, encoding: 'utf8', cwd: top });
    return { ...result, json: () => JSON.parse(result.stdout) };
  };
  // The same, without blocking, so independent fixtures run side by side.
  const runAsync = (step, ...rest) => new Promise((resolve, reject) => {
    const child = spawn(bash, [script, step, GUEST, ...rest], { env, cwd: top });
    let stdout = '';
    let stderr = '';
    child.stdout.on('data', chunk => { stdout += chunk; });
    child.stderr.on('data', chunk => { stderr += chunk; });
    child.on('error', reject);
    child.on('close', status => resolve({ status, stdout, stderr, json: () => JSON.parse(stdout) }));
  });
  const ok = (step, ...rest) => {
    const result = run(step, ...rest);
    assert.equal(result.status, 0, `${step} failed: ${result.stderr}\n${result.stdout}`);
    return result;
  };
  const world = () => JSON.parse(readFileSync(join(G, '.world.json'), 'utf8'));
  const setWorld = change => writeFileSync(join(G, '.world.json'), JSON.stringify({ ...world(), ...change }));
  const calls = () => readFileSync(join(G, '.calls'), 'utf8').trim().split('\n').filter(Boolean).map(line => JSON.parse(line));
  const stageArgs = (change = {}) => {
    const values = { oldPath: inputs.old.path, oldSha: inputs.old.sha256, oldCli: inputs.old.cli, oldCliSha: inputs.old.cliSha256,
      oldBuild: OLD_BUILD, newPath: inputs.new.path, newSha: inputs.new.sha256, newCli: inputs.new.cli,
      newCliSha: inputs.new.cliSha256, newBuild: NEW_BUILD, ...change };
    return [values.oldPath, values.oldSha, values.oldCli, values.oldCliSha, values.oldBuild,
      values.newPath, values.newSha, values.newCli, values.newCliSha, values.newBuild];
  };
  const stage = () => ok('stage', ...stageArgs());
  const meshUp = () => { ok('mesh-up', '--dry-run'); return ok('mesh-up', '--acknowledge-host-forwarding'); };
  const provisions = () => (existsSync(join(G, '.provision'))
    ? readFileSync(join(G, '.provision'), 'utf8').trim().split('\n') : []);
  const root = join(G, 'var/lib/canaveral-upgrade-lab');
  return { G, top, bin, bash, script, root, run, runAsync, ok, world, setWorld, calls, stage, stageArgs, meshUp,
    provisions, inputs, write };
}

// The whole rehearsal against one fake guest, up to the formed host.
function formed(t, overrides) {
  const fixture = guestWorld(t, overrides);
  fixture.ok('preflight');
  fixture.stage();
  fixture.ok('start-control');
  fixture.meshUp();
  fixture.ok('tenant');
  fixture.ok('host-prepare');
  fixture.ok('start-host');
  fixture.ok('create-service');
  return fixture;
}

let shared;
// One full rehearsal reused by the evidence and grading tests.
function rehearsal(t) {
  if (shared) return shared;
  const fixture = formed({ after: () => {} });
  const outputs = { preflightSeen: true };
  outputs.rc1 = fixture.ok('snapshot', 'rc1-ready');
  outputs.daemonTransition = fixture.ok('upgrade-daemon');
  outputs.daemon = fixture.ok('snapshot', 'daemon-upgraded');
  outputs.executorTransition = fixture.ok('restart-executor');
  outputs.executor = fixture.ok('snapshot', 'executor-restarted');
  const evidence = join(fixture.top, 'evidence');
  mkdirSync(evidence);
  for (const name of Object.keys(FILES)) writeFileSync(join(evidence, FILES[name]), outputs[name].stdout);
  shared = { fixture, outputs, evidence, records: Object.fromEntries(Object.keys(FILES).map(name => [name, outputs[name].json()])) };
  t.after?.(() => {});
  return shared;
}
process.on('exit', () => { if (shared) rmSync(shared.fixture.top, { recursive: true, force: true }); });

// Every phase on a formed guest; the world is changed before the executor restart.
function upgraded(t, world) {
  const fixture = formed(t);
  const outputs = { rc1: fixture.ok('snapshot', 'rc1-ready') };
  outputs.daemonTransition = fixture.ok('upgrade-daemon');
  outputs.daemon = fixture.ok('snapshot', 'daemon-upgraded');
  fixture.setWorld(world);
  outputs.executorTransition = fixture.ok('restart-executor');
  outputs.executor = fixture.ok('snapshot', 'executor-restarted');
  return { fixture, outputs,
    records: Object.fromEntries(Object.keys(FILES).map(name => [name, outputs[name].json()])) };
}
let unpolled;
// One rehearsal whose stop no poll sees, reused by the watch tests.
function unpolledRehearsal() {
  unpolled ??= upgraded({ after: () => {} }, { stopUnpolled: true });
  return unpolled;
}
process.on('exit', () => { if (unpolled) rmSync(unpolled.fixture.top, { recursive: true, force: true }); });

const evidenceOf = records => ({
  records,
  texts: Object.fromEntries(Object.entries(records).map(([name, record]) => [name, JSON.stringify(record)])),
});
const clone = value => JSON.parse(JSON.stringify(value));
const statusOf = (result, id) => result.checks.find(item => item.id === id)?.status;
const sysctlWrites = calls => calls.filter(([name, ...rest]) => name === 'sysctl' && rest.some(arg => arg.includes('=')));

test('service upgrade test fake runs on an allowlisted PATH and rewrites every guest system path', t => {
  const fixture = guestWorld(t);
  const allowed = new Set([...commands, ...readers, ...writers]);
  for (const name of readdirSync(fixture.bin)) {
    assert.ok(allowed.has(name), `${name} is not on the allowlist`);
    const path = join(fixture.bin, name);
    if (readers.includes(name)) {
      assert.ok(lstatSync(path).isSymbolicLink(), name);
      const target = readlinkSync(path);
      assert.ok(isAbsolute(target) && !target.startsWith(fixture.top + '/'), `${name} links to ${target}`);
      continue;
    }
    const text = readFileSync(path, 'utf8');
    // A stub names a platform tool only by absolute path, and never itself.
    for (const line of text.split('\n').slice(1)) {
      assert.ok(!new RegExp(`(^|[;|&(]\\s*|\\$\\()${name.replace('.', '\\.')}(\\s|$)`).test(line.trim()), `${name} runs itself: ${line}`);
    }
    if (writers.includes(name)) assert.match(text, /\nexec '\/[^']+' "\$@"\n$/);
  }
  // A writer refuses a path outside the guest and leaves it alone.
  const outside = join(fixture.top, 'outside');
  writeFileSync(outside, 'keep');
  const refused = spawnSync(join(fixture.bin, 'rm'), ['-f', '--', outside], {
    env: { PATH: fixture.bin, LAB_GUEST: fixture.G }, encoding: 'utf8' });
  assert.equal(refused.status, 97);
  assert.equal(readFileSync(outside, 'utf8'), 'keep');
  // The rewritten helper names no host path except the reviewed few.
  const rewritten = readFileSync(fixture.script, 'utf8');
  assert.deepEqual(absolutePaths(rewritten), [...STILL_ABSOLUTE].sort());
});

test('service upgrade guest refuses before any change without the marker, a VM, the guest hostname or ARM64 Linux', async t => {
  const cases = [
    [fixture => rmSync(join(fixture.G, 'etc/canaveral-lab-guest')), /disposable guest marker/],
    [fixture => chmodSync(join(fixture.G, 'etc/canaveral-lab-guest'), 0o644), /disposable guest marker/],
    [{ virt: 'none' }, /no virtual machine/],
    [fixture => fixture.write('proc/sys/kernel/hostname', 'lima-cvl-lab-other\n'), /hostname is not lima-cvl-lab-u1/],
    [{ machine: 'x86_64' }, /Linux ARM64/],
    [fixture => rmSync(join(fixture.G, 'opt/canaveral-lab/source'), { recursive: true }), /synced lab source/],
  ];
  await Promise.all(cases.map(async ([change, message]) => {
    const fixture = guestWorld(t, typeof change === 'function' ? {} : change);
    if (typeof change === 'function') change(fixture);
    for (const step of ['preflight', 'stage', 'start-control', 'cleanup']) {
      const result = await fixture.runAsync(step);
      assert.notEqual(result.status, 0, step);
      assert.match(result.stderr, message, step);
    }
    assert.ok(!existsSync(fixture.root));
    const changing = fixture.calls().filter(([name]) => ['systemd-run', 'systemctl', 'mount', 'sysctl', 'curl'].includes(name));
    assert.deepEqual(changing, []);
  }));
  const fixture = guestWorld(t);
  // The unmodified helper refuses another name before it runs any command:
  // its PATH is an empty directory.
  const empty = join(fixture.top, 'empty');
  mkdirSync(empty);
  const named = spawnSync(fixture.bash, [guestScript, 'preflight', 'not-a-lab-guest'],
    { encoding: 'utf8', env: { PATH: empty, LC_ALL: 'C' }, cwd: empty });
  assert.notEqual(named.status, 0);
  assert.match(named.stderr, /cvl-lab-\* lab guest name/);
  assert.equal(fixture.run('preflight').status, 0);
});

test('service upgrade preflight refuses unmanaged state and missing runtime prerequisites', async t => {
  const clean = guestWorld(t);
  const passed = clean.ok('preflight').json();
  assert.equal(passed.ok, true);
  assert.deepEqual(passed.refusals, []);
  const cases = [
    [fixture => mkdirSync(join(fixture.G, 'var/lib/canaveral-core')), /installed Canaveral exists/],
    [fixture => mkdirSync(fixture.root), /already exists; run cleanup/],
    [fixture => fixture.setWorld({ knownUnits: 'canaveral-core.service loaded active running\n' }), /systemd already knows a canaveral unit/],
    [fixture => fixture.setWorld({ unitFiles: 'canaveral-core.service enabled\n' }), /unit file is installed/],
    [fixture => fixture.setWorld({ processes: ['containerd'] }), /a containerd process is running/],
    [fixture => fixture.setWorld({ processes: ['canaverald'] }), /a canaverald process is running/],
    [fixture => fixture.setWorld({ processes: ['containerd-shim-runc-v2'] }), /a containerd-shim-runc-v2 process is running/],
    [fixture => writeFileSync(join(fixture.G, 'run/netns/cnvupg'), ''), /netns\/cnvupg already exists/],
    [fixture => writeFileSync(join(fixture.G, 'run/netns/cnv-mesh'), ''), /netns\/cnv-mesh already exists/],
    [fixture => writeFileSync(join(fixture.G, 'run/netns/cvl-mesh'), ''), /netns\/cvl-mesh already exists/],
    [fixture => mkdirSync(join(fixture.G, 'sys/fs/cgroup/canaveral-upgrade-lab')), /canaveral-upgrade-lab already exists/],
    [fixture => fixture.setWorld({ links: ['cnvupg-host'] }), /link cnvupg-host already exists/],
    [fixture => fixture.setWorld({ links: ['cnv-mesh-host'] }), /link cnv-mesh-host already exists/],
    [fixture => fixture.setWorld({ links: ['cvl-mesh-host'] }), /link cvl-mesh-host already exists/],
    [fixture => fixture.setWorld({ extraAddresses: '5: br0    inet 10.84.0.1/28 scope global br0\n' }), /an address in/],
    [fixture => fixture.setWorld({ extraRoutes: '198.18.124.2 via 192.168.104.2 dev eth0 proto 99\n' }), /a route in/],
    [fixture => fixture.setWorld({ nft: 'table inet cnv_project_boundary\n' }), /nftables table exists/],
    [fixture => fixture.setWorld({ nft: 'table bridge cb0123456789ab\n' }), /nftables table exists/],
    [fixture => fixture.setWorld({ nft: 'table inet cb0123456789ab\n' }), /nftables table exists/],
    [fixture => fixture.setWorld({ links: ['cb0123456789ab'] }), /project network link exists/],
    [fixture => fixture.setWorld({ links: ['cv0123456789ab@if3'] }), /project network link exists/],
    [fixture => fixture.setWorld({ listeners: 'tcp LISTEN 0 128 127.0.0.1:18080 0.0.0.0:*\n' }), /a listener already uses port/],
    [fixture => fixture.setWorld({ busyboxApplets: ['httpd', 'wget'] }), /busybox lacks nslookup/],
    [fixture => rmSync(join(fixture.G, 'opt/canaveral-container-runtime/bin/runc')), /missing .*runc from lab container-runtime/],
    [fixture => fixture.write('opt/canaveral-container-runtime/bin/containerd', '#!/bin/sh\n# swapped\n', 0o755), /differ from/],
    [fixture => rmSync(join(fixture.G, 'opt/canaveral-lab/source/tools/lab/mesh/provision-linux.sh')), /provision-linux\.sh/],
    [fixture => fixture.write('sys/fs/cgroup/cgroup.controllers', 'cpu memory\n'), /lacks the pids controller/],
    [fixture => {
      mkdirSync(join(fixture.G, 'run/canaveral-mesh'));
      writeFileSync(join(fixture.G, 'run/canaveral-mesh/other'), '');
    }, /already holds a mesh namespace; use an exclusive guest/],
    [fixture => fixture.setWorld({ sysctl: {} }), /cannot read net\.ipv4\.ip_forward/],
  ];
  await Promise.all(cases.map(async ([change, message], index) => {
    const fixture = guestWorld(t);
    change(fixture);
    const result = await fixture.runAsync('preflight');
    assert.equal(result.status, 1, String(message));
    const report = result.json();
    assert.equal(report.ok, false);
    assert.ok(report.refusals.some(reason => message.test(reason)), `${message}: ${report.refusals}`);
    if (index % 6 === 0) {
      const staged = await fixture.runAsync('stage', ...fixture.stageArgs());
      assert.equal(staged.status, 1, String(message));
      assert.equal(existsSync(join(fixture.root, 'claim.json')), false);
    }
    assert.deepEqual(fixture.calls().filter(([name]) => ['systemd-run', 'mount'].includes(name)), []);
    assert.deepEqual(sysctlWrites(fixture.calls()), []);
  }));
});

test('service upgrade stage claims the guest, verifies both binaries and refuses a second claim', t => {
  const fixture = guestWorld(t);
  const staged = fixture.stage().json();
  assert.equal(staged.guest, GUEST);
  assert.deepEqual(staged.builds, {
    old: { build: OLD_BUILD, sha256: fixture.inputs.old.sha256, version: 'canaverald 0.10.0-rc.1',
      cli_sha256: fixture.inputs.old.cliSha256, cli_version: 'canaveral 0.10.0-rc.1' },
    new: { build: NEW_BUILD, sha256: fixture.inputs.new.sha256, version: 'canaverald 0.10.0',
      cli_sha256: fixture.inputs.new.cliSha256, cli_version: 'canaveral 0.10.0' },
  });
  assert.deepEqual(staged.busybox, { nslookup_type_a: true });
  for (const release of ['old', 'new']) {
    assert.equal(sha(readFileSync(join(fixture.root, 'bin', release, 'canaverald'))), fixture.inputs[release].sha256);
    assert.equal(sha(readFileSync(join(fixture.root, 'bin', release, 'canaveral'))), fixture.inputs[release].cliSha256);
  }
  const claim = JSON.parse(readFileSync(join(fixture.root, 'claim.json'), 'utf8'));
  assert.equal(claim.address, '192.168.104.10');
  assert.equal(claim.gateway, '192.168.104.2');
  // The sysctls are recorded at stage, before any step changes one.
  assert.equal(readFileSync(join(fixture.root, 'sysctl.before'), 'utf8'), SYSCTL_BEFORE);
  assert.deepEqual(sysctlWrites(fixture.calls()), []);
  // Each build's flags were read offline from its own help, and the daemon
  // was shown to refuse the operator's setup.
  const probes = fixture.calls().filter(([, , ...rest]) => rest.includes('--help')).map(([name, release, ...rest]) =>
    `${release} ${name} ${rest.filter(arg => arg !== '--help').join(' ')}`.trim());
  for (const release of ['old', 'new']) {
    for (const probe of ['canaverald serve', 'canaverald status', 'canaverald mesh-worker', 'canaverald host-executor',
      'canaverald setup', 'canaveral', 'canaveral setup', 'canaveral login', 'canaveral org create',
      'canaveral project create', 'canaveral node update', 'canaveral permanent', 'canaveral permanent service create']) {
      assert.ok(probes.includes(`${release} ${probe}`), `${release} ${probe}`);
    }
  }
  assert.ok(probes.includes('new canaveral permanent service watch'));
  assert.ok(!probes.includes('old canaveral permanent service watch'));
  const again = fixture.run('stage', ...fixture.stageArgs());
  assert.equal(again.status, 1);
  assert.match(again.stdout, /already exists; run cleanup/);
  // Every later step checks the claim's guest and boot.
  fixture.write('proc/sys/kernel/random/boot_id', '7f1c1a2e-0d7b-4c39-9a51-2c1f6a0b9d12\n');
  const rebooted = fixture.run('start-control');
  assert.equal(rebooted.status, 1);
  assert.match(rebooted.stderr, /booted again since stage; only cleanup runs now/);
});

test('service upgrade stage refuses a digest, build or version that differs from the inputs', async t => {
  const cases = [
    [fixture => ({ oldSha: 'f'.repeat(64) }), /old canaverald digest differs/],
    [fixture => ({ newCliSha: 'e'.repeat(64) }), /new canaveral digest differs/],
    [fixture => ({ newSha: fixture.inputs.old.sha256 }), /four different SHA-256 digests/],
    [fixture => ({ oldCliSha: fixture.inputs.old.sha256 }), /four different SHA-256 digests/],
    [() => ({ newBuild: OLD_BUILD }), /two different hexadecimal build IDs/],
    [() => ({ oldBuild: 'v0.10.0-rc.1' }), /hexadecimal build IDs/],
    [() => ({ oldCli: 'inputs/canaveral-old' }), /must be absolute/],
    // A CLI staged as the daemon reports the CLI's name.
    [fixture => ({ oldPath: fixture.inputs.old.cli, oldSha: fixture.inputs.old.cliSha256,
      oldCli: fixture.inputs.old.path, oldCliSha: fixture.inputs.old.sha256 }), /old canaverald reports 'canaveral 0\.10\.0-rc\.1'/],
    [fixture => { fixture.setWorld({ oldVersion: 'canaverald 0.9.4' }); return {}; }, /reports 'canaverald 0.9.4'/],
    [fixture => { fixture.setWorld({ newVersion: 'canaverald 0.10.0-rc.1' }); return {}; }, /new canaverald reports/],
    [fixture => { fixture.setWorld({ oldCliVersion: 'canaveral 0.9.4' }); return {}; }, /old canaveral reports 'canaveral 0.9.4'/],
    [fixture => { fixture.setWorld({ newCliVersion: 'canaveral 0.10.1' }); return {}; }, /not the new canaverald's version/],
    [fixture => { fixture.setWorld({ helpMissing: { 'old canaverald serve': ['--system'] } }); return {}; },
      /old canaverald serve lacks --system/],
    [fixture => { fixture.setWorld({ helpMissing: { 'new canaveral setup': ['--credential-file'] } }); return {}; },
      /new canaveral setup lacks --credential-file/],
    [fixture => { fixture.setWorld({ helpMissing: { 'new canaveral permanent service watch': ['--cursor'] } }); return {}; },
      /new canaveral permanent service watch lacks --cursor/],
  ];
  await Promise.all(cases.map(async ([change, message]) => {
    const fixture = guestWorld(t);
    const result = await fixture.runAsync('stage', ...fixture.stageArgs(change(fixture)));
    assert.equal(result.status, 1, String(message));
    assert.match(result.stderr, message);
    assert.deepEqual(sysctlWrites(fixture.calls()), []);
  }));
});

test('service upgrade mesh-up requires a reviewed dry run and acknowledgement, enables forwarding before the provisioner and cleanup restores what it changed', t => {
  const fixture = guestWorld(t);
  fixture.stage();
  fixture.ok('start-control');
  assert.match(fixture.run('mesh-up').stderr, /needs --dry-run first/);
  assert.match(fixture.run('mesh-up', '--acknowledge-host-forwarding').stderr, /run mesh-up --dry-run and review/);
  assert.deepEqual(sysctlWrites(fixture.calls()), []);
  assert.deepEqual(fixture.provisions(), []);
  const dry = fixture.ok('mesh-up', '--dry-run').stdout;
  assert.match(dry, /Host IPv4 forwarding setting: 0/);
  assert.match(dry, /helper sysctl net\.ipv4\.ip_forward: 0 -> 1, restored by cleanup/);
  assert.match(dry, /helper sysctl net\.ipv4\.conf\.all\.rp_filter: 2 -> 0, restored by cleanup/);
  assert.match(dry, /helper sysctl net\.bridge\.bridge-nf-call-iptables: absent at stage, left alone/);
  assert.deepEqual(sysctlWrites(fixture.calls()), []);
  // A sysctl that moved after stage stops the step before any change.
  fixture.setWorld({ sysctl: { ...SYSCTL, 'net.ipv4.conf.all.rp_filter': '1' } });
  assert.match(fixture.run('mesh-up', '--acknowledge-host-forwarding').stderr, /changed since stage; destroy the guest/);
  assert.deepEqual(sysctlWrites(fixture.calls()), []);
  fixture.setWorld({ sysctl: { ...SYSCTL } });
  fixture.ok('mesh-up', '--acknowledge-host-forwarding');
  const topology = '--namespace cnvupg --host-link cnvupg-host --installation 11111111-1111-4111-8111-111111111111 ' +
    '--node 22222222-2222-4222-8222-222222222222 --endpoint 198.18.124.1 --gateway 169.254.241.1 --peer 198.18.124.2=192.168.104.2';
  assert.deepEqual(fixture.provisions(), [`forwarding=0 prepare --dry-run ${topology}`,
    `forwarding=1 prepare --acknowledge-host-forwarding ${topology}`]);
  assert.deepEqual(fixture.world().sysctl, { 'net.ipv4.ip_forward': '1', 'net.ipv4.conf.all.rp_filter': '0',
    'net.ipv4.conf.default.rp_filter': '0' });
  assert.equal(readFileSync(join(fixture.root, 'sysctl.applied'), 'utf8'),
    'net.ipv4.ip_forward\nnet.ipv4.conf.all.rp_filter\nnet.ipv4.conf.default.rp_filter\n');
  for (const option of ['--dry-run', '--acknowledge-host-forwarding']) {
    assert.match(fixture.run('mesh-up', option).stderr, /already changed the sysctls/);
  }
  fixture.ok('tenant');
  fixture.ok('host-prepare');
  // Every root controller was already enabled, so the root was not written.
  assert.equal(readFileSync(join(fixture.G, 'sys/fs/cgroup/cgroup.subtree_control'), 'utf8'), 'cpuset cpu io memory pids\n');
  assert.equal(existsSync(join(fixture.root, 'cgroup.enabled')), false);
  writeFileSync(join(fixture.G, 'sys/fs/cgroup/canaveral-upgrade-lab/cgroup.events'), 'populated 0\n');
  assert.equal(fixture.ok('cleanup').json().ok, true);
  assert.deepEqual(fixture.world().sysctl, SYSCTL);
  assert.match(fixture.provisions().pop(), new RegExp(`^forwarding=1 teardown ${topology}$`));

  // Only the missing controller is enabled, and only it is disabled again.
  const partial = guestWorld(t, { subtree: 'cpu memory\n' });
  partial.stage();
  partial.ok('start-control');
  partial.meshUp();
  partial.ok('tenant');
  partial.ok('host-prepare');
  assert.equal(readFileSync(join(partial.G, 'sys/fs/cgroup/cgroup.subtree_control'), 'utf8'), '+pids\n');
  assert.equal(readFileSync(join(partial.root, 'cgroup.enabled'), 'utf8'), 'pids\n');
  writeFileSync(join(partial.G, 'sys/fs/cgroup/canaveral-upgrade-lab/cgroup.events'), 'populated 0\n');
  partial.ok('cleanup');
  assert.equal(readFileSync(join(partial.G, 'sys/fs/cgroup/cgroup.subtree_control'), 'utf8'), '-pids\n');
});

test('service upgrade guest runs the RC1 sole voter, mesh worker and executor with the documented flags', t => {
  const { fixture } = rehearsal(t);
  const { root } = fixture;
  const state = join(root, 'node/state');
  const runtime = join(root, 'node/runtime');
  const started = short => fixture.calls().filter(([name, ...rest]) => name === 'systemd-run' &&
    rest.includes(`--unit=canaveral-upgrade-lab-${short}`)).map(call => ({
    command: call.slice(call.indexOf('--') + 1),
    env: Object.fromEntries(call.filter(arg => arg.startsWith('--setenv=')).map(arg => arg.slice(9).split(/=(.*)/s).slice(0, 2))),
    props: call.flatMap((arg, i) => (call[i - 1] === '-p' ? [arg] : [])),
    options: call.slice(1, call.indexOf('--')),
  }));
  const serve = started('serve')[1];
  assert.equal(serve.command[0], join(root, 'bin/old/canaverald'));
  assert.deepEqual(serve.command.slice(1), ['--output', 'json', 'serve', '--system', '--config', join(root, 'serve-config.json'),
    '--state-dir', state, '--runtime-dir', runtime,
    '--node-name', GUEST, '--bind', '127.0.0.1:18080', '--replication-bind', '127.0.0.1:18444',
    '--enrolment-bind', '192.168.104.10:18443', '--mesh-advertise', '198.18.124.1:51820',
    '--control', 'true', '--host', 'true', '--ordinary-renewal', 'true', '--registry-imports', join(root, 'imports.json')]);
  assert.deepEqual(serve.env, { HOME: '/root', CANAVERAL_HOST_EXECUTOR_QUEUE: join(root, 'host/queue') });
  assert.equal(readFileSync(join(root, 'serve-config.json'), 'utf8'), '{}\n');
  // systemd bounds every stop.
  for (const short of ['serve', 'mesh', 'containerd', 'executor']) {
    assert.ok(started(short).every(item => item.options.includes('--property=TimeoutStopSec=30')), short);
  }
  const executors = started('executor');
  assert.deepEqual(executors.map(item => item.command), ['old', 'new'].map(release => [join(root, `bin/${release}/canaverald`),
    'host-executor', '--state-dir', state, '--queue', join(root, 'host/queue'), '--config', join(root, 'host/executor.json')]));
  const [mesh] = started('mesh');
  assert.deepEqual(mesh.props, [`NetworkNamespacePath=${join(fixture.G, 'run/netns/cnvupg')}`,
    'AmbientCapabilities=CAP_NET_ADMIN CAP_BPF', 'CapabilityBoundingSet=CAP_NET_ADMIN CAP_BPF']);
  assert.deepEqual(mesh.command.slice(1, 5), ['--output', 'json', 'mesh-worker', '--socket']);
  assert.equal(mesh.command[0], join(root, 'bin/old/canaverald'));
  // The control-only start came first, without host flags or the queue.
  const starts = started('serve');
  assert.equal(starts.length, 3);
  assert.ok(!starts[0].command.includes('--host') && !('CANAVERAL_HOST_EXECUTOR_QUEUE' in starts[0].env));
  assert.deepEqual(fixture.provisions().map(line => line.split(' ').slice(0, 3).join(' ')),
    ['forwarding=0 prepare --dry-run', 'forwarding=1 prepare --acknowledge-host-forwarding']);
  const config = JSON.parse(readFileSync(join(root, 'host/executor.json'), 'utf8'));
  assert.equal(config.organisation, fixture.world().org);
  assert.equal(config.cgroupParent, join(fixture.G, 'sys/fs/cgroup/canaveral-upgrade-lab'));
  assert.deepEqual(config.range, { base: '10.84.0.0', prefix: 24, project_prefix: 28 });
  assert.equal(config.containerdVersion, '2.4.2');
  assert.match(config.ctr.sha256, /^[0-9a-f]{64}$/);
  const imports = JSON.parse(readFileSync(join(root, 'imports.json'), 'utf8'));
  assert.equal(imports[0].reference,
    'registry-1.docker.io/library/busybox@sha256:f6a95d611e0a8780fabdb2aec43e31275b2720dfefa3e41b16835bfc42454478');
  const spec = JSON.parse(readFileSync(join(root, 'spec.json'), 'utf8'));
  assert.deepEqual(spec.workload.config.containers[0].command, ['/bin/httpd']);
  assert.equal(spec.workload.config.containers[0].image.id, imports[0].imageId);
  assert.deepEqual(fixture.world().nodeUpdate.roles, { control: true, host: ['container'] });
  assert.deepEqual(fixture.world().nodeUpdate.tenancy, { kind: 'dedicated', organisationId: fixture.world().org });
  assert.equal(fixture.world().sysctl['net.ipv4.conf.all.rp_filter'], '0');
  assert.deepEqual(started('containerd')[0].command, [join(fixture.G, 'opt/canaveral-container-runtime/bin/containerd'),
    '--config', join(root, 'host/containerd.toml')]);
  assert.equal(readFileSync(join(root, 'sysctl.before'), 'utf8'), SYSCTL_BEFORE);
  // Steps refuse to run twice or out of order.
  for (const step of ['start-control', 'tenant', 'host-prepare', 'create-service']) {
    assert.equal(fixture.run(step).status, 1, step);
  }
  const early = guestWorld(t);
  early.stage();
  for (const step of ['mesh-up', 'tenant', 'host-prepare', 'start-host', 'create-service', 'upgrade-daemon', 'restart-executor']) {
    assert.equal(early.run(step).status, 1, step);
  }
});

test('service upgrade guest sends every operator command through the staged canaveral CLI of the serving release, never canaverald', t => {
  const { fixture } = rehearsal(t);
  const calls = fixture.calls();
  // canaverald answered only its version, help and local status.
  for (const [name, , ...rest] of calls.filter(([name]) => name === 'canaverald')) {
    const command = rest.filter((arg, i) => arg !== '--output' && rest[i - 1] !== '--output')[0];
    assert.ok(rest.includes('--help') || ['--version', 'status'].includes(command), `${name} ${rest.join(' ')}`);
    assert.ok(!rest.includes('--api') && !rest.includes('--session-file'), rest.join(' '));
  }
  assert.equal(fixture.world().daemonRefusals, undefined);
  // Each API call used the CLI of the release serve ran at the time.
  const upgrade = calls.findIndex(([name, ...rest]) => name === 'systemd-run' &&
    rest.includes('--unit=canaveral-upgrade-lab-serve') && rest.some(arg => arg.endsWith('/bin/new/canaverald')));
  assert.ok(upgrade > 0);
  const api = calls.map((call, index) => ({ call, index })).filter(({ call }) => call[0] === 'canaveral' && call.includes('--api'));
  assert.ok(api.length > 0);
  for (const { call, index } of api) {
    assert.equal(call[1], index < upgrade ? 'old' : 'new', call.join(' '));
    assert.deepEqual(call.slice(2, 8), ['--output', 'json', '--api', 'http://127.0.0.1:18080',
      '--session-file', join(fixture.root, 'operator/session.json')]);
  }
  for (const command of OPERATOR_COMMANDS) {
    assert.ok(api.some(({ call }) => call[8] === command), command);
  }
  // The fake daemon refuses an operator command as the real one does.
  const refused = spawnSync(fixture.inputs.old.path, ['--output', 'json', 'setup', '--credential-file', '/nonexistent'],
    { encoding: 'utf8', env: { LAB_GUEST: fixture.G, FAKE: fake, FAKE_NODE: process.execPath, PATH: fixture.bin } });
  assert.equal(refused.status, 2);
  assert.match(refused.stderr, /unrecognized subcommand 'setup'/);
});

test('service upgrade guest snapshots identity, PID, cgroup, DNS and the journal without credentials', t => {
  const { records, outputs, fixture } = rehearsal(t);
  const rc1 = records.rc1;
  assert.equal(rc1.phase, 'rc1-ready');
  assert.equal(rc1.serve.release, 'old');
  assert.equal(rc1.executor.release, 'old');
  assert.equal(rc1.running_tasks, 1);
  assert.match(rc1.task.id, /^cnv-[0-9a-f]{64}$/);
  assert.ok(rc1.task.cgroup.startsWith(CGROUP_PARENT) && rc1.task.cgroup.endsWith(rc1.task.id));
  assert.deepEqual(rc1.task.resolver, { nameserver: '10.84.0.1', search: 'cnv' });
  assert.deepEqual(rc1.task.dns.cnv, { name: `svc-${rc1.ids.service}.cnv`, query: 'a', rcode: 'noerror', addresses: [rc1.task.address] });
  assert.equal(rc1.task.dns.cvl.rcode, 'nxdomain');
  assert.equal(rc1.task.http, 'ok');
  assert.equal(rc1.journal_envelope, 'CNVREPL4');
  assert.deepEqual(rc1.queue_permits, [41]);
  assert.deepEqual(rc1.inventory.prefixes.tasks, { cnv: 1 });
  assert.deepEqual(rc1.inventory.read_errors, []);
  assert.deepEqual(rc1.service.observed.map(entry => [entry.permitId, entry.state]), [[41, 'ready']]);
  assert.equal(rc1.local_status.gate, 'open');
  assert.ok(fixture.calls().some(([name, ...rest]) => name === 'nsenter' && rest.includes('nslookup') && rest.includes('-type=a')));
  const executor = records.executor;
  assert.match(executor.task.id, /^cvl-/);
  assert.equal(executor.task.resolver.search, 'cvl');
  assert.equal(executor.task.dns.cvl.rcode, 'noerror');
  assert.equal(executor.task.dns.cnv.rcode, 'noerror');
  assert.equal(executor.journal_envelope, 'CNVREPL5');
  for (const [name, result] of Object.entries(outputs)) {
    if (typeof result !== 'object') continue;
    assert.ok(!result.stdout.includes(TOKEN) && !result.stderr.includes(TOKEN), `${name} leaked the session token`);
    assert.ok(!result.stdout.includes('SETUP-CREDENTIAL'), `${name} leaked the setup credential`);
    assert.deepEqual(credentialFindings(result.stdout), [], name);
  }
  // Snapshots only read: no unit, mount, sysctl or API write.
  const before = fixture.calls().length;
  fixture.ok('snapshot', 'executor-restarted');
  const writes = fixture.calls().slice(before).filter(([name, ...rest]) =>
    ['systemd-run', 'mount', 'umount', 'sysctl', 'curl'].includes(name) ||
    (name === 'systemctl' && !['is-active', 'show'].includes(rest[0])) ||
    (['canaverald', 'canaveral'].includes(name) && rest.some(arg => ['create', 'update', 'delete', 'login', 'setup'].includes(arg))));
  assert.deepEqual(writes, []);
  assert.equal(fixture.run('snapshot', 'mid-upgrade').status, 1);
});

test('service upgrade snapshot records an unreadable containerd list as unknown and uses nslookup -type=a only where BusyBox supports it', t => {
  const fixture = formed(t, { nslookupTypes: false });
  assert.deepEqual(JSON.parse(readFileSync(join(fixture.root, 'claim.json'), 'utf8')).busybox, { nslookup_type_a: false });
  const plain = fixture.ok('snapshot', 'rc1-ready').json();
  assert.equal(plain.task.dns.cnv.query, 'default');
  assert.equal(plain.task.dns.cnv.rcode, 'noerror');
  assert.ok(!fixture.calls().some(([name, ...rest]) => name === 'nsenter' && rest.includes('-type=a')));
  fixture.setWorld({ ctrFails: 1000 });
  const unknown = fixture.ok('snapshot', 'rc1-ready').json();
  assert.equal(unknown.running_tasks, null);
  assert.equal(unknown.task, null);
  assert.deepEqual(unknown.inventory.read_errors, ['containers', 'tasks', 'snapshots']);
  assert.equal(unknown.inventory.prefixes.tasks, null);
  assert.match(fixture.run('upgrade-daemon').stderr, /cannot read the containerd task list/);
  assert.equal(fixture.world().units['canaveral-upgrade-lab-serve'].active, true);
});

test('service upgrade daemon step replaces serve only and samples the task, executor, containerd and mesh worker throughout', t => {
  const { records, fixture } = rehearsal(t);
  const transition = records.daemonTransition;
  assert.equal(transition.before.serve.release, 'old');
  assert.equal(transition.after.serve.release, 'new');
  assert.notEqual(transition.before.serve.pid, transition.after.serve.pid);
  assert.deepEqual(transition.after.executor, transition.before.executor);
  for (const role of ['containerd', 'mesh']) {
    assert.equal(transition.before[role].active, true, role);
    assert.deepEqual(transition.after[role], transition.before[role], role);
  }
  assert.ok(transition.samples.some(sample => sample.serve !== 'active'));
  for (const sample of transition.samples) {
    assert.equal(sample.task_read, 'ok');
    assert.deepEqual(sample.task, transition.before.sample.task);
    assert.deepEqual(sample.executor, { pid: transition.before.executor.pid, start_ticks: transition.before.executor.start_ticks });
    for (const role of ['containerd', 'mesh']) {
      assert.deepEqual(sample[role], { pid: transition.before[role].pid, start_ticks: transition.before[role].start_ticks }, role);
    }
  }
  const serveStarts = fixture.calls().filter(([name, ...rest]) => name === 'systemd-run' && rest.includes('--unit=canaveral-upgrade-lab-serve'));
  const [, hostStart, upgradeStart] = serveStarts.map(call => call.slice(call.indexOf('--') + 1));
  assert.equal(upgradeStart[0].endsWith('/bin/new/canaverald'), true);
  assert.deepEqual(upgradeStart.slice(1), hostStart.slice(1));
  assert.equal(records.daemon.task.pid, records.rc1.task.pid);
  assert.equal(records.daemon.task.start_ticks, records.rc1.task.start_ticks);
  assert.deepEqual(records.daemon.containerd, records.rc1.containerd);
  assert.deepEqual(records.daemon.mesh, records.rc1.mesh);
  // A second daemon upgrade refuses: serve already runs the new release.
  assert.match(fixture.run('upgrade-daemon').stderr, /already runs another release/);
});

test('service upgrade executor step fences the cnv- replica and waits for a Ready cvl- replacement', t => {
  const { records, fixture } = rehearsal(t);
  const transition = records.executorTransition;
  assert.equal(transition.before.permit, 41);
  assert.equal(transition.before.executor.release, 'old');
  assert.equal(transition.after.executor.release, 'new');
  assert.deepEqual(transition.after.serve, transition.before.serve);
  assert.ok(transition.samples.some(sample => sample.observed?.some(entry =>
    entry.permitId === 41 && entry.state === 'stopped' && entry.stopEvidence === 'absence_confirmed')));
  const final = records.executor;
  assert.deepEqual(final.service.observed.map(entry => [entry.permitId, entry.state]), [[42, 'ready']]);
  assert.deepEqual(final.inventory.prefixes, { containers: { cvl: 1 }, tasks: { cvl: 1 }, snapshots: { cvl: 1 }, member_cgroups: { cvl: 1 } });
  assert.notEqual(final.task.pid, records.daemon.task.pid);
  assert.match(fixture.run('restart-executor').stderr, /not the old release/);

  const stuck = formed(t, { launchDelay: 1000 });
  stuck.ok('upgrade-daemon');
  const result = stuck.run('restart-executor');
  assert.equal(result.status, 1);
  assert.match(result.stderr, /no new permit reached Ready with a cvl- task/);
});

test('service upgrade executor step reads a stop no poll saw from the changes committed after its checkpoint', t => {
  const { fixture, outputs, records } = unpolledRehearsal();
  const transition = records.executorTransition;
  const stopped = entry => entry.permitId === 41 && entry.state === 'stopped';
  assert.ok(!transition.samples.some(sample => sample.observed?.some(stopped)));
  assert.equal(transition.watch.source, 'watch');
  assert.equal(transition.watch.end, 'checkpoint');
  assert.deepEqual(transition.watch.observations.filter(stopped), [{ organisation: records.rc1.ids.organisation,
    project: records.rc1.ids.project, service: records.rc1.ids.service, generation: 1, observedGeneration: 1,
    permitId: 41, replica: 0, state: 'stopped', exits: 0, stopEvidence: 'absence_confirmed' }]);
  // No cursor, message or spec leaves the guest.
  const { stdout } = outputs.executorTransition;
  assert.ok(!/CURSOR-must-stay|upgrade-web|"cursor"|"resource"|"spec"/.test(stdout), stdout);
  // The checkpoint comes from the new CLI, before the old executor stops.
  const calls = fixture.calls();
  const checkpoint = calls.findIndex(call => call[0] === 'canaveral' && call.includes('watch'));
  const stop = calls.findIndex(([name, verb, unit]) => name === 'systemctl' && verb === 'stop' &&
    unit === 'canaveral-upgrade-lab-executor');
  assert.ok(checkpoint >= 0 && checkpoint < stop);
  assert.equal(calls[checkpoint][1], 'new');
  assert.ok(!calls[checkpoint].includes('--cursor'));

  // Without a checkpoint the step stops before it touches the executor.
  const refused = formed(t);
  refused.ok('upgrade-daemon');
  refused.setWorld({ watchRefused: true });
  const executor = refused.world().units['canaveral-upgrade-lab-executor'];
  const failed = refused.run('restart-executor');
  assert.equal(failed.status, 1);
  assert.match(failed.stderr, /watch checkpoint; the executor was not stopped/);
  assert.deepEqual(refused.world().units['canaveral-upgrade-lab-executor'], executor);

  // A failed read is recorded and gives no credit; nor does a missing stop.
  for (const [world, end] of [[{ stopUnpolled: true, watchFails: true }, 'read_failed'],
    [{ stopUncommitted: true }, 'checkpoint']]) {
    const run = upgraded(t, world);
    assert.equal(run.records.executorTransition.watch.end, end);
    assert.ok(!run.records.executorTransition.watch.observations.some(stopped));
    const result = grade(evidenceOf(run.records));
    assert.equal(statusOf(result, 'executor.fence'), 'inconclusive', end);
    assert.equal(result.verdict, 'inconclusive');
  }
});

test('service upgrade guest refuses an upgrade step that would start from the wrong state', t => {
  const fixture = formed(t);
  assert.match(fixture.run('restart-executor').stderr, /upgrade the daemon first/);
  const { tasks } = fixture.world();
  fixture.setWorld({ tasks: [] });
  assert.match(fixture.run('upgrade-daemon').stderr, /exactly one running task/);
  fixture.setWorld({ tasks, gateNeverOpens: true });
  const result = fixture.run('upgrade-daemon');
  assert.equal(result.status, 1);
  assert.match(result.stderr, /mesh gate did not reopen/);
});

test('service upgrade cleanup keeps its root and fails while a mount or workload cgroup stays', t => {
  const fixture = guestWorld(t);
  fixture.stage();
  fixture.ok('start-control');
  fixture.meshUp();
  fixture.ok('tenant');
  fixture.ok('host-prepare');
  writeFileSync(join(fixture.G, 'sys/fs/cgroup/canaveral-upgrade-lab/cgroup.events'), 'populated 1\n');
  const images = join(fixture.root, 'host/images');
  fixture.setWorld({ stuckMounts: [images] });
  const result = fixture.run('cleanup');
  assert.equal(result.status, 1);
  const report = result.json();
  assert.equal(report.ok, false);
  assert.ok(report.failures.some(reason => /is still populated/.test(reason)));
  assert.ok(report.failures.some(reason => reason === `could not unmount ${images}`));
  assert.ok(report.failures.some(reason => /mounts remain under/.test(reason)));
  assert.ok(existsSync(join(fixture.root, 'claim.json')));
  // The sysctls are restored even while the root stays for another cleanup.
  assert.deepEqual(fixture.world().sysctl, SYSCTL);
});

test('service upgrade cleanup after a reboot still runs while every other step refuses', t => {
  const fixture = guestWorld(t);
  fixture.stage();
  fixture.ok('start-control');
  fixture.write('proc/sys/kernel/random/boot_id', '7f1c1a2e-0d7b-4c39-9a51-2c1f6a0b9d12\n');
  fixture.setWorld({ units: {}, mounts: [] });
  rmSync(join(fixture.G, '.units'), { recursive: true, force: true });
  for (const step of ['mesh-up', 'snapshot', 'upgrade-daemon', 'restart-executor']) {
    assert.match(fixture.run(step, 'rc1-ready').stderr, /booted again since stage/, step);
  }
  const result = fixture.ok('cleanup').json();
  assert.equal(result.ok, true);
  assert.equal(existsSync(fixture.root), false);
  assert.deepEqual(sysctlWrites(fixture.calls()), []);
  // A claim for another guest is never cleaned.
  const other = guestWorld(t);
  other.stage();
  const claim = JSON.parse(readFileSync(join(other.root, 'claim.json'), 'utf8'));
  writeFileSync(join(other.root, 'claim.json'), JSON.stringify({ ...claim, guest: 'cvl-lab-u2' }));
  assert.match(other.run('cleanup').stderr, /belongs to another guest/);
  assert.ok(existsSync(other.root));
});

test('service upgrade grading passes the expected upgrade and claims no PID continuity through the executor restart', t => {
  const { evidence } = rehearsal(t);
  const result = gradeDirectory(evidence);
  assert.equal(result.verdict, 'pass', JSON.stringify(result.checks.filter(item => item.status !== 'pass'), null, 1));
  assert.ok(result.checks.every(item => item.status === 'pass'));
  assert.ok(result.checks.some(item => item.id === 'daemon.isolation'));
  assert.match(result.continuity.executor_restart, /no PID continuity is claimed/);
  assert.match(result.continuity.daemon_upgrade, /same task process/);
  const cli = spawnSync(process.execPath, [grader, 'grade', evidence], { encoding: 'utf8' });
  assert.equal(cli.status, EXIT.pass);
  assert.equal(JSON.parse(cli.stdout).verdict, 'pass');
});

test('service upgrade grading fails a changed task PID, a restarted executor or an exit at the daemon upgrade', t => {
  const { records } = rehearsal(t);
  const allBuilds = change => value => { for (const name of ['rc1', 'daemon', 'executor']) change(value[name].builds); };
  const cases = [
    ['daemon.task_identity', value => { value.daemon.task.pid += 1; }],
    ['daemon.task_identity', value => { value.daemon.task.start_ticks += 1; }],
    ['daemon.transition', value => { value.daemonTransition.samples[1].task.pid += 1; }],
    ['daemon.transition', value => { value.daemonTransition.samples[0].task = null; }],
    ['daemon.transition', value => { value.daemonTransition.samples[0].executor.start_ticks += 1; }],
    ['daemon.transition', value => { value.daemonTransition.samples.forEach(sample => { sample.serve = 'active'; }); }],
    // A contradiction fails even beside an unreadable sample.
    ['daemon.transition', value => {
      Object.assign(value.daemonTransition.samples[0], { task_read: 'error', task: null });
      value.daemonTransition.samples[1].task.pid += 1;
    }],
    ['daemon.isolation', value => { value.daemonTransition.samples[1].containerd.pid += 1; }],
    ['daemon.isolation', value => { value.daemonTransition.samples[0].mesh = null; }],
    ['daemon.isolation', value => { value.daemonTransition.after.mesh.start_ticks += 1; }],
    ['daemon.isolation', value => { value.daemon.containerd.start_ticks += 1; }],
    ['daemon.releases', value => { value.daemon.executor.pid += 1; }],
    ['daemon.releases', value => { value.daemon.serve.release = 'old'; }],
    ['daemon.service', value => { value.daemon.service.observed[0].permitId = 99; }],
    ['daemon.service', value => { value.daemon.service.generation = 2; }],
    ['daemon.dns_cnv', value => { value.daemon.task.dns.cnv.rcode = 'servfail'; }],
    ['daemon.journal', value => { value.daemon.journal_envelope = 'CNVREPL5'; }],
    ['daemon.gate', value => { value.daemon.local_status.gate = 'expired'; }],
    ['rc1.task', value => { value.rc1.task.resolver.search = 'cvl'; }],
    ['rc1.task', value => { value.rc1.task.cgroup = '/system.slice/other/' + value.rc1.task.id; }],
    ['rc1.ready', value => { value.rc1.queue_permits = []; }],
    ['evidence.same_guest_and_boot', value => { value.executor.boot_id = '00000000-0000-4000-8000-000000000001'; }],
    ['evidence.builds', value => { value.daemon.builds.new.sha256 = 'e'.repeat(64); }],
    ['evidence.builds', allBuilds(builds => { builds.new.cli_version = 'canaveral 9.9.9'; })],
    ['evidence.builds', allBuilds(builds => { builds.old.cli_sha256 = builds.old.sha256; })],
    ['evidence.builds', allBuilds(builds => { builds.old.cli_version = 'canaverald 0.10.0-rc.1'; })],
  ];
  for (const [id, change] of cases) {
    const value = clone(records);
    change(value);
    const result = grade(evidenceOf(value));
    assert.equal(statusOf(result, id), 'fail', `${id}: ${JSON.stringify(result.checks.find(item => item.id === id))}`);
    assert.equal(result.verdict, 'fail');
  }
});

test('service upgrade grading fails leftover cnv- objects, an unanswered zone or an unchanged journal after the executor restart', t => {
  const { records } = rehearsal(t);
  const cases = [
    ['executor.old_task_gone', value => { value.executor.inventory.prefixes.snapshots.cnv = 1; }],
    ['executor.old_task_gone', value => { value.executor.inventory.prefixes.member_cgroups.cnv = 1; }],
    ['executor.old_task_gone', value => { value.executor.inventory.tasks.push({ id: value.daemon.task.id, pid: 1, status: 'STOPPED' }); }],
    ['executor.dns_cvl_and_cnv', value => { value.executor.task.dns.cvl.rcode = 'nxdomain'; }],
    ['executor.dns_cvl_and_cnv', value => { value.executor.task.dns.cnv.addresses = ['10.84.0.99']; }],
    ['executor.journal', value => { value.executor.journal_envelope = 'CNVREPL4'; }],
    ['executor.fence', value => { value.executorTransition.samples[1].observed[0].stopEvidence = 'exit_confirmed'; }],
    ['executor.fence', value => { value.executorTransition.samples[1].observed[0].exits = 1; }],
    ['executor.replacement', value => { value.executor.service.observed[0].permitId = 41; }],
    ['executor.replacement', value => { value.executor.service.observed[0].exits = 1; }],
    ['executor.transition', value => { value.executorTransition.after.executor.release = 'old'; }],
    ['executor.transition', value => { value.executorTransition.after.serve.pid += 1; }],
    ['executor.releases', value => { value.executor.serve.start_ticks += 1; }],
    ['http', value => { value.executor.task.http = 'failed'; }],
  ];
  for (const [id, change] of cases) {
    const value = clone(records);
    change(value);
    const result = grade(evidenceOf(value));
    assert.equal(statusOf(result, id), 'fail', `${id}: ${JSON.stringify(result.checks.find(item => item.id === id))}`);
    assert.equal(result.verdict, 'fail');
  }
});

test('service upgrade grading is inconclusive on missing evidence or an unseen fence', t => {
  const { records, evidence } = rehearsal(t);
  const unseen = clone(records);
  for (const sample of unseen.executorTransition.samples) {
    sample.observed = sample.observed?.filter(entry => entry.permitId !== 41) ?? null;
  }
  assert.equal(statusOf(grade(evidenceOf(unseen)), 'executor.fence'), 'pass');
  delete unseen.executorTransition.watch;
  const fence = grade(evidenceOf(unseen));
  assert.equal(statusOf(fence, 'executor.fence'), 'inconclusive');
  assert.equal(fence.verdict, 'inconclusive');
  const partial = clone(records);
  delete partial.executor;
  const missing = grade(evidenceOf(partial));
  assert.equal(statusOf(missing, 'evidence.complete'), 'inconclusive');
  assert.equal(missing.verdict, 'inconclusive');
  const noTask = clone(records);
  noTask.daemon.task = null;
  noTask.daemon.running_tasks = 1;
  assert.equal(statusOf(grade(evidenceOf(noTask)), 'daemon.task_identity'), 'inconclusive');
  // A containerd list the guest could not read is unknown, never absence.
  const unread = clone(records);
  Object.assign(unread.daemonTransition.samples[1], { task_read: 'error', task: null });
  const unreadSample = grade(evidenceOf(unread));
  assert.equal(statusOf(unreadSample, 'daemon.transition'), 'inconclusive');
  assert.equal(unreadSample.verdict, 'inconclusive');
  const unreadList = clone(records);
  unreadList.executor.inventory.tasks = null;
  unreadList.executor.inventory.prefixes.tasks = null;
  assert.equal(statusOf(grade(evidenceOf(unreadList)), 'executor.old_task_gone'), 'inconclusive');
  const unreadTasks = clone(records);
  unreadTasks.rc1.running_tasks = null;
  unreadTasks.rc1.task = null;
  assert.equal(statusOf(grade(evidenceOf(unreadTasks)), 'rc1.task'), 'inconclusive');
  const noIsolation = clone(records);
  for (const sample of noIsolation.daemonTransition.samples) delete sample.containerd;
  assert.equal(statusOf(grade(evidenceOf(noIsolation)), 'daemon.isolation'), 'inconclusive');
  const noHttp = clone(records);
  noHttp.rc1.task.http = 'failed';
  noHttp.executor.task.http = 'failed';
  const http = grade(evidenceOf(noHttp));
  assert.equal(statusOf(http, 'http'), 'not_shown');
  assert.equal(http.verdict, 'pass');
  // The command exits 3 for an incomplete directory and 2 without one.
  const incomplete = join(evidence, '..', 'incomplete');
  mkdirSync(incomplete, { recursive: true });
  writeFileSync(join(incomplete, FILES.rc1), JSON.stringify(records.rc1));
  writeFileSync(join(incomplete, FILES.daemon), '{not json');
  const cli = spawnSync(process.execPath, [grader, 'grade', incomplete], { encoding: 'utf8' });
  assert.equal(cli.status, EXIT.inconclusive);
  assert.ok(JSON.parse(cli.stdout).checks.some(item => item.id === 'evidence.parse'));
  assert.equal(spawnSync(process.execPath, [grader, 'grade'], { encoding: 'utf8' }).status, EXIT.usage);
});

test('service upgrade grading credits a watched stop only when it binds the old permit and the watch was read to its checkpoint', t => {
  const { records } = unpolledRehearsal();
  const fence = value => grade(evidenceOf(value)).checks.find(item => item.id === 'executor.fence');
  const passed = grade(evidenceOf(records));
  assert.equal(passed.verdict, 'pass', JSON.stringify(passed.checks.filter(item => item.status !== 'pass'), null, 1));
  assert.match(fence(records).detail, /read from the watch/);
  assert.match(fence(rehearsal(t).records).detail, /seen by a poll/);
  const stop = value => value.executorTransition.watch.observations.find(entry => entry.state === 'stopped');
  const cases = [
    ['inconclusive', value => { delete value.executorTransition.watch; }],
    ['inconclusive', value => { value.executorTransition.watch.observations = []; }],
    ['inconclusive', value => { delete value.executorTransition.watch.observations; }],
    ['inconclusive', value => { value.executorTransition.watch.end = 'limit'; }],
    ['inconclusive', value => { value.executorTransition.watch.end = 'read_failed'; }],
    ['inconclusive', value => { stop(value).permitId = 99; }],
    ['inconclusive', value => { stop(value).stopEvidence = null; }],
    ['inconclusive', value => { delete stop(value).exits; }],
    ['inconclusive', value => { stop(value).exits = null; }],
    ['inconclusive', value => { delete value.rc1.service.observed[0].exits; }],
    ['inconclusive', value => { stop(value).state = 'ready'; }],
    ['fail', value => { stop(value).stopEvidence = 'exit_confirmed'; }],
    ['fail', value => { stop(value).exits = 1; }],
    ['fail', value => { stop(value).exits = '0'; }],
    ['fail', value => { stop(value).exits = -1; }],
    ['fail', value => { stop(value).organisation = value.rc1.ids.project; }],
    ['fail', value => { stop(value).project = value.rc1.ids.organisation; }],
    ['fail', value => { stop(value).service = value.rc1.ids.image; }],
    ['fail', value => { stop(value).generation = 2; }],
    ['fail', value => { stop(value).observedGeneration = 2; }],
    ['fail', value => { stop(value).replica = 1; }],
    ['fail', value => { value.executorTransition.watch.source = 'poll'; }],
    // A contradiction in the polls fails beside a good watch.
    ['fail', value => { value.executorTransition.samples[0].observed =
      [{ ...value.rc1.service.observed[0], stopEvidence: 'exit_confirmed' }]; }],
  ];
  for (const [status, change] of cases) {
    const value = clone(records);
    change(value);
    assert.equal(fence(value).status, status, `${change}: ${fence(value).detail}`);
  }
  // A contradiction in the watch fails beside a good poll.
  const polled = clone(rehearsal(t).records);
  for (const end of ['read_failed', 'limit', undefined]) {
    polled.executorTransition.watch.end = end;
    assert.equal(fence(polled).status, 'inconclusive');
  }
  stop(polled).exits = 1;
  assert.equal(fence(polled).status, 'fail');
  delete polled.executorTransition.watch;
  assert.equal(fence(polled).status, 'pass');
  const old = polled.executorTransition.samples.flatMap(sample => sample.observed ?? [])
    .find(entry => entry.state === 'stopped');
  old.replica++;
  assert.equal(fence(polled).status, 'fail');
  old.replica--;
  old.generation++;
  assert.equal(fence(polled).status, 'fail');
});

test('service upgrade grading fails evidence that carries credentials', t => {
  const { records } = rehearsal(t);
  for (const leak of [{ token: TOKEN }, { header: `Authorization: Bearer ${TOKEN}` },
    { key: '-----BEGIN OPENSSH PRIVATE KEY-----' }, { joinString: 'cnv-join-abc' }, { path: '/x/operator-setup.token' }]) {
    const value = clone(records);
    value.rc1.note = leak;
    const result = grade(evidenceOf(value));
    assert.equal(statusOf(result, 'evidence.no_credentials'), 'fail', JSON.stringify(leak));
    assert.equal(result.verdict, 'fail');
  }
  assert.deepEqual(credentialFindings(JSON.stringify(records)), []);
});

test('service upgrade cleanup reports project links and tables and removes only what the helper owns', t => {
  // The rehearsal's own guest, after every phase, so this test runs last.
  const { fixture, evidence } = rehearsal(t);
  writeFileSync(join(fixture.G, 'sys/fs/cgroup/canaveral-upgrade-lab/cgroup.events'), 'populated 0\nfrozen 0\n');
  fixture.setWorld({ mounts: [...fixture.world().mounts, join(fixture.root, 'host/network/netns-a'), '/var/lib/other'],
    links: ['cnv-br-1a2b', 'cb0123456789ab', 'cv9876543210ab@if3', 'cbshort', 'cv9876543210abcd'],
    nft: 'table inet cnv_project_boundary\ntable bridge cb0123456789ab\ntable inet cb0123456789ab\n' +
      'table ip cb0123456789ab\ntable bridge cb0123456789abc\ntable inet cb0123\n' });
  const before = fixture.calls().length;
  const result = fixture.ok('cleanup').json();
  assert.equal(result.ok, true);
  assert.deepEqual(result.failures, []);
  assert.deepEqual(result.not_owned_leftovers, ['link cnv-br-1a2b', 'link cb0123456789ab',
    'link cv9876543210ab@if3', 'nft table inet cnv_project_boundary',
    'nft table bridge cb0123456789ab', 'nft table inet cb0123456789ab']);
  const world = fixture.world();
  for (const unit of ['containerd', 'mesh', 'serve', 'executor']) {
    assert.equal(world.units[`canaveral-upgrade-lab-${unit}`].active, false, unit);
  }
  assert.deepEqual(world.mounts, ['/var/lib/other']);
  assert.equal(existsSync(fixture.root), false);
  assert.equal(existsSync(join(fixture.G, 'sys/fs/cgroup/canaveral-upgrade-lab')), false);
  assert.deepEqual(world.sysctl, SYSCTL);
  assert.equal(readFileSync(join(fixture.G, 'sys/fs/cgroup/cgroup.subtree_control'), 'utf8'), 'cpuset cpu io memory pids\n');
  assert.match(fixture.provisions().pop(), /^forwarding=1 teardown --namespace cnvupg --host-link cnvupg-host /);
  const stops = fixture.calls().slice(before).filter(([name, verb]) => name === 'systemctl' && verb === 'stop').map(call => call[2]);
  assert.deepEqual(stops, ['canaveral-upgrade-lab-executor', 'canaveral-upgrade-lab-serve',
    'canaveral-upgrade-lab-mesh', 'canaveral-upgrade-lab-containerd']);
  // Nothing else is stopped, unmounted or removed, and a second run finds no claim.
  assert.ok(!fixture.calls().slice(before).some(([name, ...rest]) => name === 'umount' && rest.includes('/var/lib/other')));
  assert.match(fixture.run('cleanup').stderr, /no helper claim/);
  assert.ok(existsSync(join(evidence, FILES.executor)));
});
