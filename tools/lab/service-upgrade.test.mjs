// Offline tests for the service upgrade rehearsal. The guest helper runs
// against service-upgrade-fake.mjs beneath a temporary directory, with its
// absolute paths rewritten there: no Lima, guest, VM, unit, containerd, mesh,
// registry or network operation starts. The grader reads the evidence the
// fake run produced and variations of it.
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { CGROUP_PARENT, EXIT, FILES, credentialFindings, grade, gradeDirectory } from './service-upgrade.mjs';

const guestScript = fileURLToPath(new URL('./service-upgrade-guest.sh', import.meta.url));
const fake = fileURLToPath(new URL('./service-upgrade-fake.mjs', import.meta.url));
const grader = fileURLToPath(new URL('./service-upgrade.mjs', import.meta.url));
const GUEST = 'cnv-lab-u1';
const TOKEN = 'SESSION-TOKEN-must-never-leave-the-guest';
const sha = bytes => createHash('sha256').update(bytes).digest('hex');
const OLD_BUILD = '620fd775c';
const NEW_BUILD = 'a1b2c3d4e5f6';
const commands = ['uname', 'systemd-detect-virt', 'stat', 'systemd-run', 'systemctl', 'nsenter', 'ip', 'sha256sum',
  'pgrep', 'ss', 'nft', 'busybox', 'timeout', 'mount', 'umount', 'mountpoint', 'findmnt', 'sysctl', 'curl',
  'truncate', 'mkfs.ext4', 'conntrack', 'sleep', 'fake-uuid', 'rmdir'];

const wrapper = name => `#!/bin/sh\nexec "$FAKE_NODE" "$FAKE" ${name} "$@"\n`;
// The most frequent calls answer in sh; the rest go to the fake.
const fastPaths = {
  sleep: 'exit 0',
  uname: 'case $1 in -s) echo Linux ;; *) echo "${FAKE_MACHINE:-aarch64}" ;; esac',
  'systemd-detect-virt': 'echo "${FAKE_VIRT:-kvm}"; [ "${FAKE_VIRT:-kvm}" != none ]',
  stat: `for p; do :; done
mode=$(/usr/bin/stat -c %a "$p" 2>/dev/null || /usr/bin/stat -f %Lp "$p") || exit 1
echo "0 $mode"`,
  systemctl: `unit=; for a; do unit=$a; done
case $1 in
  is-active)
    if [ -s "$LAB_GUEST/.units/$unit" ]; then [ "$2" = --quiet ] || echo active; exit 0; fi
    [ "$2" = --quiet ] || echo inactive; exit 3 ;;
  show) if [ -s "$LAB_GUEST/.units/$unit" ]; then cat "$LAB_GUEST/.units/$unit"; echo; else echo 0; fi; exit 0 ;;
esac
exec "$FAKE_NODE" "$FAKE" systemctl "$@"`,
  sha256sum: `[ "$1" = --check ] && exec "$FAKE_NODE" "$FAKE" sha256sum "$@"
[ "$1" = -- ] && shift
h=$(openssl dgst -sha256 -r "$1" 2>/dev/null) || { echo "sha256sum: $1: No such file" >&2; exit 1; }
printf '%s  %s\\n' "\${h%% *}" "$1"`,
};
const shim = name => (fastPaths[name] ? `#!/bin/sh\n${fastPaths[name]}\n` : wrapper(name));

// A provisioned lab guest: marker, Lima hostname, synced source with the mesh
// provisioner, the lab container runtime and both staged inputs.
function guestWorld(t, overrides = {}) {
  const prefix = process.env.CANAVERAL_LAB_TEST_TMPDIR;
  const top = mkdtempSync(prefix ? `${prefix}/` : '/tmp/cnv-upgrade.');
  t.after(() => rmSync(top, { recursive: true, force: true }));
  const G = join(top, 'g');
  const bin = join(top, 'bin');
  for (const dir of [bin, 'etc', 'proc/sys/kernel/random', 'opt/canaveral-lab/source/tools/lab/mesh',
    'opt/canaveral-container-runtime/bin', 'sys/fs/cgroup', 'run/netns', 'var/lib', 'usr/lib', 'inputs']) {
    mkdirSync(dir.startsWith('/') ? dir : join(G, dir), { recursive: true });
  }
  const write = (path, text, mode = 0o644) => { writeFileSync(join(G, path), text); chmodSync(join(G, path), mode); };
  write('etc/canaveral-lab-guest', '', 0o600);
  write('proc/sys/kernel/random/boot_id', '6f1c1a2e-0d7b-4c39-9a51-2c1f6a0b9d11\n');
  write('proc/sys/kernel/hostname', `lima-${GUEST}\n`);
  write('sys/fs/cgroup/cgroup.controllers', 'cpuset cpu io memory hugetlb pids rdma misc\n');
  write('opt/canaveral-lab/source/tools/lab/mesh/linux-links.sh', '');
  write('opt/canaveral-lab/source/tools/lab/mesh/provision-linux.sh',
    '#!/bin/bash\nprintf \'%s\\n\' "$*" >> "$LAB_GUEST/.provision"\n', 0o755);
  for (const tool of ['containerd', 'ctr', 'containerd-shim-runc-v2', 'runc']) {
    write(`opt/canaveral-container-runtime/bin/${tool}`, tool === 'ctr' ? wrapper('ctr') : `#!/bin/sh\n# ${tool}\n`, 0o755);
  }
  write('opt/canaveral-container-runtime/binaries.sha256', ['containerd', 'ctr', 'containerd-shim-runc-v2', 'runc']
    .map(tool => `${sha(readFileSync(join(G, 'opt/canaveral-container-runtime/bin', tool)))}  bin/${tool}`).join('\n') + '\n');
  write('opt/canaveral-container-runtime/version', '2.4.2\n');
  for (const release of ['old', 'new']) {
    write(`inputs/canaverald-${release}`, `#!/bin/sh\n# release ${release}\nexec "$FAKE_NODE" "$FAKE" canaverald ${release} "$@"\n`, 0o755);
  }
  for (const name of commands) writeFileSync(join(bin, name), shim(name), { mode: 0o755 });
  writeFileSync(join(G, '.calls'), '');
  writeFileSync(join(G, '.world.json'), JSON.stringify({
    units: {}, tasks: [], containers: [], snapshots: [], mounts: [], nextPid: 1000, nextPermit: 41, sequence: 1,
    uuid: 0, gate: 'closed', installation: '11111111-1111-4111-8111-111111111111',
    node: '22222222-2222-4222-8222-222222222222', account: '33333333-3333-4333-8333-333333333333', token: TOKEN,
    sysctl: { 'net.ipv4.ip_forward': '1', 'net.ipv4.conf.all.rp_filter': '2', 'net.ipv4.conf.default.rp_filter': '2' },
    ...overrides,
  }));
  const script = join(top, 'service-upgrade-guest.sh');
  writeFileSync(script, readFileSync(guestScript, 'utf8')
    .replaceAll('$EUID == 0', '0 == 0')
    .replaceAll('test -S ', 'test -e ')
    .replaceAll('rm -rf --one-file-system --', 'rm -rf --')
    .replace(/new_uuid\(\) \{ [^}]*\}/, 'new_uuid() { fake-uuid; }')
    .replace(/^proc=\/proc$/m, 'proc=$LAB_GUEST/proc')
    .replaceAll(/^(short|start|gate|ready)_wait=\d+$/gm, '$1_wait=4')
    .replaceAll(/(?<![\w$])\/(etc|var|opt|sys|run|proc|usr)\//g, '$LAB_GUEST/$1/'));
  const inputs = Object.fromEntries(['old', 'new'].map(release => {
    const path = join(G, `inputs/canaverald-${release}`);
    return [release, { path, sha256: sha(readFileSync(path)) }];
  }));
  const env = { PATH: `${bin}:/usr/bin:/bin:/usr/sbin:/sbin:${process.env.PATH}`, LAB_GUEST: G, FAKE: fake,
    FAKE_NODE: process.execPath, LC_ALL: 'C', ...(overrides.machine ? { FAKE_MACHINE: overrides.machine } : {}),
    ...(overrides.virt ? { FAKE_VIRT: overrides.virt } : {}) };
  const run = (step, ...rest) => {
    const result = spawnSync('bash', [script, step, GUEST, ...rest], { env, encoding: 'utf8', cwd: top });
    return { ...result, json: () => JSON.parse(result.stdout) };
  };
  // The same, without blocking, so independent fixtures run side by side.
  const runAsync = (step, ...rest) => new Promise((resolve, reject) => {
    const child = spawn('bash', [script, step, GUEST, ...rest], { env, cwd: top });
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
  const stage = () => ok('stage', inputs.old.path, inputs.old.sha256, OLD_BUILD, inputs.new.path, inputs.new.sha256, NEW_BUILD);
  const root = join(G, 'var/lib/canaveral-upgrade-lab');
  return { G, top, root, run, runAsync, ok, world, setWorld, calls, stage, inputs, write };
}

// The whole rehearsal against one fake guest, up to the formed host.
function formed(t, overrides) {
  const fixture = guestWorld(t, overrides);
  fixture.ok('preflight');
  fixture.stage();
  fixture.ok('start-control');
  fixture.ok('mesh-up');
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

const evidenceOf = records => ({
  records,
  texts: Object.fromEntries(Object.entries(records).map(([name, record]) => [name, JSON.stringify(record)])),
});
const clone = value => JSON.parse(JSON.stringify(value));
const statusOf = (result, id) => result.checks.find(item => item.id === id)?.status;

test('service upgrade guest refuses before any change without the marker, a VM, the guest hostname or ARM64 Linux', async t => {
  const cases = [
    [fixture => rmSync(join(fixture.G, 'etc/canaveral-lab-guest')), /disposable guest marker/],
    [fixture => chmodSync(join(fixture.G, 'etc/canaveral-lab-guest'), 0o644), /disposable guest marker/],
    [{ virt: 'none' }, /no virtual machine/],
    [fixture => fixture.write('proc/sys/kernel/hostname', 'lima-cnv-lab-other\n'), /hostname is not lima-cnv-lab-u1/],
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
  const named = spawnSync('bash', [guestScript, 'preflight', 'not-a-lab-guest'], { encoding: 'utf8' });
  assert.notEqual(named.status, 0);
  assert.match(named.stderr, /cnv-lab-\* lab guest name/);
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
    [fixture => writeFileSync(join(fixture.G, 'run/netns/cnvupg'), ''), /netns\/cnvupg already exists/],
    [fixture => mkdirSync(join(fixture.G, 'sys/fs/cgroup/canaveral-upgrade-lab')), /canaveral-upgrade-lab already exists/],
    [fixture => fixture.setWorld({ links: ['cnvupg-host'] }), /link cnvupg-host already exists/],
    [fixture => fixture.setWorld({ extraAddresses: '5: br0    inet 10.84.0.1/28 scope global br0\n' }), /an address in/],
    [fixture => fixture.setWorld({ extraRoutes: '198.18.124.2 via 192.168.104.2 dev eth0 proto 99\n' }), /a route in/],
    [fixture => fixture.setWorld({ nft: 'table inet cnv_project_boundary\n' }), /nftables table exists/],
    [fixture => fixture.setWorld({ listeners: 'tcp LISTEN 0 128 127.0.0.1:18080 0.0.0.0:*\n' }), /a listener already uses port/],
    [fixture => fixture.setWorld({ busyboxApplets: ['httpd', 'wget'] }), /busybox lacks nslookup/],
    [fixture => rmSync(join(fixture.G, 'opt/canaveral-container-runtime/bin/runc')), /missing .*runc from lab container-runtime/],
    [fixture => fixture.write('opt/canaveral-container-runtime/bin/containerd', '#!/bin/sh\n# swapped\n', 0o755), /differ from/],
    [fixture => rmSync(join(fixture.G, 'opt/canaveral-lab/source/tools/lab/mesh/provision-linux.sh')), /provision-linux\.sh/],
    [fixture => fixture.write('sys/fs/cgroup/cgroup.controllers', 'cpu memory\n'), /lacks the pids controller/],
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
      const staged = await fixture.runAsync('stage', fixture.inputs.old.path, fixture.inputs.old.sha256, OLD_BUILD,
        fixture.inputs.new.path, fixture.inputs.new.sha256, NEW_BUILD);
      assert.equal(staged.status, 1, String(message));
      assert.equal(existsSync(join(fixture.root, 'claim.json')), false);
    }
    assert.deepEqual(fixture.calls().filter(([name]) => ['systemd-run', 'mount', 'sysctl'].includes(name)), []);
  }));
});

test('service upgrade stage claims the guest, verifies both binaries and refuses a second claim', t => {
  const fixture = guestWorld(t);
  const staged = fixture.stage().json();
  assert.equal(staged.guest, GUEST);
  assert.deepEqual(staged.builds, {
    old: { build: OLD_BUILD, sha256: fixture.inputs.old.sha256, version: 'canaverald 0.10.0-rc.1' },
    new: { build: NEW_BUILD, sha256: fixture.inputs.new.sha256, version: 'canaverald 0.10.0' },
  });
  for (const release of ['old', 'new']) {
    assert.equal(sha(readFileSync(join(fixture.root, 'bin', release, 'canaverald'))), fixture.inputs[release].sha256);
  }
  const claim = JSON.parse(readFileSync(join(fixture.root, 'claim.json'), 'utf8'));
  assert.equal(claim.address, '192.168.104.10');
  assert.equal(claim.gateway, '192.168.104.2');
  const again = fixture.run('stage', fixture.inputs.old.path, fixture.inputs.old.sha256, OLD_BUILD,
    fixture.inputs.new.path, fixture.inputs.new.sha256, NEW_BUILD);
  assert.equal(again.status, 1);
  assert.match(again.stdout, /already exists; run cleanup/);
  // Every later step checks the claim's guest and boot.
  fixture.write('proc/sys/kernel/random/boot_id', '7f1c1a2e-0d7b-4c39-9a51-2c1f6a0b9d12\n');
  const rebooted = fixture.run('start-control');
  assert.equal(rebooted.status, 1);
  assert.match(rebooted.stderr, /booted again since stage; only cleanup runs now/);
});

test('service upgrade stage refuses a digest, build or version that differs from the inputs', t => {
  const attempt = (fixture, overrides) => {
    const values = { oldPath: fixture.inputs.old.path, oldSha: fixture.inputs.old.sha256, oldBuild: OLD_BUILD,
      newPath: fixture.inputs.new.path, newSha: fixture.inputs.new.sha256, newBuild: NEW_BUILD, ...overrides };
    return fixture.run('stage', values.oldPath, values.oldSha, values.oldBuild, values.newPath, values.newSha, values.newBuild);
  };
  const cases = [
    [fixture => ({ oldSha: 'f'.repeat(64) }), /old binary digest differs/],
    [fixture => ({ newSha: fixture.inputs.old.sha256 }), /two different SHA-256 digests/],
    [() => ({ newBuild: OLD_BUILD }), /two different hexadecimal build IDs/],
    [() => ({ oldBuild: 'v0.10.0-rc.1' }), /hexadecimal build IDs/],
    [() => ({ oldPath: 'inputs/canaverald-old' }), /must be absolute/],
    [fixture => { fixture.setWorld({ oldVersion: 'canaverald 0.9.4' }); return {}; }, /reports 'canaverald 0.9.4'/],
    [fixture => { fixture.setWorld({ newVersion: 'canaverald 0.10.0-rc.1' }); return {}; }, /new binary reports/],
  ];
  for (const [change, message] of cases) {
    const fixture = guestWorld(t);
    const result = attempt(fixture, change(fixture));
    assert.equal(result.status, 1, String(message));
    assert.match(result.stderr, message);
  }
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
  }));
  const serve = started('serve')[1];
  assert.equal(serve.command[0], join(root, 'bin/old/canaverald'));
  assert.deepEqual(serve.command.slice(1), ['--output', 'json', 'serve', '--state-dir', state, '--runtime-dir', runtime,
    '--node-name', GUEST, '--bind', '127.0.0.1:18080', '--replication-bind', '127.0.0.1:18444',
    '--enrolment-bind', '192.168.104.10:18443', '--mesh-advertise', '198.18.124.1:51820',
    '--control', 'true', '--host', 'true', '--ordinary-renewal', 'true', '--registry-imports', join(root, 'imports.json')]);
  assert.deepEqual(serve.env, { HOME: '/root', CANAVERAL_HOST_EXECUTOR_QUEUE: join(root, 'host/queue') });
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
  const provision = readFileSync(join(fixture.G, '.provision'), 'utf8').trim().split('\n');
  assert.deepEqual(provision, ['prepare --acknowledge-host-forwarding --namespace cnvupg --host-link cnvupg-host ' +
    '--installation 11111111-1111-4111-8111-111111111111 --node 22222222-2222-4222-8222-222222222222 ' +
    '--endpoint 198.18.124.1 --gateway 169.254.241.1 --peer 198.18.124.2=192.168.104.2']);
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
  assert.equal(readFileSync(join(root, 'sysctl.before'), 'utf8'),
    'net.ipv4.ip_forward=1\nnet.ipv4.conf.all.rp_filter=2\nnet.ipv4.conf.default.rp_filter=2\n');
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
  assert.deepEqual(rc1.task.dns.cnv, { name: `svc-${rc1.ids.service}.cnv`, rcode: 'noerror', addresses: [rc1.task.address] });
  assert.equal(rc1.task.dns.cvl.rcode, 'nxdomain');
  assert.equal(rc1.task.http, 'ok');
  assert.equal(rc1.journal_envelope, 'CNVREPL4');
  assert.deepEqual(rc1.queue_permits, [41]);
  assert.deepEqual(rc1.inventory.prefixes.tasks, { cnv: 1 });
  assert.deepEqual(rc1.service.observed.map(entry => [entry.permitId, entry.state]), [[41, 'ready']]);
  assert.equal(rc1.local_status.gate, 'open');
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
    (name === 'canaverald' && rest.some(arg => ['create', 'update', 'delete', 'login', 'setup'].includes(arg))));
  assert.deepEqual(writes, []);
  assert.equal(fixture.run('snapshot', 'mid-upgrade').status, 1);
});

test('service upgrade daemon step replaces serve only and samples the task and executor throughout', t => {
  const { records, fixture } = rehearsal(t);
  const transition = records.daemonTransition;
  assert.equal(transition.before.serve.release, 'old');
  assert.equal(transition.after.serve.release, 'new');
  assert.notEqual(transition.before.serve.pid, transition.after.serve.pid);
  assert.deepEqual(transition.after.executor, transition.before.executor);
  assert.ok(transition.samples.some(sample => sample.serve !== 'active'));
  for (const sample of transition.samples) {
    assert.deepEqual(sample.task, transition.before.sample.task);
    assert.deepEqual(sample.executor, { pid: transition.before.executor.pid, start_ticks: transition.before.executor.start_ticks });
  }
  const serveStarts = fixture.calls().filter(([name, ...rest]) => name === 'systemd-run' && rest.includes('--unit=canaveral-upgrade-lab-serve'));
  const [, hostStart, upgradeStart] = serveStarts.map(call => call.slice(call.indexOf('--') + 1));
  assert.equal(upgradeStart[0].endsWith('/bin/new/canaverald'), true);
  assert.deepEqual(upgradeStart.slice(1), hostStart.slice(1));
  assert.equal(records.daemon.task.pid, records.rc1.task.pid);
  assert.equal(records.daemon.task.start_ticks, records.rc1.task.start_ticks);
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
  // A claim for another guest is never cleaned.
  const other = guestWorld(t);
  other.stage();
  const claim = JSON.parse(readFileSync(join(other.root, 'claim.json'), 'utf8'));
  writeFileSync(join(other.root, 'claim.json'), JSON.stringify({ ...claim, guest: 'cnv-lab-u2' }));
  assert.match(other.run('cleanup').stderr, /belongs to another guest/);
  assert.ok(existsSync(other.root));
});

test('service upgrade grading passes the expected upgrade and claims no PID continuity through the executor restart', t => {
  const { evidence } = rehearsal(t);
  const result = gradeDirectory(evidence);
  assert.equal(result.verdict, 'pass', JSON.stringify(result.checks.filter(item => item.status !== 'pass'), null, 1));
  assert.ok(result.checks.every(item => item.status === 'pass'));
  assert.match(result.continuity.executor_restart, /no PID continuity is claimed/);
  assert.match(result.continuity.daemon_upgrade, /same task process/);
  const cli = spawnSync(process.execPath, [grader, 'grade', evidence], { encoding: 'utf8' });
  assert.equal(cli.status, EXIT.pass);
  assert.equal(JSON.parse(cli.stdout).verdict, 'pass');
});

test('service upgrade grading fails a changed task PID, a restarted executor or an exit at the daemon upgrade', t => {
  const { records } = rehearsal(t);
  const cases = [
    ['daemon.task_identity', value => { value.daemon.task.pid += 1; }],
    ['daemon.task_identity', value => { value.daemon.task.start_ticks += 1; }],
    ['daemon.transition', value => { value.daemonTransition.samples[1].task.pid += 1; }],
    ['daemon.transition', value => { value.daemonTransition.samples[0].task = null; }],
    ['daemon.transition', value => { value.daemonTransition.samples[0].executor.start_ticks += 1; }],
    ['daemon.transition', value => { value.daemonTransition.samples.forEach(sample => { sample.serve = 'active'; }); }],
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

test('service upgrade cleanup removes only what the helper owns and reports other Canaveral objects', t => {
  // The rehearsal's own guest, after every phase, so this test runs last.
  const { fixture, evidence } = rehearsal(t);
  writeFileSync(join(fixture.G, 'sys/fs/cgroup/canaveral-upgrade-lab/cgroup.events'), 'populated 0\nfrozen 0\n');
  fixture.setWorld({ mounts: [...fixture.world().mounts, join(fixture.root, 'host/network/netns-a'), '/var/lib/other'],
    links: ['cnv-br-1a2b'], nft: 'table inet cnv_project_boundary\n' });
  const before = fixture.calls().length;
  const result = fixture.ok('cleanup').json();
  assert.equal(result.ok, true);
  assert.deepEqual(result.failures, []);
  assert.deepEqual(result.not_owned_leftovers, ['link cnv-br-1a2b', 'nft table inet cnv_project_boundary']);
  const world = fixture.world();
  for (const unit of ['containerd', 'mesh', 'serve', 'executor']) {
    assert.equal(world.units[`canaveral-upgrade-lab-${unit}`].active, false, unit);
  }
  assert.deepEqual(world.mounts, ['/var/lib/other']);
  assert.equal(existsSync(fixture.root), false);
  assert.equal(existsSync(join(fixture.G, 'sys/fs/cgroup/canaveral-upgrade-lab')), false);
  assert.deepEqual(world.sysctl, { 'net.ipv4.ip_forward': '1', 'net.ipv4.conf.all.rp_filter': '2', 'net.ipv4.conf.default.rp_filter': '2' });
  const teardown = readFileSync(join(fixture.G, '.provision'), 'utf8').trim().split('\n').pop();
  assert.match(teardown, /^teardown --namespace cnvupg --host-link cnvupg-host /);
  const stops = fixture.calls().slice(before).filter(([name, verb]) => name === 'systemctl' && verb === 'stop').map(call => call[2]);
  assert.deepEqual(stops, ['canaveral-upgrade-lab-executor', 'canaveral-upgrade-lab-serve',
    'canaveral-upgrade-lab-mesh', 'canaveral-upgrade-lab-containerd']);
  // Nothing else is stopped, unmounted or removed, and a second run finds no claim.
  assert.ok(!fixture.calls().slice(before).some(([name, ...rest]) => name === 'umount' && rest.includes('/var/lib/other')));
  assert.match(fixture.run('cleanup').stderr, /no helper claim/);
  assert.ok(existsSync(join(evidence, FILES.executor)));
});
