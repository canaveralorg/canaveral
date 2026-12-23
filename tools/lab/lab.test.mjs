import { bootMedia } from './phase1-media.mjs';
import { vmWorkloadId } from './phase1-workload-id.mjs';
import './loss-clock.test.mjs';
import './phase1-evidence.test.mjs';
import './soak.test.mjs';
import './loss-timing.test.mjs';
import './loss-apply.test.mjs';
import './loss-apply-pair.test.mjs';
import './host-loss.test.mjs';
import './phase1-transfer.test.mjs';
import './loss-stop.test.mjs';
import './loss-profile-compose.test.mjs';
import './drain-move.test.mjs';
import './proof6.test.mjs';
import './proof5.test.mjs';
import './pause-expiry.test.mjs';
import './proof7-split.test.mjs';
import './proof7-pin.test.mjs';
import './recovery-pair.test.mjs';
import './proof10-outage.test.mjs';
import './service-upgrade.test.mjs';
import './service-probe.test.mjs';
import './ingress-vm/streams.test.mjs';
import './service-probe-analyze.test.mjs';
import './apple-renewal.test.mjs';
import './mixed-move.test.mjs';
import './volume-service.test.mjs';
import './volume-export.test.mjs';
import './volume-link.test.mjs';
import './media-playback.test.mjs';
import './watchlist/watchlist.test.mjs';
import './watchlist/page.test.mjs';
import './remote-volume.test.mjs';
import './replicated-volume.test.mjs';
import { maintenanceGeneration, maintenanceLibtest, maintenanceObservations } from './maintenance-probe.test.mjs';
import { maintenanceCases, maintenanceEvidence } from './maintenance-probe.mjs';
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { createHash, createPrivateKey, createPublicKey, randomBytes } from 'node:crypto';
import {
  chmodSync, copyFileSync, existsSync, linkSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, renameSync,
  lstatSync, readlinkSync, rmSync, realpathSync, statSync, symlinkSync, unlinkSync, writeFileSync,
} from 'node:fs';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

// Every test drives the harness against limactl.stub. None starts Lima or a VM.
const cli = fileURLToPath(new URL('./lab', import.meta.url));
const stub = fileURLToPath(new URL('./limactl.stub', import.meta.url));
const template = readFileSync(new URL('./ubuntu.yaml', import.meta.url), 'utf8');
const pinnedNetworks = fileURLToPath(new URL('./networks.yaml', import.meta.url));
const provisionScript = fileURLToPath(new URL('./provision.sh', import.meta.url));
const faultGuestScript = fileURLToPath(new URL('./fault-guest.sh', import.meta.url));
const locksScript = fileURLToPath(new URL('./locks.sh', import.meta.url));
const GiB = 1024 ** 3;
const token = 'ab'.repeat(16);

test('OS lab publishes both slot artifacts even beside a stale memory image', t => {
  const { root } = fixture(t);
  const releases = join(root, 'release input');
  const release = join(releases, '2');
  mkdirSync(release, { recursive: true });
  const artifacts = ['canaveral_2.efi', 'canaveral_2.root-arm64.raw'];
  for (const artifact of [...artifacts, 'canaveral-ram_2.efi']) {
    writeFileSync(join(release, artifact), artifact);
  }
  const lib = fileURLToPath(new URL('./os/lib.sh', import.meta.url));
  const result = spawnSync('sh', ['-ec', 'sha256sum() { shasum -a 256 "$@"; }; . "$1"; publish 2', 'os-test', lib], {
    env: { ...process.env, CANAVERAL_OS_WORK: root, CANAVERAL_OS_RELEASES: releases },
    encoding: 'utf8',
  });
  assert.equal(result.status, 0, result.stderr);
  const mirror = join(root, 'mirror');
  assert.deepEqual(readdirSync(mirror).sort(), ['SHA256SUMS', ...artifacts]);
  const expected = artifacts.map(artifact =>
    `${createHash('sha256').update(artifact).digest('hex')}  ${artifact}\n`).join('');
  assert.equal(readFileSync(join(mirror, 'SHA256SUMS'), 'utf8'), expected);
});

test('phase1 selects the same VM reservation as the Rust placement contract', () => {
  const [org, project, vm] = [1, 2, 3].map(n => '00000000-0000-0000-0000-' + String(n).padStart(12, '0'));
  const slot = vmWorkloadId(org, project, vm);
  assert.equal(slot, '1043aab4-5602-8f4d-b139-8d0258f454fa');
  assert.notEqual(slot, vm);
  assert.notEqual(slot, vmWorkloadId(project, org, vm));
  assert.notEqual(slot, vmWorkloadId(org, project, org));
  for (const bad of [null, [org], 'vm', '00000000-0000-0000-0000-000000000000', slot.toUpperCase()]) {
    assert.throws(() => vmWorkloadId(org, project, bad), /UUIDs/);
  }
});

function fixture(t, { freshHome = false } = {}) {
  // Lima's socket path budget applies even with the fake backend.
  const prefix = process.env.CANAVERAL_LAB_TEST_TMPDIR;
  const root = mkdtempSync(prefix ? `${prefix}/` : '/tmp/cvl-lab-test.');
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const bin = join(root, 'bin');
  mkdirSync(bin);
  const limaHome = join(root, 'h');
  if (!freshHome) {
    mkdirSync(limaHome, { mode: 0o700 });
    writeFileSync(join(limaHome, '.canaveral-lab-home'), '');
  }
  const log = join(root, 'calls');
  const executable = (name, body) => writeFileSync(join(bin, name), body, { mode: 0o755 });
  copyFileSync(stub, join(bin, 'limactl'));
  chmodSync(join(bin, 'limactl'), 0o755);
  executable('uname', `#!/bin/bash
case "$1" in
  -s) echo Darwin ;;
  -m) echo arm64 ;;
esac
`);
  executable('memory_pressure', '#!/bin/sh\nprintf "System-wide memory free percentage: %s%%\\n" "${LAB_TEST_MEMORY_FREE:-91}"\n');
  executable('sysctl', '#!/bin/sh\ncase "$2" in hw.logicalcpu) echo "${LAB_TEST_CPUS:-14}" ;; hw.memsize) echo "${LAB_TEST_MEMORY_BYTES:-38654705664}" ;; vm.loadavg) echo "{ ${LAB_TEST_LOAD:-5.32} 5.50 5.47 }" ;; esac\n');
  executable('ps', '#!/bin/sh\nprintf "%s\\n" "${LAB_TEST_PS-1 /sbin/launchd}"\nexit "${LAB_TEST_PS_STATUS:-0}"\n');
  executable('df', `#!/bin/bash
echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'
echo "disk 100000000 10000000 \${LAB_TEST_FREE_KIB:-90000000} 1% /"
`);
  const env = {
    ...process.env,
    PATH: `${bin}:${process.env.PATH}`,
    CANAVERAL_LAB_HOME: limaHome,
    CANAVERAL_LAB_PROFILE: 'default',
    LAB_TEST_CALLS: log,
    LAB_TEST_ARCHIVE: join(root, 'source.tar'),
    LAB_TEST_HANG_MARKER: join(root, 'hung'),
    LAB_TEST_PROVISION_INPUT: join(root, 'provision-input'),
  };
  return {
    root,
    home: limaHome,
    executable,
    archive: env.LAB_TEST_ARCHIVE,
    provisionInput: env.LAB_TEST_PROVISION_INPUT,
    path: (...parts) => join(limaHome, ...parts),
    run(args, overrides) {
      return spawnSync(cli, args, { env: { ...env, ...overrides }, encoding: 'utf8' });
    },
    background(args, overrides) {
      const child = spawn(cli, args, { env: { ...env, ...overrides }, stdio: ['ignore', 'ignore', 'pipe'] });
      let stderr = '';
      child.stderr.setEncoding('utf8').on('data', chunk => { stderr += chunk; });
      return new Promise(resolve => child.on('close', status => resolve({ status, stderr })));
    },
    // Start the harness, wait until the stub reaches the named hang point and
    // deliver SIGTERM, as an operator's interrupt would.
    async interrupt(args, overrides) {
      rmSync(env.LAB_TEST_HANG_MARKER, { force: true });
      const child = spawn(cli, args, { env: { ...env, ...overrides }, stdio: ['ignore', 'pipe', 'pipe'] });
      let stderr = '';
      child.stderr.setEncoding('utf8').on('data', chunk => { stderr += chunk; });
      child.stdout.resume();
      const closed = new Promise(resolve => child.on('close', (status, signal) => resolve({ status, signal })));
      const deadline = Date.now() + 15_000;
      while (!existsSync(env.LAB_TEST_HANG_MARKER)) {
        if (Date.now() > deadline || child.exitCode !== null) {
          child.kill('SIGKILL');
          throw new Error(`the harness did not reach the hang point: ${stderr}`);
        }
        await new Promise(resolve => setTimeout(resolve, 20));
      }
      child.kill('SIGTERM');
      // The stub sleeps for 60 s; output closes promptly only if the harness
      // ended the limactl process it was supervising.
      let timer;
      const outlived = new Promise((_, reject) => { timer = setTimeout(() => reject(new Error(`limactl outlived the interrupted harness: ${stderr}`)), 10_000); });
      try {
        return { ...(await Promise.race([closed, outlived])), stderr };
      } finally {
        clearTimeout(timer);
      }
    },
    script(name, args, overrides) {
      const path = fileURLToPath(new URL(`./${name}`, import.meta.url));
      return spawnSync(path, args, { env: { ...env, ...overrides }, encoding: 'utf8' });
    },
    runNode(scriptPath, args, overrides) {
      return spawnSync(process.execPath, [scriptPath, ...args],
        { env: { ...env, ...overrides }, encoding: 'utf8' });
    },
    calls() {
      return existsSync(log) ? readFileSync(log, 'utf8').split('\0').slice(0, -1) : [];
    },
    leakedEnvironment() {
      return existsSync(`${log}.env`) ? readFileSync(`${log}.env`, 'utf8') : '';
    },
    instance(name, ownership = 'owned', { state = 'ready', profile = 'default' } = {}) {
      const dir = join(limaHome, name);
      mkdirSync(dir, { recursive: true, mode: 0o700 });
      const tokened = !['foreign', 'untokened'].includes(ownership);
      writeFileSync(join(dir, 'lima.yaml'), tokened ? `${template}message: canaveral-lab-owner-${token}\n` : template);
      const stamp = value => `token ${value}\nprofile ${profile}\nnested ${profile === 'cluster' ? 'false' : 'true'}\n`;
      const owner = join(dir, '.canaveral-lab-owner');
      if (ownership === 'owned' || ownership === 'untokened') writeFileSync(owner, stamp(token));
      if (ownership === 'modified') writeFileSync(owner, stamp('cd'.repeat(16)));
      if (ownership === 'symlinked') {
        writeFileSync(join(dir, 'stamp'), stamp(token));
        symlinkSync(join(dir, 'stamp'), owner);
      }
      writeFileSync(join(dir, '.canaveral-lab-state'), `state ${state}\n`);
      if (state === 'ready') writeFileSync(join(dir, '.canaveral-lab-provisioned'), '');
      if (profile === 'cluster') {
        writeFileSync(join(dir, '.test-shape'), JSON.stringify({ cpus: 2, memory: 4 * GiB, disk: 16 * GiB, nested: false }));
      }
      return dir;
    },
  };
}

const read = path => readFileSync(path, 'utf8');
const stateOf = dir => read(join(dir, '.canaveral-lab-state')).trim();
const labLocks = home => readdirSync(home).filter(name => /^\.canaveral-lab-(lock$|active-)/.test(name));

test('help and invalid arguments never invoke Lima', t => {
  const lab = fixture(t);
  for (const verb of ['create', 'start', 'stop', 'destroy', 'clean', 'sync', 'run', 'networks-native', 'mesh-native', 'executor-native', 'fault']) {
    assert.match(lab.run([verb, '--help']).stdout, /Usage:/);
    assert.equal(lab.run([verb]).status, 2);
  }
  for (const args of [
    ['unknown'], ['unknown', '--help'], ['create', 'cvl-lab-a', '--force'],
    ['start', 'cvl-lab-a', '--force'], ['run', 'cvl-lab-a', 'echo', 'hello'],
    ['run', 'cvl-lab-a', '--root', '--'], ['run', 'cvl-lab-a', '--', ''],
    ['sync', 'cvl-lab-a', '/worktree', 'HEAD', 'extra'], ['list', 'cvl-lab-a'],
    ['networks-native', 'cvl-lab-a', '/worktree'],
    ['mesh-native', 'cvl-lab-a', '/worktree'],
    ['executor-native', 'cvl-lab-a', '/worktree'],
  ]) {
    assert.equal(lab.run(args).status, 2, args.join(' '));
  }
  assert.deepEqual(lab.calls(), []);
});

// D125: guests of the previous cnv-lab- prefix stay with the older checkout.
const legacyAdvice = /older checkout that created them[\s\S]*only cvl-lab- guests: use a separate empty CANAVERAL_LAB_HOME[\s\S]*Nothing was changed/;
const homeTree = home => readdirSync(home, { recursive: true }).sort().map(entry => {
  const path = join(home, entry);
  return lstatSync(path).isFile() ? `${entry}=${read(path)}` : entry;
});

test('previous cnv-lab- names, guests, locks and pending creates are refused before Lima or any change', t => {
  const lab = fixture(t);
  const receipt = join(lab.root, 'receipt.json');
  writeFileSync(receipt, '{}');
  const uuid = '00000000-0000-0000-0000-000000000001';
  const evidence = join(lab.root, 'evidence');
  for (const args of [
    ['create', 'cnv-lab-a'], ['create', 'cnv-lab-a', '--no-nested'], ['start', 'cnv-lab-a'], ['stop', 'cnv-lab-a'],
    ['destroy', 'cnv-lab-a'], ['clean', 'cnv-lab-a'], ['sync', 'cnv-lab-a', lab.root], ['run', 'cnv-lab-a', '--', 'true'],
    ['forward', 'cnv-lab-a', '8080', '80'], ['container-runtime', 'cnv-lab-a'],
    ['fault', 'cnv-lab-a', 'cvl-lab-b', 'daemon-kill', evidence], ['fault', 'cvl-lab-a', 'cnv-lab-b', 'daemon-kill', evidence],
    ['fault-group', 'cvl-lab-c1', 'cvl-lab-c3,cnv-lab-c2', 'paths', receipt, evidence, '5'],
    ['move-probe', 'cnv-lab-c1'], ['boot-probe', 'cnv-lab-h1'], ['drain-move', 'cnv-lab-h1', receipt, receipt, uuid, evidence],
    ['proof4', 'cnv-lab-h1', receipt, uuid, evidence], ['soak', 'cnv-lab-h2', receipt, uuid, evidence],
    ['workload', receipt, receipt, uuid, '--prepare-host=cnv-lab-h1'],
  ]) {
    const result = lab.run(args);
    assert.equal(result.status, 1, args.join(' '));
    assert.match(result.stderr, /^lab: cnv-lab-[a-z0-9]+ uses the previous cnv-lab- guest prefix\.$/m, args.join(' '));
    assert.match(result.stderr, legacyAdvice, args.join(' '));
  }
  assert.deepEqual(lab.calls(), []);
  assert.deepEqual(homeTree(lab.home), ['.canaveral-lab-home=']);

  // A home that holds anything of the old prefix is refused as a whole, even
  // for a valid cvl-lab- guest and for list, and nothing in it changes.
  const legacy = lab.instance('cnv-lab-a');
  lab.instance('cvl-lab-b');
  const commands = [
    ['list'], ['create', 'cvl-lab-c'], ['start', 'cvl-lab-b'], ['stop', 'cvl-lab-b'], ['destroy', 'cvl-lab-b'],
    ['clean', 'cvl-lab-b'], ['run', 'cvl-lab-b', '--', 'true'], ['sync', 'cvl-lab-b', lab.root],
    ['fault', 'cvl-lab-b', 'cvl-lab-d', 'daemon-kill', evidence],
  ];
  const refuseAll = entries => {
    const before = homeTree(lab.home);
    for (const args of commands) {
      const result = lab.run(args, { LAB_TEST_INSTANCE_STATUS: 'Running' });
      assert.equal(result.status, 1, args.join(' '));
      assert.match(result.stderr, new RegExp(`^lab: refusing Lima home .*: it holds state of the previous cnv-lab- guest prefix: ${entries}\\.$`, 'm'),
        args.join(' '));
      assert.match(result.stderr, legacyAdvice, args.join(' '));
    }
    assert.deepEqual(homeTree(lab.home), before);
    assert.ok(!existsSync(lab.path('_config')));
    assert.ok(!existsSync(evidence));
    assert.deepEqual(lab.calls(), []);
  };
  refuseAll('cnv-lab-a');

  // Only the old guest's operation lock or pending create is left.
  rmSync(legacy, { recursive: true });
  mkdirSync(lab.path('.canaveral-lab-active-partition-cnv-lab-a.cvl-lab-b'));
  refuseAll('\\.canaveral-lab-active-partition-cnv-lab-a\\.cvl-lab-b');
  rmSync(lab.path('.canaveral-lab-active-partition-cnv-lab-a.cvl-lab-b'), { recursive: true });
  mkdirSync(lab.path('.canaveral-lab-pending'), { mode: 0o700 });
  writeFileSync(lab.path('.canaveral-lab-pending', 'cnv-lab-z'), `token ${token}\nstate interrupted\n`, { mode: 0o600 });
  writeFileSync(lab.path('.canaveral-lab-pending', 'cnv-lab-z.yaml'), template, { mode: 0o600 });
  refuseAll('\\.canaveral-lab-pending/cnv-lab-z \\.canaveral-lab-pending/cnv-lab-z\\.yaml');

  // An old name elsewhere, such as in a guest command, is not a slot.
  rmSync(lab.path('.canaveral-lab-pending'), { recursive: true });
  const command = lab.run(['run', 'cvl-lab-b', '--', 'echo', 'cnv-lab-x'], { LAB_TEST_INSTANCE_STATUS: 'Running' });
  assert.doesNotMatch(command.stderr, /previous cnv-lab-/);
});

const actor = 'cvl-lab-a';
const peer = 'cvl-lab-b';
const running = { LAB_TEST_INSTANCE_STATUS: 'Running' };

test('faults reject invalid input and unsafe Lima targets before guest commands', t => {
  const lab = fixture(t);
  const evidence = join(lab.root, 'evidence');
  for (const args of [
    [actor, actor, 'partition', evidence, '5'], [actor, '--bad', 'partition', evidence, '5'],
    [actor, peer, 'kill', evidence], [actor, peer, 'partition', evidence],
    [actor, peer, 'daemon-pause', evidence, '301'], [actor, peer, 'vm-pause', evidence, '01'],
    [actor, peer, 'daemon-kill', evidence, '4321'], [actor, peer, 'guest-power-off', evidence, '3'],
  ]) {
    assert.equal(lab.run(['fault', ...args], running).status, 2, args.join(' '));
  }
  assert.deepEqual(lab.calls(), []);
  lab.instance(actor);
  const peerDir = lab.instance(peer, 'foreign');
  const fault = ['fault', actor, peer, 'partition', evidence, '5'];
  assert.match(lab.run(fault, running).stderr, /not owned.*cvl-lab-b/);
  lab.instance(peer, 'owned', { state: 'booting' });
  assert.match(lab.run(fault, running).stderr, /provisioned, ready/);
  lab.instance(peer);
  writeFileSync(join(peerDir, '.test-status'), 'Stopped');
  assert.match(lab.run(fault, running).stderr, /running guest/);
  unlinkSync(join(peerDir, '.test-status'));
  const patch = join(peerDir, '.test-patch');
  writeFileSync(patch, '.sshAddress = "0.0.0.0"');
  assert.match(lab.run(fault, running).stderr, /loopback SSH/);
  writeFileSync(patch, '.config.mounts = [{location:"~", writable:true}]');
  assert.match(lab.run(fault, running).stderr, /altered effective configuration: mounts/);
  unlinkSync(patch);
  mkdirSync(evidence);
  writeFileSync(join(evidence, 'run.log'), 'existing');
  assert.match(lab.run(fault, running).stderr, /directory must be new/);
  assert.equal(read(join(evidence, 'run.log')), 'existing');
  assert.ok(!lab.calls().includes('shell'));
});

test('fault dispatch saves correlated guest timestamps for all six modes', t => {
  const lab = fixture(t);
  const actorDir = lab.instance(actor);
  lab.instance(peer);
  for (const [mode, duration] of [
    ['partition', '300'], ['partition-one-way', '1'], ['daemon-pause', '2'],
    ['daemon-kill'], ['vm-pause', '3'], ['guest-power-off'],
  ]) {
    const evidence = join(lab.root, `evidence ${mode}`);
    const before = lab.calls().length;
    const result = lab.run(['fault', actor, peer, mode, evidence, ...(duration ? [duration] : [])], running);
    assert.equal(result.status, 0, result.stderr + read(join(evidence, 'actor.log')));
    assert.equal(statSync(evidence).mode & 0o777, 0o700);
    const manifest = read(join(evidence, 'run.log'));
    const [, id] = /^id=([0-9a-f]{32})$/m.exec(manifest);
    const actorLog = read(join(evidence, 'actor.log'));
    const peerLog = read(join(evidence, 'peer.log'));
    assert.match(manifest, /^status=0$/m);
    for (const phase of ['started', 'finished']) {
      assert.match(manifest, new RegExp(`^${phase}=\\d{4}-\\S+\\.\\d{3}Z$`, 'm'));
    }
    assert.match(actorLog, new RegExp('id=' + id + ' actor_ready'));
    for (const [guest, command] of [[actor, 'mark'], [peer, 'mark'], [actor, 'apply']]) {
      const prefix = '\\d{4}-\\S+\\.\\d{3}Z ' + guest + ' ' + command;
      assert.match(manifest, new RegExp('^' + prefix + ' begin$', 'm'));
      assert.match(manifest, new RegExp('^' + prefix + ' end status=0$', 'm'));
    }
    assert.match(peerLog, new RegExp(`Z uptime=60.00 id=${id} peer_ready`));
    assert.match(peerLog, new RegExp(`Z uptime=60.00 id=${id} peer_finished`));
    const calls = lab.calls().slice(before);
    const apply = calls.indexOf('apply');
    assert.ok(apply > calls.indexOf('peer_ready') && apply < calls.indexOf('peer_finished'));
    assert.deepEqual(calls.slice(apply + 1, apply + 4), [id, mode, duration ?? '0']);
    assert.ok(calls.includes('--start=false') && calls.includes('--reconnect=false'));
    assert.ok(!calls.some(arg => ['start', 'stop', 'delete'].includes(arg)));
    if (mode.startsWith('partition')) {
      assert.deepEqual(calls.slice(apply + 4, apply + 7), ['lima0', '192.168.104.10', '192.168.104.11']);
    }
    if (mode === 'guest-power-off') {
      assert.match(manifest, /^stopped=\d{4}-\S+\.\d{3}Z$/m);
      assert.match(actorLog, new RegExp(`Z uptime=91.00 id=${id} poweroff_scheduled method=/usr/bin/systemctl poweroff --force --force --no-wall`));
      assert.equal(read(join(actorDir, '.test-status')), 'Stopped\n');
    } else {
      assert.match(actorLog, new RegExp(`Z uptime=91.00 id=${id} applied`));
      assert.match(actorLog, new RegExp(`Z uptime=92.00 id=${id} cleanup_finished`));
    }
    assert.deepEqual(labLocks(lab.home), []);
  }
});

test('fault preflight and execution failures preserve evidence and release the lock', t => {
  const lab = fixture(t);
  lab.instance(actor);
  lab.instance(peer);
  lab.executable('sleep', '#!/bin/sh\nexit 0\n');
  for (const [mode, overrides, shouldApply, diagnostic] of [
    ['partition', { LAB_TEST_FAULT_PEER_IP: '192.168.104.10' }, false, /distinct user-v2/],
    ['partition', { LAB_TEST_FAIL: 'fault-route' }, false, /route did not pass/],
    ['partition', { LAB_TEST_FAIL: 'fault-peer_ready' }, false, /peer readiness/],
    ['partition', { LAB_TEST_FAIL: 'fault-cleanup' }, true, /collection failed/],
    ['partition', { LAB_TEST_FAIL: 'fault-peer_finished' }, true, /collection failed/],
    ['vm-pause', { LAB_TEST_FAIL: 'fault-vm-pause' }, true, /collection failed/],
    ['guest-power-off', { LAB_TEST_FAULT_KEEP_RUNNING: '1' }, true, /collection failed/],
  ]) {
    const evidence = mkdtempSync(join(lab.root, 'unused.'));
    rmSync(evidence, { recursive: true });
    const before = lab.calls().length;
    const duration = mode === 'guest-power-off' ? [] : ['5'];
    const result = lab.run(['fault', actor, peer, mode, evidence, ...duration], { ...running, ...overrides });
    assert.equal(result.status, 1, result.stderr);
    assert.match(result.stderr, diagnostic);
    assert.equal(lab.calls().slice(before).includes('apply'), shouldApply);
    assert.deepEqual(labLocks(lab.home), []);
    const manifest = read(join(evidence, 'run.log'));
    if (shouldApply) assert.match(manifest, /^status=[19]$/m);
    else assert.doesNotMatch(manifest, /^status=/m);
    if (mode === 'guest-power-off') {
      assert.match(manifest, /did not confirm the requested power-off/);
      assert.doesNotMatch(manifest, /^stopped=/m);
    }
  }
  lab.executable('node', '#!/bin/sh\nexit 1\n');
  const before = lab.calls().length;
  const evidence = join(lab.root, 'no-clock');
  const result = lab.run(['fault', actor, peer, 'daemon-kill', evidence], running);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /cannot record fault start time/);
  assert.ok(!lab.calls().slice(before).includes('apply'));
  assert.deepEqual(labLocks(lab.home), []);
});

test('faults accept phase1 control and host slots and refuse a mismatched slot shape', t => {
  const lab = fixture(t);
  writeFileSync(lab.path('.canaveral-lab-home'), 'phase1\n', { mode: 0o600 });
  chmodSync(lab.path('.canaveral-lab-home'), 0o600);
  for (const [guest, role, cpus] of [['cvl-lab-c4', 'control', 1], ['cvl-lab-h2', 'host', 2]]) {
    const dir = lab.instance(guest, 'owned', { profile: 'phase1' });
    const owner = join(dir, '.canaveral-lab-owner');
    chmodSync(owner, 0o600);
    writeFileSync(owner, read(owner) + `role ${role}\n`);
    writeFileSync(join(dir, '.test-shape'), JSON.stringify({ cpus, memory: cpus * 2 * GiB, disk: 16 * GiB, nested: true }));
  }
  const args = ['fault', 'cvl-lab-c4', 'cvl-lab-h2', 'daemon-pause', join(lab.root, 'phase1-fault'), '5'];
  const binary = `/opt/canaveral-lab/runtimes/${'a'.repeat(64)}/canaverald`;
  const unit = 'phase1-control@c4.service';
  const env = {
    ...running, CANAVERAL_LAB_PROFILE: 'phase1',
    CANAVERAL_LAB_FAULT_DAEMON_UNIT: unit, CANAVERAL_LAB_FAULT_DAEMON_BINARY: binary,
  };
  const result = lab.run(args, env);
  assert.equal(result.status, 0, result.stderr);
  const calls = lab.calls();
  assert.deepEqual(calls.slice(calls.indexOf('apply') + 7, calls.indexOf('apply') + 9), [unit, binary]);

  writeFileSync(lab.path('cvl-lab-h2', '.test-patch'), '.cpus = 1 | .memory = 2147483648');
  const before = calls.length;
  assert.match(lab.run(args, env).stderr, /altered effective configuration: CPU, memory or disk size/);
  assert.ok(!lab.calls().slice(before).includes('apply'));

  const owner = lab.path('cvl-lab-c4', '.canaveral-lab-owner');
  writeFileSync(owner, read(owner).replace('role control', 'role host'));
  assert.match(lab.run(args, env).stderr, /invalid fault guest profile or slot: cvl-lab-c4/);
  assert.deepEqual(labLocks(lab.home), []);
});

test('overlapping cuts share guests with a probe and exclude lifecycle changes', async t => {
  const lab = fixture(t);
  for (const guest of [actor, 'cvl-lab-c1', 'cvl-lab-c2']) lab.instance(guest);
  mkdirSync(lab.path('_config'), { mode: 0o700 });
  copyFileSync(pinnedNetworks, lab.path('_config', 'networks.yaml'));
  chmodSync(lab.path('_config', 'networks.yaml'), 0o600);
  const probe = spawn('bash', ['-ec', `
    die() { echo "$*" >&2; exit 1; }
    LIMA_HOME=$2 verb=renewal-probe
    source "$1"
    trap unlock_lab EXIT
    lock_lifecycle
    read -r _
  `, 'bash', locksScript, lab.home], { stdio: ['pipe', 'ignore', 'inherit'] });
  probe.stdin.on('error', () => {});
  const probeClosed = new Promise(resolve => probe.on('close', resolve));
  const cuts = [];
  const active = [];
  async function waitFor(path) {
    const deadline = Date.now() + 10_000;
    while (!existsSync(path) && Date.now() < deadline) await new Promise(resolve => setTimeout(resolve, 20));
    assert.ok(existsSync(path), `operation did not reach ${path}`);
  }
  try {
    await waitFor(lab.path('.canaveral-lab-active-probe'));
    for (const [from, to] of [[actor, 'cvl-lab-c1'], [actor, 'cvl-lab-c2'], ['cvl-lab-c1', actor]]) {
      const pair = `${from}.${to}`;
      const marker = join(lab.root, `applied-${pair}`);
      active.push(marker);
      cuts.push(lab.background(['fault', from, to, 'partition-one-way', join(lab.root, pair), '10'], {
        ...running, LAB_TEST_FAULT_ACTIVE: marker,
      }));
      await waitFor(marker);
    }
    const duplicate = lab.run(['fault', actor, 'cvl-lab-c1', 'partition', join(lab.root, 'duplicate'), '5'], running);
    assert.match(duplicate.stderr, /another partition-.* operation is active/);
    const before = lab.calls().length;
    for (const args of [['create', 'cvl-lab-new'], ['destroy', actor]]) {
      assert.match(lab.run(args, running).stderr, /a lab fault or probe is active/);
    }
    assert.equal(lab.calls().length, before);
    probe.stdin.end('done\n');
    assert.equal(await probeClosed, 0);
    assert.match(lab.run(['stop', actor], running).stderr, /a lab fault or probe is active/);
  } finally {
    probe.stdin.end();
    for (const marker of active) rmSync(marker, { force: true });
    await probeClosed;
    for (const result of await Promise.all(cuts)) assert.equal(result.status, 0, result.stderr);
  }
  assert.equal(lab.run(['stop', actor], running).status, 0);
  assert.deepEqual(labLocks(lab.home), []);
  const lifecycleLock = lab.path('.canaveral-lab-lock');
  mkdirSync(lifecycleLock);
  const refused = lab.run(['fault', actor, 'cvl-lab-c1', 'partition', join(lab.root, 'exclusive'), '5'], running);
  assert.match(refused.stderr, /another lab lifecycle command is active/);
  assert.deepEqual(labLocks(lab.home), ['.canaveral-lab-lock']);
});

function groupFixture(t) {
  const lab = fixture(t);
  const env = { ...running, CANAVERAL_LAB_PROFILE: 'phase1' };
  const topology = join(lab.root, 'topology.json');
  writeFileSync(lab.path('.canaveral-lab-home'), 'phase1\n', { mode: 0o600 });
  chmodSync(lab.path('.canaveral-lab-home'), 0o600);
  const guests = ['c1', 'c2', 'c3', 'c4', 'h1'].map((slot, index) => {
    const guest = 'cvl-lab-' + slot;
    const expected_role = slot[0] === 'c' ? 'control' : 'host';
    const dir = lab.instance(guest, 'owned', { profile: 'phase1' });
    const owner = join(dir, '.canaveral-lab-owner');
    chmodSync(owner, 0o600);
    writeFileSync(owner, read(owner) + `role ${expected_role}\n`);
    const cpus = expected_role === 'control' ? 1 : 2;
    writeFileSync(join(dir, '.test-shape'), JSON.stringify({ cpus, memory: cpus * 2 * GiB, disk: 16 * GiB, nested: true }));
    return {
      guest, expected_role, node_id: `10000000-0000-0000-0000-00000000000${index + 2}`,
      management_ipv4: `192.168.104.${20 + index}`, raft_port: expected_role === 'control' ? 7100 + index : null,
      mesh: { namespace: 'cvl-mesh', host_link: 'cvl-mesh-host', interface: 'cnvwg0',
        endpoint: `198.18.124.${index + 1}`, port: 51820 + index },
    };
  });
  const record = { status: 'deployed', installation_id: '10000000-0000-0000-0000-000000000001', guests };
  writeFileSync(topology, JSON.stringify(record));
  return { lab, topology, record, env, args(from, to, mode, evidence, seconds = '6') {
    const csv = slots => slots.map(slot => 'cvl-lab-' + slot).join(',');
    return ['fault-group', csv(from), csv(to), mode, topology, join(lab.root, evidence), seconds];
  } };
}

async function activeGroup(lab, evidence, actors) {
  const deadline = Date.now() + 4000;
  while (Date.now() < deadline) {
    const path = join(lab.root, evidence, 'run.log');
    const id = existsSync(path) && /^id=(\w+)$/m.exec(read(path))?.[1];
    if (id && actors.every(actor => existsSync(lab.path(`cut-${id}-cvl-lab-${actor}`)))) return id;
    await new Promise(resolve => setTimeout(resolve, 20));
  }
  assert.fail('group did not reach the stub activation point');
}

test('group cuts reserve every cross pair and heal only the selected cut', async t => {
  const { lab, env, args } = groupFixture(t);
  const group = lab.background(args(['c1', 'c2'], ['c3', 'c4', 'h1'], 'paths', 'group'), env);
  let groupId;
  let other;
  let otherId;
  try {
    groupId = await activeGroup(lab, 'group', ['c1', 'c2']);
    const locksBefore = labLocks(lab.home);
    assert.equal(locksBefore.length, 1);
    assert.match(locksBefore[0], /^\.canaveral-lab-active-cut-[0-9a-f]{32}\.cvl-c1\./);
    for (const actor of ['c1', 'c2']) {
      for (const peer of ['c3', 'c4', 'h1']) {
        assert.match(locksBefore[0], new RegExp(`-${actor}\\.${peer}-`));
        assert.match(locksBefore[0], new RegExp(`-${peer}\\.${actor}-`));
      }
    }
    const before = lab.calls().length;
    const conflict = lab.run(args(['c4'], ['c3', 'c1'], 'paths', 'conflict'), env);
    assert.match(conflict.stderr, /another partition-cvl-lab-c4.cvl-lab-c1/);
    const legacy = lab.run(['fault', 'cvl-lab-h1', 'cvl-lab-c2', 'partition', join(lab.root, 'legacy'), '1'], env);
    assert.match(legacy.stderr, /another partition-cvl-lab-h1.cvl-lab-c2/);
    assert.deepEqual(lab.calls().slice(before), []);
    assert.deepEqual(labLocks(lab.home), locksBefore);
    other = lab.background(args(['c3'], ['c4'], 'raft-requests-one-way', 'other'), env);
    otherId = await activeGroup(lab, 'other', ['c3']);
    const heal = lab.run(['fault-heal', groupId], env);
    assert.equal(heal.status, 0, heal.stderr);
    assert.ok(existsSync(lab.path(`cut-${otherId}-cvl-lab-c3`)));
    assert.equal(labLocks(lab.home).length, 1);
    assert.match(read(join(lab.root, 'group', 'cvl-lab-h1.log')), /T10:00:00\.000000000Z .*peer_finished/);
    assert.match(read(join(lab.root, 'group', 'cvl-lab-c2.log')), /cleanup_finished/);
    const report = read(join(lab.root, 'other', 'run.log'));
    const requestFrames = 'Append,Vote,Progress,ActiveLeafPin,Barrier,Propose,MeshReadBack,Voters,SnapshotBegin,SnapshotChunk,SnapshotFinish';
    const fields = report.split('\n');
    assert.ok(fields.includes(`actor_to_peer_suppressed_requests=${requestFrames}`));
    assert.ok(fields.includes(`peer_to_actor_passing_requests=${requestFrames}`));
    assert.ok(fields.includes('bidirectional_passing_responses=Vote,Append,Boundary,Progress,ActiveLeafPin,Outcome,Voters,Snapshot,Unit,Refused,Deferred,MissingHistory,Failed'));
    assert.ok(fields.includes('bidirectional_passing_control_frame=Keepalive'));
  } finally {
    if (groupId && existsSync(lab.path(`cut-${groupId}-cvl-lab-c1`))) lab.run(['fault-heal', groupId], env);
    if (otherId) assert.equal(lab.run(['fault-heal', otherId], env).status, 0);
    for (const result of await Promise.all([group, ...(other ? [other] : [])])) {
      assert.equal(result.status, 0, result.stderr);
    }
  }
  assert.deepEqual(labLocks(lab.home), []);
});

// D125: a topology value can embed an old name, and a cut reservation without
// the cvl label may belong to the older checkout, which uses the same names.
test('group cuts refuse an embedded cnv-lab- topology name and never heal an unlabelled cut', t => {
  const { lab, topology, record, env, args } = groupFixture(t);
  const before = homeTree(lab.home);
  const embedded = structuredClone(record);
  embedded.guests[0].mesh.namespace = 'lima-cnv-lab-c1';
  writeFileSync(topology, JSON.stringify(embedded));
  const refused = lab.run(args(['c1'], ['c3'], 'paths', 'embedded'), env);
  assert.equal(refused.status, 1, refused.stderr);
  assert.match(refused.stderr, /names guests of the previous cnv-lab- prefix\./);
  assert.match(refused.stderr, legacyAdvice);
  assert.ok(!existsSync(join(lab.root, 'embedded')));
  assert.deepEqual(homeTree(lab.home), before);
  assert.deepEqual(lab.calls(), []);
  writeFileSync(topology, JSON.stringify(record));

  // A cut in the older checkout's format: the pair list without a label.
  const id = 'ab'.repeat(16);
  const legacy = lab.path(`.canaveral-lab-active-cut-${id}.-c1.c3-`);
  mkdirSync(legacy);
  writeFileSync(join(legacy, 'evidence'), join(lab.root, 'legacy-evidence') + '\n');
  const heal = lab.run(['fault-heal', id], env);
  assert.equal(heal.status, 1, heal.stderr);
  assert.match(heal.stderr, new RegExp(`cut ${id} has no cvl label of this checkout and was not signalled`));
  assert.deepEqual(readdirSync(legacy), ['evidence']);
  assert.ok(!existsSync(lab.path('.canaveral-lab-partitions')));
  // It still reserves its pairs and the lab against lifecycle changes.
  const conflict = lab.run(args(['c1'], ['c3'], 'paths', 'conflict'), env);
  assert.match(conflict.stderr, /another partition-cvl-lab-c1\.cvl-lab-c3 operation is active/);
  assert.ok(!existsSync(join(lab.root, 'conflict')));
  assert.match(lab.run(['stop', 'cvl-lab-c4'], env).stderr, /a lab fault or probe is active/);
  assert.deepEqual(labLocks(lab.home), [`.canaveral-lab-active-cut-${id}.-c1.c3-`]);
  assert.ok(!lab.calls().includes('shell'));
});

test('group cut interruption stops submitted guest workers and releases every reservation', async t => {
  const { lab, topology, record, env, args } = groupFixture(t);
  const cut = args(['c1', 'c2'], ['c3'], 'paths-one-way', 'cut');
  writeFileSync(topology, JSON.stringify({ ...record, status: 'blocked' }));
  assert.match(lab.run(cut, env).stderr, /invalid deployment topology/);
  assert.deepEqual(lab.calls(), []);
  writeFileSync(topology, JSON.stringify(record));
  const result = await lab.interrupt(cut, { ...env, LAB_TEST_GROUP_SIGNAL: 'cvl-lab-c1' });
  assert.equal(result.status, 143, result.stderr);
  assert.deepEqual(labLocks(lab.home), [], result.stderr);
  assert.ok(!existsSync(lab.path('.canaveral-lab-partitions')), result.stderr);
  assert.ok(!readdirSync(lab.home).some(name => name.startsWith('cut-')));
  assert.match(read(join(lab.root, 'cut', 'run.log')), /cleanup_status=0\nstatus=143/);
  assert.match(read(join(lab.root, 'cut', 'cvl-lab-c1.log')), /cleanup_finished/);
  assert.match(read(join(lab.root, 'cut', 'cvl-lab-c3.log')), /peer_finished/);
});

test('group interruption times out a hung start and still releases the reservation', async t => {
  const { lab, env, args } = groupFixture(t);
  const cut = args(['c1'], ['c3'], 'paths-one-way', 'cut');
  const result = await lab.interrupt(cut, { ...env, LAB_TEST_HANG: 'group-start-cvl-lab-c1' });
  assert.equal(result.status, 143, result.stderr);
  assert.match(result.stderr, /cvl-lab-c1 group-start timed out; terminated local SSH job/);
  assert.match(read(join(lab.root, 'cut', 'run.log')), /cvl-lab-c1 group-start timed_out/);
  assert.match(read(join(lab.root, 'cut', 'run.log')), /cleanup_status=1\nstatus=143/);
  assert.match(read(join(lab.root, 'cut', 'cvl-lab-c1.log')), /cleanup_finished/);
  assert.deepEqual(labLocks(lab.home), [], result.stderr);
  assert.ok(!existsSync(lab.path('.canaveral-lab-partitions')), result.stderr);
  assert.ok(!readdirSync(lab.home).some(name => name.startsWith('cut-')));
});

test('group firewall covers the Raft listener and routed WireGuard endpoints with timed sets', () => {
  for (const mode of ['paths', 'paths-one-way']) {
    const result = spawnSync('bash', ['-ec', `
      source "$1"
      id=group
      write_group_rules "$fault_table_prefix$id" "$2" 45 lima0 192.168.104.21 7101 cvl-mesh-host 198.18.124.1 51821 \\
        192.168.104.22 7102 198.18.124.2 51822 192.168.104.31 0 198.18.124.3 51823
    `, 'bash', faultGuestScript, mode], { encoding: 'utf8' });
    assert.equal(result.status, 0, result.stderr);
    assert.match(result.stdout, /output oifname "lima0" ip saddr 192\.168\.104\.21 ip daddr \. tcp dport @raft counter drop/);
    assert.match(result.stdout, /forward iifname "cvl-mesh-host" oifname "lima0" ip saddr 198\.18\.124\.1 udp sport 51821 ip daddr \. udp dport @mesh counter drop/);
    assert.match(result.stdout, /element ip cvl_lab_fault_group raft { 192\.168\.104\.22 \. 7102 timeout 45s }/);
    assert.match(result.stdout, /element ip cvl_lab_fault_group mesh { 198\.18\.124\.3 \. 51823 timeout 45s }/);
    assert.match(result.stdout, /element ip cvl_lab_fault_group direct { 192\.168\.104\.31 timeout 45s }/);
    assert.doesNotMatch(result.stdout, /raft { 192\.168\.104\.31/);
    assert.equal(result.stdout.includes('hook input'), mode === 'paths');
    assert.equal(result.stdout.includes('iifname "lima0" oifname "cvl-mesh-host"'), mode === 'paths');
  }
});

test('guest power-off schedules a double-force systemctl request and records the method', () => {
  const result = spawnSync('bash', ['-c', `
    source "$1"
    id=test
    systemd-run() { printf '%s\\n' "$@"; }
    event() { printf '%s\\n' "$*"; }
    apply_fault guest-power-off 0 '' '' '' '' ''
  `, 'bash', faultGuestScript], { encoding: 'utf8' });
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /^--on-active=3s$/m);
  assert.match(result.stdout, /^\/usr\/bin\/systemctl\npoweroff\n--force\n--force\n--no-wall$/m);
  assert.match(result.stdout, /^poweroff_scheduled method=\/usr\/bin\/systemctl poweroff --force --force --no-wall$/m);
});

test('guest daemon faults require the configured unit and executable to match', () => {
  for (const [unit, binary, actual, diagnostic] of [
    ['phase1@c4.service', '/opt/runtime/canaverald', '/opt/runtime/canaverald', /^kill --kill-whom=main --signal=SIGKILL phase1@c4\.service$/m],
    ['phase1@c4.service', '/opt/runtime/canaverald', '/usr/bin/other', /active main process.*is not/],
    ['*.service', '/opt/runtime/canaverald', '/opt/runtime/canaverald', /expected one systemd daemon service name/],
    ['phase1@c4.service', 'canaverald', 'canaverald', /expected an absolute path/],
  ]) {
    const result = spawnSync('bash', ['-c', `
      source "$1"
      systemctl() {
        case $1 in
          is-active) [[ $3 == "$unit" ]] ;;
          show)
            case $2 in
              --property=MainPID) echo 42 ;;
              --property=InvocationID) echo 11111111111111111111111111111111 ;;
              *) return 1 ;;
            esac ;;
          kill) echo "$*" ;;
          *) return 1 ;;
        esac
      }
      readlink() { [[ $1 == /proc/42/exe ]] && echo "$actual"; }
      event() { echo "$*"; }
      run_service() { worker; }
      unit=$2 actual=$4
      apply_fault daemon-kill 0 '' '' '' "$unit" "$3"
    `, 'bash', faultGuestScript, unit, binary, actual], { encoding: 'utf8' });
    if (unit === 'phase1@c4.service' && binary === actual && binary.startsWith('/')) {
      assert.equal(result.status, 0, result.stderr);
      assert.match(result.stdout, diagnostic);
    } else {
      assert.equal(result.status, 1, result.stdout);
      assert.match(result.stderr, diagnostic);
      assert.doesNotMatch(result.stdout, /^kill /m);
    }
  }
});

test('guest partition rules bind to the selected pair and expire independently of SSH', t => {
  const directory = mkdtempSync('/tmp/cvl-fault-guest.');
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  for (const mode of ['partition', 'partition-one-way', 'failed']) {
    const state = join(directory, mode);
    mkdirSync(state);
    const result = spawnSync('bash', ['-c', `
      source "$1"
      state=$2 mode=$3 id=test iface=lima0
      table="$fault_table_prefix$id"
      daemon='' daemon_binary=''
      seconds=5 own=192.168.104.10 peer=192.168.104.11
      write_worker
      bash -n "$state/worker"
      nft() {
        if [[ $1 == -j ]]; then printf '{"nftables":[]}'; return; fi
        if [[ $1 == list && $mode == failed ]]; then return 1; fi
        printf 'nft %s\\n' "$*"
        if [[ $1 == -f ]]; then cat; [[ $mode != failed ]]; fi
      }
      event() { printf '%s\\n' "$1"; }
      partition || { restore; exit 9; }
      restore
    `, 'bash', faultGuestScript, state, mode], { encoding: 'utf8' });
    assert.equal(result.status, mode === 'failed' ? 9 : 0, result.stderr);
    assert.match(result.stdout, /create table ip cvl_lab_fault_test/);
    assert.match(result.stdout, /192\.168\.104\.11 timeout 5s/);
    assert.match(result.stdout, /output oifname "lima0" ip saddr 192\.168\.104\.10 ip daddr @peer counter drop/);
    assert.equal(result.stdout.includes('input iifname "lima0" ip saddr @peer ip daddr 192.168.104.10 counter drop'), mode === 'partition');
    assert.equal(result.stdout.includes('nft delete table ip cvl_lab_fault_test'), mode !== 'failed');
    assert.ok(!existsSync(state));
  }
  for (const [ssh, route, expected, via = '[]'] of [
    ['192.168.5.1 3333 192.168.5.2 22', '[{"dev":"lima0","prefsrc":"192.168.104.10"}]', 0],
    ['192.168.5.1 3333 192.168.104.10 22', '[]', 1],
    ['192.168.5.1 3333 192.168.5.2 22', '[{"dev":"lima0","prefsrc":"192.168.104.10"}]', 1, '[{"dst":"198.18.124.2","gateway":"192.168.104.11"}]'],
    ['192.168.5.1 3333 192.168.5.2 22', '[{"dev":"lima0","prefsrc":"192.168.104.10","gateway":"192.168.104.1"}]', 1],
  ]) {
    const result = spawnSync('bash', ['-c', `
      source "$1"
      SSH_CONNECTION=$2
      route=$3 via=$4
      ip() {
        if [[ $3 == route && $4 == show ]]; then echo "$via"; return; fi
        if [[ $3 == address ]]; then
          printf '%s\\n' '[{"addr_info":[{"local":"192.168.104.10","prefixlen":24,"scope":"global"}]}]'
        else
          printf '%s\\n' "$route"
        fi
      }
      route_to_peer lima0 192.168.104.10 192.168.104.11
    `, 'bash', faultGuestScript, ssh, route, via], { encoding: 'utf8' });
    assert.equal(result.status, expected, result.stderr);
  }
});

test('shared user-v2 links exclude the verified SSH gateway from faults', () => {
  const own = '192.168.104.1';
  const peer = '192.168.104.3';
  const gateway = '192.168.104.2';
  const route = { dev: 'eth0', gateway, prefsrc: own };
  const run = ({ source = gateway, server = own, target = peer, link = 'lima0',
    defaults = [route], address = own, peerDevice = 'eth0', port = '22' } = {}) => {
    const result = spawnSync('bash', ['-ec', `
      source "$1"
      SSH_CONNECTION=$2 routes=$3 addr=$4 peerDevice=$5
      ip() {
        case "$*" in
          '-j -4 route show default') echo "$routes" ;;
          '-j -4 address show dev eth0 scope global')
            echo '[{"addr_info":[{"prefixlen":24,"scope":"global","local":"'"$addr"'"}]}]' ;;
          '-j -4 route get '*)
            echo '[{"dev":"'"$peerDevice"'","prefsrc":"'"$addr"'"}]' ;;
          '-j -4 route show table all via '*) echo '[]' ;;
          *) exit 99 ;;
        esac
      }
      command() { [[ $1 == -v && $2 == nft ]]; }
      event() { :; }
      run_service() { echo "selected $iface $own $peer"; }
      apply_fault partition 10 "$6" "$addr" "$7" '' ''
    `, 'bash', faultGuestScript, `${source} 3311 ${server} ${port}`, JSON.stringify(defaults),
    address, peerDevice, link, target], { encoding: 'utf8' });
    return result;
  };
  const good = run();
  assert.equal(good.status, 0, good.stderr);
  assert.match(good.stdout, /selected eth0 192\.168\.104\.1 192\.168\.104\.3/);
  for (const options of [{ target: gateway }, { source: peer }, { port: '2222' },
    { server: peer }, { address: peer, target: own }, { link: 'en0' }, { peerDevice: 'eth1' },
    { defaults: [] }, { defaults: [route, route] }, { defaults: [{ ...route, gateway: peer }] },
    { defaults: [{ ...route, dev: 'eth1' }] }, { defaults: [{ ...route, prefsrc: peer }] }]) {
    const refused = run(options);
    assert.equal(refused.status, 1, JSON.stringify(options));
    assert.doesNotMatch(refused.stdout, /selected/);
  }
});

test('guest service freeze thaws after a restart and preserves failed cleanup state', t => {
  const directory = mkdtempSync('/tmp/cvl-fault-restore.');
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  for (const scenario of ['normal', 'restart', 'thaw-failed', 'resume-failed']) {
    const state = mkdtempSync(join(directory, 'state.'));
    const result = spawnSync('bash', ['-c', `
      source "$1"
      state=$2 scenario=$3 mode=daemon-pause seconds=1
      daemon=phase1-control.service
      freezer=running service_id=original
      daemon_identity() { echo "$service_id"; }
      systemctl() {
        case $1 in
          show) echo "$freezer" ;;
          freeze) freezer=frozen; if [[ $scenario == restart ]]; then service_id=new; fi ;;
          thaw) echo thaw; [[ $scenario != thaw-failed ]] || return 1; freezer=running ;;
          *) exit 99 ;;
        esac
      }
      event() { echo "$1"; }
      sleep() { :; }
      qmp() { return 1; }
      if [[ $scenario == resume-failed ]]; then
        echo inode > "$state/qmp-id"
      else
        (worker) || echo interrupted
      fi
      restore
    `, 'bash', faultGuestScript, state, scenario], { encoding: 'utf8' });
    const failed = scenario.endsWith('-failed');
    assert.equal(result.status, failed ? 1 : 0, result.stderr);
    assert.equal(result.stdout.includes('thaw'), scenario !== 'resume-failed');
    assert.equal(result.stdout.includes('interrupted'), scenario === 'restart');
    assert.equal(result.stdout.includes('cleanup_failed state=' + state), failed);
    assert.equal(existsSync(state), failed);
  }
  const direct = spawnSync('bash', [faultGuestScript], { encoding: 'utf8' });
  assert.equal(direct.status, 1);
  assert.match(direct.stderr, /use the lab fault command/);
});

test('nested QMP pause and cleanup use only the named KVM fixture and same socket', t => {
  const directory = mkdtempSync('/tmp/cvl-fault-qmp.');
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const mock = join(directory, 'qmp.cjs');
  const marker = join(directory, 'marker');
  const status = join(directory, 'status');
  const transcript = join(directory, 'transcript');
  const [, qmp] = /<<'JS'\n([\s\S]*?)\nJS/.exec(read(faultGuestScript));
  // Stub the Node bindings before loading the guest worker. No socket is created.
  writeFileSync(mock, `
    const fs = require('node:fs');
    const net = require('node:net');
    const { PassThrough } = require('node:stream');
    const { syncBuiltinESMExports } = require('node:module');
    const env = process.env;
    const originalStat = fs.lstatSync;
    fs.lstatSync = (path, options) => {
      if (path === '/run/canaveral-lab-qemu') return { isDirectory: () => true, uid: 0, mode: 0o700 };
      if (path === '/run/canaveral-lab-qemu/qmp.sock') {
        return { isSocket: () => true, uid: 0n, dev: 1n, ino: BigInt(env.TEST_QMP_INODE) };
      }
      return originalStat(path, options);
    };
    net.createConnection = path => {
      if (path !== '/run/canaveral-lab-qemu/qmp.sock') throw new Error('unexpected QMP socket');
      const stream = new PassThrough();
      const reply = data => stream.push(JSON.stringify(data) + '\\n');
      queueMicrotask(() => reply({ QMP: {} }));
      stream.write = line => {
        const { execute, id } = JSON.parse(line);
        fs.appendFileSync(env.TEST_QMP_TRANSCRIPT, execute + '\\n');
        let value = {};
        switch (execute) {
          case 'qmp_capabilities': break;
          case 'query-name': value = { name: env.TEST_QMP_NAME }; break;
          case 'query-kvm': value = { enabled: true }; break;
          case 'query-status': {
            const status = fs.readFileSync(env.TEST_QMP_STATUS, 'utf8');
            value = { status, running: status === 'running' };
            break;
          }
          case 'stop': fs.writeFileSync(env.TEST_QMP_STATUS, 'paused'); break;
          case 'cont': fs.writeFileSync(env.TEST_QMP_STATUS, 'running'); break;
          default: throw new Error('unexpected QMP command');
        }
        if (execute === 'stop' && env.TEST_QMP_LOSE_STOP_REPLY === '1') stream.push(null);
        else reply({ return: value, id });
        return true;
      };
      return stream;
    };
    syncBuiltinESMExports();
  `);
  const run = (action, overrides = {}) => spawnSync(process.execPath,
    ['--require', mock, '--input-type=module', '-', action, marker], {
      input: qmp, encoding: 'utf8', env: { ...process.env, TEST_QMP_INODE: '2',
        TEST_QMP_NAME: 'canaveral-lab-fault', TEST_QMP_STATUS: status, TEST_QMP_TRANSCRIPT: transcript, ...overrides },
    });
  writeFileSync(status, 'running');
  const wrongName = run('pause', { TEST_QMP_NAME: 'managed-workload' });
  assert.equal(wrongName.status, 1, wrongName.stderr);
  assert.ok(!existsSync(marker));
  assert.doesNotMatch(read(transcript), /^stop$/m);

  const pause = run('pause');
  assert.equal(pause.status, 0, pause.stderr);
  assert.equal(read(status), 'paused');
  const changed = run('resume', { TEST_QMP_INODE: '3' });
  assert.equal(changed.status, 1, changed.stderr);
  assert.doesNotMatch(read(transcript), /^cont$/m);
  const resume = run('resume');
  assert.equal(resume.status, 0, resume.stderr);
  assert.equal(read(status), 'running');

  unlinkSync(marker);
  const uncertain = run('pause', { TEST_QMP_LOSE_STOP_REPLY: '1' });
  assert.equal(uncertain.status, 1, uncertain.stderr);
  assert.equal(read(status), 'paused');
  assert.equal(run('resume').status, 0);
  assert.equal(read(status), 'running');
});

// Invariant II: only instances whose stamp matches the token in their own lima.yaml.
test('instance operations reject unsafe names and unowned or edited guests', t => {
  const lab = fixture(t);
  for (const name of ['', 'default', '--force', 'cvl-lab-', 'cvl-lab-..',
    'cvl-lab-a/b', 'cvl-lab--a', 'cvl-lab-a-', 'cvl-lab-A', 'cvl-lab-' + 'a'.repeat(25)]) {
    assert.equal(lab.run(['stop', name]).status, 2, name);
  }
  for (const ownership of ['foreign', 'modified', 'symlinked', 'untokened']) {
    const name = `cvl-lab-${ownership}`;
    lab.instance(name, ownership);
    for (const args of [
      ['start', name], ['stop', name], ['destroy', name], ['clean', name], ['sync', name, lab.root],
      ['run', name, '--root', '--', 'true'], ['container-runtime', name],
      ['networks-native', name, lab.root, 'HEAD'],
      ['mesh-native', name, lab.root, 'HEAD'],
      ['executor-native', name, lab.root, 'HEAD'],
    ]) {
      const result = lab.run(args);
      assert.equal(result.status, 1, result.stderr);
      assert.match(result.stderr, /not owned/);
    }
    assert.match(lab.run(['create', name]).stderr, /already exists/);
  }
  assert.ok(!lab.calls().some(arg => ['start', 'stop', 'delete', 'shell'].includes(arg)));
});

// Invariant I: the harness creates a private home and refuses any home in
// which Lima would merge configuration the template does not define.
test('lab home is created private and refused when Lima would merge other configuration', t => {
  const lab = fixture(t);
  const fresh = join(lab.root, 'new');
  const created = lab.run(['create', 'cvl-lab-a'], { CANAVERAL_LAB_HOME: fresh, LIMA_SSH_OVER_VSOCK: 'true', LIMACTL_DEBUG: '1' });
  assert.equal(created.status, 0, created.stderr);
  assert.equal(statSync(fresh).mode & 0o777, 0o700);
  assert.ok(existsSync(join(fresh, '.canaveral-lab-home')));
  assert.equal(lab.leakedEnvironment(), '', 'Lima variables other than LIMA_HOME reach limactl');
  assert.equal(read(join(fresh, '_config', 'networks.yaml')), read(pinnedNetworks));

  const refused = (home, pattern, args = ['create', 'cvl-lab-b']) => {
    const before = lab.calls().length;
    const result = lab.run(args, { CANAVERAL_LAB_HOME: home });
    assert.equal(result.status, 1, `${home}: ${result.stderr}`);
    assert.match(result.stderr, pattern);
    assert.equal(lab.calls().length, before, `${home} reached limactl`);
  };
  const unmarked = join(lab.root, 'unmarked');
  mkdirSync(unmarked, { mode: 0o700 });
  refused(unmarked, /not a lab-owned Lima home/);
  const shared = join(lab.root, 'shared');
  mkdirSync(shared, { mode: 0o700 });
  writeFileSync(join(shared, '.canaveral-lab-home'), '');
  chmodSync(shared, 0o770);
  refused(shared, /not writable by group or others/);
  const linked = join(lab.root, 'linked');
  symlinkSync(fresh, linked);
  refused(linked, /not a symlink/);
  refused(join(lab.root, 'absent', 'home'), /parent of the Lima home does not exist/);

  lab.instance('cvl-lab-c');
  mkdirSync(lab.path('_config'), { mode: 0o700 });
  for (const file of ['user', 'user.pub']) writeFileSync(lab.path('_config', file), '');
  copyFileSync(pinnedNetworks, lab.path('_config', 'networks.yaml'));
  chmodSync(lab.path('_config', 'networks.yaml'), 0o600);

  assert.equal(lab.run(['stop', 'cvl-lab-c']).status, 0);
  for (const file of ['default.yaml', 'override.yaml', 'base.yaml', 'override.yml', '.hidden']) {
    writeFileSync(lab.path('_config', file), 'mounts: [{location: "~", writable: true}]\n');
    for (const args of [['create', 'cvl-lab-b'], ['start', 'cvl-lab-c'], ['run', 'cvl-lab-c', '--', 'true'], ['list']]) {
      refused(lab.home, /configuration that Lima would merge/, args);
    }
    rmSync(lab.path('_config', file));
  }
  chmodSync(lab.path('_config'), 0o777);
  refused(lab.home, /not private/, ['start', 'cvl-lab-c']);
});

// Invariant I: no directory from / to the home may be replaceable by another
// local account. Tests cannot create another user's files, so they cover the
// mode, symlink and physical-path checks; root-owned system ancestors such
// as /tmp and /var/folders are the normal path on every run.
test('lab home ancestry is refused when another account could replace it', t => {
  const lab = fixture(t);
  const refused = (home, pattern, args = ['create', 'cvl-lab-a']) => {
    const before = lab.calls().length;
    const result = lab.run(args, { CANAVERAL_LAB_HOME: home });
    assert.equal(result.status, 1, `${home}: ${result.stderr}`);
    assert.match(result.stderr, pattern);
    assert.equal(lab.calls().length, before, `${home} reached limactl`);
  };
  const open = join(lab.root, 'open');
  mkdirSync(open);
  chmodSync(open, 0o777);
  refused(join(open, 'home'), new RegExp(`ancestor ${realpathSync(open)} must be`));
  assert.equal(existsSync(join(open, 'home')), false, 'the home was created under a replaceable ancestor');
  mkdirSync(join(open, 'inner'), { mode: 0o700 });
  refused(join(open, 'inner', 'home'), /ancestor .*open must be/);
  const group = join(lab.root, 'group');
  mkdirSync(group);
  chmodSync(group, 0o770);
  refused(join(group, 'home'), /ancestor .*group must be/);
  // An existing, marked and private home is refused under a replaceable ancestor too.
  const planted = join(open, 'planted');
  mkdirSync(planted, { mode: 0o700 });
  writeFileSync(join(planted, '.canaveral-lab-home'), '');
  refused(planted, /ancestor .*open must be/, ['list']);
  // A symlink is resolved once and its physical target is checked.
  symlinkSync(open, join(lab.root, 'via-open'));
  refused(join(lab.root, 'via-open', 'home'), new RegExp(`ancestor ${realpathSync(open)} must be`));

  const sticky = join(lab.root, 'sticky');
  mkdirSync(sticky);
  chmodSync(sticky, 0o1777);
  const shared = lab.run(['create', 'cvl-lab-a'], { CANAVERAL_LAB_HOME: join(sticky, 'home') });
  assert.equal(shared.status, 0, shared.stderr);
  const real = join(lab.root, 'real');
  mkdirSync(real, { mode: 0o700 });
  symlinkSync(real, join(lab.root, 'via-real'));
  const linked = lab.run(['create', 'cvl-lab-b'], { CANAVERAL_LAB_HOME: join(lab.root, 'via-real', 'home') });
  assert.equal(linked.status, 0, linked.stderr);
  // Lima receives the physical path, not the symlinked spelling.
  assert.equal(read(`${join(lab.root, 'calls')}.cwd`).trim(), join(realpathSync(real), 'home', '.canaveral-lab-pending'));
  // The platform default, ~/.lima-cvl, works below a private home directory.
  // It is not ~/.lima-canaveral, the older checkouts' default (D125), which
  // stays as it was even when it holds a cnv-lab- guest.
  const user = join(lab.root, 'user');
  mkdirSync(user, { mode: 0o700 });
  mkdirSync(join(user, '.lima-canaveral', 'cnv-lab-a'), { recursive: true, mode: 0o700 });
  const older = homeTree(join(user, '.lima-canaveral'));
  const defaults = { CANAVERAL_LAB_HOME: '', HOME: user };
  assert.equal(lab.run(['list'], defaults).status, 0);
  assert.equal(existsSync(join(user, '.lima-cvl')), false, 'list created the default home');
  const standard = lab.run(['create', 'cvl-lab-c'], defaults);
  assert.equal(standard.status, 0, standard.stderr);
  assert.ok(existsSync(join(user, '.lima-cvl', 'cvl-lab-c', '.canaveral-lab-owner')));
  assert.deepEqual(homeTree(join(user, '.lima-canaveral')), older);
});

// Invariant I: networks.yaml decides what backs the instance's user-v2
// network, so the harness writes the layout checked against Lima v2.3.0
// before Lima can generate its own, and refuses any other bytes.
test('the user-v2 network is pinned to the verified Lima layout before Lima runs', t => {
  const lab = fixture(t);
  const pinned = read(pinnedNetworks);
  assert.match(pinned, /^networks:\n {2}user-v2:\n {4}mode: user-v2\n {4}gateway: 192\.168\.104\.1\n {4}netmask: 255\.255\.255\.0\n$/m);
  assert.doesNotMatch(pinned, /^(paths|group):/m);
  lab.instance('cvl-lab-a');
  const networks = lab.path('_config', 'networks.yaml');
  assert.equal(lab.run(['stop', 'cvl-lab-a']).status, 0);
  assert.equal(read(networks), pinned);
  assert.equal(statSync(networks).mode & 0o777, 0o600);
  assert.equal(statSync(lab.path('_config')).mode & 0o777, 0o700);
  for (const variant of [
    pinned.replace('mode: user-v2', 'mode: shared'),
    pinned.replace('mode: user-v2', 'mode: bridged\n    interface: en0'),
    pinned.replace('192.168.104.1', '10.0.0.1'),
    `${pinned}  host:\n    mode: host\n    gateway: 192.168.106.1\n    netmask: 255.255.255.0\n`,
    `paths:\n  socketVMNet: /opt/socket_vmnet/bin/socket_vmnet\n  varRun: /private/var/run/lima\ngroup: everyone\n${pinned}`,
    `${pinned}\n`,
    '',
  ]) {
    writeFileSync(networks, variant);
    for (const args of [['start', 'cvl-lab-a'], ['list']]) {
      const before = lab.calls().length;
      const result = lab.run(args);
      assert.equal(result.status, 1, variant);
      assert.match(result.stderr, /differs from the lab's pinned user-v2 layout/);
      assert.equal(lab.calls().length, before, 'a different network layout reached limactl');
    }
  }
  rmSync(networks);
  symlinkSync(pinnedNetworks, networks);
  assert.match(lab.run(['start', 'cvl-lab-a']).stderr, /differs from the lab's pinned user-v2 layout/);
  rmSync(networks);
  assert.equal(lab.run(['stop', 'cvl-lab-a']).status, 0);
  assert.equal(read(networks), pinned);
});

test('matching network configuration must still be private and single-link', t => {
  const lab = fixture(t);
  lab.instance('cvl-lab-a');
  assert.equal(lab.run(['stop', 'cvl-lab-a']).status, 0);
  const networks = lab.path('_config', 'networks.yaml');
  const before = lab.calls().length;
  const refused = () => {
    const result = lab.run(['start', 'cvl-lab-a']);
    assert.equal(result.status, 1);
    assert.match(result.stderr, /not a private regular file with one link/);
    assert.equal(lab.calls().length, before);
  };
  chmodSync(networks, 0o662);
  refused();
  chmodSync(networks, 0o600);
  const alias = lab.path('_config', 'user');
  linkSync(networks, alias);
  refused();
  rmSync(alias);
  assert.equal(lab.run(['stop', 'cvl-lab-a']).status, 0);
});

// Invariants II and III: clean trusts a pending record only in a private
// journal, as a private regular file with one link and a well-formed token.
test('clean refuses pending records that are symlinked, shared or malformed', t => {
  const lab = fixture(t);
  const name = 'cvl-lab-a';
  assert.equal(lab.run(['create', name], { LAB_TEST_FAIL: 'create' }).status, 1);
  const journal = lab.path('.canaveral-lab-pending');
  const record = join(journal, name);
  const evidence = read(record);
  assert.match(evidence, /^state create-failed$/m);
  assert.equal(statSync(record).mode & 0o777, 0o600, 'updating the pending state widened its mode');
  assert.equal(statSync(journal).mode & 0o777, 0o700);
  const refused = (pattern, args = ['clean', name]) => {
    const before = lab.calls().length;
    const result = lab.run(args);
    assert.equal(result.status, 1, result.stderr);
    assert.match(result.stderr, pattern);
    assert.equal(lab.calls().length, before, 'an untrusted pending record reached limactl');
    assert.equal(existsSync(lab.path('.canaveral-lab-lock')), false);
  };
  for (const mode of [0o640, 0o604, 0o620]) {
    chmodSync(record, mode);
    refused(/must be a private regular file with one link that holds a create token/);
    assert.match(lab.run(['list']).stdout, new RegExp(`${name}\\tpending\\trefused\\tnot a private record`));
  }
  chmodSync(record, 0o600);
  const elsewhere = join(lab.root, 'evidence');
  writeFileSync(elsewhere, evidence, { mode: 0o600 });
  rmSync(record);
  symlinkSync(elsewhere, record);
  refused(/must be a private regular file/);
  rmSync(record);
  linkSync(elsewhere, record);
  refused(/must be a private regular file/);
  rmSync(record);
  for (const body of ['', 'state interrupted\n', `token ${'g'.repeat(32)}\nstate interrupted\n`]) {
    writeFileSync(record, body, { mode: 0o600 });
    refused(/holds a create token/);
  }
  writeFileSync(record, evidence, { mode: 0o600 });
  assert.equal(read(elsewhere), evidence);

  chmodSync(journal, 0o777);
  for (const args of [['clean', name], ['create', 'cvl-lab-b'], ['list']]) refused(/pending journal is not a private directory/, args);
  chmodSync(journal, 0o700);
  renameSync(journal, `${journal}.real`);
  symlinkSync(`${journal}.real`, journal);
  refused(/pending journal is not a private directory/);
  unlinkSync(journal);
  renameSync(`${journal}.real`, journal);

  const cleaned = lab.run(['clean', name]);
  assert.equal(cleaned.status, 0, cleaned.stderr);
  assert.match(cleaned.stdout, /no instance was created/);
  assert.equal(existsSync(record), false);
});

// Invariant I: Lima's effective configuration is checked before every boot.
test('boot refuses an effective Lima configuration outside the template', t => {
  const lab = fixture(t);
  assert.doesNotMatch(template, /^message:/m);
  assert.match(template, /^mounts: \[\]$/m);
  assert.match(template, /^propagateProxyEnv: false$/m);
  const dir = lab.instance('cvl-lab-a');
  for (const [patch, reason] of [
    ['.config.mounts = [{location: "/Users", writable: true}]', 'mounts'],
    ['.config.mounts = [{location: "/tmp/lima", writable: false}]', 'mounts'],
    ['.config.base = ["template://default"]', 'base templates'],
    ['.config.portForwards += [{guestPort: 22, hostIP: "0.0.0.0", hostPort: 2222}]', 'port forwards'],
    ['.config.portForwards[0].ignore = false', 'port forwards'],
    ['.config.portForwards[0].reverse = true', 'port forwards'],
    ['.config.portForwards[0].guestPortRange = [1, 1024]', 'port forwards'],
    ['.config.portForwards = []', 'port forwards'],
    ['.config.networks += [{vzNAT: true}]', 'networks'],
    ['.config.networks[0] = {lima: "shared"}', 'networks'],
    ['.config.networks[0].socket = "/var/run/socket_vmnet"', 'networks'],
    ['.config.copyToHost = [{guest: "/etc/passwd", host: "/tmp/x"}]', 'copyToHost'],
    ['.config.additionalDisks = [{name: "data"}]', 'additional disks'],
    ['.config.blockDevices = ["disk4"]', 'block devices'],
    ['.config.provision = [{mode: "system", script: "true"}]', 'provision scripts'],
    ['.config.caCerts.files = ["/etc/ssl/cert.pem"]', 'CA certificates'],
    ['.config.ssh.forwardAgent = true', 'SSH forwarding'],
    ['.config.ssh.loadDotSSHPubKeys = true', 'SSH forwarding'],
    ['.config.vmOpts = {vz: {rosetta: {enabled: true}}}', 'Rosetta share'],
    ['.config.video.display = "default"', 'display'],
    ['.config.audio.device = "default"', 'audio'],
    ['.config.propagateProxyEnv = true', 'host proxy environment'],
    ['del(.config.propagateProxyEnv)', 'host proxy environment'],
    ['.config.vmType = "qemu"', 'driver'],
    ['.config.images = [{location: "https://example.invalid/other.img", arch: "aarch64"}] + .config.images', 'images'],
    [`.disk = ${40 * GiB}`, 'CPU, memory or disk size'],
    ['.cpus = 8', 'CPU, memory or disk size'],
    ['.config.nestedVirtualization = false', 'nested virtualisation'],
  ]) {
    writeFileSync(join(dir, '.test-patch'), patch);
    const result = lab.run(['start', 'cvl-lab-a']);
    assert.equal(result.status, 1, patch);
    assert.match(result.stderr, new RegExp(`differs from the lab template in: .*${reason}`), patch);
    assert.equal(stateOf(dir), 'state config-refused');
  }
  assert.ok(!lab.calls().includes('start'), 'a refused configuration was booted');
  rmSync(join(dir, '.test-patch'));
  assert.equal(lab.run(['start', 'cvl-lab-a']).status, 0);
  assert.equal(stateOf(dir), 'state ready');

  const created = lab.run(['create', 'cvl-lab-b'], { LAB_TEST_CREATE_PATCH: '.config.mounts = [{location: "~", writable: true}]', LAB_TEST_FREE_KIB: '200000000' });
  assert.equal(created.status, 1);
  assert.match(created.stderr, /refusing to boot cvl-lab-b.*mounts/);
  assert.equal(stateOf(lab.path('cvl-lab-b')), 'state config-refused');
  assert.equal(lab.calls().filter(arg => arg === 'start').length, 1);
  assert.match(lab.run(['list']).stdout, /cvl-lab-b\tlab\tconfig-refused\tStopped/);
  assert.equal(lab.run(['clean', 'cvl-lab-b']).status, 0);
  assert.equal(existsSync(lab.path('cvl-lab-b')), false);
});

// Invariant II: the stamp follows only this invocation's successful create.
test('create stamps ownership only after its own create succeeded', t => {
  const lab = fixture(t);
  const name = 'cvl-lab-a';
  const failed = lab.run(['create', name], { LAB_TEST_FAIL: 'create' });
  assert.equal(failed.status, 1);
  assert.match(failed.stderr, /limactl create failed/);
  assert.equal(read(lab.path('.canaveral-lab-pending', name)).match(/^state (.*)$/m)[1], 'create-failed');
  assert.match(lab.run(['list']).stdout, /cvl-lab-a\tpending\tcreate-failed/);
  assert.match(lab.run(['create', name]).stderr, /did not finish/);
  const cleaned = lab.run(['clean', name]);
  assert.equal(cleaned.status, 0, cleaned.stderr);
  assert.match(cleaned.stdout, /no instance was created/);

  const foreign = lab.run(['create', name], { LAB_TEST_FOREIGN_CREATE: '1' });
  assert.equal(foreign.status, 1);
  assert.match(foreign.stderr, /does not carry this create's token/);
  assert.equal(existsSync(lab.path(name, '.canaveral-lab-owner')), false);
  for (const verb of ['start', 'stop', 'destroy']) assert.match(lab.run([verb, name]).stderr, /not owned/);
  const untouched = lab.run(['clean', name]);
  assert.equal(untouched.status, 0, untouched.stderr);
  assert.match(untouched.stdout, /left cvl-lab-a untouched/);
  assert.ok(existsSync(lab.path(name, 'lima.yaml')));
  assert.ok(!lab.calls().some(arg => ['start', 'stop', 'delete'].includes(arg)));
  assert.match(lab.run(['list']).stdout, /cvl-lab-a\tforeign/);

  const created = lab.run(['create', 'cvl-lab-b'], { LAB_TEST_FREE_KIB: '200000000' });
  assert.equal(created.status, 0, created.stderr);
  const stamp = read(lab.path('cvl-lab-b', '.canaveral-lab-owner'));
  const own = /^token ([0-9a-f]{32})$/m.exec(stamp)[1];
  assert.match(read(lab.path('cvl-lab-b', 'lima.yaml')), new RegExp(`^message: canaveral-lab-owner-${own}$`, 'm'));
  // Lima writes lima.REJECTED.yaml to its working directory, so create runs in the private pending directory.
  assert.equal(read(`${join(lab.root, 'calls')}.cwd`).trim(), realpathSync(lab.path('.canaveral-lab-pending')));
  assert.equal(existsSync(lab.path('.canaveral-lab-pending', 'cvl-lab-b')), false);
  assert.equal(stateOf(lab.path('cvl-lab-b')), 'state ready');

  mkdirSync(lab.path('.canaveral-lab-lock'));
  assert.match(lab.run(['create', 'cvl-lab-c']).stderr, /another lab lifecycle command is active/);
});

// Invariant III: memory, load and aggregate disk headroom are enforced.
test('creation bounds capacity and subsequent lifecycle operations use the owned instance', t => {
  const lab = fixture(t);
  const name = 'cvl-lab-a';
  assert.match(lab.run(['create', name], { LAB_TEST_FREE_KIB: String(80 * 1024 * 1024 - 1) }).stderr, /80 GiB free/);
  assert.match(lab.run(['create', name], { LAB_TEST_MEMORY_FREE: '38' }).stderr, /need 14 GiB of free memory/);
  assert.match(lab.run(['create', name], { LAB_TEST_LOAD: '12.00' }).stderr, /load below 12/);
  assert.ok(!lab.calls().includes('create'));
  lab.instance('cvl-lab-b');
  lab.instance('cvl-lab-c');
  const full = lab.run(['create', name], { LAB_TEST_INSTANCE_STATUS: 'Running', LAB_TEST_FREE_KIB: '200000000' });
  assert.equal(full.status, 1);
  assert.match(full.stderr, /two lab instances/);
  assert.ok(!lab.calls().includes('create'));
  const created = lab.run(['create', name, '--no-nested'], { LAB_TEST_MEMORY_FREE: '39', LAB_TEST_FREE_KIB: String(140 * 1024 * 1024) });
  assert.equal(created.status, 0, created.stderr);
  // The supervised provisioning shell reads provision.sh, not /dev/null.
  assert.equal(read(lab.provisionInput), read(provisionScript));
  assert.equal(lab.run(['stop', name]).status, 0);
  assert.equal(lab.run(['start', name], { LAB_TEST_FREE_KIB: String(140 * 1024 * 1024) }).status, 0);
  assert.equal(lab.run(['destroy', name]).status, 0);
  assert.equal(existsSync(lab.path(name)), false);
  const calls = lab.calls();
  assert.ok(calls.includes('--nested-virt=false'));
  assert.ok(!calls.includes('--force'));
  assert.equal(calls.filter(arg => arg === 'shell').length, 1, 'provision only on the first boot');
  for (const verb of ['create', 'start', 'stop', 'delete']) assert.ok(calls.includes(verb));
});

test('disk headroom counts every lab disk at its maximum size', t => {
  const lab = fixture(t);
  const other = lab.instance('cvl-lab-b');
  writeFileSync(join(other, '.test-shape'), JSON.stringify({ cpus: 4, memory: 6 * GiB, disk: 10 * GiB, nested: true }));
  // 10 GiB existing + 30 GiB requested + 50 GiB margin.
  const needed = 90 * 1024 * 1024;
  assert.match(lab.run(['create', 'cvl-lab-a'], { LAB_TEST_FREE_KIB: String(needed - 1) }).stderr, /need at least 90 GiB free/);
  writeFileSync(join(other, 'disk'), Buffer.alloc(4 * 1024 * 1024, 1));
  const used = Number(spawnSync('du', ['-k', join(other, 'disk')], { encoding: 'utf8' }).stdout.split(/\s/)[0]);
  assert.ok(used > 0);
  assert.equal(lab.run(['create', 'cvl-lab-a'], { LAB_TEST_FREE_KIB: String(needed - used - 1) }).status, 1);
  assert.ok(!lab.calls().includes('create'));
  const fits = lab.run(['create', 'cvl-lab-a'], { LAB_TEST_FREE_KIB: String(needed - used) });
  assert.equal(fits.status, 0, fits.stderr);
  writeFileSync(join(other, '.test-patch'), 'del(.disk)');
  assert.match(lab.run(['start', 'cvl-lab-a'], { LAB_TEST_FREE_KIB: '900000000' }).stderr, /maximum disk size of every Lima instance/);
});

// Invariant III: a failed or interrupted boot stops the guest it started.
test('failed or interrupted boots stop the guest and leave a listed recoverable state', async t => {
  const lab = fixture(t);
  const provision = lab.run(['create', 'cvl-lab-a'], { LAB_TEST_FAIL: 'provision' });
  assert.equal(provision.status, 1);
  assert.match(provision.stderr, /provisioning failed; cvl-lab-a was marked provision-failed and stopped if this command started it/);
  assert.deepEqual(lab.calls().slice(-3), ['--tty=false', 'stop', 'cvl-lab-a']);
  assert.equal(stateOf(lab.path('cvl-lab-a')), 'state provision-failed');
  assert.equal(existsSync(lab.path('cvl-lab-a', '.canaveral-lab-provisioned')), false);
  assert.match(lab.run(['list']).stdout, /cvl-lab-a\tlab\tprovision-failed\tStopped/);
  assert.equal(lab.run(['start', 'cvl-lab-a']).status, 0);
  assert.equal(stateOf(lab.path('cvl-lab-a')), 'state ready');
  assert.match(lab.run(['clean', 'cvl-lab-a']).stderr, /is ready; use lab stop and lab destroy/);

  const boot = lab.run(['create', 'cvl-lab-b'], { LAB_TEST_FAIL: 'start', LAB_TEST_FREE_KIB: '200000000' });
  assert.equal(boot.status, 1);
  assert.equal(stateOf(lab.path('cvl-lab-b')), 'state boot-failed');
  assert.deepEqual(lab.calls().slice(-3), ['--tty=false', 'stop', 'cvl-lab-b']);

  const running = lab.instance('cvl-lab-running', 'owned', { state: 'created' });
  writeFileSync(join(running, '.test-status'), 'Running');
  const before = lab.calls().length;
  const kept = lab.run(['start', 'cvl-lab-running'], { LAB_TEST_FAIL: 'provision', LAB_TEST_FREE_KIB: '900000000' });
  assert.equal(kept.status, 1);
  assert.ok(!lab.calls().slice(before).some(arg => ['start', 'stop'].includes(arg)), 'a guest the harness did not start was started or stopped');
  assert.equal(stateOf(running), 'state provision-failed');
  rmSync(running, { recursive: true });

  for (const point of ['start', 'provision']) {
    const name = `cvl-lab-${point}`;
    lab.instance(name, 'owned', { state: 'created' });
    const interrupted = await lab.interrupt(['start', name], { LAB_TEST_HANG: point, LAB_TEST_FREE_KIB: '900000000' });
    assert.equal(interrupted.status, 143, interrupted.stderr);
    assert.match(interrupted.stderr, /interrupted; the guest was stopped/);
    assert.deepEqual(lab.calls().slice(-3), ['--tty=false', 'stop', name]);
    assert.equal(stateOf(lab.path(name)), 'state interrupted');
    assert.equal(existsSync(lab.path('.canaveral-lab-lock')), false, 'the lifecycle lock was not released');
  }
  assert.match(lab.run(['list']).stdout, /cvl-lab-provision\tlab\tinterrupted\tStopped/);
  writeFileSync(lab.path('cvl-lab-provision', '.test-status'), 'Running');
  assert.match(lab.run(['clean', 'cvl-lab-provision']).stderr, /not stopped/);
  rmSync(lab.path('cvl-lab-provision', '.test-status'));
  const cleaned = lab.run(['clean', 'cvl-lab-provision']);
  assert.equal(cleaned.status, 0, cleaned.stderr);
  assert.match(cleaned.stdout, /removed cvl-lab-provision \(state interrupted\)/);
  assert.equal(existsSync(lab.path('cvl-lab-provision')), false);
});

// Invariants II and III: an interrupted create stays recognisable by its token.
test('interrupted create leaves a pending record that clean resolves without adopting foreign instances', async t => {
  const lab = fixture(t);
  for (const replaced of [false, true]) {
    const name = replaced ? 'cvl-lab-b' : 'cvl-lab-a';
    const interrupted = await lab.interrupt(['create', name], { LAB_TEST_HANG: 'create' });
    assert.equal(interrupted.status, 143, interrupted.stderr);
    assert.match(interrupted.stderr, /create interrupted/);
    assert.equal(existsSync(lab.path('.canaveral-lab-lock')), false);
    const record = read(lab.path('.canaveral-lab-pending', name));
    assert.match(record, /^state interrupted$/m);
    const pendingToken = /^token ([0-9a-f]{32})$/m.exec(record)[1];
    assert.match(read(lab.path(name, 'lima.yaml')), new RegExp(`canaveral-lab-owner-${pendingToken}`));
    assert.equal(existsSync(lab.path(name, '.canaveral-lab-owner')), false);
    assert.match(lab.run(['stop', name]).stderr, /not owned/);
    assert.match(lab.run(['create', name]).stderr, /did not finish/);
    assert.match(lab.run(['list']).stdout, new RegExp(`${name}\\tpending\\tinterrupted\\tclean with lab clean ${name}`));
    if (replaced) writeFileSync(lab.path(name, 'lima.yaml'), template);
    const before = lab.calls().filter(arg => arg === 'delete').length;
    const cleaned = lab.run(['clean', name]);
    assert.equal(cleaned.status, 0, cleaned.stderr);
    assert.equal(lab.calls().filter(arg => arg === 'delete').length, before + (replaced ? 0 : 1));
    assert.equal(existsSync(lab.path(name)), replaced);
    assert.equal(existsSync(lab.path('.canaveral-lab-pending', name)), false);
  }
  assert.ok(!lab.calls().includes('start'));
});

test('cluster profile sizes three guests and reserves host resources', t => {
  const lab = fixture(t);
  const profile = { CANAVERAL_LAB_PROFILE: 'cluster', LAB_TEST_FREE_KIB: '110000000' };
  const create = (name, env = {}) => lab.run(['create', name], { ...profile, ...env });
  assert.match(create('cvl-lab-c1', { LAB_TEST_FREE_KIB: String(66 * 1024 * 1024 - 1) }).stderr, /66 GiB/);
  assert.match(create('cvl-lab-c1', { LAB_TEST_CPUS: '9' }).stderr, /four logical CPUs/);
  assert.match(create('cvl-lab-c1', { LAB_TEST_LOAD: '12' }).stderr, /load below 12/);
  assert.match(create('cvl-lab-c1', { LAB_TEST_MEMORY_FREE: '55' }).stderr, /need 20 GiB of free memory/);
  assert.equal(create('cvl-lab-c1').status, 0);
  assert.equal(create('cvl-lab-c2', { LAB_TEST_INSTANCE_STATUS: 'Running' }).status, 0);
  assert.match(create('cvl-lab-c3', { LAB_TEST_INSTANCE_STATUS: 'Running', LAB_TEST_FREE_KIB: String(98 * 1024 * 1024 - 1) }).stderr, /98 GiB/);
  assert.equal(create('cvl-lab-c3', { LAB_TEST_INSTANCE_STATUS: 'Running' }).status, 0);
  assert.match(create('cvl-lab-c4', { LAB_TEST_INSTANCE_STATUS: 'Running' }).stderr, /three cluster guests/);
  assert.match(create('cvl-lab-c4').stderr, /already has three guests/);
  for (const arg of ['--cpus=2', '--memory=4', '--disk=16', '--nested-virt=false']) {
    assert.equal(lab.calls().filter(call => call === arg).length, 3);
  }
  assert.equal(lab.calls().join(' ').match(/bash -s -- cluster/g)?.length, 3);
  assert.match(lab.run(['start', 'cvl-lab-c1']).stderr, /requires the cluster capacity profile/);
  lab.instance('cvl-lab-legacy');
  assert.match(lab.run(['start', 'cvl-lab-legacy'], profile).stderr, /created without the cluster profile/);
  assert.match(create('cvl-lab-c5').stderr, /dedicated Lima home/);
});

const KiBPerGiB = GiB / 1024;
const phase1Env = {
  CANAVERAL_LAB_PROFILE: 'phase1',
  LAB_TEST_FREE_KIB: String(146 * KiBPerGiB),
};

const stageCommit = 'a'.repeat(40);
const stageNames = ['canaverald', 'canaveral', 'qemu-helper', 'qemu-native'];
const supervisedNames = [...stageNames, 'vm-supervisor'];
const supervisorTest = 'node_enrolment::control::renewal_tests::vm_placement_tests::process::separate_supervisor_confirms_real_kvm_watchdog_halt';
const stageHash = bytes => createHash('sha256').update(bytes).digest('hex');
const stageJson = value => Buffer.from(JSON.stringify(value, null, 2) + '\n');
function phase1Build(files) {
  const binaries = files.map((bytes, i) => ({ name: supervisedNames[i], sha256: stageHash(bytes), size: bytes.length }));
  return {
    target: 'linux-arm64', commit: stageCommit, versions: { canaverald: '0.10.0', canaveral: '0.10.0' },
    binaries, state_format: { schema: 3, raft: 2, snapshot: 'S1' }, openapi_sha256: stageHash('api\n'),
  };
}

// Minimal ELF headers with a null section. These fixtures never execute on the host.
function phase1Elf(name) {
  const bytes = Buffer.alloc(128);
  bytes.write('\x7fELF\x02\x01\x01', 'latin1');
  bytes.writeUInt16LE(183, 18);
  bytes.writeBigUInt64LE(64n, 40);
  bytes.writeUInt16LE(64, 58);
  bytes.writeUInt16LE(1, 60);
  return Buffer.concat([bytes, Buffer.from(name)]);
}

function stageFixture(t) {
  const lab = fixture(t, { freshHome: true });
  const guest = 'cvl-lab-h1';
  const create = lab.run(['create', guest], phase1Env);
  assert.equal(create.status, 0, create.stderr);
  const dir = join(lab.root, 'build with spaces');
  mkdirSync(dir);
  const files = stageNames.map(phase1Elf);
  files.forEach((bytes, i) => writeFileSync(join(dir, stageNames[i]), bytes));
  const manifest = stageJson(phase1Build(files));
  const stage = (env = {}, record = manifest, pin = stageHash(record), ref = stageCommit) => {
    writeFileSync(join(dir, 'phase1.json'), record);
    return lab.run(['stage', guest, dir, ref, pin], {
      ...phase1Env, LAB_TEST_INSTANCE_STATUS: 'Running', ...env,
    });
  };
  return { lab, guest, dir, files, manifest, stage };
}

test('phase1 stage sends only a pinned build to a running owned slot and verifies the receipt', t => {
  const { lab, stage, guest, manifest, files } = stageFixture(t);
  const before = lab.calls().filter(c => c === 'shell').length;
  assert.match(stage({ CANAVERAL_LAB_PROFILE: 'default' }).stderr, /requires the phase1 profile/);
  assert.match(stage({ LAB_TEST_INSTANCE_STATUS: 'Stopped' }).stderr, /running guest/);
  const patch = lab.path(guest, '.test-patch');
  writeFileSync(patch, '.sshAddress = "0.0.0.0"');
  assert.match(stage().stderr, /loopback SSH/);
  writeFileSync(patch, '.config.mounts = [{location:"~"}]');
  assert.match(stage().stderr, /altered guest/);
  unlinkSync(patch);
  assert.equal(lab.calls().filter(c => c === 'shell').length, before);
  const result = stage();
  assert.equal(result.status, 0, result.stderr);
  const pin = stageHash(manifest);
  assert.deepEqual(JSON.parse(result.stdout), {
    guest, commit: stageCommit, build_sha256: pin, version: '0.10.0', target: 'linux-arm64',
    directory: '/opt/canaveral-lab/runtimes/' + pin,
  });
  assert.deepEqual(readFileSync(lab.archive), Buffer.concat([manifest, ...files]));
  assert.match(stage({ LAB_TEST_STAGE_REPLY: '{}' }).stderr, /did not confirm/);
  assert.match(stage({ LAB_TEST_FAIL: 'stage' }).stderr, /transfer or verification failed/);
  assert.equal(existsSync(lab.path('.canaveral-lab-lock')), false);
  unlinkSync(lab.path(guest, '.canaveral-lab-provisioned'));
  assert.match(stage().stderr, /provisioned/);
  unlinkSync(lab.path(guest, '.canaveral-lab-owner'));
  assert.match(stage().stderr, /not owned/);
});

test('phase1 stage interruption releases the lock and leaves a running guest ready', async t => {
  const { lab, dir, guest, manifest } = stageFixture(t);
  writeFileSync(join(dir, 'phase1.json'), manifest);
  const result = await lab.interrupt(['stage', guest, dir, stageCommit, stageHash(manifest)], {
    ...phase1Env, LAB_TEST_INSTANCE_STATUS: 'Running', LAB_TEST_HANG: 'stage',
  });
  assert.equal(result.status, 143, result.stderr);
  assert.equal(stateOf(lab.path(guest)), 'state ready');
  assert.equal(existsSync(lab.path('.canaveral-lab-lock')), false);
  assert.ok(!lab.calls().includes('stop'));
});

test('phase1 stage rejects a wrong ref, digest, manifest, platform or binary before transfer', t => {
  const { lab, dir, files, manifest, stage } = stageFixture(t);
  const before = lab.calls().filter(c => c === 'shell').length;
  assert.match(stage({}, manifest, 'b'.repeat(64)).stderr, /digest/);
  assert.match(stage({}, manifest, undefined, 'b'.repeat(40)).stderr, /Wrong phase 1/);
  assert.match(stage({}, Buffer.concat([manifest, Buffer.from('\n')])).stderr, /record/);
  for (const patch of [{ target: 'linux-x86_64' }, { test_data: true }, { binaries: [] },
    { versions: { canaverald: '1.0.0', canaveral: '1.1.0' } }]) {
    assert.notEqual(stage({}, stageJson({ ...phase1Build(files), ...patch })).status, 0);
  }
  const helper = join(dir, 'qemu-helper');
  files[2].writeUInt16LE(62, 18);
  writeFileSync(helper, files[2]);
  assert.match(stage().stderr, /differs from the build record/);
  assert.match(stage({}, stageJson(phase1Build(files))).stderr, /executable for linux-arm64/);
  unlinkSync(helper);
  symlinkSync(join(dir, 'canaveral'), helper);
  assert.notEqual(stage().status, 0);
  assert.equal(lab.calls().filter(c => c === 'shell').length, before);
});

// The Linux job uses the GNU tools in the guest. Adapt the differing BSD
// command options on macOS, keeping the real byte streams and digests.
function linuxStageTools(lab) {
  lab.executable('uname', '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo aarch64 ;; esac\n');
  if (process.platform !== 'darwin') return;
  lab.executable('sha256sum', '#!/bin/sh\nexec shasum -a 256 "$@"\n');
  lab.executable('stat', '#!/bin/bash\ncase "$2" in %s) statfmt=%z ;; %a) statfmt=%Lp ;; esac\nexec /usr/bin/stat -f "$statfmt" "${!#}"\n');
  lab.executable('dd', `#!/bin/bash
for arg do
  case $arg in count=*) exec /bin/dd bs=1 count="\${arg#count=}" 2>/dev/null ;; esac
done
exit 2
`);
  lab.executable('mv', '#!/bin/bash\n[[ $1 == -nT && $2 == -- ]] || exit 2\n[[ -e $4 || -L $4 ]] || exec /bin/mv "$3" "$4"\n');
  lab.executable('timeout', '#!/bin/sh\nshift 3\nexec "$@"\n');
}

function stageScripts() {
  return [
    '#!/bin/sh\ncase "$1" in --version) echo canaverald 0.10.0 ;; --state-format-version) echo schema=3 raft=2 snapshot=S1 ;; --openapi) echo api ;; *) exit 2 ;; esac\n',
    '#!/bin/sh\necho canaveral 0.10.0\n',
    '#!/bin/sh\nexit 2\n',
    '#!/bin/sh\ntest "$1" = --list && echo "real_qemu_kvm_boot: test"\n',
  ].map(text => Buffer.from(text));
}

// Model the privileged guest boundary. The receiver still verifies real staged files.
async function deployGuestModel() {
  const { readFileSync, writeFileSync, appendFileSync, existsSync } = await import('node:fs');
  const assert = (await import('node:assert/strict')).default;
  const [pin, guest, , operation, ...args] = process.argv.slice(2);
  const previousPin = args[0]?.startsWith('--from=') ? args.shift().slice(7) : undefined;
  const flags = [];
  while (args[0]?.startsWith('--')) flags.push(args.shift());
  const [arg] = args;
  const path = process.env.LAB_TEST_DEPLOY_MODEL + '.json';
  const model = JSON.parse(readFileSync(path));
  appendFileSync(path + '.ops', `${operation} ${guest}\n`);
  if (operation === 'vacant') {
    assert.ok(!model.guests.includes(guest));
    return console.log(JSON.stringify({ vacant: !(model.heldSpares ?? []).includes(guest) }));
  }
  // Node IDs and addresses follow the slot, not its place in a topology.
  const slotOf = name => ['c1', 'c2', 'c3', 'c4', 'h1', 'h2'].indexOf(name.slice('cvl-lab-'.length));
  assert.ok(model.guests.includes(guest) || (operation === 'inspect' && model.spares?.includes(guest)));
  const index = slotOf(guest);
  const isControl = guest.startsWith('cvl-lab-c');
  const id = i => `10000000-0000-0000-0000-00000000000${i + 1}`;
  const node = model.nodes[id(index)];
  const seed = id(0);
  const position = { term: 1, index: model.index, leader: seed };
  const input = () => JSON.parse(readFileSync(0));
  const changeKinds = { AddLearner: 'add_learner', UpdateEndpoints: 'update_endpoints', Transition: 'transition_voters' };
  const peers = model.guests.map(slotOf).map(i => ({
    nodeId: id(i), overlayAddress: `fd00::${i + 1}`, directPathVerified: true,
  })).filter(peer => peer.nodeId !== id(index));
  const report = value => console.log(JSON.stringify(value));
  const save = () => writeFileSync(path, JSON.stringify(model));
  const firstReads = (key, count) => {
    const file = `${path}.reads-${key}`;
    const seen = existsSync(file) ? Number(readFileSync(file, 'utf8')) : 0;
    writeFileSync(file, String(seen + 1));
    return seen < count;
  };
  // A daemon pins the roster at startup only as a voter of a settled roster.
  // The pin is durable: a later start keeps it whatever the roster is.
  const settledVoter = nodeId => model.voterSets.length === 1 && model.voterSets[0].includes(nodeId) && !model.pending;
  // Lab control settings go only to the seed and the control joins.
  assert.ok(isControl || (!flags.includes('--lab-raft-cuts') && !flags.includes('--lab-loss-profile')));

  switch (operation) {
    case 'inspect':
      assert.ok(!node?.previousPin || node.previousPin === previousPin);
      return report({
        build_sha256: pin, address: '192.168.104.' + (index + 11), boot_id: id(index),
        identity: node && { node_id: node.id, installation_id: node.foreign ? id(8) : id(7) },
        active: node?.active ?? false, replicated: isControl && !!node?.replicated,
        pending: node?.pending ?? false,
        replacing_build: !!node?.previousPin, mesh_endpoints: model.mesh?.[guest] ?? null,
        lab_settings: node?.lab ?? null, lab_guest: !(model.unmarked ?? []).includes(guest),
      });
    case 'stage':
      if (!isControl) assert.deepEqual(flags, []);
      break;
    case 'install':
      if (!isControl) assert.deepEqual(flags, []);
      if (index !== 0) assert.ok(!flags.includes('--protected-host-failover') && !flags.includes('--lab-loss-timing'));
      if (index === 0 && !node) {
        model.protectedHostFailover = flags.includes('--protected-host-failover');
        model.labLossTiming = flags.includes('--lab-loss-timing');
      }
      assert.ok(index === 0 || node);
      assert.ok(index === 0 || !isControl || model.learners.includes(id(index)) ||
        model.voterSets.some(set => set.includes(id(index))));
      model.nodes[id(index)] = {
        ...node, ordinaryRenewal: flags.includes('--ordinary-renewal'), id: id(index), active: !model.inactiveSeed || index !== 0, control: isControl, replicated: isControl,
        pin: node?.pin ?? (isControl && flags.includes('--ordinary-renewal') && settledVoter(id(index)) ? 'applied' : null),
      };
      delete model.nodes[id(index)].previousPin;
      // The installer fixes the lab settings of its first install.
      model.nodes[id(index)].lab = node?.lab ?? {
        lab_raft_cuts: flags.includes('--lab-raft-cuts'),
        lab_loss_timing_profile: flags.includes('--lab-loss-profile'),
      };
      save();
      break;
    case 'lab-controls':
      assert.deepEqual(args, []);
      return report(model.labReadBack?.[guest] ??
        node.lab ?? { lab_raft_cuts: false, lab_loss_timing_profile: false });
    case 'operator': {
      assert.ok(node.active);
      const { publicKey, ...rest } = input();
      assert.deepEqual(rest, {});
      assert.match(publicKey, /^[A-Za-z0-9_-]{43}$/);
      // The installation registers the first key it is given.
      model.recoveryPublicKey ??= publicKey;
      save();
      const { createHash } = await import('node:crypto');
      const raw = Buffer.from(model.recoveryPublicKey, 'base64url');
      return report({ fingerprint: 'sha256:' + createHash('sha256').update(raw).digest('hex') });
    }
    case 'offer': return report({ joinString: 'cnv1.test-fixture' });
    case 'join':
      assert.deepEqual(input(), { joinString: 'cnv1.test-fixture' });
      model.nodes[id(index)] = { id: id(index), active: false, control: false };
      save();
      break;
    case 'grant-control':
      model.nodes[arg].control = true;
      save();
      break;
    case 'request-control':
      assert.ok(node.control);
      return report({ AddLearner: { peer: { identity: { node_id: node.id } } } });
    case 'endpoints':
      assert.ok(node.active);
      return report({ UpdateEndpoints: { identity: { node_id: node.id } } });
    case 'roster':
      return report({ controlSet: {
        current: { ...position, epoch: 1, voterSets: model.voterSets },
        pending: model.pending,
        progress: model.learners.map(nodeId => ({ nodeId, promotionBlocker: model.nodes[nodeId].active ? null : 'behind_leader' })),
      }, nodes: Object.values(model.nodes).map(({ id: nodeId, control }) => ({
        id: nodeId, state: 'active', roles: { control, host: control ? [] : ['vm'] },
      })) });
    case 'membership-receipt':
      assert.equal(input().action, 'apply');
      return report(model.receipts[arg] ? { position: model.receipts[arg] } : { missing: true });
    case 'membership': {
      const request = input();
      appendFileSync(path + '.ops', `${request.action}\n`);
      if (request.action === 'prepare') {
        assert.deepEqual(request.expectedRevision, position);
        const [kind, change] = Object.entries(request.change)[0];
        const nodes = change.voters ?? [change.peer?.identity.node_id ?? change.identity?.node_id];
        if (kind === 'Transition') assert.deepEqual(model.endpoints, nodes.slice(1));
        model.pending = { kind: changeKinds[kind], nodes, operationId: arg, expectedRevision: position };
        if (model.pending.kind === model.interrupt && nodes[0] === id(2)) {
          delete model.interrupt;
          save();
          process.exitCode = 1;
          return;
        }
      } else {
        const pending = model.pending;
        assert.equal(arg, pending.operationId);
        if (request.action === 'archive') {
          assert.deepEqual(request.position, pending.checkpointRequired);
          delete pending.checkpointRequired;
        } else if (pending.kind === 'transition_voters' && !pending.jointRevision) {
          model.voterSets.push(pending.nodes);
          pending.jointRevision = { ...position, index: ++model.index };
          pending.checkpointRequired = pending.jointRevision;
          save();
          return report({ retry: true });
        } else {
          assert.deepEqual(request.expectedRevision, pending.jointRevision ?? pending.expectedRevision);
          assert.ok(!pending.checkpointRequired);
          if (pending.kind === 'add_learner') model.learners.push(...pending.nodes);
          if (pending.kind === 'update_endpoints') model.endpoints.push(...pending.nodes);
          if (pending.kind === 'transition_voters') model.voterSets = [pending.nodes];
          model.index++;
          model.receipts[arg] = position;
          model.pending = null;
        }
      }
      save();
      return report({ position });
    }
    case 'mesh': {
      const { peers: meshPeers } = input();
      assert.equal(meshPeers.length, model.guests.length - 1);
      model.mesh = { ...model.mesh, [guest]: meshPeers.map(peer => peer.split('=')[0]).sort() };
      save();
      break;
    }
    case 'vm-placement': {
      assert.ok(!isControl);
      const { createHash } = await import('node:crypto');
      const media = input();
      for (const name of ['kernel', 'initrd']) {
        assert.equal(createHash('sha256').update(Buffer.from(media[name], 'base64')).digest('hex'),
          media[name + '_sha256']);
      }
      return report({ host: { nodeId: node.id }, image_pins: 1, roster_loaded: true });
    }
    case 'renewal-restart': {
      assert.ok(isControl && flags.includes('--ordinary-renewal'));
      assert.deepEqual(args, []);
      if (node.pin) return report({ restarted: false });
      assert.notEqual(model.leader, node.id);
      node.pin = settledVoter(node.id) ? 'applied' : null;
      if (model.restartChangesMembership) model.index++;
      save();
      writeFileSync(`${path}.warmup-${index}`, String(model.restartWarmup ?? 0));
      return report({ restarted: true });
    }
    case 'ping':
      assert.deepEqual(input(), peers.map(peer => peer.overlayAddress));
      return report({ reachable: peers.map(peer => peer.overlayAddress) });
    case 'reset':
      if (model.failReset) process.exit(1);
      return report({ installer_purged: true, removed: ['/opt/canaveral-lab-managed'] });
    case 'status': {
      const optionsSeen = path + '.options-seen-' + index;
      const hideOptions = node.control && process.env.LAB_TEST_DEPLOY_TRANSIENT_OPTIONS && !existsSync(optionsSeen);
      if (hideOptions) writeFileSync(optionsSeen, '');
      const stalled = process.env.LAB_TEST_DEPLOY_STALLED === guest;
      if (stalled) peers[0].directPathVerified = false;
      // A restarted service needs a moment before it is active again.
      const warmup = `${path}.warmup-${index}`;
      const left = existsSync(warmup) ? Number(readFileSync(warmup, 'utf8')) : 0;
      if (left > 0) {
        writeFileSync(warmup, String(left - 1));
        return report({ service_state: 'activating' });
      }
      // Right after a restart a voter can still report the previous term.
      const lagging = model.lagTerm && firstReads(`term-${index}`, model.lagTerm.reads);
      const stale = model.stalePinReads?.[guest] && firstReads(`pin-${index}`, model.stalePinReads[guest]);
      const applied = { term: 1, index: model.index - (stale ? 1 : 0), leader: seed };
      return report({
        service_state: 'active', daemonRunning: true, boot_id: id(index), storePresent: node.control,
        raftRunning: node.control, memberRunning: !node.control,
        raftLeader: process.env.LAB_TEST_DEPLOY_NO_QUORUM ? { status: 'unknown' } :
          lagging ? { status: 'known', nodeId: model.lagTerm.leader, term: model.lagTerm.term } :
            { status: 'known', nodeId: model.leader, term: model.term },
        renewalRosterPin: !node.control || !node.pin ? null :
          node.pin === 'applied' ? { revision: applied, membershipChanged: false } : node.pin,
        bootstrapOptions: node.control && !hideOptions ? {
          ordinaryRenewal: node.ordinaryRenewal ?? false,
          protectedHostFailover: model.protectedHostFailover ?? false,
          labLossTiming: model.labLossTiming ?? false,
        } : undefined,
        mesh: { gate: stalled ? 'cnv_session_fixture-private' : 'open', peers },
      });
    }
    default: throw new Error(`Unexpected deployment operation ${operation}`);
  }
  report({});
}

// Builds c1..cN and both hosts, plus any spare control slots in `spares`.
function deployFixture(t, supervised = false, { voters = 4, spares = [] } = {}) {
  const lab = fixture(t);
  linuxStageTools(lab);
  mkdirSync(lab.path('_config'), { mode: 0o700 });
  copyFileSync(pinnedNetworks, lab.path('_config', 'networks.yaml'));
  chmodSync(lab.path('_config', 'networks.yaml'), 0o600);
  writeFileSync(lab.path('.canaveral-lab-home'), 'phase1\n', { mode: 0o600 });
  chmodSync(lab.path('.canaveral-lab-home'), 0o600);
  const guests = [...Array.from({ length: voters }, (_, i) => `c${i + 1}`), 'h1', 'h2']
    .map(slot => 'cvl-lab-' + slot);
  const names = supervised ? supervisedNames : stageNames;
  const files = names.map(phase1Elf);
  const manifest = stageJson(phase1Build(files));
  const pin = stageHash(manifest);
  const path = join(lab.root, 'phase1.json');
  writeFileSync(path, manifest);
  for (const guest of [...guests, ...spares]) {
    const control = guest.startsWith('cvl-lab-c');
    const dir = lab.instance(guest, 'owned', { profile: 'phase1' });
    const owner = join(dir, '.canaveral-lab-owner');
    writeFileSync(owner, read(owner) + `role ${control ? 'control' : 'host'}\n`);
    chmodSync(owner, 0o600);
    writeFileSync(join(dir, '.test-shape'), JSON.stringify({
      cpus: control ? 1 : 2, memory: (control ? 2 : 4) * GiB, disk: 16 * GiB, nested: true,
    }));
    const runtime = join(dir, 'runtimes', pin);
    mkdirSync(runtime, { recursive: true, mode: 0o700 });
    writeFileSync(join(runtime, 'phase1.json'), manifest);
    files.forEach((bytes, i) => writeFileSync(join(runtime, names[i]), bytes, { mode: 0o700 }));
  }
  const args = ['deploy', pin, path, ...(voters === 4 ? [] : [`--voters=${voters}`])];
  const mock = join(lab.root, 'deploy.mjs');
  const model = {
    guests, spares, nodes: {}, learners: [], endpoints: [], index: 1, term: 1, leader: '10000000-0000-0000-0000-000000000001',
    pending: null, receipts: {}, voterSets: [['10000000-0000-0000-0000-000000000001']],
  };
  writeFileSync(mock, `await (${deployGuestModel})();\n`);
  const save = value => writeFileSync(mock + '.json', JSON.stringify(value));
  save(model);
  lab.executable('sudo', '#!/bin/sh\nshift 7\nexec node "$LAB_TEST_DEPLOY_MODEL" "$@"\n');
  const env = { ...phase1Env, LAB_TEST_INSTANCE_STATUS: 'Running', LAB_TEST_DEPLOY_MODEL: mock };
  return { lab, args, env, guests, pin, model, save, mock };
}

test('phase1 proof 4 requires a late refusal and an on-time physical stop', async () => {
  const { assessProof4 } = await import('./proof4.mjs');
  const row = { workloadId: 'vm', executionId: 'run', sender: { nodeId: 'host' },
    hostBootId: 'host-boot', received: { boot_id: 'old-boot', boot_ns: '100' },
    stage: 'renewal', outcome: 'granted', grantDeadlineHostBootNs: '300' };
  const refused = { ...row, received: { boot_id: 'old-boot', boot_ns: '250' },
    outcome: 'refused', cause: 'Unavailable' };
  const sample = {
    oldBoot: 'old-boot', hostBoot: 'host-boot', hostId: 'host', workload: 'vm',
    execution: 'run', election: { latest_ns: '240' }, raftCut: '150',
    receipts: [row, refused],
    supervisor: [{ boot: 'host-boot', deadline_ns: '300' }, { boot: 'host-boot', stopped_ns: '299' }],
    oldClock: { map: (_boot, ns) => ({ earliest_ns: ns }) },
  };
  assert.equal(assessProof4(sample).stopped_host_boot_ns, '299');
  for (const received of [undefined, { boot_id: 'old-boot', boot_ns: 'invalid' }]) {
    assert.throws(() => assessProof4({ ...sample, receipts: [row, refused, { ...row, received }] }),
      /invalid receive timestamp/);
  }
  assert.throws(() => assessProof4({ ...sample, election: { latest_ns: '250' } }), /strictly after/);
  assert.throws(() => assessProof4({ ...sample, receipts: [row, refused,
    { ...refused, outcome: 'granted' }] }), /definite refusal/);
  assert.throws(() => assessProof4({ ...sample, supervisor: [sample.supervisor[0],
    { boot: 'host-boot', stopped_ns: '301' }] }), /expired/);
  assert.throws(() => assessProof4({ ...sample, supervisor: [sample.supervisor[0],
    { boot: 'other-boot', stopped_ns: '299' }] }), /last applied/);
});

test('phase1 proof 4 wrapper validates the host and dispatches the deployment receipt', t => {
  const { lab, env } = deployFixture(t);
  const receipt = lab.path('proof-receipt.json');
  writeFileSync(receipt, '{}');
  const workload = '10000000-0000-0000-0000-000000000001';
  const args = ['proof4', 'cvl-lab-h1', receipt, workload, lab.path('evidence')];
  assert.match(lab.run(['proof4', 'cvl-lab-c1', ...args.slice(2)], env).stderr,
    /proof4 requires HOST/);
  assert.match(lab.run(args, env).stderr, /Expected a six-guest deployment receipt/);
});

test('phase1 drain move wrapper checks the source, media, VM and profile before dispatch', t => {
  const { lab, env } = deployFixture(t);
  const receipt = lab.path('drain-receipt.json');
  const media = lab.path('media.json');
  const output = lab.path('drain-evidence');
  const vm = '10000000-0000-0000-0000-000000000001';
  writeFileSync(receipt, '{}');
  writeFileSync(media, '{}');
  const args = ['drain-move', 'cvl-lab-h1', receipt, media, vm, output];
  const before = lab.calls().length;
  for (const [index, bad] of [[1, 'cvl-lab-c1'], [2, output], [3, output], [4, '0'.repeat(36)], [5, '-o']]) {
    const result = lab.run(args.with(index, bad), env);
    assert.equal(result.status, 2);
    assert.match(result.stderr, /drain-move requires HOST/);
  }
  assert.equal(lab.run([...args, 'extra'], env).status, 2);
  assert.match(lab.run(args, { ...env, CANAVERAL_LAB_PROFILE: 'default' }).stderr, /requires the phase1 profile/);
  assert.equal(lab.calls().length, before);
  const result = lab.run(args, env);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /Expected a six-guest deployment receipt/);
  assert.ok(lab.calls().slice(before).every(call => !call.includes('shell')));
  assert.ok(!existsSync(output));
});

test('phase1 apply-timing checks inputs and locks the exact managed voter topology', t => {
  const { lab, env } = deployFixture(t, true, { voters: 3 });
  const receipt = lab.path('deployment.json');
  const profile = lab.path('timing profile.json');
  const measurement = lab.path('host timing.json');
  const args = ['apply-timing', receipt, profile, '12', measurement];
  const spare = ['apply-timing', '--spare=cvl-lab-c4', ...args.slice(1)];
  for (const file of [receipt, profile, measurement]) writeFileSync(file, '{}');
  for (const invalid of [spare.with(1, '--spare=cvl-lab-c2'), spare.with(0, 'apply-pair-timing'), [...args, spare[1]],
    [spare[0], spare[1], ...spare.slice(1)]]) {
    const refused = lab.run(invalid, env);
    assert.equal(refused.status, 2);
    assert.match(refused.stderr.split('\n')[0], /--spare/);
  }
  const calls = lab.calls().length;
  for (const invalid of [args.slice(0, -1), [...args, lab.path('missing')], args.with(1, lab.path('absent')),
    ...['', '00', '0', '-1', '1.2', '1e9', '1234567890123456'].map(version => args.with(3, version))]) {
    const result = lab.run(invalid, env);
    assert.equal(result.status, 2, invalid.join(' '));
    assert.match(result.stderr, /apply-timing requires/);
  }
  assert.match(lab.run(args, { ...env, CANAVERAL_LAB_PROFILE: 'default' }).stderr, /requires the phase1 profile/);
  assert.equal(lab.calls().length, calls);
  const lock = lab.path('.canaveral-lab-lock');
  mkdirSync(lock);
  assert.match(lab.run(args, env).stderr, /another lab lifecycle command is active/);
  rmSync(lock, { recursive: true });
  writeFileSync(receipt, '{"voters":2}');
  assert.match(lab.run(args, env).stderr, /three or four voters/);
  writeFileSync(receipt, '{"voters":4}');
  assert.match(lab.run(args, env).stderr, /cvl-lab-c4/);
  assert.match(lab.run(spare, env).stderr, /spare requires three voters/);
  writeFileSync(receipt, '{"voters":3}');
  // c4 is checked only in the opt-in path and is not added to the receipt.
  assert.match(lab.run(spare, env).stderr, /not owned.*cvl-lab-c4|cvl-lab-c4.*not owned/);
  assert.ok(!existsSync(lock));
  const result = lab.run(args, env);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /lab apply-timing: Expected a managed phase1 deployment receipt/);
  assert.equal(JSON.parse(result.stdout).changed, false);
  assert.ok(!existsSync(lock));
  unlinkSync(lab.path('cvl-lab-h2', '.canaveral-lab-owner'));
  assert.match(lab.run(args, env).stderr, /not owned.*h2/);
  assert.ok(lab.calls().slice(calls).every(call => !call.includes('shell')));

  // Even an owned spare must not be inspected with a partial receipt.
  const all = deployFixture(t, true, { voters: 4 });
  const held = all.lab.path('three.json');
  writeFileSync(held, JSON.stringify({ voters: 3, build_sha256: all.pin }));
  const partial = all.lab.run(spare.with(2, held), all.env);
  assert.equal(partial.status, 1);
  assert.match(partial.stderr, /Expected a managed phase1 deployment receipt/);
  assert.equal(existsSync(all.mock + '.json.ops'), false);
  assert.ok(!existsSync(all.lab.path('.canaveral-lab-lock')));
});

test('phase1 apply-pair-timing checks inputs and locks exactly the two-voter pair', t => {
  const { lab, env } = deployFixture(t, true, { voters: 2 });
  const receipt = lab.path('deployment.json');
  const profile = lab.path('timing profile.json');
  const measurement = lab.path('host timing.json');
  const args = ['apply-pair-timing', receipt, profile, '12', measurement];
  for (const file of [receipt, profile, measurement]) writeFileSync(file, '{}');
  const calls = lab.calls().length;
  for (const invalid of [args.slice(0, -1), [...args, lab.path('missing')], args.with(1, lab.path('absent')),
    ...['', '00', '0', '-1', '1.2', '1e9', '1234567890123456'].map(version => args.with(3, version))]) {
    const result = lab.run(invalid, env);
    assert.equal(result.status, 2, invalid.join(' '));
    assert.match(result.stderr, /apply-pair-timing requires/);
  }
  assert.match(lab.run(args, { ...env, CANAVERAL_LAB_PROFILE: 'default' }).stderr, /requires the phase1 profile/);
  assert.equal(lab.calls().length, calls);
  const lock = lab.path('.canaveral-lab-lock');
  mkdirSync(lock);
  assert.match(lab.run(args, env).stderr, /another lab lifecycle command is active/);
  rmSync(lock, { recursive: true });
  // The pair verb takes only two voters, and apply-timing still refuses them.
  for (const voters of [1, 3, 4]) {
    writeFileSync(receipt, JSON.stringify({ voters }));
    assert.match(lab.run(args, env).stderr, /only to the disposable two-voter pair/, String(voters));
  }
  writeFileSync(receipt, '{"voters":2}');
  assert.match(lab.run(args.with(0, 'apply-timing'), env).stderr, /three or four voters/);
  const result = lab.run(args, env);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /lab apply-pair-timing: Expected a managed phase1 deployment receipt/);
  assert.equal(JSON.parse(result.stdout).changed, false);
  assert.ok(!existsSync(lock));
  unlinkSync(lab.path('cvl-lab-c2', '.canaveral-lab-owner'));
  assert.match(lab.run(args, env).stderr, /not owned.*c2/);
  assert.ok(lab.calls().slice(calls).every(call => !call.includes('shell')));
});

test('phase1 soak wrapper validates the host, duration and profile before dispatch', t => {
  const { lab, env } = deployFixture(t);
  const receipt = lab.path('soak-receipt.json');
  writeFileSync(receipt, '{}');
  const workload = '10000000-0000-0000-0000-000000000001';
  const args = ['soak', 'cvl-lab-h1', receipt, workload, lab.path('evidence')];
  for (const invalid of [['soak', 'cvl-lab-c1', ...args.slice(2)], [...args, '299'], [...args, '3601'],
    [...args, '600s'], [...args, '300', lab.path('absent')], [...args, '300', receipt, 'extra'],
    ['soak', 'cvl-lab-h1', receipt, 'vm', lab.path('evidence')]]) {
    const result = lab.run(invalid, env);
    assert.equal(result.status, 2, invalid.join(' '));
    assert.match(result.stderr, /soak requires HOST DEPLOY_RECEIPT/);
  }
  assert.match(lab.run(args, { ...env, CANAVERAL_LAB_PROFILE: 'default' }).stderr, /soak requires the phase1 profile/);
  const calls = lab.calls().length;
  for (const extra of [[], ['600'], ['300', receipt]]) {
    const result = lab.run([...args, ...extra], env);
    assert.equal(result.status, 1);
    assert.match(result.stderr, /lab soak: Expected a six-guest deployment receipt/);
  }
  assert.ok(lab.calls().slice(calls).every(call => !call.includes('shell')), 'no guest command before the receipt passes');
  assert.ok(!existsSync(lab.path('evidence')));
});

test('phase1 deploy provisions verified placement media on both VM hosts', t => {
  const { lab, args, env, mock } = deployFixture(t, true);
  const { kernel, busybox } = probeInputs();
  const kernelPath = lab.path('Image');
  const busyboxPath = lab.path('busybox');
  const descriptor = lab.path('vm-media.json');
  const id = '10000000-0000-0000-0000-000000000001';
  writeFileSync(kernelPath, kernel);
  writeFileSync(busyboxPath, busybox);
  writeFileSync(descriptor, JSON.stringify({
    project: { organisationId: id, projectId: id }, image: id,
    kernel: kernelPath, kernel_sha256: stageHash(kernel),
    busybox: busyboxPath, busybox_sha256: stageHash(busybox),
  }));
  const result = lab.run([...args, `--vm-media=${descriptor}`], env);
  assert.equal(result.status, 0, result.stderr);
  const guests = JSON.parse(result.stdout).guests;
  assert.deepEqual(guests.filter(guest => guest.placement).map(guest => guest.guest),
    ['cvl-lab-h1', 'cvl-lab-h2']);
  assert.deepEqual(read(mock + '.json.ops').split('\n').filter(line => line.startsWith('vm-placement ')),
    ['vm-placement cvl-lab-h1', 'vm-placement cvl-lab-h2']);
});

function privilegedDeployFixture(t, slot = 'c1') {
  const lab = fixture(t);
  const guest = join(lab.root, 'guest');
  const pin = 'a'.repeat(64);
  const path = (...parts) => join(guest, ...parts);
  const base = path('opt/canaveral-lab-managed');
  const state = path('var/lib/canaveral-core');
  const runtime = path('runtimes', pin);
  const operator = join(state, 'lab-operator');
  const accountId = 'f904b397-9ac1-86e0-87d1-2f71482b8c6f';
  // The lab's public recovery key. The mock CLI's fingerprint is the hash of
  // the registered key's text.
  const labPublic = '-' + 'p'.repeat(41) + 'A';
  const labKey = 'sha256:' + stageHash(labPublic);
  const daemon = '#!/bin/sh\ncase "$*" in *join*) echo \'{"installationId":"installation","nodeId":"node"}\' ;; *) exit 2 ;; esac\n';
  const cli = `#!/bin/bash
shift 6
if [[ $1 == --operation-id ]]; then shift 2; fi
case "$1 $2" in
  'setup --credential-file')
    [[ -s $3 && -s $5 && $8 == "--recovery-public-key=$LAB_PUBLIC" && $# == 8 ]] || exit 2
    test "$(cat "$3")" = cnv_setup_fixture || exit 2
    rm "$3"
    touch "$LAB_GUEST/redeemed"
    if [[ \${LAB_FAIL_RECOVERY_KEY:-} == 1 ]]; then
      echo 'Setup succeeded, but the installation recovery key was not registered.' >&2
    else
      printf %s "\${8#*=}" > "$LAB_GUEST/registered"
    fi
    echo 'Setup status is uncertain.' >&2
    exit 1
    ;;
  'recovery-key show')
    [[ -f $LAB_GUEST/registered ]] || { echo '{"apiCode":"not_found"}' >&2; exit 1; }
    printf '{"fingerprint":"sha256:%s"}\\n' "$(sha256sum < "$LAB_GUEST/registered" | cut -c1-64)"
    ;;
  'recovery-key create')
    [[ $3 == "--public-key=$LAB_PUBLIC" && $# == 3 && ! -f $LAB_GUEST/registered &&
      \${LAB_FAIL_CREATE:-} != 1 ]] || exit 2
    printf %s "\${3#*=}" > "$LAB_GUEST/registered"
    ;;
  'login ${accountId}')
    [[ -f $LAB_GUEST/redeemed && -s $4 && \${LAB_FAIL_LOGIN:-} != 1 ]] || exit 2
    printf 'cnv_session_fixture\\n' > "$LAB_GUEST/var/lib/canaveral-core/lab-operator/session.json"
    ;;
  'node control-set')
    echo cnv_session_fixture-warning >&2
    [[ \${LAB_EXPIRED_SESSION:-} != 1 ]] || { echo '{"code":"unauthenticated"}' >&2; exit 1; }
    echo '{"current":{"term":1}}'
    ;;
  'node list') echo '{"items":[]}' ;;
  'node membership')
    echo cnv_session_fixture-warning >&2
    case "$(jq -r .action "$3")" in
      apply) echo '{"position":{"term":1,"index":4},"withdrawn":false}' ;;
      *) echo '{"code":"operation_conflict"}' >&2; exit 1 ;;
    esac
    ;;
  'join-token create')
    echo cnv_session_fixture-warning >&2
    echo '{"joinString":"cnv1.test-fixture"}'
    ;;
  *) exit 2 ;;
esac
`;
  for (const dir of [runtime, path('run/canaveral-core'), path('proc/sys/kernel/random'),
    path('etc/systemd/system'), path('usr/lib/canaveral-core')]) mkdirSync(dir, { recursive: true });
  writeFileSync(path('proc/sys/kernel/random/boot_id'), '10000000-0000-0000-0000-000000000001\n');
  writeFileSync(join(runtime, 'phase1.json'), JSON.stringify({
    binaries: [{ name: 'canaverald', sha256: stageHash(daemon) }],
  }));
  writeFileSync(join(runtime, 'canaveral'), cli, { mode: 0o700 });
  linuxStageTools(lab);
  lab.executable('runuser', '#!/bin/sh\nshift 3\nexec "$@"\n');
  lab.executable('id', '#!/bin/sh\nif [ "$*" = "-g canaveral-core" ]; then echo 1001; else exec /usr/bin/id "$@"; fi\n');
  lab.executable('chown', '#!/bin/sh\n[ "$1" = canaveral-core:1001 ]\n');
  lab.executable('install', '#!/bin/sh\n' +
    'if [ "$4" = -o ]; then [ "$7" = 1001 ] || exit 2; exec /usr/bin/install "$1" "$2" "$3" "$8"; fi\n' +
    'exec /usr/bin/install "$@"\n');
  lab.executable('stat', '#!/bin/bash\ncase $2 in\n' +
    '%u:%a) case "$4" in *.build.Foreign1) echo 1001:700;; *.build.????????) echo 0:700;; *) echo 0:755;; esac;;\n' +
    '%U:%a) echo canaveral-supervisor:700;;\n' +
    '%s) [[ $# == 4 ]] && shift; size=$(wc -c < "$3"); printf "%d\n" "$size";;\n*) exit 2;; esac\n');
  lab.executable('mv', '#!/bin/sh\n[ "$1" = -T ] && shift\nexec /bin/mv "$@"\n');
  lab.executable('ip', '#!/bin/sh\necho \'[{"addr_info":[{"local":"192.168.104.11"}]}]\'\n');
  lab.executable('systemctl', '#!/bin/sh\n[ "$*" = "show -p ActiveState --value canaveral-core.service" ] && echo inactive\n');
  // networkd has loaded no drop-in unless a test says otherwise.
  lab.executable('networkctl', '#!/bin/sh\n[ "$1" = status ]\n');

  // Run the real privileged branch with guest paths confined to the fixture.
  const script = read(fileURLToPath(new URL('./phase1-deploy-guest.sh', import.meta.url)))
    .replaceAll('$EUID == 0', '1 == 1')
    .replaceAll(/\/(?:opt|var|run|usr|etc|proc|sys)\//g, match => '$LAB_GUEST' + match);
  const slotEndpoint = '198.18.124.' + ({ h1: 5, h2: 6 }[slot] ?? slot.slice(1));
  const run = (operation, args = [], input, env = {}, build = pin, endpoint = slotEndpoint) => spawnSync('/bin/bash', [
    '-c', script, 'phase1-deploy-guest', '--privileged', build, 'cvl-lab-' + slot,
    endpoint, operation, ...args,
  ], {
    cwd: guest, input, encoding: 'utf8',
    env: { ...process.env, PATH: join(lab.root, 'bin') + ':' + process.env.PATH, LAB_GUEST: guest,
      LAB_PUBLIC: labPublic, ...env },
  });
  const worker = () => spawnSync('/bin/bash', ['-c', script, 'phase1-deploy-guest', 'mesh-worker'], {
    cwd: guest, encoding: 'utf8',
    env: { ...process.env, PATH: join(lab.root, 'bin') + ':' + process.env.PATH, LAB_GUEST: guest },
  });
  const claim = (build = pin) => {
    mkdirSync(base, { recursive: true, mode: 0o755 });
    writeFileSync(join(base, 'owner'), JSON.stringify({ build_sha256: build, guest: 'cvl-lab-' + slot, address: '192.168.104.11' }));
  };
  return { lab, run, worker, claim, state, operator, path, daemon, labKey, labPublic };
}

test('phase1 guest script refuses unmanaged state and an existing owner with a different build pin', t => {
  const { run, claim, state, path, daemon } = privilegedDeployFixture(t);
  mkdirSync(state, { recursive: true });
  assert.match(run('inspect').stderr, /unmanaged installation/);
  claim();
  writeFileSync(path('usr/lib/canaveral-core/canaverald'), daemon, { mode: 0o755 });
  writeFileSync(join(state, 'identity.json'), '{"installationId":"installation","nodeId":"node","epoch":1,"replicated":true}');
  const result = run('inspect');
  assert.equal(result.status, 0, result.stderr);
  assert.equal(JSON.parse(result.stdout).replicated, true);
  assert.deepEqual(JSON.parse(result.stdout).identity, {
    installation_id: 'installation', node_id: 'node', epoch: 1, replicated: true,
  });
  assert.match(run('inspect', [], undefined, {}, 'b'.repeat(64)).stderr, /owner, address or build pin differs/);
});

test('phase1 guest replaces an explicitly pinned earlier runtime only after installation succeeds', t => {
  const { run, claim, state, path, daemon } = privilegedDeployFixture(t);
  const pin = 'a'.repeat(64);
  const candidate = '#!/bin/bash\n[[ ${LAB_FAIL_INSTALL:-0} == 0 ]] || exit 1\n[[ $1 == install ]] || exit 2\n' +
    'cp "$0" "$LAB_GUEST/usr/lib/canaveral-core/canaverald"\n';
  const record = binary => JSON.stringify({ binaries: [{ name: 'canaverald', sha256: stageHash(binary) }] });
  const previous = stageHash(record(daemon));
  const identity = '{"installationId":"installation","nodeId":"node","epoch":1,"replicated":true}';
  const owner = path('opt/canaveral-lab-managed/owner');
  const installed = path('usr/lib/canaveral-core/canaverald');
  mkdirSync(path('runtimes', previous), { recursive: true });
  writeFileSync(path('runtimes', previous, 'phase1.json'), record(daemon));
  writeFileSync(path('runtimes', pin, 'phase1.json'), record(candidate));
  writeFileSync(path('runtimes', pin, 'canaverald'), candidate, { mode: 0o700 });
  claim(previous);
  mkdirSync(state, { recursive: true });
  writeFileSync(join(state, 'identity.json'), identity);
  writeFileSync(installed, daemon, { mode: 0o755 });

  const from = [`--from=${previous}`];
  assert.equal(JSON.parse(run('inspect', from).stdout).replacing_build, true);
  assert.match(run('inspect', ['--from=' + 'b'.repeat(64)]).stderr, /owner, address or build pin differs/);
  assert.notEqual(run('install', from, undefined, { LAB_FAIL_INSTALL: '1' }).status, 0);
  assert.equal(JSON.parse(read(owner)).build_sha256, previous);

  const upgraded = run('install', from);
  assert.equal(upgraded.status, 0, upgraded.stderr);
  assert.equal(read(installed), candidate);
  assert.equal(JSON.parse(read(owner)).build_sha256, pin);
  assert.equal(read(join(state, 'identity.json')), identity);
  assert.equal(JSON.parse(run('inspect').stdout).replacing_build, false);
});

test('phase1 c1 swaps only a pinned CLI and reset recovers an interrupted swap', t => {
  const { lab, run, claim, path } = privilegedDeployFixture(t);
  const base = path('opt/canaveral-lab-managed');
  const owner = join(base, 'owner');
  const cli = join(base, 'canaveral');
  const stage = version => {
    const daemon = '#!/bin/sh\n# ' + version + '\ncase "$1" in\n' +
      'install) cp "$0" "$LAB_GUEST/usr/lib/canaveral-core/canaverald" ;;\n' +
      'uninstall) /bin/rm -f "$LAB_GUEST/usr/lib/canaveral-core/canaverald" ;;\n*) exit 2;; esac\n';
    const binary = 'CLI ' + version;
    const manifest = JSON.stringify({ binaries: [
      { name: 'canaverald', sha256: stageHash(daemon) },
      { name: 'canaveral', sha256: stageHash(binary) },
    ] });
    const pin = stageHash(manifest);
    const dir = path('runtimes', pin);
    mkdirSync(dir);
    writeFileSync(join(dir, 'phase1.json'), manifest);
    writeFileSync(join(dir, 'canaverald'), daemon, { mode: 0o700 });
    writeFileSync(join(dir, 'canaveral'), binary, { mode: 0o700 });
    return { pin, binary };
  };
  const previous = stage('previous');
  const next = stage('next');
  const install = env => run('install', ['--from=' + previous.pin], undefined, env, next.pin);
  const reset = () => run('reset', [], undefined, {}, '0'.repeat(64));
  const ownerPin = () => JSON.parse(read(owner)).build_sha256;
  const putCli = binary => writeFileSync(cli, binary, { mode: 0o755 });
  claim(previous.pin);
  putCli('unknown CLI');
  const refused = install();
  assert.equal(refused.status, 1, refused.stderr);
  assert.match(refused.stderr, /managed CLI digest differs/);
  assert.equal(ownerPin(), previous.pin);
  assert.equal(read(cli), 'unknown CLI');

  for (const binary of [previous.binary, next.binary]) {
    claim(previous.pin);
    putCli(binary);
    const swapped = install();
    assert.equal(swapped.status, 0, swapped.stderr);
    assert.equal(ownerPin(), next.pin);
    assert.equal(stageHash(read(cli)), stageHash(next.binary));
  }

  claim(previous.pin);
  putCli(previous.binary);
  lab.executable('rm', '#!/bin/bash\n/bin/rm "$@" || exit\n' +
    'if [[ $* == "-- $LAB_GUEST/opt/canaveral-lab-managed/canaveral" ]]; then kill -KILL "$PPID"; fi\n');
  const interrupted = install();
  assert.equal(interrupted.status, 137, interrupted.stderr);
  assert.ok(!existsSync(cli));
  assert.equal(ownerPin(), previous.pin, 'the owner must survive removal of the old CLI');
  const foreign = base + '.build.Foreign1';
  const similar = base + '.build.longer-than-eight';
  const link = base + '.build.Link0001';
  mkdirSync(foreign);
  mkdirSync(similar);
  symlinkSync(foreign, link);
  lab.executable('systemctl', '#!/bin/sh\n[ "$*" = daemon-reload ]\n');
  const purged = reset();
  assert.equal(purged.status, 0, purged.stderr);
  const scratch = JSON.parse(purged.stdout).removed.filter(file => file.startsWith(base + '.build.'));
  assert.equal(scratch.length, 1);
  assert.ok(!existsSync(scratch[0]) && !existsSync(base));
  assert.ok([foreign, similar, link].every(file => existsSync(file)));
});

test('phase1 guest assigns placement media to the supervisor primary group', t => {
  const { lab, run, claim, path } = privilegedDeployFixture(t, 'h1');
  claim();
  const directory = path('var/lib/canaveral-supervisor');
  mkdirSync(directory, { recursive: true, mode: 0o700 });
  writeFileSync(join(directory, 'placement-status.json'), '{"host":"h1","image_pins":[],"roster_loaded":true}');
  const daemon = path('usr/lib/canaveral-core/canaverald');
  const binary = '#!/bin/sh\n[ "$*" = "--output json vm-placement --system" ] || exit 2\nprintf "{}\\n"\n';
  writeFileSync(daemon, binary, { mode: 0o755 });
  writeFileSync(path('runtimes', 'a'.repeat(64), 'phase1.json'), JSON.stringify({
    binaries: [{ name: 'canaverald', sha256: stageHash(binary) }],
  }));
  mkdirSync(path('etc/canaveral-core'));
  writeFileSync(path('etc/canaveral-core/config.json'), '{"mesh_advertise":"198.18.124.5:51820"}');
  mkdirSync(path('proc/42'));
  symlinkSync(daemon, path('proc/42/exe'));
  lab.executable('systemctl', '#!/bin/sh\ncase "$*" in\n' +
    '"show -p ActiveState --value canaveral-core.service") echo active;;\n' +
    '"show -p FragmentPath --value canaveral-core.service") echo "$LAB_GUEST/etc/systemd/system/canaveral-core.service";;\n' +
    '"show -p MainPID --value canaveral-core.service") echo 42;;\n' +
    '"restart canaveral-supervisor.service"|"is-active --quiet canaveral-supervisor.service") exit 0;;\n' +
    '*) exit 2;; esac\n');
  lab.executable('id', '#!/bin/sh\n[ "$*" = "-g canaveral-supervisor" ] && echo 31415\n');
  lab.executable('chown', '#!/bin/sh\n[ "$1" != -R ] || shift\n' +
    '[ "$1" = canaveral-supervisor:31415 ] || exit 2\nprintf "%s\\n" "$1" >> "$LAB_GUEST/chown.log"\n');
  const result = run('vm-placement', [], JSON.stringify({
    kernel: Buffer.from('kernel').toString('base64'), kernel_sha256: stageHash('kernel'),
    initrd: Buffer.from('initrd').toString('base64'), initrd_sha256: stageHash('initrd'),
    project: 'project', image: 'image',
  }));
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(JSON.parse(result.stdout), { host: 'h1', image_pins: [], roster_loaded: true });
  assert.equal(read(path('chown.log')), 'canaveral-supervisor:31415\n'.repeat(2));
  assert.equal(JSON.parse(read(join(directory, 'placement.json'))).images[0].id, 'image');
});

test('phase1 guest status binds the deployed host boot and identity for expiry probes', t => {
  const { lab, run, claim, state, path } = privilegedDeployFixture(t, 'h1');
  claim();
  const daemon = path('usr/lib/canaveral-core/canaverald');
  const binary = '#!/bin/sh\n[ "$*" = "--output json status --local --system" ] || exit 2\necho \'{"memberRunning":true}\'\n';
  writeFileSync(daemon, binary, { mode: 0o755 });
  writeFileSync(path('runtimes', 'a'.repeat(64), 'phase1.json'), JSON.stringify({
    binaries: [{ name: 'canaverald', sha256: stageHash(binary) }],
  }));
  mkdirSync(path('etc/canaveral-core'));
  writeFileSync(path('etc/canaveral-core/config.json'), '{"mesh_advertise":"198.18.124.5:51820"}');
  mkdirSync(path('proc/42'));
  symlinkSync(daemon, path('proc/42/exe'));
  lab.executable('systemctl', '#!/bin/sh\ncase "$*" in\n' +
    '"show -p ActiveState --value canaveral-core.service") echo active;;\n' +
    '"show -p FragmentPath --value canaveral-core.service") echo "$LAB_GUEST/etc/systemd/system/canaveral-core.service";;\n' +
    '"show -p MainPID --value canaveral-core.service") echo 42;;\n' +
    '*) exit 2;; esac\n');
  const status = () => {
    const result = run('status');
    assert.equal(result.status, 0, result.stderr);
    return JSON.parse(result.stdout);
  };
  assert.equal(status().identity, null);
  mkdirSync(state, { recursive: true });
  const identity = { installation_id: 'installation', node_id: 'member' };
  writeFileSync(join(state, 'node-enrolment.json'), JSON.stringify({
    ...identity, phase: { state: 'joined' }, private: 'do not export',
  }));
  assert.deepEqual(status(), { service_state: 'active', memberRunning: true, identity,
    boot_id: '10000000-0000-0000-0000-000000000001' });
});

test('phase1 guest restarts only an unpinned follower voter that holds no workload', t => {
  const { lab, run, claim, state, path } = privilegedDeployFixture(t, 'c2');
  claim();
  const daemon = path('usr/lib/canaveral-core/canaverald');
  const binary = '#!/bin/sh\n[ "$*" = "--output json status --local --system" ] || exit 2\nprintf "%s\\n" "$LAB_STATUS"\n';
  writeFileSync(daemon, binary, { mode: 0o755 });
  writeFileSync(path('runtimes', 'a'.repeat(64), 'phase1.json'), JSON.stringify({
    binaries: [{ name: 'canaverald', sha256: stageHash(binary) }],
  }));
  const node = '10000000-0000-0000-0000-000000000002';
  mkdirSync(state, { recursive: true });
  writeFileSync(join(state, 'identity.json'), JSON.stringify({
    installationId: 'installation', nodeId: node, epoch: 1, replicated: true,
  }));
  mkdirSync(path('etc/canaveral-core'));
  writeFileSync(path('etc/canaveral-core/config.json'), JSON.stringify({
    mesh_advertise: '198.18.124.2:51820', bind: '127.0.0.1:7402', replication_bind: '192.168.104.11:7101',
    enrolment_bind: '192.168.104.11:7444', ordinary_renewal: true,
  }));
  mkdirSync(path('proc/42'));
  symlinkSync(daemon, path('proc/42/exe'));
  lab.executable('systemctl', '#!/bin/sh\nprintf "%s\\n" "$*" >> "$LAB_GUEST/systemctl.log"\ncase "$*" in\n' +
    '"show -p ActiveState --value canaveral-core.service") echo active;;\n' +
    '"show -p FragmentPath --value canaveral-core.service") echo "$LAB_GUEST/etc/systemd/system/canaveral-core.service";;\n' +
    '"show -p MainPID --value canaveral-core.service") echo 42;;\n' +
    '"is-active --quiet canaveral-supervisor.service") exit "${LAB_SUPERVISOR:-3}";;\n' +
    '"is-active --quiet canaveral-host-executor.service") exit 3;;\n' +
    '"restart canaveral-core.service"|"is-active --quiet canaveral-core.service") exit 0;;\n' +
    '*) exit 2;; esac\n');
  const restarts = () => existsSync(path('systemctl.log')) ?
    read(path('systemctl.log')).split('\n').filter(line => line === 'restart canaveral-core.service').length : 0;
  const leader = nodeId => ({ status: 'known', nodeId, term: 2 });
  const follower = JSON.stringify({ raftLeader: leader('10000000-0000-0000-0000-000000000001'), renewalRosterPin: null });
  const renewal = ['--ordinary-renewal'];
  const statusRead = run('status', renewal, undefined, { LAB_STATUS: follower });
  assert.equal(statusRead.status, 0, statusRead.stderr);
  assert.deepEqual(JSON.parse(statusRead.stdout).identity, { installation_id: 'installation', node_id: node });
  for (const [args, status, message, extra = {}] of [
    [[], follower, /requires a control voter with ordinary renewal/],
    [[...renewal, 'extra'], follower, /takes no arguments/],
    [renewal, JSON.stringify({ raftLeader: leader(node), renewalRosterPin: null }), /refusing to restart the Raft leader/],
    [renewal, JSON.stringify({ raftLeader: { status: 'unknown' }, renewalRosterPin: null }), /without a known leader/],
    [renewal, follower, /runs a workload service/, { LAB_SUPERVISOR: '0' }],
  ]) {
    const result = run('renewal-restart', args, undefined, { LAB_STATUS: status, ...extra });
    assert.equal(result.status, 1, message.source);
    assert.match(result.stderr, message);
  }
  const events = path('sys/fs/cgroup/canaveral.slice/cgroup.events');
  mkdirSync(dirname(events), { recursive: true });
  writeFileSync(events, 'populated 1\nfrozen 0\n');
  assert.match(run('renewal-restart', renewal, undefined, { LAB_STATUS: follower }).stderr, /holds workloads/);
  assert.equal(restarts(), 0);
  writeFileSync(events, 'populated 0\nfrozen 0\n');
  // A voter that already pins a roster keeps it across restarts: leave it.
  const pinned = run('renewal-restart', renewal, undefined, { LAB_STATUS: JSON.stringify({
    raftLeader: leader('10000000-0000-0000-0000-000000000001'),
    renewalRosterPin: { revision: { term: 1, index: 9, leader: node }, membershipChanged: false },
  }) });
  assert.equal(pinned.status, 0, pinned.stderr);
  assert.deepEqual(JSON.parse(pinned.stdout), { restarted: false });
  assert.equal(restarts(), 0);
  const restarted = run('renewal-restart', renewal, undefined, { LAB_STATUS: follower });
  assert.equal(restarted.status, 0, restarted.stderr);
  assert.deepEqual(JSON.parse(restarted.stdout), { restarted: true });
  assert.equal(restarts(), 1);
});

test('phase1 guest installs lab control settings only on control and keeps ordinary network bytes', t => {
  const installer = '#!/bin/sh\nprintf "%s\\n" "$*" >> "$LAB_GUEST/install.log"\n';
  const setup = slot => {
    const fixture = privilegedDeployFixture(t, slot);
    writeFileSync(fixture.path('runtimes', 'a'.repeat(64), 'canaverald'), installer, { mode: 0o700 });
    const installs = () => existsSync(fixture.path('install.log')) ? read(fixture.path('install.log')).trimEnd().split('\n') : [];
    return { ...fixture, installs };
  };
  const control = '"bind":"127.0.0.1:7401","replication_bind":"192.168.104.11:7101","enrolment_bind":"192.168.104.11:7444"';
  const seed = setup('c1');
  let result = seed.run('install');
  assert.equal(result.status, 0, result.stderr);
  result = seed.run('install', ['--ordinary-renewal', '--protected-host-failover', '--lab-loss-timing']);
  assert.equal(result.status, 0, result.stderr);
  // Without lab controls the installer receives exactly the earlier bytes.
  assert.deepEqual(seed.installs(), [
    `install --mode bootstrap --network-config {"mesh_advertise":"198.18.124.1:51820",${control}}`,
    `install --mode bootstrap --network-config {"mesh_advertise":"198.18.124.1:51820",${control},` +
      '"ordinary_renewal":true,"protected_host_failover":true,"loss_timing_lab":true}',
  ]);
  const all = ['--ordinary-renewal', '--protected-host-failover', '--lab-loss-timing', '--lab-raft-cuts', '--lab-loss-profile'];
  for (const [flags, message] of [
    [['--lab-loss-profile'], /lab loss timing profile requires ordinary renewal/],
    [['--ordinary-renewal', '--lab-loss-profile'], /requires lab loss timing and protected host failover/],
    [['--ordinary-renewal', '--lab-loss-timing', '--lab-loss-profile'], /requires lab loss timing and protected host failover/],
    [all, /lab control settings require the lab guest marker/],
    [['--lab-raft-cuts'], /lab control settings require the lab guest marker/],
  ]) {
    result = seed.run('install', flags);
    assert.equal(result.status, 1, flags.join(' '));
    assert.match(result.stderr, message, flags.join(' '));
  }
  assert.equal(seed.installs().length, 2);
  writeFileSync(seed.path('etc/canaveral-lab-guest'), '', { mode: 0o600 });
  result = seed.run('install', all);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(seed.installs()[2], `install --mode bootstrap --network-config {"mesh_advertise":"198.18.124.1:51820",${control},` +
    '"ordinary_renewal":true,"protected_host_failover":true,"loss_timing_lab":true,"lab_raft_cuts":true,' +
    '"lab_loss_timing_profile":true}');

  // An installed configuration fixes the settings: stage and install refuse
  // others before they claim or change anything, and inspect reports them.
  const config = seed.path('etc/canaveral-core/config.json');
  mkdirSync(dirname(config), { recursive: true });
  writeFileSync(config, JSON.stringify({ mesh_advertise: '198.18.124.1:51820', lab_raft_cuts: true }));
  for (const flags of [[], all, ['--lab-loss-profile', ...all.slice(0, 3)]]) {
    result = seed.run('install', flags);
    assert.equal(result.status, 1, flags.join(' '));
    assert.match(result.stderr, /managed lab control settings differ from the deployment/);
  }
  assert.equal(seed.installs().length, 3);
  result = seed.run('install', ['--lab-raft-cuts']);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(seed.installs()[3], `install --mode bootstrap --network-config {"mesh_advertise":"198.18.124.1:51820",${control},` +
    '"lab_raft_cuts":true}');
  result = seed.run('inspect');
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(JSON.parse(result.stdout).lab_settings, { lab_raft_cuts: true, lab_loss_timing_profile: false });
  assert.equal(JSON.parse(result.stdout).lab_guest, true);
  writeFileSync(config, JSON.stringify({ lab_raft_cuts: false }));
  assert.match(seed.run('inspect').stderr, /invalid managed lab control settings/);
  rmSync(config);
  rmSync(seed.path('etc/canaveral-lab-guest'));
  result = seed.run('inspect');
  assert.deepEqual([JSON.parse(result.stdout).lab_settings, JSON.parse(result.stdout).lab_guest], [null, false]);

  // A control join carries them too; a host never does.
  const join = setup('c2');
  writeFileSync(join.path('etc/canaveral-lab-guest'), '', { mode: 0o600 });
  result = join.run('stage', ['--ordinary-renewal', '--lab-raft-cuts', '--lab-loss-profile']);
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(join.installs(), ['install --mode control-join --network-config {"mesh_advertise":"198.18.124.2:51820",' +
    '"bind":"127.0.0.1:7402","replication_bind":"192.168.104.11:7101","enrolment_bind":"192.168.104.11:7444",' +
    '"ordinary_renewal":true,"lab_raft_cuts":true,"lab_loss_timing_profile":true} --stage']);
  const host = setup('h1');
  assert.match(host.run('install', ['--lab-raft-cuts']).stderr, /lab Raft cuts require control/);
  assert.match(host.run('install', ['--lab-loss-profile']).stderr, /lab loss timing profile requires control/);
  result = host.run('install');
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(host.installs(), ['install --mode host-join --network-config {"mesh_advertise":"198.18.124.5:51820"}']);
});

test('phase1 guest reports lab controls only when the unit, its environment and the configuration agree', t => {
  const { lab, run, claim, state, path, daemon } = privilegedDeployFixture(t, 'c2');
  claim();
  writeFileSync(path('usr/lib/canaveral-core/canaverald'), daemon, { mode: 0o755 });
  mkdirSync(state, { recursive: true });
  writeFileSync(join(state, 'identity.json'), JSON.stringify({
    installationId: 'installation', nodeId: '10000000-0000-0000-0000-000000000002', epoch: 1, replicated: true,
  }));
  mkdirSync(path('etc/canaveral-core'));
  mkdirSync(path('proc/42'));
  symlinkSync(path('usr/lib/canaveral-core/canaverald'), path('proc/42/exe'));
  lab.executable('systemctl', '#!/bin/sh\ncase "$*" in\n' +
    '"show -p ActiveState --value canaveral-core.service") echo "${LAB_ACTIVE:-active}";;\n' +
    '"show -p FragmentPath --value canaveral-core.service") echo "$LAB_GUEST/etc/systemd/system/canaveral-core.service";;\n' +
    '"show -p MainPID --value canaveral-core.service") echo 42;;\n' +
    '"show -p Environment --value canaveral-core.service") printf "%s\\n" "$LAB_UNIT_ENV";;\n' +
    '*) exit 2;; esac\n');
  const unitLine = 'Environment=CANAVERAL_LAB_RAFT_CUTS=1';
  const secret = 'CANAVERAL_TEST_SECRET=hunter2';
  const install = ({ cuts, profile, unit, loaded, running, marker = true }) => {
    writeFileSync(path('etc/canaveral-core/config.json'), JSON.stringify({
      mesh_advertise: '198.18.124.2:51820', bind: '127.0.0.1:7402', replication_bind: '192.168.104.11:7101',
      enrolment_bind: '192.168.104.11:7444', ...(cuts && { lab_raft_cuts: true }),
      ...(profile && { ordinary_renewal: true, lab_loss_timing_profile: true }),
    }));
    writeFileSync(path('etc/systemd/system/canaveral-core.service'),
      `[Service]\nType=exec\nUser=canaveral-core\n${unit ? unitLine + '\n' : ''}ExecStart=/usr/lib/canaveral-core/canaverald\n`);
    writeFileSync(path('proc/42/environ'), ['PATH=/usr/bin', secret, ...(running ? ['CANAVERAL_LAB_RAFT_CUTS=1'] : [])]
      .join('\0') + '\0');
    if (marker) writeFileSync(path('etc/canaveral-lab-guest'), '', { mode: 0o600 });
    else rmSync(path('etc/canaveral-lab-guest'), { force: true });
    return { LAB_UNIT_ENV: [secret, ...(loaded ? ['CANAVERAL_LAB_RAFT_CUTS=1'] : [])].join(' ') };
  };
  const flags = ({ cuts, profile }) => [...(profile ? ['--ordinary-renewal'] : []), ...(cuts ? ['--lab-raft-cuts'] : []),
    ...(profile ? ['--lab-loss-profile'] : [])];
  for (const [settings, expected] of [
    [{}, { lab_raft_cuts: false, lab_loss_timing_profile: false }],
    [{ cuts: true, unit: true, loaded: true, running: true }, { lab_raft_cuts: true, lab_loss_timing_profile: false }],
    [{ cuts: true, profile: true, unit: true, loaded: true, running: true },
      { lab_raft_cuts: true, lab_loss_timing_profile: true }],
    [{ profile: true }, { lab_raft_cuts: false, lab_loss_timing_profile: true }],
    [{ marker: false }, { lab_raft_cuts: false, lab_loss_timing_profile: false }],
  ]) {
    const result = run('lab-controls', flags(settings), undefined, install(settings));
    assert.equal(result.status, 0, result.stderr);
    // Only the two booleans leave the guest, never the unit environment.
    assert.equal(result.stdout, JSON.stringify(expected) + '\n');
    assert.doesNotMatch(result.stdout + result.stderr, /hunter2|PATH=/);
  }
  for (const [settings, message] of [
    [{ cuts: true, unit: true, loaded: true }, /does not run with the installed lab Raft cut setting/],
    [{ cuts: true, unit: true, running: true }, /does not run with the installed lab Raft cut setting/],
    [{ cuts: true, loaded: true, running: true }, /does not run with the installed lab Raft cut setting/],
    [{ unit: true, loaded: true, running: true }, /lab Raft cut setting the installation does not record/],
    [{ running: true }, /lab Raft cut setting the installation does not record/],
    [{ loaded: true }, /lab Raft cut setting the installation does not record/],
    [{ cuts: true, unit: true, loaded: true, running: true, marker: false }, /require the lab guest marker/],
    [{ profile: true, marker: false }, /require the lab guest marker/],
  ]) {
    const result = run('lab-controls', flags(settings), undefined, install(settings));
    assert.equal(result.status, 1, message.source);
    assert.match(result.stderr, message);
    assert.doesNotMatch(result.stdout + result.stderr, /hunter2/);
  }
  const env = install({});
  assert.match(run('lab-controls', ['extra'], undefined, env).stderr, /takes no arguments/);
  assert.match(run('lab-controls', [], undefined, { ...env, LAB_ACTIVE: 'inactive' }).stderr,
    /requires the active managed service/);
});

test('phase1 guest reset removes only the lab timing profile of the installation it purges', t => {
  const { lab, run, claim, state, path } = privilegedDeployFixture(t);
  const installation = '10000000-0000-0000-0000-000000000007';
  const installer = '#!/bin/sh\n[ "$*" = "uninstall --purge-all-state-without-confirmation" ] || exit 2\n' +
    'rm -rf "$LAB_GUEST/var/lib/canaveral-core"\n';
  const manifest = JSON.stringify({ binaries: [{ name: 'canaverald', sha256: stageHash(installer) }] });
  const pin = stageHash(manifest);
  mkdirSync(path('runtimes', pin));
  writeFileSync(path('runtimes', pin, 'phase1.json'), manifest);
  writeFileSync(path('runtimes', pin, 'canaverald'), installer);
  lab.executable('systemctl', '#!/bin/sh\nprintf "%s\\n" "$*" >> "$LAB_GUEST/systemctl.log"\n');
  const stat = join(lab.root, 'bin/stat');
  writeFileSync(stat, read(stat).replace('%u:%a) case "$4" in',
    '%u:%a) case "$4" in *loss-timing.json) echo "${LAB_PROFILE_MODE:-0:600}";; */canaveral-lab) echo "${LAB_PROFILE_DIRECTORY_MODE:-0:755}";;'));
  const directory = path('run/canaveral-lab');
  const profile = join(directory, 'loss-timing.json');
  const base = path('opt/canaveral-lab-managed');
  const prepare = (envelope = { installationId: installation, profile: { provenance: 'measured-lab' } }, replicated = true) => {
    claim(pin);
    mkdirSync(state, { recursive: true });
    writeFileSync(join(state, 'identity.json'), JSON.stringify({ installationId: installation, nodeId: 'node', epoch: 1, replicated }));
    mkdirSync(directory, { recursive: true });
    rmSync(profile, { force: true });
    if (envelope) writeFileSync(profile, JSON.stringify(envelope), { mode: 0o600 });
  };
  const reset = (env = {}) => {
    const result = run('reset', [], undefined, env, '0'.repeat(64));
    assert.equal(result.status, 0, result.stderr);
    return JSON.parse(result.stdout);
  };
  const other = { installationId: '10000000-0000-0000-0000-000000000008', profile: {} };
  writeFileSync(path('unowned.json'), JSON.stringify({ installationId: installation, profile: {} }));
  for (const [title, setup, env = {}] of [
    ['another installation', () => prepare(other)],
    ['a link', () => { prepare(null); symlinkSync(path('unowned.json'), profile); }],
    ['a group-writable file', () => prepare(), { LAB_PROFILE_MODE: '0:660' }],
    ['a file of another owner', () => prepare(), { LAB_PROFILE_MODE: '1000:600' }],
    ['an open directory', () => prepare(), { LAB_PROFILE_DIRECTORY_MODE: '0:777' }],
    ['a non-replicated identity', () => prepare(undefined, false)],
    ['invalid JSON', () => { prepare(null); writeFileSync(profile, '{'); }],
  ]) {
    setup();
    const before = read(profile);
    const receipt = reset(env);
    assert.ok(receipt.installer_purged, title);
    assert.ok(!receipt.removed.includes(profile), title);
    assert.equal(read(profile), before, title);
    assert.ok(!existsSync(base) && !existsSync(state), title);
  }
  assert.equal(read(path('unowned.json')), JSON.stringify({ installationId: installation, profile: {} }));
  prepare();
  let receipt = reset();
  assert.ok(receipt.removed.includes(profile));
  assert.ok(!existsSync(profile) && existsSync(directory));
  prepare(null);
  receipt = reset();
  assert.ok(!receipt.removed.includes(profile));
  // An unmanaged guest's profile is never touched.
  mkdirSync(directory, { recursive: true });
  writeFileSync(profile, JSON.stringify({ installationId: installation, profile: {} }));
  assert.deepEqual(reset(), { installer_purged: false, removed: [] });
  assert.ok(existsSync(profile));
});

test('phase1 guest script recovers operator sign-in and keeps credential warnings out of receipts', t => {
  const { run, claim, state, operator, path, labKey, labPublic } = privilegedDeployFixture(t);
  claim();
  mkdirSync(state, { recursive: true });
  writeFileSync(join(state, 'operator-setup.token'), 'cnv_setup_fixture\n', { mode: 0o600 });
  const key = JSON.stringify({ publicKey: labPublic });
  const interrupted = run('operator', [], key, { LAB_FAIL_LOGIN: '1' });
  assert.equal(interrupted.status, 1, interrupted.stderr);
  assert.match(interrupted.stderr, /could not sign in/);
  assert.ok(!existsSync(join(state, 'operator-setup.token')));
  const password = statSync(join(operator, 'password'));
  assert.equal(password.mode & 0o777, 0o600);
  assert.equal(password.uid, process.getuid());
  for (const [operation, args, request, env, expected] of [
    ['operator', [], key, {}, { fingerprint: labKey }],
    ['roster', [], undefined, {}, { controlSet: { current: { term: 1 } }, nodes: [] }],
    ['membership', ['operation-id'], '{"action":"apply"}', {}, { position: { term: 1, index: 4 } }],
    ['membership-receipt', ['operation-id'], '{"action":"probe"}', {}, { missing: true }],
    ['roster', [], undefined, { LAB_EXPIRED_SESSION: '1' }, null],
    ['operator', [], key, {}, { fingerprint: labKey }],
    ['roster', [], undefined, {}, { controlSet: { current: { term: 1 } }, nodes: [] }],
  ]) {
    const result = run(operation, args, request, env);
    assert.doesNotMatch(result.stdout + result.stderr, /cnv1\.|cnv_session_|session\.json/);
    assert.equal(result.status, expected === null ? 1 : 0, result.stderr);
    if (expected !== null) assert.deepEqual(JSON.parse(result.stdout), expected);
  }
  assert.equal(statSync(join(operator, 'password')).ino, password.ino);
  // Setup registered the lab's public key, and no recovery key file exists
  // on the guest.
  assert.equal(read(path('registered')), labPublic);
  assert.deepEqual(readdirSync(operator).sort(), ['account-id', 'password', 'session.json']);
});

test('phase1 guest accepts a leading dash in the lab public key and reports the registered one', t => {
  const { run, claim, state, path, labKey, labPublic } = privilegedDeployFixture(t);
  const key = JSON.stringify({ publicKey: labPublic });
  claim();
  mkdirSync(state, { recursive: true });
  writeFileSync(join(state, 'operator-setup.token'), 'cnv_setup_fixture\n', { mode: 0o600 });
  // A request without a well-formed public key changes nothing.
  for (const request of ['{}', JSON.stringify({ publicKey: 'short' }),
    JSON.stringify({ publicKey: `${'p'.repeat(42)}=` })]) {
    const refused = run('operator', [], request);
    assert.equal(refused.status, 1);
    assert.match(refused.stderr, /invalid lab recovery public key/);
  }
  assert.ok(existsSync(join(state, 'operator-setup.token')) && !existsSync(path('redeemed')));

  // Setup that does not register the key: its warning stays visible, and
  // the deploy registers the public key itself.
  const adopted = run('operator', [], key, { LAB_FAIL_RECOVERY_KEY: '1' });
  assert.equal(adopted.status, 0, adopted.stderr);
  assert.match(adopted.stderr, /recovery key was not registered\.\n/);
  assert.deepEqual(JSON.parse(adopted.stdout), { fingerprint: labKey });
  assert.equal(read(path('registered')), labPublic);

  // An installation with another key reports that key, unchanged, for the
  // lab to refuse; a failed registration fails the deploy.
  writeFileSync(path('registered'), 'q'.repeat(43));
  const other = run('operator', [], key);
  assert.equal(other.status, 0, other.stderr);
  assert.deepEqual(JSON.parse(other.stdout), { fingerprint: 'sha256:' + stageHash('q'.repeat(43)) });
  assert.equal(read(path('registered')), 'q'.repeat(43));
  rmSync(path('registered'));
  const failed = run('operator', [], key, { LAB_FAIL_CREATE: '1' });
  assert.equal(failed.status, 1);
  assert.match(failed.stderr, /could not register the installation recovery key/);
});

// The lab's key file, as phase1-deploy.mjs writes it.
const labRecoveryHeader = '# Canaveral lab installation recovery key. Kept by the lab on this Mac.\n';
function labRecoveryKey(seed = randomBytes(32)) {
  const prefix = Buffer.from('302e020100300506032b657004220420', 'hex');
  const privateKey = createPrivateKey({ key: Buffer.concat([prefix, seed]), format: 'der', type: 'pkcs8' });
  const publicKey = createPublicKey(privateKey).export({ format: 'jwk' }).x;
  const fingerprint = 'sha256:' + stageHash(Buffer.from(publicKey, 'base64url'));
  return {
    publicKey, fingerprint, seed: seed.toString('base64url'),
    text: `${labRecoveryHeader}fingerprint: ${fingerprint}\nprivate-key: ${seed.toString('base64url')}\n`,
  };
}

test('phase1 deploy keeps the recovery private key on the Mac and sends guests only the public key', t => {
  const { lab, args, env, save, mock } = deployFixture(t);
  const keyPath = lab.path('phase1-recovery-key.txt');
  const first = lab.run(args, env);
  assert.equal(first.status, 0, first.stderr);
  const text = read(keyPath);
  assert.equal(statSync(keyPath).mode & 0o777, 0o600);
  const seed = Buffer.from(/^private-key: (.*)$/m.exec(text)[1], 'base64url');
  const expected = labRecoveryKey(seed);
  assert.equal(text, expected.text);
  const model = JSON.parse(read(mock + '.json'));
  assert.equal(model.recoveryPublicKey, expected.publicKey);
  assert.ok(!(read(mock + '.json') + first.stdout + first.stderr).includes(expected.seed));
  assert.deepEqual(readdirSync(lab.path()).filter(name => name.includes('recovery')),
    ['phase1-recovery-key.txt']);

  // A later deploy reuses the key, and fails if the installation holds another.
  const again = lab.run(args, env);
  assert.equal(again.status, 0, again.stderr);
  assert.equal(read(keyPath), text);
  save({ ...JSON.parse(read(mock + '.json')), recoveryPublicKey: labRecoveryKey().publicKey });
  const other = lab.run(args, env);
  assert.equal(other.status, 1);
  assert.match(other.stderr, /not the lab key on this Mac/);
  assert.equal(read(keyPath), text);
});

test('phase1 deploy removes the scratch key file when writing or syncing it fails', t => {
  const { lab, args, env } = deployFixture(t);
  // A preload makes the key writer fail after the private key is in the
  // scratch file: a short write, or a failed sync of the complete file.
  for (const fault of ['write', 'sync']) {
    const preload = join(lab.root, `fail-${fault}.mjs`);
    writeFileSync(preload, `
      import fs from 'node:fs';
      import { syncBuiltinESMExports } from 'node:module';
      const { writeFileSync, fsyncSync } = fs;
      const keyFds = new Set();
      const fail = () => Object.assign(new Error('injected ${fault} failure'), { code: 'EIO' });
      fs.writeFileSync = (target, data, ...rest) => {
        if (typeof target !== 'number' || !String(data).includes('private-key: ')) {
          return writeFileSync(target, data, ...rest);
        }
        if (${JSON.stringify(fault)} === 'sync') {
          keyFds.add(target);
          return writeFileSync(target, data, ...rest);
        }
        writeFileSync(target, String(data).slice(0, -8), ...rest);
        throw fail();
      };
      fs.fsyncSync = fd => {
        if (keyFds.has(fd)) throw fail();
        return fsyncSync(fd);
      };
      syncBuiltinESMExports();
    `);
    const result = lab.run(args, { ...env, NODE_OPTIONS: `--import=${preload}` });
    assert.equal(result.status, 1, fault);
    assert.match(result.stderr, new RegExp(`injected ${fault} failure`), fault);
    assert.deepEqual(readdirSync(lab.path()).filter(name => name.includes('recovery')), [], fault);
  }
});

test('phase1 deploy refuses a recovery key file that is not the lab key', t => {
  const { lab, args, env, mock } = deployFixture(t);
  const keyPath = lab.path('phase1-recovery-key.txt');
  const valid = labRecoveryKey();
  const cases = [
    ['a symlink', () => symlinkSync(lab.path('elsewhere'), keyPath)],
    ['a group-readable file', () => {
      writeFileSync(keyPath, valid.text, { mode: 0o600 });
      // A private umask would mask the group bit at creation time.
      chmodSync(keyPath, 0o640);
    }],
    ['a file without the lab header', () => writeFileSync(keyPath, valid.text.slice(labRecoveryHeader.length), { mode: 0o600 })],
    ['a label for another key', () => writeFileSync(keyPath,
      valid.text.replace(valid.fingerprint, labRecoveryKey().fingerprint), { mode: 0o600 })],
    ['a second link', () => {
      writeFileSync(keyPath, valid.text, { mode: 0o600 });
      linkSync(keyPath, lab.path('linked.txt'));
    }],
  ];
  for (const [what, make] of cases) {
    rmSync(keyPath, { force: true });
    rmSync(lab.path('linked.txt'), { force: true });
    make();
    const before = lstatSync(keyPath);
    const refused = lab.run(args, env);
    assert.equal(refused.status, 1, what);
    assert.match(refused.stderr, /Unexpected lab recovery key file/, what);
    assert.equal(lstatSync(keyPath).ino, before.ino, what);
    assert.ok(!read(mock + '.json.ops').includes('operator '), what);
  }
});

test('phase1 reset removes only the lab recovery key it owns, after every guest is reset', t => {
  const { lab, env, save, model } = deployFixture(t);
  const keyPath = lab.path('phase1-recovery-key.txt');
  const reset = () => {
    const result = lab.run(['reset', '--confirm'], env);
    return { status: result.status, receipt: JSON.parse(result.stdout) };
  };
  const key = labRecoveryKey();

  // A guest that is not reset keeps the key.
  writeFileSync(keyPath, key.text, { mode: 0o600 });
  save({ ...model, failReset: true });
  let result = reset();
  assert.equal(result.status, 1);
  assert.equal(result.receipt.recovery_key, 'kept');
  assert.equal(read(keyPath), key.text);
  save(model);

  // Anything other than the lab's own file stays and fails the reset.
  for (const make of [
    () => symlinkSync(lab.path('elsewhere'), keyPath),
    () => writeFileSync(keyPath, 'fingerprint: sha256:00\n', { mode: 0o600 }),
  ]) {
    rmSync(keyPath);
    make();
    result = reset();
    assert.equal(result.status, 1);
    assert.equal(result.receipt.status, 'reset_failed');
    assert.match(result.receipt.recovery_key.error, /Unexpected lab recovery key file/);
    assert.ok(lstatSync(keyPath));
  }

  rmSync(keyPath);
  writeFileSync(keyPath, key.text, { mode: 0o600 });
  result = reset();
  assert.equal(result.status, 0);
  assert.equal(result.receipt.recovery_key, 'removed');
  assert.ok(!existsSync(keyPath));
  assert.equal(reset().receipt.recovery_key, 'absent');
});

test('phase1 deploy verifies opted-in renewal and committed loss policy', t => {
  const { lab, args, env } = deployFixture(t);
  const optedIn = lab.run(
    [...args, '--ordinary-renewal', '--protected-host-failover', '--lab-loss-timing', '--prepare-renewal-pins'],
    { ...env, LAB_TEST_DEPLOY_TRANSIENT_OPTIONS: '1' },
  );
  assert.equal(optedIn.status, 0, optedIn.stderr);
  const report = JSON.parse(optedIn.stdout);
  assert.deepEqual(report.bootstrap_options, {
    ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: true,
  });
  assert.deepEqual(report.renewal_pins.prepared, ['cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-c4']);
  assert.match(lab.run([...args, '--prepare-renewal-pins'], env).stderr,
    /renewal pin preparation requires ordinary renewal/);
  const mismatch = lab.run(args, env);
  assert.notEqual(mismatch.status, 0);
  assert.match(mismatch.stderr, /bootstrap options differ/);
});

test('phase1 deploy installs lab Raft cuts on every voter and verifies them apart from bootstrap options', t => {
  const { lab, args, env, mock, save } = deployFixture(t);
  const changes = /^(stage|install|offer|join|grant-control|membership|mesh|operator|renewal-restart) /m;
  const result = lab.run([...args, '--lab-raft-cuts'], env);
  assert.equal(result.status, 0, result.stderr);
  const report = JSON.parse(result.stdout);
  assert.deepEqual(report.lab_controls, { raftCuts: true, lossTimingProfile: false });
  assert.deepEqual(report.bootstrap_options, { ordinaryRenewal: false, protectedHostFailover: false, labLossTiming: false });
  // Each running service was read back before the receipt: the plan on every
  // voter and nothing on a host.
  assert.deepEqual(read(mock + '.json.ops').match(/^lab-controls .*$/gm),
    report.guests.map(guest => `lab-controls ${guest.guest}`));
  const model = JSON.parse(read(mock + '.json'));
  const nodes = Object.values(model.nodes);
  assert.equal(nodes.length, 6);
  assert.deepEqual(nodes.map(node => [node.control, node.lab.lab_raft_cuts, node.lab.lab_loss_timing_profile]),
    nodes.map(node => [node.control, node.control, false]));

  // The installer fixed the setting: a deploy without it changes nothing.
  writeFileSync(mock + '.json.ops', '');
  assertDeployRefused(lab, args, env, /cvl-lab-c1, cvl-lab-c2, cvl-lab-c3, cvl-lab-c4: installed with different lab control settings/);
  assertDeployRefused(lab, [...args, '--lab-raft-cuts', '--lab-loss-profile', '--lab-loss-timing', '--ordinary-renewal',
    '--protected-host-failover'], env, /installed with different lab control settings/);
  assert.doesNotMatch(read(mock + '.json.ops'), changes);

  // A previous receipt that recorded other lab controls is refused.
  const receipt = join(lab.root, 'lab-receipt.json');
  writeFileSync(receipt, JSON.stringify({ ...report, lab_controls: { raftCuts: false, lossTimingProfile: false } }));
  assertDeployRefused(lab, [...args, '--lab-raft-cuts', '--after', receipt], env,
    /Previous deployment receipt does not match the live installation/);
  assert.doesNotMatch(read(mock + '.json.ops'), changes);

  // A voter whose running service lost the setting fails the read-back.
  save({ ...model, labReadBack: { 'cvl-lab-c3': { lab_raft_cuts: false, lab_loss_timing_profile: false } } });
  assertDeployRefused(lab, [...args, '--lab-raft-cuts'], env,
    /cvl-lab-c3: the running service carries different lab control settings/);
  save({ ...model, labReadBack: { 'cvl-lab-h1': { lab_raft_cuts: true, lab_loss_timing_profile: false } } });
  assertDeployRefused(lab, [...args, '--lab-raft-cuts'], env, /cvl-lab-h1: the running service carries different/);
  save({ ...model, labReadBack: { 'cvl-lab-c2': { lab_raft_cuts: 'yes', lab_loss_timing_profile: false } } });
  assertDeployRefused(lab, [...args, '--lab-raft-cuts'], env, /cvl-lab-c2: invalid lab control receipt/);
});

test('phase1 deploy installs the lab loss timing profile only with its prerequisites and the lab marker', t => {
  const { lab, args, env, mock, save, model } = deployFixture(t, false, { voters: 3, spares: ['cvl-lab-c4'] });
  for (const flags of [['--lab-loss-profile'], ['--lab-loss-profile', '--ordinary-renewal', '--protected-host-failover'],
    ['--lab-loss-profile', '--lab-loss-timing', '--ordinary-renewal'],
    ['--lab-loss-profile', '--ordinary-renewal']]) {
    const result = lab.run([...args, ...flags], env);
    assert.equal(result.status, 2, flags.join(' '));
    assert.match(result.stderr, /lab loss timing profile requires --lab-loss-timing, --ordinary-renewal and --protected-host-failover/);
  }
  assert.ok(!lab.calls().includes('shell'));
  const flags = ['--ordinary-renewal', '--protected-host-failover', '--lab-loss-timing', '--prepare-renewal-pins',
    '--lab-loss-profile', '--lab-raft-cuts'];
  // A control slot without the lab marker is refused before any change.
  save({ ...model, unmarked: ['cvl-lab-c2'] });
  assertDeployRefused(lab, [...args, ...flags], env, /cvl-lab-c2: lab control settings require the lab guest marker/);
  assert.doesNotMatch(read(mock + '.json.ops'), /^(stage|install|operator) /m);
  save(model);
  const result = lab.run([...args, ...flags], env);
  assert.equal(result.status, 0, result.stderr);
  const report = JSON.parse(result.stdout);
  assert.deepEqual(report.lab_controls, { raftCuts: true, lossTimingProfile: true });
  assert.deepEqual(report.bootstrap_options, { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: true });
  const nodes = Object.values(JSON.parse(read(mock + '.json')).nodes);
  assert.deepEqual(nodes.map(node => [node.control, node.lab.lab_raft_cuts, node.lab.lab_loss_timing_profile]),
    nodes.map(node => [node.control, node.control, node.control]));
  // A spare slot is never asked about lab controls.
  assert.doesNotMatch(read(mock + '.json.ops'), /^lab-controls cvl-lab-c4$/m);

  // With a complete receipt, --spare must reach apply. It inspects only
  // the owned spare, which has not yet been staged as a learner.
  const receipt = lab.path('three.json');
  const profile = lab.path('profile.json');
  const measurement = lab.path('measurement.json');
  writeFileSync(receipt, result.stdout);
  writeFileSync(profile, '{}');
  writeFileSync(measurement, '{}');
  const before = read(mock + '.json.ops');
  const inspected = lab.run(['apply-timing', '--spare=cvl-lab-c4', receipt, profile, '12', measurement], env);
  assert.equal(inspected.status, 1);
  assert.match(inspected.stderr, /cvl-lab-c4 inspection: the service must be active/);
  assert.equal(read(mock + '.json.ops').slice(before.length), 'inspect cvl-lab-c4\n');
  assert.ok(!existsSync(lab.path('.canaveral-lab-lock')));
});

test('phase1 deploy forms four voters and two hosts, then verifies a new leader without provisioning again', t => {
  const { lab, args, env, guests, pin, save, mock } = deployFixture(t);
  const receipt = join(lab.root, 'previous-deploy.json');
  assert.match(lab.run([...args, '--after', receipt], env).stderr, /receipt not found/);
  for (let attempt = 0; attempt < 2; attempt++) {
    const result = lab.run(attempt ? [...args, '--after', receipt] : args, env);
    assert.equal(result.status, 0, result.stderr);
    assert.doesNotMatch(result.stdout + result.stderr, /cnv1\.|cnv_session_|session\.json/);
    const report = JSON.parse(result.stdout);
    assert.equal(report.status, 'deployed');
    assert.deepEqual(report.lab_controls, { raftCuts: false, lossTimingProfile: false });
    assert.equal(report.commit, stageCommit);
    assert.equal(report.build_sha256, pin);
    assert.equal(report.versions.canaverald, '0.10.0');
    assert.deepEqual(report.binaries.map(file => file.name), stageNames);
    assert.deepEqual(report.guests.map(({ guest, expected_role }) => [guest, expected_role]),
      guests.map((guest, index) => [guest, index < 4 ? 'control' : 'host']));
    assert.ok(report.guests.every(guest => guest.service_state === 'active' && guest.mesh.read_back.peers.length === 5));
    assert.deepEqual(report.roster.membership.voterSets, [report.guests.slice(0, 4).map(guest => guest.node_id)]);
    assert.deepEqual(report.raft_leader, { status: 'known', nodeId: report.guests[attempt].node_id, term: attempt + 1 });
    assert.ok(!existsSync(lab.path('.canaveral-lab-lock')));

    assert.ok(report.guests.every(({ mesh }) => mesh.ping.passed === 5 && mesh.ping.expected === 5));
    if (attempt === 0) {
      writeFileSync(receipt, result.stdout);
      const before = read(mock + '.json.ops');
      assertDeployRefused(lab, [...args, '--after', receipt], { ...env, NODE_OPTIONS: `--import=${expiringClock(lab)}` },
        /term did not rise above the previous deployment receipt \(term 1\) on every voter\. Last observation: cvl-lab-c1: term 1 led by cvl-lab-c1; /);
      assert.doesNotMatch(read(mock + '.json.ops').slice(before.length), /^(install|operator|mesh|membership) /m);
      const model = JSON.parse(read(mock + '.json'));
      assert.match(read(mock + '.json.ops'), /prepare\n[\s\S]*apply\n[\s\S]*archive\n[\s\S]*apply\n/);
      save({ ...model, leader: report.guests[1].node_id, term: 2 });
      writeFileSync(mock + '.json.ops', '');
    } else {
      assert.deepEqual(report.leader_change, {
        previous: JSON.parse(read(receipt)).raft_leader, current: report.raft_leader, changed: true,
      });
    }
  }
  assert.doesNotMatch(read(mock + '.json.ops'), /^(stage|install|offer|join|grant-control|membership) /m);
});

for (const voters of [1, 2, 3]) {
  test(`phase1 deploy forms ${voters} voter${voters === 1 ? '' : 's'} with both hosts at their own endpoints`, t => {
    const spares = Array.from({ length: 4 - voters }, (_, i) => `cvl-lab-c${voters + i + 1}`);
    const { lab, args, env, guests, mock, save } = deployFixture(t, false, { voters, spares: spares.slice(0, 1) });
    const flags = ['--ordinary-renewal', '--protected-host-failover', '--lab-loss-timing', '--prepare-renewal-pins'];
    const result = lab.run([...args, ...flags], env);
    assert.equal(result.status, 0, result.stderr);
    const report = JSON.parse(result.stdout);
    assert.equal(report.voters, voters);
    // The seed pins at bootstrap. Each promoted voter started as a learner,
    // so this deploy restarts it once the roster settles, even with two
    // voters: no deploy claimed this voter set ready before.
    assert.deepEqual(report.renewal_pins.prepared,
      Array.from({ length: voters - 1 }, (_, i) => `cvl-lab-c${i + 2}`));
    assert.deepEqual(report.renewal_pins.voters.map(pin => [pin.guest, pin.revision, pin.membership_changed]),
      report.guests.slice(0, voters).map(guest => [guest.guest, report.renewal_pins.revision, false]));
    assert.deepEqual(report.bootstrap_options,
      { ordinaryRenewal: true, protectedHostFailover: true, labLossTiming: true });
    assert.deepEqual(report.guests.map(({ guest, expected_role }) => [guest, expected_role]),
      guests.map(guest => [guest, guest.startsWith('cvl-lab-c') ? 'control' : 'host']));
    const controls = report.guests.slice(0, voters).map(guest => guest.node_id);
    assert.deepEqual(report.roster.membership.voterSets, [controls]);
    assert.deepEqual(report.roster.nodes.map(node => node.id).sort(),
      report.guests.map(guest => guest.node_id).sort());
    // Endpoints stay with the slot: the hosts keep .5 and .6 in every topology.
    const endpoints = report.guests.map(guest => guest.mesh.endpoint);
    assert.deepEqual(endpoints, [...controls.map((_, i) => `198.18.124.${i + 1}`), '198.18.124.5', '198.18.124.6']);
    const model = JSON.parse(read(mock + '.json'));
    for (const guest of report.guests) {
      assert.equal(guest.mesh.read_back.peers.length, guests.length - 1);
      assert.deepEqual(guest.mesh.ping, {
        passed: guests.length - 1, expected: guests.length - 1, reachable: guest.mesh.read_back.peers.map(peer => peer.overlayAddress),
      });
      assert.deepEqual(model.mesh[guest.guest], endpoints.filter(endpoint => endpoint !== guest.mesh.endpoint));
    }
    const operations = read(mock + '.json.ops');
    // Both hosts enrol even when the seed alone is already the voter set.
    for (const host of ['cvl-lab-h1', 'cvl-lab-h2']) {
      assert.match(operations, new RegExp(`^join ${host}$[\\s\\S]*^install ${host}$`, 'm'));
    }
    assert.deepEqual(operations.match(/^vacant .*$/gm), spares.slice(0, 1).map(guest => `vacant ${guest}`));
    // A spare slot is only asked whether it is vacant.
    assert.doesNotMatch(operations, new RegExp(`^(?!vacant )\\S+ cvl-lab-c[${voters + 1}-4]$`, 'm'));
    if (voters === 1) assert.doesNotMatch(operations, /^(grant-control|membership) /m);
    else assert.equal(operations.match(/^grant-control /gm).length, voters - 1);

    // A restart elects again under a higher term without enrolling anything.
    const receipt = join(lab.root, `deploy-${voters}.json`);
    writeFileSync(receipt, result.stdout);
    save({ ...model, leader: report.guests[voters - 1].node_id, term: 2 });
    writeFileSync(mock + '.json.ops', '');
    const after = lab.run([...args, ...flags, '--after', receipt], env);
    assert.equal(after.status, 0, after.stderr);
    assert.deepEqual(JSON.parse(after.stdout).leader_change, {
      previous: report.raft_leader, current: { status: 'known', nodeId: controls.at(-1), term: 2 },
      changed: voters > 1,
    });
    assert.deepEqual(JSON.parse(after.stdout).renewal_pins.prepared, []);
    assert.doesNotMatch(read(mock + '.json.ops'), /^renewal-restart /m);
    assert.doesNotMatch(read(mock + '.json.ops'), /^(stage|install|offer|join|grant-control|membership) /m);
  });
}

test('phase1 deploy refuses a voter count outside one to four before any guest command', t => {
  const { lab, args, env } = deployFixture(t);
  for (const flags of [['--voters=0'], ['--voters=5'], ['--voters=two'], ['--voters=2', '--voters=3']]) {
    const result = lab.run([...args, ...flags], env);
    assert.equal(result.status, 2, flags.join(' '));
    assert.match(result.stderr, /voters/);
  }
  for (const flags of [['--voters=5'], ['--voters=1', 'cvl-lab-c1'], ['--voters']]) {
    assert.equal(lab.run(['reset', '--confirm', ...flags], env).status, 2, flags.join(' '));
  }
  assert.ok(!lab.calls().includes('shell'));
});

test('phase1 deploy never drops a deployed voter outside the requested topology', t => {
  const seed = '10000000-0000-0000-0000-000000000001';
  const third = '10000000-0000-0000-0000-000000000003';
  const changes = /^(stage|install|offer|join|grant-control|membership|mesh|operator) /m;

  // A running spare that holds a deployment stops the command before any change.
  let { lab, args, env, model, save, mock } = deployFixture(t, false, { voters: 2, spares: ['cvl-lab-c3', 'cvl-lab-c4'] });
  save({ ...model, heldSpares: ['cvl-lab-c4'] });
  assertDeployRefused(lab, args, env, /cvl-lab-c4 holds a lab deployment outside the 2-voter topology/);
  assert.doesNotMatch(read(mock + '.json.ops'), changes);
  assert.ok(!existsSync(lab.path('phase1-recovery-key.txt')));

  // A spare slot that exists must be running and owned so it can be checked.
  writeFileSync(lab.path('cvl-lab-c3', '.test-status'), 'Stopped\n');
  assertDeployRefused(lab, args, env, /requires a running guest.*cvl-lab-c3/);
  unlinkSync(lab.path('cvl-lab-c3', '.test-status'));
  const owner = lab.path('cvl-lab-c3', '.canaveral-lab-owner');
  writeFileSync(owner, read(owner).replace('role control', 'role host'));
  assertDeployRefused(lab, args, env, /invalid phase1 profile, role or ownership.*cvl-lab-c3/);

  // A voter whose slot is gone is still in the roster: refuse to transition it away.
  ({ lab, args, env, model, save, mock } = deployFixture(t, false, { voters: 2 }));
  model.nodes[seed] = { id: seed, active: true, control: true, replicated: true };
  model.nodes[third] = { id: third, active: true, control: true, replicated: true };
  model.voterSets = [[seed, third]];
  save(model);
  assertDeployRefused(lab, args, env, /1 control or enrolled node\(s\) outside the 2-voter topology/);
  assert.doesNotMatch(read(mock + '.json.ops'), /^(stage|install|offer|join|grant-control|membership|mesh) /m);

  // A provisioned mesh from another topology is refused before membership moves.
  delete model.nodes[third];
  model.voterSets = [[seed]];
  model.mesh = { 'cvl-lab-c1': ['198.18.124.2', '198.18.124.3', '198.18.124.5', '198.18.124.6'] };
  save(model);
  writeFileSync(mock + '.json.ops', '');
  assertDeployRefused(lab, args, env, /cvl-lab-c1: deployed with a different topology than 2 voters/);
  assert.doesNotMatch(read(mock + '.json.ops'), changes);

  // A receipt from another voter count cannot anchor a restart check.
  delete model.mesh;
  save(model);
  const result = lab.run(args, env);
  assert.equal(result.status, 0, result.stderr);
  const receipt = join(lab.root, 'previous.json');
  writeFileSync(receipt, JSON.stringify({ ...JSON.parse(result.stdout), voters: 3 }));
  assertDeployRefused(lab, [...args, '--after', receipt], env, /receipt does not match/);
});

test('phase1 reset with fewer voters resets only active slots and keeps the key for a held spare', t => {
  const { lab, env, save, model, mock } = deployFixture(t, false, { voters: 2, spares: ['cvl-lab-c3'] });
  const keyPath = lab.path('phase1-recovery-key.txt');
  const key = labRecoveryKey();
  writeFileSync(keyPath, key.text, { mode: 0o600 });
  const reset = (...flags) => {
    const result = lab.run(['reset', '--confirm', ...flags], env);
    return { ...result, receipt: result.stdout && JSON.parse(result.stdout) };
  };

  // The default four voters needs c4, which this lab never created.
  assert.match(reset().stderr, /not owned.*cvl-lab-c4/);

  save({ ...model, heldSpares: ['cvl-lab-c3'] });
  let result = reset('--voters=2');
  assert.equal(result.status, 1);
  assert.match(result.stderr, /cvl-lab-c3 holds a lab deployment outside the 2-voter topology/);
  assert.deepEqual(result.receipt, { status: 'reset_failed', voters: 2, guests: [], recovery_key: 'kept' });
  assert.equal(read(keyPath), key.text);
  assert.doesNotMatch(read(mock + '.json.ops'), /^reset /m);

  save(model);
  result = reset('--voters=2');
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.receipt.status, 'reset');
  assert.equal(result.receipt.voters, 2);
  assert.deepEqual(result.receipt.guests.map(({ guest }) => guest),
    ['cvl-lab-c1', 'cvl-lab-c2', 'cvl-lab-h1', 'cvl-lab-h2']);
  assert.ok(result.receipt.guests.every(guest => guest.installer_purged));
  assert.deepEqual(result.receipt.spares, [{ guest: 'cvl-lab-c3', vacant: true }]);
  assert.equal(result.receipt.recovery_key, 'removed');
  assert.ok(!existsSync(keyPath));
  assert.doesNotMatch(read(mock + '.json.ops'), /^reset cvl-lab-c3$/m);
});

test('phase1 guest keeps slot endpoints, reports spare vacancy and checks mesh topology and pings', t => {
  const spare = privilegedDeployFixture(t, 'c3');
  assert.match(spare.run('vacant', [], undefined, {}, 'a'.repeat(64), '198.18.124.4').stderr,
    /mesh endpoint differs from the slot/);
  let result = spare.run('vacant');
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(JSON.parse(result.stdout), { vacant: true });
  mkdirSync(spare.path('opt/canaveral-lab-managed'), { recursive: true });
  assert.deepEqual(JSON.parse(spare.run('vacant').stdout), { vacant: false });
  assert.match(spare.run('vacant', ['extra']).stderr, /only to a spare control slot/);

  const { lab, run, claim, path } = privilegedDeployFixture(t);
  assert.match(run('vacant').stderr, /only to a spare control slot/);
  lab.executable('systemctl', '#!/bin/sh\ncase "$1" in show) echo inactive ;; is-enabled) exit 1 ;; ' +
    '*) printf "%s\\n" "$*" >> "$LAB_GUEST/systemctl.log" ;; esac\n');
  claim();
  const scripts = { 'provision-linux.sh': '', 'linux-links.sh': '' };
  const mesh = peers => run('mesh', [], JSON.stringify({
    installation: 'installation', node: 'node', peers, scripts,
  }));
  for (const peers of [
    ['198.18.124.3=192.168.104.13', '198.18.124.5=192.168.104.14', '198.18.124.6=192.168.104.15'],
    ['198.18.124.5=192.168.104.14'],
    ['198.18.124.5=192.168.104.14', '198.18.124.6=192.168.104.14'],
    ['198.18.124.1=192.168.104.14', '198.18.124.5=192.168.104.15', '198.18.124.6=192.168.104.16'],
  ]) {
    assert.match(mesh(peers).stderr, /mesh peers do not form a lab topology/, peers.join(' '));
  }
  assert.ok(!existsSync(path('opt/canaveral-lab-managed/mesh.json')));
  const single = ['198.18.124.5=192.168.104.14', '198.18.124.6=192.168.104.15'];
  result = mesh(single);
  assert.equal(result.status, 0, result.stderr);
  assert.match(read(path('systemctl.log')), /^enable canaveral-lab-mesh.service$/m);
  const worker = read(path('etc/systemd/system/canaveral-lab-mesh.service'));
  // The core unit owns /run/canaveral-core/mesh.sock. A failed core
  // process must take the old listener down as well as an explicit stop.
  assert.match(worker, /^After=network-online\.target canaveral-core\.service$/m);
  assert.match(worker, /^BindsTo=canaveral-core\.service$/m);
  assert.match(worker, /^PartOf=canaveral-core\.service$/m);
  assert.match(worker, /^WantedBy=canaveral-core\.service$/m);
  result = run('inspect');
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(JSON.parse(result.stdout).mesh_endpoints, ['198.18.124.5', '198.18.124.6']);
  assert.match(mesh([...single, '198.18.124.2=192.168.104.12']).stderr, /topology differs from the deployed guest/);

  assert.match(run('ping', [], JSON.stringify(['fd00::5', 'fd00::6', 'fd00::2'])).stderr,
    /one overlay address per mesh peer/);
  assert.match(run('ping', [], JSON.stringify(['fd00::5', 'fd00::5'])).stderr, /one overlay address per mesh peer/);
  result = run('ping', [], JSON.stringify(['fd00::5', 'fd00::6']));
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(JSON.parse(result.stdout), { reachable: ['fd00::5', 'fd00::6'] });
});

for (const [cliPresent, mesh] of [[true, 'absent'], [false, 'absent'], [true, 'owned'], [true, 'mismatched']]) {
  const title = mesh === 'absent' ? `uses the owner pin with CLI present=${cliPresent}` : `checks the ${mesh} mesh marker`;
  test(`phase1 guest reset ${title}`, t => {
    const { run, claim, state, path } = privilegedDeployFixture(t);
    const reset = () => run('reset', [], undefined, {}, '0'.repeat(64));
    const installer = '#!/bin/sh\n[ "$*" = "uninstall --purge-all-state-without-confirmation" ] || exit 2\n' +
      'rm -rf "$LAB_GUEST/var/lib/canaveral-core"\n';
    const cli = 'verified operator binary';
    const manifest = JSON.stringify({ binaries: [
      { name: 'canaverald', sha256: stageHash(installer) },
      { name: 'canaveral', sha256: stageHash(cli) },
    ] });
    const pin = stageHash(manifest);
    const runtime = path('runtimes', pin);
    mkdirSync(runtime);
    writeFileSync(join(runtime, 'phase1.json'), manifest);
    writeFileSync(join(runtime, 'canaverald'), installer);
    mkdirSync(state, { recursive: true });
    assert.match(reset().stderr, /unmanaged installation/);
    claim(pin);
    const base = path('opt/canaveral-lab-managed');
    const installedCli = join(base, 'canaveral');
    writeFileSync(installedCli, 'foreign binary', { mode: 0o755 });
    assert.match(reset().stderr, /managed CLI digest differs/);
    writeFileSync(installedCli, cli);
    const leftover = join(base, '.build.leftover');
    mkdirSync(leftover);
    assert.match(reset().stderr, /unexpected content/);
    rmSync(leftover, { recursive: true });
    const owner = join(base, 'owner');
    const stamp = read(owner);
    writeFileSync(owner, stamp.replace('192.168.104.11', '192.168.104.12'));
    assert.match(reset().stderr, /owner or address differs/);
    writeFileSync(owner, stamp);
    writeFileSync(join(base, 'mesh.json'), '{}');
    const unit = path('etc/systemd/system/canaveral-lab-mesh.service');
    writeFileSync(unit, `ExecStart=/bin/bash ${base}/deploy.sh mesh-worker\n`);
    const systemctl = join(path('..'), 'bin/systemctl');
    writeFileSync(systemctl, '#!/bin/sh\nprintf "%s\\n" "$*" >> "$LAB_GUEST/systemctl.log"\n');
    writeFileSync(path('unrelated'), 'keep');
    if (!cliPresent) unlinkSync(installedCli);
    const meshFiles = [];
    if (mesh !== 'absent') {
      const installation = '10000000-0000-0000-0000-000000000001';
      const node = '10000000-0000-0000-0000-000000000002';
      const marker = path('run/canaveral-mesh/cvl-mesh');
      mkdirSync(dirname(marker), { recursive: true });
      const topology = { installation, node, endpoint: '198.18.124.1', peers: ['198.18.124.2=192.168.104.12'] };
      writeFileSync(join(base, 'mesh.json'), JSON.stringify(topology));
      writeFileSync(marker, mesh === 'owned' ? installation : node, { mode: 0o600 });
      meshFiles.push(join(base, 'provision-linux.sh'), join(base, 'linux-links.sh'));
      writeFileSync(meshFiles[1], '');
      writeFileSync(meshFiles[0], `#!/bin/bash
[ "$*" = "teardown --namespace cvl-mesh --host-link cvl-mesh-host --gateway 169.254.241.1 --installation ${installation} --node ${node} --endpoint 198.18.124.1 --peer 198.18.124.2=192.168.104.12" ] || exit 2
[ "$(cat "$LAB_GUEST/systemctl.log")" = "stop canaveral-lab-mesh.service" ] || exit 2
[ -d "$LAB_GUEST/var/lib/canaveral-core" ] || exit 2
[ "$(cat "${marker}")" = "${installation}" ] || { echo 'arguments differ from the owned topology' >&2; exit 1; }
rm "${marker}"
`);
      const stat = join(path('..'), 'bin/stat');
      writeFileSync(stat, read(stat).replace('echo 0:755', 'case "${*: -1}" in */canaveral-lab-managed|*/canaveral) echo 0:755;; *) echo 0:600;; esac'));
      if (mesh === 'mismatched') {
        assert.match(reset().stderr, /arguments differ from the owned topology/);
        assert.ok(existsSync(marker) && existsSync(base) && existsSync(state));
        return;
      }
    }
    const result = reset();
    assert.equal(result.status, 0, result.stderr);
    assert.deepEqual(JSON.parse(result.stdout).removed.sort(), [base, ...meshFiles, ...(cliPresent ? [installedCli] : []), join(base, 'owner'), join(base, 'mesh.json'), unit].sort());
    assert.equal(read(path('systemctl.log')), 'stop canaveral-lab-mesh.service\ndaemon-reload\n');
    assert.equal(read(path('unrelated')), 'keep');
    assert.ok(existsSync(runtime));
    assert.ok(!existsSync(base) && !existsSync(unit) && !existsSync(state));
    assert.deepEqual(JSON.parse(reset().stdout), { installer_purged: false, removed: [] });
  });

}

test('phase1 mesh worker publishes owned peer routes and reset forgets them after teardown', t => {
  const { lab, run, worker, claim, path } = privilegedDeployFixture(t);
  const installation = '10000000-0000-0000-0000-000000000001';
  const node = '10000000-0000-0000-0000-000000000002';
  const base = path('opt/canaveral-lab-managed');
  const marker = path('run/canaveral-mesh/cvl-mesh');
  const network = path('run/systemd/network/10-netplan-eth0.network');
  const routes = join(network + '.d', '90-cvl-peer-routes.conf');
  const manager = path('etc/systemd/networkd.conf.d/canaveral-mesh.conf');
  const uplink = path('etc/systemd/network/10-netplan-eth0.network.d/keep-dhcp.conf');
  const managed = '[Network]\nManageForeignRoutes=yes\nManageForeignRoutingPolicyRules=no\n';
  const topology = { installation, node, endpoint: '198.18.124.1',
    peers: ['198.18.124.5=192.168.104.15', '198.18.124.2=192.168.104.12'] };
  const owned = [`canaveral/${installation}/${node}`, 'cvl-mesh-host', '198.18.124.1', '169.254.241.1',
    '198.18.124.2=192.168.104.12', '198.18.124.5=192.168.104.15', ''].join('\n');
  const expected = `# canaveral-lab phase1 peer routes; owner canaveral/${installation}/${node}\n` +
    '[Route]\nDestination=198.18.124.2/32\nGateway=192.168.104.12\nProtocol=99\n' +
    '[Route]\nDestination=198.18.124.5/32\nGateway=192.168.104.15\nProtocol=99\n';

  const installer = '#!/bin/sh\n[ "$*" = "uninstall --purge-all-state-without-confirmation" ] || exit 2\n';
  const manifest = JSON.stringify({ binaries: [{ name: 'canaverald', sha256: stageHash(installer) }] });
  const pin = stageHash(manifest);
  mkdirSync(path('runtimes', pin));
  writeFileSync(path('runtimes', pin, 'phase1.json'), manifest);
  writeFileSync(path('runtimes', pin, 'canaverald'), installer);
  claim(pin);
  for (const file of [marker, network, manager, uplink, path('etc/canaveral-lab-guest')]) {
    mkdirSync(dirname(file), { recursive: true });
  }
  writeFileSync(network, '[Match]\nName=eth0\n');
  writeFileSync(path('etc/canaveral-lab-guest'), '');
  writeFileSync(uplink, '[Network]\nKeepConfiguration=dhcp\n');
  writeFileSync(join(base, 'mesh.json'), JSON.stringify(topology));
  writeFileSync(join(base, 'linux-links.sh'), '');
  writeFileSync(join(base, 'provision-linux.sh'), `#!/bin/bash
case $1 in
  prepare) ;;
  teardown) [[ -f "${routes}" ]] || exit 2; rm "${marker}" ;;
  *) exit 2 ;;
esac
`);
  writeFileSync(marker, owned);
  lab.executable('sysctl', '#!/bin/sh\n');
  lab.executable('mountpoint', '#!/bin/sh\n');
  lab.executable('ln', '#!/bin/sh\n[ "$1" = -T ] && shift\n[ ! -d "$2" ] && exec /bin/ln "$@"\n');
  const stat = join(lab.root, 'bin/stat');
  writeFileSync(stat, read(stat).replace('*) echo 0:755;; esac;;',
    '*/cvl-mesh|*/mesh.json|*/provision-linux.sh|*/linux-links.sh) echo 0:600;; ' +
    '*90-cvl-peer-routes.conf) echo 0:644;; *) echo 0:755;; esac;;'));

  // A guest without the current static settings gets no routes.
  writeFileSync(manager, '[Network]\nManageForeignRoutes=no\nManageForeignRoutingPolicyRules=no\n');
  let result = worker();
  assert.equal(result.status, 0, result.stderr);
  assert.ok(!existsSync(routes));
  writeFileSync(manager, managed);

  writeFileSync(marker, owned.replace('192.168.104.12', '192.168.104.13'));
  assert.match(worker().stderr, /require the owned mesh marker/);
  writeFileSync(marker, owned);
  lab.executable('networkctl', '#!/bin/sh\necho "Network File: /etc/systemd/network/shadow.network"\n');
  assert.match(worker().stderr, /eth0 network file changed/);
  lab.executable('networkctl', `#!/bin/sh
[ "$1" = status ] && echo "    Network File: ${network}"
`);
  const guestIp = read(join(lab.root, 'bin/ip'));
  const nextHop = result => lab.executable('ip', `#!/bin/sh
if [ "$1 $2 $3 $4" = "-j -4 route get" ]; then
  if [ "$5" = 192.168.104.15 ]; then echo '${JSON.stringify(result)}'; else echo '[{"dev":"eth0"}]'; fi
  exit 0
fi
${guestIp}
`);
  for (const route of [[], [{ dev: 'eth1' }], [{ dev: 'eth0', gateway: '192.168.104.2' }]]) {
    nextHop(route);
    assert.match(worker().stderr, /not directly reachable on eth0/);
    assert.ok(!existsSync(routes));
  }
  nextHop([{ dev: 'eth0' }]);
  for (const peer of ['198.18.124.2=192.168.104.12 x', '198.18.124.1=192.168.104.12']) {
    writeFileSync(join(base, 'mesh.json'), JSON.stringify({ ...topology, peers: [peer] }));
    assert.match(worker().stderr, /invalid mesh peer route topology/, peer);
  }
  assert.ok(!existsSync(routes));
  writeFileSync(join(base, 'mesh.json'), JSON.stringify(topology));

  result = worker();
  assert.equal(result.status, 0, result.stderr);
  assert.equal(read(routes), expected);
  assert.equal(statSync(routes).mode & 0o777, 0o644);
  assert.deepEqual(readdirSync(dirname(routes)), ['90-cvl-peer-routes.conf']);
  result = worker();
  assert.equal(result.status, 0, result.stderr);
  assert.equal(read(routes), expected);

  lab.executable('systemctl', '#!/bin/sh\nprintf "%s\\n" "$*" >> "$LAB_GUEST/systemctl.log"\n');
  lab.executable('networkctl', `#!/bin/sh
case $1 in
  status) echo "    Network File: ${network}"
    if [ -f "$LAB_GUEST/loaded" ]; then cat "$LAB_GUEST/loaded"; fi ;;
  reload)
    [ ! -f "${marker}" ] && [ ! -e "${routes}" ] && [ ! -f "$LAB_GUEST/fail-reload" ] || exit 1
    echo reload >> "$LAB_GUEST/reload.log"
    rm "$LAB_GUEST/loaded"
    ;;
  *) exit 2 ;;
esac
`);
  const reset = () => run('reset', [], undefined, {}, '0'.repeat(64));
  const foreign = () => {
    assert.match(worker().stderr, /refusing to replace foreign peer routes/);
    assert.match(reset().stderr, /reset refuses foreign peer routes/);
    assert.ok(existsSync(marker) && existsSync(base));
    assert.ok(!existsSync(path('systemctl.log')));
  };
  writeFileSync(routes, expected + '# edited\n');
  foreign();
  assert.equal(read(routes), expected + '# edited\n');
  unlinkSync(routes);
  writeFileSync(path('elsewhere'), expected);
  symlinkSync(path('elsewhere'), routes);
  foreign();
  assert.equal(read(path('elsewhere')), expected);
  unlinkSync(routes);
  writeFileSync(routes, expected, { mode: 0o644 });

  // A failed reload leaves the file gone but loaded; the retry reloads.
  writeFileSync(path('loaded'), `Network File: ${network}\n ${routes}\n`);
  writeFileSync(path('fail-reload'), '');
  assert.match(reset().stderr, /did not forget the peer routes/);
  assert.ok(!existsSync(routes) && !existsSync(marker) && existsSync(base));
  unlinkSync(path('fail-reload'));
  result = reset();
  assert.equal(result.status, 0, result.stderr);
  assert.equal(read(path('reload.log')), 'reload\n');
  assert.ok(!existsSync(base));
});

test('phase1 reset requires confirmation, the dedicated home, all six owned slots and the lifecycle lock', t => {
  const { lab, env, guests, mock } = deployFixture(t);
  const args = ['reset', '--confirm'];
  assert.match(lab.run(['reset'], env).stderr, /requires --confirm/);
  assert.match(lab.run(args).stderr, /requires the phase1 profile/);
  assert.match(lab.run([...args, 'cvl-lab-c5'], env).stderr, /requires --confirm/);
  const marker = lab.path('.canaveral-lab-home');
  writeFileSync(marker, '');
  assert.match(lab.run(args, env).stderr, /dedicated Lima home/);
  writeFileSync(marker, 'phase1\n');
  const lock = lab.path('.canaveral-lab-lock');
  mkdirSync(lock);
  assert.match(lab.run(args, env).stderr, /another lab lifecycle command is active/);
  rmSync(lock, { recursive: true });
  const owner = lab.path(guests.at(-1), '.canaveral-lab-owner');
  const stamp = read(owner);
  unlinkSync(owner);
  assert.match(lab.run(args, env).stderr, /not owned.*h2/);
  assert.ok(!existsSync(mock + '.json.ops'));
  writeFileSync(owner, stamp, { mode: 0o600 });

  const result = lab.run(args, env);
  assert.equal(result.status, 0, result.stderr);
  const receipt = JSON.parse(result.stdout);
  assert.equal(receipt.status, 'reset');
  assert.deepEqual(receipt.guests.map(({ guest }) => guest), guests);
  assert.ok(receipt.guests.every(guest => guest.installer_purged));
  assert.ok(!lab.calls().some(arg => ['start', 'stop', 'delete'].includes(arg)));
});

test('phase1 deploy resumes prepared learner and endpoint changes without preparing them again', t => {
  for (const kind of ['add_learner', 'update_endpoints']) {
    const { lab, args, env, model, save, mock } = deployFixture(t);
    save({ ...model, interrupt: kind });
    assertDeployRefused(lab, args, env, /membership: Guest transfer or verification failed/);
    assert.equal(JSON.parse(read(mock + '.json')).pending.kind, kind);
    writeFileSync(mock + '.json.ops', '');

    const result = lab.run(args, env);
    assert.equal(result.status, 0, result.stderr);
    assert.equal(JSON.parse(result.stdout).status, 'deployed');
    const operations = read(mock + '.json.ops');
    assert.match(operations, /membership cvl-lab-c1\napply\n/);
    assert.equal(operations.match(/\n(prepare|apply)\n/)?.[1], 'apply');
    assert.doesNotMatch(operations, /^endpoints cvl-lab-c2$/m);
    if (kind === 'update_endpoints') assert.doesNotMatch(operations, /^endpoints cvl-lab-c3$/m);
  }
});

test('phase1 deploy resumes with a new pinned runtime without replacing enrolled identities', t => {
  const { lab, args, env, model, save, mock } = deployFixture(t);
  const previousPin = 'b'.repeat(64);
  const learner = '10000000-0000-0000-0000-000000000002';
  model.nodes[model.leader] = { id: model.leader, active: true, control: true, replicated: true, previousPin };
  model.nodes[learner] = { id: learner, active: false, control: true, replicated: true, previousPin };
  model.learners.push(learner);
  save(model);
  const result = lab.run([...args, previousPin], env);
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(JSON.parse(result.stdout).guests.slice(0, 2).map(guest => guest.node_id),
    [model.leader, learner]);
  const operations = read(mock + '.json.ops');
  assert.match(operations, /install cvl-lab-c1\n/);
  assert.match(operations, /install cvl-lab-c2\n/);
  assert.doesNotMatch(operations, /^(stage|join) cvl-lab-c[12]$/m);
});

test('phase1 deploy refuses interrupted enrolment and an inactive seed that cannot be repaired', t => {
  const { lab, args, env, model, save, mock } = deployFixture(t);
  const other = '10000000-0000-0000-0000-000000000002';
  model.nodes[model.leader] = { id: model.leader, active: false, control: true, replicated: true };
  model.nodes[other] = { id: other, active: false, pending: true };
  save(model);
  assertDeployRefused(lab, args, env, /interrupted enrolment needs its original offer/);
  assert.doesNotMatch(read(mock + '.json.ops'), /^install /m);

  delete model.nodes[other];
  save({ ...model, inactiveSeed: true });
  assertDeployRefused(lab, args, env, /seed service is inactive after repair/);
  assert.match(read(mock + '.json.ops'), /^install cvl-lab-c1$/m);

  save(model);
  const result = lab.run(args, env);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(JSON.parse(result.stdout).guests[0].node_id, model.leader);
});

test('phase1 deploy checks all six guests before reading staged files and refuses altered bytes', t => {
  const { lab, args, env, pin } = deployFixture(t);
  assert.match(lab.run(args).stderr, /requires the phase1 profile/);
  assert.match(lab.run([args[0], 'b'.repeat(64), args[2]], env).stderr, /builder pin/);
  const last = 'cvl-lab-h2';
  const patch = lab.path(last, '.test-patch');
  writeFileSync(patch, '.config.mounts = [{location:"~"}]');
  assert.match(lab.run(args, env).stderr, /altered guest configuration.*h2/);
  unlinkSync(patch);
  const owner = lab.path(last, '.canaveral-lab-owner');
  const stamp = read(owner);
  unlinkSync(owner);
  assert.match(lab.run(args, env).stderr, /not owned.*h2/);
  assert.ok(!lab.calls().includes('shell'));
  writeFileSync(owner, stamp, { mode: 0o600 });
  const binary = lab.path(last, 'runtimes', pin, 'canaverald');
  const changed = readFileSync(binary);
  changed[0] ^= 1;
  writeFileSync(binary, changed);
  const result = lab.run(args, env);
  assert.equal(result.status, 1);
  assert.equal(result.stdout, '');
  assert.match(result.stderr, /digest mismatch for canaverald[\s\S]+cvl-lab-h2/);
  assert.ok(!existsSync(lab.path('.canaveral-lab-lock')));
});

// Makes every bounded wait give up after its first check.
function expiringClock(lab) {
  const clock = join(lab.root, 'clock.mjs');
  writeFileSync(clock, 'let tick = 0; performance.now = () => tick += 120001;\n');
  return clock;
}

// A deployed installation: every slot enrolled and active, the voters
// settled, and each control holding the renewal pin it applied.
function settledRenewalModel(model) {
  for (const guest of model.guests) {
    const control = guest.startsWith('cvl-lab-c');
    const slot = ['c1', 'c2', 'c3', 'c4', 'h1', 'h2'].indexOf(guest.slice('cvl-lab-'.length));
    const id = `10000000-0000-0000-0000-00000000000${slot + 1}`;
    model.nodes[id] = {
      id, active: true, control, replicated: control, ordinaryRenewal: control, pin: control ? 'applied' : null,
    };
  }
  model.voterSets = [Object.values(model.nodes).filter(node => node.control).map(node => node.id)];
  return model;
}

const nodeOf = slot => `10000000-0000-0000-0000-00000000000${slot}`;

test('phase1 deploy requires the settled renewal pin on every voter and restarts unpinned followers only on request', t => {
  const { lab, args, env, mock, model, save } = deployFixture(t);
  // As formed: the seed pinned at bootstrap, and c2 to c4 started as learners.
  settledRenewalModel(model);
  for (const slot of [2, 3, 4]) model.nodes[nodeOf(slot)].pin = null;
  save({ ...model, protectedHostFailover: true });
  const flags = ['--ordinary-renewal', '--protected-host-failover'];
  assertDeployRefused(lab, [...args, ...flags], env, new RegExp(
    'Renewal pins are missing on cvl-lab-c2, cvl-lab-c3, cvl-lab-c4 for the settled roster revision ' +
    '\\(term 1 index \\d+\\)\\. [\\s\\S]*Deploy restarted nothing\\. [\\s\\S]*--prepare-renewal-pins[\\s\\S]*' +
    'tools/lab/lab run cvl-lab-c4 --root -- systemctl restart canaveral-core\\.service\\.'));
  assert.doesNotMatch(read(mock + '.json.ops'), /^renewal-restart /m);

  // After its restart each voter is briefly inactive, then pins at startup.
  save({ ...JSON.parse(read(mock + '.json')), restartWarmup: 1 });
  writeFileSync(mock + '.json.ops', '');
  const result = lab.run([...args, ...flags, '--prepare-renewal-pins'], env);
  assert.equal(result.status, 0, result.stderr);
  const report = JSON.parse(result.stdout);
  const { term, index, leader } = report.roster.membership;
  assert.deepEqual(report.renewal_pins, {
    revision: { term, index, leader }, prepared: ['cvl-lab-c2', 'cvl-lab-c3', 'cvl-lab-c4'],
    voters: report.guests.slice(0, 4).map(guest => ({
      guest: guest.guest, node_id: guest.node_id, revision: { term, index, leader }, membership_changed: false,
    })),
  });
  const operations = read(mock + '.json.ops');
  assert.deepEqual(operations.match(/^renewal-restart .*$/gm),
    ['renewal-restart cvl-lab-c2', 'renewal-restart cvl-lab-c3', 'renewal-restart cvl-lab-c4']);
  // One voter at a time: each is active and pinned again before the next.
  assert.match(operations, /^renewal-restart cvl-lab-c2\n(?:.*\n)*?status cvl-lab-c2\n(?:.*\n)*?status cvl-lab-c2\n(?:.*\n)*?renewal-restart cvl-lab-c3\n/m);
  assert.doesNotMatch(operations, /^(stage|install|offer|join|grant-control|membership) /m);

  // A prepared deployment passes without the flag and without a restart.
  writeFileSync(mock + '.json.ops', '');
  const again = lab.run([...args, ...flags], env);
  assert.equal(again.status, 0, again.stderr);
  assert.deepEqual(JSON.parse(again.stdout).renewal_pins.prepared, []);
  assert.doesNotMatch(read(mock + '.json.ops'), /^(renewal-restart|install|membership) /m);
});

test('phase1 deploy waits briefly for a voter to apply the settled roster and refuses lasting pin differences', t => {
  const { lab, args, env, mock, model, save } = deployFixture(t);
  const flags = ['--ordinary-renewal', '--prepare-renewal-pins'];
  // c3 reports the previous revision to the service check and to the first
  // pin read, as a replica that applies the settled roster late.
  save({ ...settledRenewalModel(model), stalePinReads: { 'cvl-lab-c3': 2 } });
  const delayed = lab.run([...args, ...flags], env);
  assert.equal(delayed.status, 0, delayed.stderr);
  assert.deepEqual(JSON.parse(delayed.stdout).renewal_pins.prepared, []);
  assert.match(read(mock + '.json.ops'), /^status cvl-lab-c3\n(?:.*\n)*?status cvl-lab-c3\n(?:.*\n)*?status cvl-lab-c3\n/m);

  const current = JSON.parse(read(mock + '.json'));
  delete current.stalePinReads;
  const revision = { term: 1, index: current.index, leader: nodeOf(1) };
  for (const [pin, state] of [
    [{ revision: { ...revision, index: revision.index - 1 }, membershipChanged: false }, 'an earlier roster revision'],
    [{ revision: { ...revision, index: revision.index + 1 }, membershipChanged: false }, 'a different roster revision'],
    [{ revision: { ...revision, leader: nodeOf(3) }, membershipChanged: false }, 'a different roster revision'],
    [{ revision, membershipChanged: true }, 'a latched membership refusal'],
    [{ revision: { term: 1 }, membershipChanged: false }, 'an invalid pin report'],
  ]) {
    current.nodes[nodeOf(3)].pin = pin;
    save(current);
    writeFileSync(mock + '.json.ops', '');
    assertDeployRefused(lab, [...args, ...flags], { ...env, NODE_OPTIONS: `--import=${expiringClock(lab)}` },
      new RegExp(`Renewal pins do not match the settled roster revision \\(term 1 index ${revision.index}\\): ` +
        `cvl-lab-c3: ${state}\\. A pin and a latched refusal survive a restart, so deploy restarted nothing\\.`));
    assert.doesNotMatch(read(mock + '.json.ops'), /^renewal-restart /m);
  }
});

test('phase1 deploy never restarts an unpinned leader or a settled two-voter set and stops when membership moves', t => {
  {
    const { lab, args, env, mock, model, save } = deployFixture(t);
    settledRenewalModel(model);
    model.nodes[nodeOf(2)].pin = null;
    model.nodes[nodeOf(3)].pin = null;
    save({ ...model, leader: nodeOf(2) });
    const flags = ['--ordinary-renewal', '--prepare-renewal-pins'];
    assertDeployRefused(lab, [...args, '--ordinary-renewal'], env,
      /Renewal pins are missing on cvl-lab-c2, cvl-lab-c3 [\s\S]* keep quorum, except cvl-lab-c2, which leads the control set, or restart/);
    assertDeployRefused(lab, [...args, ...flags], env,
      /cvl-lab-c2 has no renewal pin and leads the control set\. Deploy restarted nothing/);
    assert.doesNotMatch(read(mock + '.json.ops'), /^renewal-restart /m);

    // A membership change during preparation stops before the next voter.
    save({ ...JSON.parse(read(mock + '.json')), leader: nodeOf(1), restartChangesMembership: true });
    writeFileSync(mock + '.json.ops', '');
    assertDeployRefused(lab, [...args, ...flags], env, /control membership changed after the roster check/);
    assert.deepEqual(read(mock + '.json.ops').match(/^renewal-restart .*$/gm), ['renewal-restart cvl-lab-c2']);
  }
  {
    const { lab, args, env, mock, model, save } = deployFixture(t, false, { voters: 2 });
    settledRenewalModel(model);
    model.nodes[nodeOf(2)].pin = null;
    save(model);
    const skipped = lab.run([...args, '--ordinary-renewal'], env);
    assert.equal(skipped.status, 1);
    assert.match(skipped.stderr, /Restarting a voter would interrupt quorum/);
    assert.match(skipped.stderr, /run cvl-lab-c2 --root -- systemctl restart canaveral-core\.service/);
    assert.doesNotMatch(skipped.stderr, /Rerun the same deploy|--prepare-renewal-pins/);
    assertDeployRefused(lab, [...args, '--ordinary-renewal', '--prepare-renewal-pins'], env,
      /Restarting cvl-lab-c2 would leave the 2-voter control set without quorum, and that set was settled before this deploy\. Deploy restarted nothing/);
    assert.doesNotMatch(read(mock + '.json.ops'), /^renewal-restart /m);
  }
});

test('phase1 deploy after a restart gives the voters a bounded chance to report the higher term', t => {
  const { lab, args: command, env, mock, model, save } = deployFixture(t);
  save(settledRenewalModel(model));
  const args = [...command, '--ordinary-renewal'];
  const first = lab.run(args, env);
  assert.equal(first.status, 0, first.stderr);
  const receipt = join(lab.root, 'previous-deploy.json');
  writeFileSync(receipt, first.stdout);
  // Each voter first reports the term from before the restart.
  save({ ...JSON.parse(read(mock + '.json')), leader: nodeOf(2), term: 2, lagTerm: { leader: nodeOf(1), term: 1, reads: 1 } });
  const after = lab.run([...args, '--after', receipt], env);
  assert.equal(after.status, 0, after.stderr);
  assert.deepEqual(JSON.parse(after.stdout).leader_change,
    { previous: JSON.parse(first.stdout).raft_leader, current: { status: 'known', nodeId: nodeOf(2), term: 2 }, changed: true });

  // A term that stays old still fails, naming what each voter reports.
  save({ ...JSON.parse(read(mock + '.json')), lagTerm: { leader: nodeOf(1), term: 1, reads: 1000 } });
  assertDeployRefused(lab, [...args, '--after', receipt], { ...env, NODE_OPTIONS: `--import=${expiringClock(lab)}` },
    /term did not rise above the previous deployment receipt \(term 1\) on every voter\. Last observation: cvl-lab-c1: term 1 led by cvl-lab-c1; cvl-lab-c2: term 1 led by cvl-lab-c1; cvl-lab-c3: term 1 led by cvl-lab-c1; cvl-lab-c4: term 1 led by cvl-lab-c1/);
});

function assertDeployRefused(lab, args, env, message) {
  const result = lab.run(args, env);
  assert.equal(result.status, 1, result.stderr);
  assert.equal(result.stdout, '');
  assert.match(result.stderr, message);
  assert.doesNotMatch(result.stderr, /cnv1\.|cnv_session_|session\.json/);
  assert.ok(!existsSync(lab.path('.canaveral-lab-lock')));
}

test('phase1 deploy refuses a different cluster or missing quorum before forming membership', t => {
  const { lab, args, env, model, save, mock } = deployFixture(t);
  model.nodes['10000000-0000-0000-0000-000000000001'] = { id: model.leader, active: true, control: true };
  const other = '10000000-0000-0000-0000-000000000002';
  model.nodes[other] = { id: other, active: true, control: true, foreign: true };
  save(model);
  assertDeployRefused(lab, args, env, /belongs to a different cluster/);
  delete model.nodes[other];
  save(model);
  const clock = join(lab.root, 'clock.mjs');
  writeFileSync(clock, 'let tick = 0; performance.now = () => tick += 120001;\n');
  assertDeployRefused(lab, args, { ...env, NODE_OPTIONS: `--import=${clock}`, LAB_TEST_DEPLOY_NO_QUORUM: '1' },
    /Could not confirm a control quorum/);
  assert.doesNotMatch(read(mock + '.json.ops'), /^(stage|install|offer|join|membership) /m);
});

test('phase1 deploy identifies a stalled guest and its missing mesh path without printing raw status', t => {
  const { lab, args, env, mock, model, save } = deployFixture(t);
  // Start with a settled roster. Only the final readiness poll should wait.
  for (const index of model.guests.keys()) {
    const id = `10000000-0000-0000-0000-00000000000${index + 1}`;
    model.nodes[id] = { id, active: true, control: index < 4, replicated: index < 4 };
  }
  model.voterSets = [Object.keys(model.nodes).slice(0, 4)];
  save(model);
  const clock = join(lab.root, 'clock.mjs');
  writeFileSync(clock, 'let tick = 0; performance.now = () => tick += 120001;\n');
  assertDeployRefused(lab, args, {
    ...env, NODE_OPTIONS: `--import=${clock}`, LAB_TEST_DEPLOY_STALLED: 'cvl-lab-h2',
  }, /Last observation: cvl-lab-h2: open mesh gate, direct paths to cvl-lab-c1\s*$/);
  assert.doesNotMatch(read(mock + '.json.ops'), /^ping /m);
});

test('phase1 deploy refuses stopped, unready, non-loopback, wrong-role and missing guests', t => {
  const { lab, args, env } = deployFixture(t);
  const guest = 'cvl-lab-h2';
  const status = lab.path(guest, '.test-status');
  writeFileSync(status, 'Stopped\n');
  assertDeployRefused(lab, args, env, /requires a running guest.*h2/);
  unlinkSync(status);

  const state = lab.path(guest, '.canaveral-lab-state');
  writeFileSync(state, 'state provision-failed\n');
  assertDeployRefused(lab, args, env, /requires a provisioned, ready guest.*h2/);
  writeFileSync(state, 'state ready\n');

  const patch = lab.path(guest, '.test-patch');
  writeFileSync(patch, '.sshAddress = "192.0.2.1"');
  assertDeployRefused(lab, args, env, /requires a running guest with loopback SSH.*h2/);
  unlinkSync(patch);

  const owner = lab.path(guest, '.canaveral-lab-owner');
  writeFileSync(owner, read(owner).replace('role host', 'role control'));
  assertDeployRefused(lab, args, env, /invalid phase1 profile, role or ownership.*h2/);

  rmSync(lab.path(guest), { recursive: true });
  assertDeployRefused(lab, args, env, /instance is not owned.*h2/);
  assert.ok(!lab.calls().includes('shell'));
});

test('phase1 deploy refuses a staged runtime directory with unsafe permissions or a symlink', t => {
  const { lab, args, env, pin } = deployFixture(t);
  const runtime = lab.path('cvl-lab-c1', 'runtimes', pin);
  chmodSync(runtime, 0o755);
  assertDeployRefused(lab, args, env, /expected a private staged runtime[\s\S]+cvl-lab-c1/);

  chmodSync(runtime, 0o700);
  const moved = runtime + '.moved';
  renameSync(runtime, moved);
  symlinkSync(moved, runtime);
  assertDeployRefused(lab, args, env, /expected a private staged runtime[\s\S]+cvl-lab-c1/);
});

test('phase1 deploy stops at the first guest transfer failure and releases the lifecycle lock', t => {
  const { lab, args, env } = deployFixture(t);
  assertDeployRefused(lab, args, { ...env, LAB_TEST_FAIL: 'deploy-cvl-lab-c2' },
    /cvl-lab-c2: inspect: Guest transfer or verification failed/);
  const calls = lab.calls();
  const guests = calls.flatMap((arg, index) => arg === 'phase1-deploy-guest' ? [calls[index - 4]] : []);
  assert.deepEqual(guests, ['cvl-lab-c1', 'cvl-lab-c2']);
});

test('phase1 builder pins the artifacts and refuses a different source, missing probe or absent fault hooks', t => {
  const lab = fixture(t);
  linuxStageTools(lab);
  const scripts = stageScripts();
  const plainDaemon = scripts[0];
  const daemon = plainDaemon.toString().replace('case "$1" in',
    'case "$1" in serve) test "$2" = --help && echo --loss-timing-lab ;;');
  scripts[0] = Buffer.from(daemon + '# lab dropped outbound Raft request\n# canaveral::lab_sleep_evidence\n');
  const build = phase1Build(scripts);
  const source = join(lab.root, 'checkout');
  mkdirSync(join(source, 'src/core/api'), { recursive: true });
  mkdirSync(join(source, 'tools/lab'), { recursive: true });
  const builder = join(source, 'tools/lab/build-phase1.sh');
  copyFileSync(new URL('./build-phase1.sh', import.meta.url), builder);
  writeFileSync(join(source, 'src/core/api/openapi.json'), 'api\n');
  scripts.forEach((bytes, i) => writeFileSync(join(source, stageNames[i]), bytes, { mode: 0o755 }));
  const { openapi_sha256, ...release } = build;
  writeFileSync(join(source, 'release-build.json'), stageJson({ ...release, binaries: build.binaries.slice(0, 2) }));
  lab.executable('git', '#!/bin/sh\ncase "$1" in rev-parse) echo ' + stageCommit + ' ;; status) exit 0 ;; *) exit 2 ;; esac\n');
  // Write a local fixture file. This test never invokes the real Cargo toolchain.
  writeFileSync(join(lab.root, 'bin', 'cargo'), `#!/bin/bash
set -eu
out="$CARGO_TARGET_DIR/release"
mkdir -p "$out/examples"
case "$1" in
  build)
    if [[ " $* " == *' -p canaverald '* ]]; then
      [[ " $* " == *' --features lab-raft-faults,lab-sleep-rehearsal '* ]] || exit 2
    fi
    cp canaverald canaveral "$out"
    cp qemu-helper "$out/examples" ;;
  test)
    [[ " $* " == *' --no-run '* && " $* " == *' --message-format=json,json-render-diagnostics '* ]] || exit 2
    if [[ " $* " == *' -p canaverald '* ]]; then
      [[ " $* " == *' --features native-host-fixture '* && " $* " == *' --bin canaverald '* ]] || exit 2
      jq -cn --arg exe "$out/canaverald" '{reason:"compiler-artifact",target:{name:"canaverald",kind:["bin"]},profile:{test:false},executable:$exe}'
      jq -cn --arg exe "$PWD/vm-supervisor" '{reason:"compiler-artifact",target:{name:"canaverald",kind:["bin"]},profile:{test:true},executable:$exe}'
      exit
    fi
    cp qemu-native "$out"
    jq -cn --arg exe "$out/qemu-native" '{reason:"compiler-artifact",target:{name:"native",kind:["test"]},executable:$exe}' ;;
  *) exit 2 ;;
esac
`, { mode: 0o755 });
  lab.executable('node', `#!/bin/bash
[[ $1 == tools/release/cli.mjs && $2 == describe && $3 == --build && $5 == --target && $6 == linux-arm64 ]] || exit 2
cp release-build.json "$4/build.json"
`);
  const run = (...args) => spawnSync('bash', [builder, ...args], {
    cwd: lab.root, encoding: 'utf8', env: { ...process.env, PATH: join(lab.root, 'bin') + ':' + process.env.PATH },
  });
  assert.match(run('b'.repeat(40)).stderr, /clean checkout/);
  for (const broken of [plainDaemon, daemon, scripts[0].toString().replace('--loss-timing-lab', '--other')]) {
    writeFileSync(join(source, 'canaverald'), broken);
    assert.match(run(stageCommit).stderr, /lacks the lab timing option or the Raft fault hook/);
  }
  writeFileSync(join(source, 'canaverald'), scripts[0].toString().replace('# canaveral::lab_sleep_evidence\n', ''));
  assert.match(run(stageCommit).stderr, /lacks the lab sleep rehearsal/);
  writeFileSync(join(source, 'canaverald'), scripts[0]);
  const result = run(stageCommit);
  assert.equal(result.status, 0, result.stderr);
  const dir = /^directory=(.*)$/m.exec(result.stdout)[1];
  const bytes = readFileSync(join(dir, 'phase1.json'));
  assert.deepEqual(bytes, stageJson(build));
  assert.ok(result.stdout.includes(stageHash(bytes)));
  const supervisor = join(source, 'vm-supervisor');
  writeFileSync(supervisor, '#!/bin/sh\necho other: test\n', { mode: 0o755 });
  assert.notEqual(run(stageCommit, '--supervised').status, 0);
  const script = Buffer.from(`#!/bin/sh
test "$*" = '--list --ignored --exact ${supervisorTest}' && echo '${supervisorTest}: test'
`);
  writeFileSync(supervisor, script);
  const full = run(stageCommit, '--supervised');
  assert.equal(full.status, 0, full.stderr);
  const fullDir = /^directory=(.*)$/m.exec(full.stdout)[1];
  assert.deepEqual(readFileSync(join(fullDir, 'phase1.json')), stageJson(phase1Build([...scripts, script])));
  assert.deepEqual(readFileSync(join(fullDir, 'vm-supervisor')), script);
  writeFileSync(supervisor, source);
  assert.match(run(stageCommit, '--supervised').stderr, /builder path/);
  assert.notEqual(run(stageCommit, '--unknown').status, 0);
  writeFileSync(join(source, 'qemu-native'), '#!/bin/sh\necho other: test\n');
  assert.notEqual(run(stageCommit).status, 0);
  writeFileSync(join(source, 'qemu-helper'), source);
  assert.match(run(stageCommit).stderr, /builder path/);
});

test('phase1 guest verifies all bytes before probing and publishes only a complete runtime', t => {
  const lab = fixture(t);
  linuxStageTools(lab);
  const receiver = readFileSync(new URL('./stage-guest.sh', import.meta.url), 'utf8');
  const files = stageScripts();
  const build = phase1Build(files);
  const runtimes = join(lab.root, 'runtimes');
  function run(record = build, change = bytes => bytes) {
    const manifest = stageJson(record);
    const parts = [manifest, ...files];
    return spawnSync('bash', ['-c', receiver, 'stage-guest', stageCommit, stageHash(manifest),
      ...parts.map(p => String(p.length))], {
      env: { ...process.env, PATH: join(lab.root, 'bin') + ':' + process.env.PATH },
      cwd: lab.root, input: change(Buffer.concat(parts)), encoding: 'utf8',
    });
  }
  assert.notEqual(run(build, bytes => bytes.subarray(0, -1)).status, 0);
  assert.notEqual(run(build, bytes => Buffer.concat([bytes, Buffer.from([0])])).status, 0);
  assert.match(run(build, bytes => { bytes[bytes.length - 1] ^= 1; return bytes; }).stderr, /SHA-256 mismatch for qemu-native/);
  assert.match(run({ ...build, openapi_sha256: 'b'.repeat(64) }).stderr, /SHA-256 mismatch/);
  assert.match(run({ ...build, state_format: { ...build.state_format, raft: 3 } }).stderr, /state-format-version/);
  assert.deepEqual(readdirSync(runtimes), []);
  const pin = stageHash(stageJson(build));
  for (let i = 0; i < 2; i++) {
    const result = run();
    assert.equal(result.status, 0, result.stderr);
    assert.equal(JSON.parse(result.stdout).build_sha256, pin);
    assert.deepEqual(readdirSync(runtimes), [pin]);
  }
  const binary = join(runtimes, pin, 'canaverald');
  writeFileSync(binary, 'different');
  assert.match(run().stderr, /published runtime differs/);
  assert.equal(read(binary), 'different');
  assert.deepEqual(readdirSync(runtimes), [pin]);
});

test('phase1 supervised staging verifies the optional fifth file and its ignored test on replay', t => {
  const { lab, dir, files, stage } = stageFixture(t);
  const fifth = phase1Elf('vm-supervisor');
  const record = phase1Build([...files, fifth]);
  writeFileSync(join(dir, 'vm-supervisor'), fifth);
  const reply = stage({}, stageJson(record));
  assert.equal(reply.status, 0, reply.stderr);
  assert.deepEqual(readFileSync(lab.archive), Buffer.concat([stageJson(record), ...files, fifth]));
  writeFileSync(join(dir, 'vm-supervisor'), phase1Elf('other'));
  assert.match(stage({}, stageJson(record)).stderr, /vm-supervisor differs/);
  record.binaries[4].name = 'other';
  assert.match(stage({}, stageJson(record)).stderr, /Expected vm-supervisor/);
  linuxStageTools(lab);
  const receiver = readFileSync(new URL('./stage-guest.sh', import.meta.url), 'utf8');
  const scripts = [...stageScripts(), Buffer.from(`#!/bin/sh
test "$*" = '--ignored --list --exact ${supervisorTest}' && echo '${supervisorTest}: test'
`)];
  const manifest = stageJson(phase1Build(scripts));
  const pin = stageHash(manifest);
  const run = (parts, description = manifest) => {
    const stream = [description, ...parts];
    return spawnSync('bash', ['-c', receiver, 'stage-guest', stageCommit, stageHash(description),
      ...stream.map(p => String(p.length))], {
      env: { ...process.env, PATH: join(lab.root, 'bin') + ':' + process.env.PATH },
      cwd: lab.root, input: Buffer.concat(stream), encoding: 'utf8',
    });
  };
  const corrupt = [...scripts.slice(0, 4), Buffer.alloc(scripts[4].length)];
  assert.match(run(corrupt).stderr, /SHA-256 mismatch for vm-supervisor/);
  const missing = [...scripts.slice(0, 4), Buffer.from('#!/bin/sh\necho other: test\n')];
  assert.match(run(missing, stageJson(phase1Build(missing))).stderr, /missing supervised/);
  assert.match(run(scripts.slice(0, 4)).stderr, /invalid phase1.json/);
  for (let i = 0; i < 2; i++) {
    const result = run(scripts);
    assert.equal(result.status, 0, result.stderr);
    assert.equal(JSON.parse(result.stdout).build_sha256, pin);
  }
  writeFileSync(join(lab.root, 'runtimes', pin, 'vm-supervisor'), 'changed');
  assert.match(run(scripts).stderr, /differs at vm-supervisor/);
});

// Header-only media fixtures. Neither the kernel nor the ELF runs in a test.
function probeInputs() {
  const kernel = Buffer.alloc(128);
  kernel.writeUInt32LE(0x644d5241, 56);
  kernel.writeBigUInt64LE(128n, 16);
  const busybox = Buffer.alloc(256);
  busybox.write('\x7fELF\x02\x01\x01', 'latin1');
  busybox.writeUInt16LE(2, 16);
  busybox.writeUInt16LE(183, 18);
  busybox.writeUInt32LE(1, 20);
  busybox.writeBigUInt64LE(192n, 24);
  busybox.writeBigUInt64LE(64n, 32);
  busybox.writeUInt16LE(64, 52);
  busybox.writeUInt16LE(56, 54);
  busybox.writeUInt16LE(1, 56);
  busybox.writeUInt32LE(1, 64);
  busybox.writeUInt32LE(5, 68);
  busybox.writeBigUInt64LE(256n, 96);
  busybox.writeBigUInt64LE(256n, 104);
  return { kernel, busybox };
}

test('phase1 boot media is reproducible with a serial userspace marker and static ARM64 inputs', () => {
  const { kernel, busybox } = probeInputs();
  const { marker, initrd } = bootMedia(kernel, busybox);
  assert.deepEqual(bootMedia(kernel, busybox), { marker, initrd });
  assert.equal(initrd.length % 512, 0);
  const listing = spawnSync('cpio', ['-it'], { input: initrd, encoding: 'utf8' });
  assert.equal(listing.status, 0, listing.stderr);
  assert.deepEqual(listing.stdout.trim().split('\n'), ['bin', 'bin/busybox', 'dev', 'dev/console', 'dev/null', 'init']);
  assert.ok(initrd.includes(busybox));
  assert.ok(initrd.includes('#!/bin/busybox sh\n'));
  assert.ok(initrd.includes(marker));
  assert.ok(initrd.includes('CANAVERAL_PHASE1_HEARTBEAT'));
  kernel[90] = 1;
  assert.notEqual(bootMedia(kernel, busybox).marker, marker);
  assert.throws(() => bootMedia(kernel.subarray(0, 64), busybox), /Image/);
  kernel[24] = 1;
  assert.throws(() => bootMedia(kernel, busybox), /Image/);
  kernel[24] = 0;
  for (const [at, value] of [[18, 62], [56, 255], [64, 3], [68, 0], [96, 1]]) {
    const bad = Buffer.from(busybox);
    bad[at] = value;
    assert.throws(() => bootMedia(kernel, bad), /BusyBox/);
  }
  busybox.writeUInt16LE(2, 56);
  busybox.writeUInt32LE(2, 120);
  busybox.writeBigUInt64LE(192n, 128);
  busybox.writeBigUInt64LE(32n, 152);
  busybox.writeBigUInt64LE(32n, 160);
  busybox.writeBigUInt64LE(1n, 192);
  assert.throws(() => bootMedia(kernel, busybox), /BusyBox/);
});

function probeFixture(t) {
  const { lab, dir, guest, manifest } = stageFixture(t);
  const { kernel, busybox } = probeInputs();
  const image = join(dir, 'Image');
  const tools = join(dir, 'busybox');
  writeFileSync(image, kernel);
  writeFileSync(tools, busybox);
  const args = ['boot-probe', guest, stageHash(manifest), image, stageHash(kernel), tools, stageHash(busybox)];
  const env = { ...phase1Env, LAB_TEST_INSTANCE_STATUS: 'Running' };
  return { lab, args, env, kernel, busybox, guest };
}

function moveFixture(t) {
  const { lab, args, env } = probeFixture(t);
  const files = supervisedNames.map(phase1Elf);
  const manifest = stageJson(phase1Build(files));
  const pin = stageHash(manifest);
  const control = 'cvl-lab-c1';
  const record = join(lab.root, 'phase1.json');
  writeFileSync(record, manifest);
  for (const guest of [control, 'cvl-lab-h2']) {
    const created = lab.run(['create', guest], phase1Env);
    assert.equal(created.status, 0, created.stderr);
  }
  for (const guest of [control, 'cvl-lab-h1', 'cvl-lab-h2']) {
    const dir = lab.path(guest, 'runtimes', pin);
    mkdirSync(dir, { recursive: true, mode: 0o700 });
    writeFileSync(join(dir, 'phase1.json'), manifest);
    files.forEach((bytes, i) => writeFileSync(join(dir, supervisedNames[i]), bytes));
  }
  const command = ['move-probe', control, pin, ...args.slice(3), record];
  env.LAB_TEST_MOVE = fileURLToPath(new URL('./move.stub.mjs', import.meta.url));
  env.NODE_OPTIONS = '--import=' + new URL('./phase1-evidence-host.stub.mjs', import.meta.url).href;
  const output = name => join(lab.root, name);
  const run = name => {
    rmSync(lab.path('source-clock-sampled'), { force: true });
    return lab.run([...command, output(name)], { ...env, LAB_TEST_MOVE_CASE: name });
  };
  return { lab, command, env, output, run };
}

test('phase1 move probe relays half-closes and binds all three receipts', t => {
  const { lab, run, output } = moveFixture(t);
  const result = run('complete');
  assert.equal(result.status, 0, result.stderr);
  const receipt = JSON.parse(result.stdout);
  assert.equal(receipt.commit, stageCommit);
  assert.equal(receipt.evidence.control.run, receipt.run);
  assert.deepEqual(receipt, JSON.parse(read(join(output('complete'), 'move.json'))));
  assert.deepEqual(receipt.guests, { control: 'cvl-lab-c1', source: 'cvl-lab-h1', destination: 'cvl-lab-h2' });
  assert.equal(receipt.evidence.source.first_sent_ns, '10000000000000001');
  assert.equal(receipt.evidence.destination.first_sent_ns, '900030000900');
  assert.equal(receipt.evidence.control.after_source_retirement.index, 67);
  assert.equal(receipt.evidence.destination.permit, '2');
  const cross = receipt.evidence.cross_guest_ordering;
  assert.equal(cross.status, 'pass');
  assert.ok(BigInt(cross.minimum_gap_ns) > 0n);
  assert.equal(cross.source_last_execution_by.boottime_ns, receipt.evidence.source.confirmed_ns);
  assert.equal(cross.destination_start_not_before.boottime_ns, receipt.evidence.destination.first_sent_ns);
  assert.equal(cross.calibrations.destination.permit.boottime_ns, '900020000000');
  for (const [role, guest] of Object.entries(receipt.guests)) {
    assert.equal(cross.calibrations[role].before.boot, receipt.workers[role].boot);
    assert.equal(cross.calibrations[role].after.boot, receipt.workers[role].boot);
    assert.deepEqual(cross.calibrations[role].before.discipline,
      { time_daemons: ['systemd-timesyncd'], tick_us: 10_000, frequency_scaled_ppm: -65_536 });
    assert.ok(existsSync(join(output('complete'), role + '.json')));
    assert.ok(!readdirSync(lab.path(guest)).some(name => name.startsWith('.move-')));
  }
  assert.notEqual(run('complete').status, 0);
  assert.ok(!existsSync(lab.path('.canaveral-lab-lock')));
});

test('phase1 move probe checks all slots and inputs before dispatch', t => {
  const { lab, command, env, output, run } = moveFixture(t);
  assert.match(lab.run([...command, output('other')], {}).stderr, /control slot/);
  assert.match(lab.run(['move-probe', 'cvl-lab-h1', ...command.slice(2), output('host')], env).stderr, /control slot/);
  assert.match(lab.run([...command, output('bad-pin')].map((s, i) => i === 2 ? '0'.repeat(64) : s), env).stderr, /builder pin/);
  for (const guest of [command[1], 'cvl-lab-h1', 'cvl-lab-h2']) {
    const patch = lab.path(guest, '.test-patch');
    writeFileSync(patch, '.sshAddress = "192.0.2.1"');
    assert.match(run('ssh').stderr, /loopback SSH/);
    writeFileSync(patch, '.cpus = 9');
    assert.match(run('altered').stderr, /altered guest/);
    unlinkSync(patch);
  }
  unlinkSync(lab.path('cvl-lab-h2', '.canaveral-lab-owner'));
  assert.match(run('unowned').stderr, /not owned/);
  assert.ok(!lab.calls().includes('/usr/bin/node'));
});

function assertMoveRejections(t, cases) {
  const { lab, output, run } = moveFixture(t);
  for (const [name, diagnostic] of cases) {
    const result = run(name);
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, diagnostic);
    assert.equal(result.stdout, '');
    assert.ok(!existsSync(join(output(name), 'move.json')));
    assert.ok(!existsSync(lab.path('.canaveral-lab-lock')));
  }
}

test('phase1 move probe rejects invalid ordering, identity, media and timing', t => {
  assertMoveRejections(t, ['crossed', 'order', 'media', 'late'].map(name => [name, /Invalid move evidence/]));
});

test('phase1 move probe rejects failed guests', t => {
  assertMoveRejections(t, [
    ['failure', /failed|refused/],
    ['missing', /failed|refused/],
    ['old', /cvl-lab-h2 failed preflight/],
  ]);
});

test('phase1 move probe stops the guest unit on interruption', async t => {
  const { lab, command, env, output } = moveFixture(t);
  const result = await lab.interrupt([...command, output('abort')], { ...env, LAB_TEST_MOVE_CASE: 'interrupt' });
  assert.notEqual(result.status, 0);
  assert.ok(!existsSync(lab.path('.canaveral-lab-lock')));
  assert.ok(!existsSync(join(output('abort'), 'move.json')));
  assert.match(read(lab.path('cvl-lab-c1', 'stop-request')), /^canaveral-lab-move-[-0-9a-f]{36}\.service$/);
});

test('phase1 move probe refuses overlapping cross-guest bounds and a changed boot', t => {
  const { lab, run, output } = moveFixture(t);
  const overlap = run('overlap');
  assert.notEqual(overlap.status, 0);
  assert.match(overlap.stderr, /cross-guest ordering inconclusive/);
  assert.equal(overlap.stdout, '');
  const report = JSON.parse(read(join(output('overlap'), 'move.json')));
  assert.equal(report.evidence.cross_guest_ordering.status, 'inconclusive');
  const reboot = run('reboot');
  assert.notEqual(reboot.status, 0);
  assert.match(reboot.stderr, /guest boot ID changed/);
  assert.ok(!existsSync(join(output('reboot'), 'move.json')));
  assert.ok(!existsSync(lab.path('.canaveral-lab-lock')));
});

test('phase1 move probe refuses unsupported guest clock settings', t => {
  const { lab, run, output } = moveFixture(t);
  for (const [scenario, error] of [
    ['chrony', /unsupported guest time daemon/],
    ['tick', /non-default guest clock tick/],
    ['fast-clock', /guest clock frequency exceeds 500 ppm/],
    ['slow-clock', /guest clock frequency exceeds 500 ppm/],
  ]) {
    const result = run(scenario);
    assert.notEqual(result.status, 0);
    assert.match(result.stderr, error);
    assert.ok(!existsSync(join(output(scenario), 'source.json')));
    assert.ok(!existsSync(join(output(scenario), 'move.json')));
  }
  assert.ok(!existsSync(lab.path('.canaveral-lab-lock')));
});

test('phase1 boot probe binds both host slots to the staged runtime and identical media', t => {
  const { lab, args, env, kernel, busybox } = probeFixture(t);
  const { initrd, marker } = bootMedia(kernel, busybox);
  const second = lab.run(['create', 'cvl-lab-h2'], phase1Env);
  assert.equal(second.status, 0, second.stderr);
  const ids = new Set();
  for (const guest of ['cvl-lab-h1', 'cvl-lab-h2']) {
    args[1] = guest;
    const run = lab.run(args, env);
    assert.equal(run.status, 0, run.stderr);
    const receipt = JSON.parse(run.stdout);
    assert.equal(receipt.guest, guest);
    assert.equal(receipt.build_sha256, args[2]);
    assert.equal(receipt.marker, marker);
    assert.equal(receipt.initrd_sha256, stageHash(initrd));
    assert.equal(receipt.busybox_sha256, stageHash(busybox));
    assert.equal(receipt.kernel_sha256, stageHash(kernel));
    assert.deepEqual(readFileSync(lab.archive), Buffer.concat([kernel, initrd]));
    ids.add(receipt.run_id);
  }
  assert.equal(ids.size, 2);
});

test('phase1 boot probe refuses altered hosts, media and stale receipts and handles cancellation', async t => {
  const { lab, args, env, guest } = probeFixture(t);
  const before = lab.calls().filter(c => c === 'shell').length;
  assert.match(lab.run(args).stderr, /phase1 host/);
  assert.match(lab.run(['boot-probe', 'cvl-lab-c1', ...args.slice(2)], env).stderr, /phase1 host/);
  assert.match(lab.run(args, phase1Env).stderr, /running guest/);
  const patch = lab.path(guest, '.test-patch');
  writeFileSync(patch, '.config.mounts = [{location:"~"}]');
  assert.match(lab.run(args, env).stderr, /altered guest/);
  unlinkSync(patch);
  for (const index of [4, 6]) {
    const altered = args.slice();
    altered[index] = 'a'.repeat(64);
    assert.match(lab.run(altered, env).stderr, /trusted input/);
  }
  assert.equal(lab.calls().filter(c => c === 'shell').length, before);
  for (const change of [{ run_id: 'old' }, { uid: 0 }, { finished: 1 }, { initrd_sha256: 'wrong' }]) {
    const result = lab.run(args, { ...env, LAB_TEST_BOOT_PATCH: JSON.stringify(change) });
    assert.match(result.stderr, /did not confirm/);
    assert.equal(result.stdout, '');
  }
  assert.match(lab.run(args, { ...env, LAB_TEST_FAIL: 'boot-probe' }).stderr, /transfer or verification failed/);
  const interrupted = await lab.interrupt(args, { ...env, LAB_TEST_HANG: 'boot-probe' });
  assert.equal(interrupted.status, 143, interrupted.stderr);
  assert.equal(existsSync(lab.path('.canaveral-lab-lock')), false);
  assert.equal(stateOf(lab.path(guest)), 'state ready');
  assert.ok(!lab.calls().includes('stop'));
});

const generation = '12af3e50-e164-4ecd-93a7-b20534bef083';
const observations = [
  `QEMU run ${generation} boot marker observed at boot-clock 10000001000000000 ns (first due 10000090000000000 ns)`,
  `run ${generation} first due 10000090000000000 ns, renewed request 10000012000000001 ns, renewed due 10000102000000001 ns`,
  `QEMU run ${generation} reported Running at boot-clock 10000090000000001 ns (first due 10000090000000000 ns, renewed due 10000102000000001 ns)`,
  `QEMU run ${generation} halt record observed at boot-clock 10000102000000001 ns (renewed completion bound 10000104200000001 ns); Stopped observed at 10000102000000003 ns`,
];

test('phase1 renewal probe binds the generation, times and test binaries to each owned host', async t => {
  const { lab, args, env } = probeFixture(t);
  const record = phase1Build(supervisedNames.map(phase1Elf));
  const manifest = join(lab.root, 'phase1.json');
  writeFileSync(manifest, stageJson(record));
  args[0] = 'renewal-probe';
  args[2] = stageHash(stageJson(record));
  args.push(manifest);
  const evidence = {
    result: supervisorTest + ' passed', observations,
    helper_sha256: record.binaries[2].sha256, supervisor_sha256: record.binaries[4].sha256,
  };
  env.LAB_TEST_RENEWAL_JSON = JSON.stringify(evidence);
  assert.match(lab.run(args.slice(0, -1), env).stderr, /phase1.json/);
  assert.match(lab.run([args[0], 'cvl-lab-c1', ...args.slice(2)], env).stderr, /phase1 host/);
  assert.match(lab.run(args, phase1Env).stderr, /running guest/);
  assert.match(lab.run([args[0], args[1], '0'.repeat(64), ...args.slice(3)], env).stderr, /builder pin/);
  const second = lab.run(['create', 'cvl-lab-h2'], phase1Env);
  assert.equal(second.status, 0, second.stderr);
  for (const host of ['cvl-lab-h1', 'cvl-lab-h2']) {
    args[1] = host;
    const result = lab.run(args, env);
    assert.equal(result.status, 0, result.stderr);
    const receipt = JSON.parse(result.stdout);
    assert.equal(receipt.guest, host);
    assert.equal(receipt.generation, generation);
    assert.equal(receipt.boot_clock_ns.renewed_sent, '10000012000000001');
    assert.equal(receipt.boot_clock_ns.running, '10000090000000001');
    assert.equal(receipt.supervisor_sha256, evidence.supervisor_sha256);
  }
  const changed = (i, from, to) => ({ observations: observations.map((line, j) => i === j ? line.replace(from, to) : line) });
  for (const patch of [
    { commit: 'b'.repeat(40) }, { helper_sha256: '0'.repeat(64) }, { supervisor_sha256: '0'.repeat(64) },
    { observations: observations.slice(1) }, { result: 'real_qemu_kvm_boot passed' },
    changed(3, generation, generation.replace('12af', 'ffaa')),
    changed(2, '10000090000000001', '10000090000000000'),
    changed(3, '10000102000000001', '10000102000000000'),
    changed(3, '10000102000000003', '10000104200000002'),
    changed(1, '10000012000000001', '10000012000000002'),
  ]) {
    const rejected = lab.run(args, { ...env, LAB_TEST_BOOT_PATCH: JSON.stringify(patch) });
    assert.notEqual(rejected.status, 0);
    assert.equal(rejected.stdout, '');
    assert.match(rejected.stderr, /did not confirm|Invalid supervised/);
  }
  const interrupted = await lab.interrupt(args, { ...env, LAB_TEST_HANG: 'renewal-probe' });
  assert.equal(interrupted.status, 143, interrupted.stderr);
  assert.equal(existsSync(lab.path('.canaveral-lab-lock')), false);
  assert.equal(stateOf(lab.path(args[1])), 'state ready');
});

test('phase1 maintenance probe takes only a fixed case on an owned host slot before any guest call', t => {
  const { lab, args, env } = probeFixture(t);
  const record = stageJson(phase1Build(supervisedNames.map(phase1Elf)));
  const manifest = join(lab.root, 'phase1.json');
  writeFileSync(manifest, record);
  const media = args.slice(3);
  const command = (host, ...rest) => ['maintenance-probe', host, stageHash(record), ...media, manifest, ...rest];
  const before = lab.calls().filter(c => c === 'shell').length;
  for (const rest of [[], ['renewal'], ['pre_ack'], ['Extension'], ['--ignored'], ['pre-ack', 'extension'],
    ['pre-ack', '--nocapture'], ['extension', '--exact'], ['session', '--nocapture']]) {
    const result = lab.run(command(args[1], ...rest), env);
    assert.equal(result.status, 2, rest.join(' '));
    assert.match(result.stderr, /maintenance-probe (requires the pinned phase1.json and CASE|CASE must be pre-ack, extension or session)/);
  }
  assert.match(lab.run(['maintenance-probe', args[1], stageHash(record), ...media, 'pre-ack'], env).stderr,
    /requires the pinned phase1.json/);
  assert.match(lab.run(command('cvl-lab-c1', 'pre-ack'), env).stderr, /phase1 host slot/);
  assert.match(lab.run(command(args[1], 'pre-ack'), { ...env, CANAVERAL_LAB_PROFILE: 'default' }).stderr, /phase1 host slot/);
  assert.match(lab.run(command(args[1], 'extension'), phase1Env).stderr, /running guest/);
  assert.match(lab.run(['maintenance-probe', args[1], '0'.repeat(64), ...media, manifest, 'extension'], env).stderr,
    /builder pin/);
  assert.equal(lab.calls().filter(c => c === 'shell').length, before);
  assert.deepEqual(labLocks(lab.home), []);
});

test('phase1 maintenance probe verifies all three receipts under the shared probe lock', t => {
  const { lab, args, env } = probeFixture(t);
  const record = phase1Build(supervisedNames.map(phase1Elf));
  const manifest = join(lab.root, 'phase1.json');
  writeFileSync(manifest, stageJson(record));
  const second = lab.run(['create', 'cvl-lab-h2'], phase1Env);
  assert.equal(second.status, 0, second.stderr);
  for (const [host, name] of [['cvl-lab-h1', 'pre-ack'], ['cvl-lab-h2', 'extension'], ['cvl-lab-h1', 'session']]) {
    const command = ['maintenance-probe', host, stageHash(stageJson(record)), ...args.slice(3), manifest, name];
    const reply = {
      case: name, result: maintenanceCases[name].test + ' passed', observations: maintenanceObservations[name],
      helper_sha256: record.binaries[2].sha256, supervisor_sha256: record.binaries[4].sha256,
      libtest: maintenanceLibtest(name),
    };
    const settings = { ...env, LAB_TEST_MAINTENANCE_JSON: JSON.stringify(reply) };
    const result = lab.run(command, settings);
    assert.equal(result.status, 0, result.stderr);
    const receipt = JSON.parse(result.stdout);
    assert.equal(receipt.kind, 'lab-maintenance-probe');
    assert.equal(receipt.case, name);
    assert.equal(receipt.guest, host);
    assert.equal(receipt.generation, name === 'session' ? undefined : maintenanceGeneration);
    if (name === 'session') assert.equal(receipt.shutdown_refusal, 'no_qualified_timing');
    assert.equal(receipt.supervisor_sha256, reply.supervisor_sha256);
    assert.equal(receipt.helper_sha256, reply.helper_sha256);
    assert.deepEqual(receipt.maintenance_boot_clock_ns, maintenanceEvidence(name, reply).maintenance_boot_clock_ns);
    assert.equal(Object.hasOwn(receipt, 'boot_clock_ns'), false);
    assert.deepEqual(labLocks(lab.home), []);
    for (const patch of [{ case: name === 'pre-ack' ? 'extension' : 'pre-ack' },
      { supervisor_sha256: '0'.repeat(64) }, { libtest: reply.libtest.slice(1) }]) {
      const bad = lab.run(command, { ...settings, LAB_TEST_BOOT_PATCH: JSON.stringify(patch) });
      assert.notEqual(bad.status, 0);
      assert.equal(bad.stdout, '');
      assert.deepEqual(labLocks(lab.home), []);
    }
  }
});

test('phase1 guest boot verifies streams and executables and requires one passing lifecycle', t => {
  const lab = fixture(t);
  linuxStageTools(lab);
  const bin = join(lab.root, 'bin');
  const stat = join(bin, 'stat');
  if (existsSync(stat)) renameSync(stat, stat + '-linux');
  lab.executable('stat', `#!/bin/bash
if [[ $* == '-c %u:%a /etc/canaveral-lab-guest' ]]; then echo 0:600; exit; fi
if [[ -x "$0-linux" ]]; then exec "$0-linux" "$@"; fi
exec /usr/bin/stat "$@"
`);
  lab.executable('id', '#!/bin/sh\necho 1001\n');
  lab.executable('uname', '#!/bin/sh\ncase "$1" in -s) echo Linux ;; -m) echo aarch64 ;; -r) echo 6.8.0 ;; esac\n');
  lab.executable('dpkg-query', '#!/bin/sh\necho 1:8.2.2+ds\n');
  // No real privilege change, service or VM. Exercise the exact argument
  // boundaries and clean environment delivered to the staged test program.
  lab.executable('sudo', `#!/bin/bash
set -eu
if [[ $1 == -n && $2 == systemctl && $3 == stop ]]; then echo "$4" >> stopped; exit; fi
[[ $1 == -n && $2 == systemd-run ]] || exit 2
mode=boot
limit=90s
if [[ " $* " == *'/vm-supervisor '* ]]; then
  mode=renewal
  limit=420s
  case " $* " in
    *'::process::pre_ack::'*|*'::maintenance::socket::kvm::'*) mode=maintenance ;;
    *'::process::extension::'*) mode=maintenance; limit=480s ;;
  esac
  [[ " $* " == *"BindPaths="*"/.$mode-"*":/tmp "* ]] || exit 5
  if [[ $BOOT_RESULT == retained ]]; then
    for arg; do
      if [[ \$arg == BindPaths=* ]]; then dir=\${arg#BindPaths=}; touch "\${dir%:/tmp}/state"; fi
    done
    exit 2
  fi
fi
for flag in --wait --collect --pipe --uid=1001 --gid=1001 SupplementaryGroups=kvm KillMode=control-group RuntimeMaxSec=$limit \
  --unit=canaveral-lab-$mode-${'1'.repeat(32)}.service /usr/bin/flock --nonblock --no-fork; do
  [[ " $* " == *" $flag "* ]] || exit 3
done
while [[ $1 != /usr/bin/env ]]; do shift; done
[[ $2 == -i ]] || exit 4
echo called >> calls
name=\${*: -4:1}
case $BOOT_RESULT in
  fail) exit 2 ;;
  empty) echo 'test result: ok. 0 passed; 0 failed; 0 ignored;'; exit ;;
  other) echo 'test another ... ok'; echo 'test result: ok. 1 passed; 0 failed; 0 ignored;'; exit ;;
  child) echo 'test ${supervisorTest} ... ok'; echo 'test result: ok. 1 passed; 0 failed; 0 ignored;'; exit ;;
  # A maintenance run whose relay child never started its test.
  maintenance-two) printf '%s\\n' "test $name ... " "test $name ... ok" 'test result: ok. 1 passed; 0 failed; 0 ignored;' \
    ok 'test result: ok. 1 passed; 0 failed; 0 ignored;'; exit ;;
esac
exec "$@"
`);
  const files = stageScripts();
  files[3] = Buffer.from(`#!/bin/bash
set -eu
[[ $* == '--ignored --exact real_qemu_kvm_boot --test-threads=1 --color never' && -z \${BOOT_RESULT:-} ]]
[[ -x $CNV_QEMU_HELPER && -f $CNV_QEMU_BASE && -s $CNV_QEMU_KERNEL && -s $CNV_QEMU_INITRD ]]
[[ $CNV_QEMU_CMDLINE == 'console=ttyAMA0 rdinit=/init panic=-1' ]]
grep -aFq "$CNV_QEMU_SERIAL_MARKER" "$CNV_QEMU_INITRD"
echo 'test real_qemu_kvm_boot ... ok'
echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'
`);
  const manifest = stageJson(phase1Build(files));
  const pin = stageHash(manifest);
  const runtime = join(lab.root, 'runtimes', pin);
  mkdirSync(runtime, { recursive: true, mode: 0o700 });
  writeFileSync(join(runtime, 'phase1.json'), manifest);
  files.forEach((bytes, i) => writeFileSync(join(runtime, stageNames[i]), bytes, { mode: 0o700 }));
  const { kernel, busybox } = probeInputs();
  const { initrd, marker } = bootMedia(kernel, busybox);
  const stream = Buffer.concat([kernel, initrd]);
  const args = ['1'.repeat(32), pin, stageHash(kernel), stageHash(initrd), stageHash(Buffer.alloc(1024 * 1024)), marker,
    String(kernel.length), String(initrd.length)];
  const script = readFileSync(new URL('./boot-guest.sh', import.meta.url), 'utf8');
  function run(input = stream, result = 'pass', params = args) {
    const reply = spawnSync('bash', ['-c', script, 'boot-guest', ...params], {
      env: { ...process.env, PATH: bin + ':' + process.env.PATH, BOOT_RESULT: result },
      cwd: lab.root, input, encoding: 'utf8',
    });
    assert.ok(!readdirSync(lab.root).some(name => name.startsWith('.boot.')));
    return reply;
  }
  assert.match(run(stream.subarray(0, -1)).stderr, /truncated/);
  assert.match(run(Buffer.concat([stream, kernel])).stderr, /unexpected bytes/);
  const corrupt = Buffer.from(stream);
  corrupt[kernel.length + 1] ^= 1;
  assert.match(run(corrupt).stderr, /digest mismatch/);
  for (const i of [2, 3]) {
    const binary = join(runtime, stageNames[i]);
    writeFileSync(binary, 'tampered');
    assert.match(run().stderr, /digest mismatch/);
    writeFileSync(binary, files[i]);
  }
  assert.equal(existsSync(join(lab.root, 'calls')), false);
  for (const result of ['fail', 'empty', 'other']) {
    const reply = run(stream, result);
    assert.notEqual(reply.status, 0);
    assert.equal(reply.stdout, '');
  }
  const reply = run();
  assert.equal(reply.status, 0, reply.stderr);
  assert.deepEqual(read(join(lab.root, 'calls')).trim().split('\n'), Array(4).fill('called'));
  assert.equal(read(join(lab.root, 'stopped')), 'canaveral-lab-boot-' + '1'.repeat(32) + '.service\n');
  const receipt = JSON.parse(reply.stdout);
  assert.equal(receipt.marker, marker);
  assert.equal(receipt.initrd_sha256, stageHash(initrd));
  assert.equal(receipt.uid, 1001);
  assert.equal(receipt.kernel_release, '6.8.0');
  assert.equal(receipt.qemu_package, '1:8.2.2+ds');
  assert.equal(receipt.commit, stageCommit);

  assert.notEqual(run(stream, 'pass', ['renewal', stageCommit, ...args]).status, 0);
  files.push(Buffer.from(`#!/bin/bash
set -eu
[[ $* == '--ignored --exact ${supervisorTest} --test-threads=1 --color never' && -z \${BOOT_RESULT:-} ]]
[[ -x $CNV_QEMU_HELPER && -f $CNV_QEMU_BASE && -s $CNV_QEMU_KERNEL && -s $CNV_QEMU_INITRD ]]
echo 'test ${supervisorTest} ... '
echo 'test ${supervisorTest} ... ok'
echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'
echo 'ok'
echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'
echo 'unrelated message' >&2
${observations.map(s => "echo '" + s + "' >&2").join('\n')}
`));
  const full = stageJson(phase1Build(files));
  const hash = stageHash(full);
  const dir = join(lab.root, 'runtimes', hash);
  mkdirSync(dir, { mode: 0o700 });
  writeFileSync(join(dir, 'phase1.json'), full);
  files.forEach((bytes, i) => writeFileSync(join(dir, supervisedNames[i]), bytes, { mode: 0o700 }));
  const params = ['renewal', stageCommit, args[0], hash, ...args.slice(2)];
  assert.match(run(stream, 'pass', ['renewal', 'b'.repeat(40), ...params.slice(2)]).stderr, /commit/);
  const success = run(stream, 'pass', params);
  assert.equal(success.status, 0, success.stderr);
  assert.deepEqual(JSON.parse(success.stdout).observations, observations);
  assert.equal(JSON.parse(success.stdout).supervisor_sha256, stageHash(files[4]));
  assert.match(run(stream, 'child', params).stderr, /child and parent/);
  assert.equal(readdirSync(lab.root).some(name => name.startsWith('.renewal-')), false);
  const failed = run(stream, 'retained', params);
  assert.notEqual(failed.status, 0);
  assert.match(failed.stderr, /retained private worker state/);
  const retained = readdirSync(lab.root).find(name => name.startsWith('.renewal-'));
  assert.ok(existsSync(join(lab.root, retained, 'state')));
  writeFileSync(join(dir, 'vm-supervisor'), 'changed');
  assert.match(run(stream, 'pass', params).stderr, /digest mismatch/);

  // The maintenance cases run the staged supervisor binary with only their
  // fixed test names. Only the two relay cases have child processes.
  const preAck = maintenanceCases['pre-ack'].test;
  const extension = maintenanceCases.extension.test;
  const maintenance = [...files.slice(0, 4), Buffer.from(`#!/bin/bash
set -eu
if [[ $1 == --nocapture ]]; then
  [[ $* == "--nocapture --ignored --exact ${maintenanceCases.session.test} --test-threads=1 --color never" ]]
  [[ -x $CNV_QEMU_HELPER && -f $CNV_QEMU_BASE && -s $CNV_QEMU_KERNEL && -s $CNV_QEMU_INITRD ]]
  echo 'test ${maintenanceCases.session.test} ... ok'
  echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 8 filtered out; finished in 121.90s'
  echo '${maintenanceObservations.session[0]}' >&2
  exit
fi
case $3 in
  ${preAck}) observations=pre-ack ;;
  ${extension}) observations=extension ;;
  *) exit 9 ;;
esac
[[ $* == "--ignored --exact $3 --test-threads=1 --color never" ]]
[[ -x $CNV_QEMU_HELPER && -f $CNV_QEMU_BASE && -s $CNV_QEMU_KERNEL && -s $CNV_QEMU_INITRD ]]
for _ in control supervisor relay; do printf '\\nrunning 1 test\\n%s' "test $3 ... "; done
printf 'ok\\n\\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 190.02s\\n\\n'
printf 'ok\\n\\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 9 filtered out; finished in 190.30s\\n'
echo 'private supervisor fixture at /tmp/cvl-vm-0' >&2
if [[ $observations == pre-ack ]]; then
${maintenanceObservations['pre-ack'].map(s => "  echo '" + s + "' >&2").join('\n')}
else
${maintenanceObservations.extension.map(s => "  echo '" + s + "' >&2").join('\n')}
fi
`)];
  const staged = stageJson(phase1Build(maintenance));
  const stagedHash = stageHash(staged);
  const stagedDir = join(lab.root, 'runtimes', stagedHash);
  mkdirSync(stagedDir, { mode: 0o700 });
  writeFileSync(join(stagedDir, 'phase1.json'), staged);
  maintenance.forEach((bytes, i) => writeFileSync(join(stagedDir, supervisedNames[i]), bytes, { mode: 0o700 }));
  const tail = [args[0], stagedHash, ...args.slice(2)];
  for (const kase of ['pre-ack', 'extension', 'session']) {
    const passed = run(stream, 'pass', ['maintenance', kase, stageCommit, ...tail]);
    assert.equal(passed.status, 0, passed.stderr);
    const reply = JSON.parse(passed.stdout);
    assert.equal(reply.case, kase);
    assert.equal(reply.result, maintenanceCases[kase].test + ' passed');
    assert.deepEqual(reply.observations, maintenanceObservations[kase]);
    assert.equal(reply.supervisor_sha256, stageHash(maintenance[4]));
    const verified = maintenanceEvidence(kase, reply);
    if (kase === 'session') assert.equal(verified.confirmations, 1);
    else assert.equal(verified.generation, maintenanceGeneration);
    for (const result of ['maintenance-two', 'child', 'empty', 'other']) {
      const failed = run(stream, result, ['maintenance', kase, stageCommit, ...tail]);
      assert.match(failed.stderr, kase === 'session' ? /expected one passing live session test/ :
        /expected passing supervisor child and Control tests/, result);
      assert.equal(failed.stdout, '');
    }
    assert.match(run(stream, 'pass', ['maintenance', kase, 'b'.repeat(40), ...tail]).stderr, /commit/);
  }
  for (const kase of ['renewal', 'pre_ack', '--ignored', '']) {
    assert.match(run(stream, 'pass', ['maintenance', kase, stageCommit, ...tail]).stderr, /unknown case/);
  }
  assert.equal(readdirSync(lab.root).some(name => name.startsWith('.maintenance-')), false);
});

const hostAgent = (pid, dir) => `${pid} /opt/homebrew/bin/limactl hostagent --pidfile ${dir}/ha.pid`;

test('phase1 is opt-in and creates only its six nested role slots', t => {
  const lab = fixture(t, { freshHome: true });
  const create = (name, env = {}, flags = []) => lab.run(['create', name, ...flags], { ...phase1Env, ...env });
  assert.match(create('cvl-lab-c1', { CANAVERAL_LAB_HOME: '' }).stderr, /explicit dedicated/);
  assert.match(create('cvl-lab-c1', {}, ['--no-nested']).stderr, /requires nested/);
  for (const name of ['cvl-lab-c0', 'cvl-lab-c5', 'cvl-lab-h3', 'cvl-lab-other']) {
    assert.match(create(name).stderr, /only cvl-lab-c1/);
  }
  assert.match(lab.run(['executor-native', 'cvl-lab-c1', '/unused', 'HEAD'], phase1Env).stderr, /prebuilt binaries/);
  assert.deepEqual(lab.calls(), []);
  assert.equal(existsSync(lab.home), false);
  for (const name of ['c1', 'c2', 'c3', 'h1', 'h2', 'c4']) {
    const guest = `cvl-lab-${name}`;
    const result = create(guest);
    assert.equal(result.status, 0, result.stderr);
    const cpus = name.startsWith('c') ? 1 : 2;
    assert.deepEqual(JSON.parse(read(lab.path(guest, '.test-shape'))), {
      cpus, memory: cpus * 2 * GiB, disk: 16 * GiB, nested: true,
    });
    const role = name.startsWith('c') ? 'control' : 'host';
    assert.ok(read(lab.path(guest, '.canaveral-lab-owner')).endsWith(`profile phase1\nnested true\nrole ${role}\n`));
    assert.equal(stateOf(lab.path(guest)), 'state ready');
  }
  assert.equal(read(lab.path('.canaveral-lab-home')), 'phase1\n');
  assert.equal(statSync(lab.home).mode & 0o777, 0o700);
  assert.equal(lab.calls().filter(call => call === '--nested-virt=true').length, 6);
  assert.equal(lab.calls().join(' ').match(/bash -s -- phase1/g)?.length, 6);
});

// Runs the phase1 profile with networkd's files under a temporary guest root.
// sudo runs only commands whose last argument is inside that root.
function phase1Provision(lab) {
  const guest = join(lab.root, 'guest');
  const calls = join(lab.root, 'runtime');
  const script = join(lab.root, 'provision-phase1.sh');
  writeFileSync(script, read(provisionScript).replaceAll(/\/(?:etc|run)\/systemd\//g, match => guest + match));
  const network = join(guest, 'run/systemd/network/10-netplan-eth0.network');
  mkdirSync(join(guest, 'run/systemd/network'), { recursive: true });
  mkdirSync(join(guest, 'etc/systemd'), { recursive: true });
  writeFileSync(network, '[Match]\nName=eth0\n');
  lab.executable('sudo', `#!/bin/bash
args="$*"
printf '%s\\n' "\${args//"$LAB_GUEST"/}" >> "$LAB_TEST_PROVISION"
[[ $1 != -n ]] || shift
case "\${*: -1}" in
  "$LAB_GUEST"/*)
    case "$1" in
      install|mktemp|tee|chmod|rm) exec "$@" ;;
      ln)
        [[ $2 == -T && $3 == "$LAB_GUEST"/* && $# == 4 ]] || exit 47
        # macOS ln lacks GNU -T. This fixture publishes files only.
        [[ ! -d $4 ]] || exit 47
        exec /bin/ln "$3" "$4" ;;
      *) exit 47 ;;
    esac ;;
esac
`);
  lab.executable('networkctl', `#!/bin/sh
printf 'networkctl %s\\n' "$*" >> "$LAB_TEST_PROVISION"
printf '             Link File: /usr/lib/systemd/network/99-default.link\\n'
printf '          Network File: %s\\n' "$LAB_TEST_NETWORK_FILE"
`);
  lab.executable('systemctl', '#!/bin/sh\nprintf "systemctl %s\\n" "$*" >> "$LAB_TEST_PROVISION"\nexit 47\n');
  lab.executable('ln', '#!/bin/sh\nprintf "ln %s\\n" "$*" >> "$LAB_TEST_PROVISION"\n');
  lab.executable('mkdir', '#!/bin/sh\nexit 0\n');
  lab.executable('curl', '#!/bin/sh\nexit 47\n');
  return {
    network,
    path: name => join(guest, 'etc/systemd', name),
    run(overrides) {
      rmSync(calls, { force: true });
      const result = spawnSync('bash', [script, 'phase1'], {
        env: {
          ...process.env, PATH: join(lab.root, 'bin') + ':' + process.env.PATH,
          LAB_GUEST: guest, LAB_TEST_PROVISION: calls, LAB_TEST_NETWORK_FILE: network, ...overrides,
        },
        encoding: 'utf8',
      });
      return { ...result, calls: existsSync(calls) ? read(calls) : '' };
    },
  };
}

test('phase1 provisions a runtime without downloading build tools', t => {
  const result = phase1Provision(fixture(t)).run();
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /runtime tools ready/);
  const commands = result.calls;
  for (const name of ['qemu-system-arm', 'qemu-utils', 'jq', 'nftables', 'iproute2', 'kmod', 'nodejs', 'adjtimex', 'procps']) {
    assert.ok(commands.split(/\s+/).includes(name));
  }
  assert.doesNotMatch(commands, /build-essential|pkg-config|git|sysctl/);
  assert.ok(commands.split('\n').includes('ln -sfn /usr/bin/node /opt/canaveral-lab/bin/node'));
  assert.match(commands, /install -m 0600 \/dev\/null \/etc\/canaveral-lab-guest/);
});

test('phase1 provisioning adds owned networkd drop-ins and refuses foreign files', t => {
  const manager = 'networkd.conf.d/canaveral-mesh.conf';
  const uplink = 'network/10-netplan-eth0.network.d/keep-dhcp.conf';
  const content = {
    [manager]: '[Network]\nManageForeignRoutes=yes\nManageForeignRoutingPolicyRules=no\n',
    [uplink]: '[Network]\nKeepConfiguration=dhcp\n',
  };
  const guest = () => phase1Provision(fixture(t));

  const fresh = guest();
  mkdirSync(fresh.path('networkd.conf.d'));
  writeFileSync(fresh.path('networkd.conf.d/foreign.conf'), 'foreign\n');
  // A pre-existing temporary-looking name is not owned by provisioning.
  symlinkSync('foreign.conf', fresh.path(manager + '.new'));
  const first = fresh.run();
  assert.equal(first.status, 0, first.stderr);
  for (const [name, expected] of Object.entries(content)) {
    assert.equal(read(fresh.path(name)), expected);
    assert.equal(statSync(fresh.path(name)).mode & 0o777, 0o644);
    assert.deepEqual(readdirSync(dirname(fresh.path(name))).filter(entry => entry.startsWith('.canaveral-mesh.')), []);
    if (name === manager) assert.equal(readlinkSync(fresh.path(name + '.new')), 'foreign.conf');
    else assert.ok(!existsSync(fresh.path(name + '.new')));
  }
  assert.equal(read(fresh.path('networkd.conf.d/foreign.conf')), 'foreign\n');
  assert.ok(first.calls.indexOf('keep-dhcp.conf') < first.calls.indexOf('apt-get'));
  // Activation is left to networkd's next start: nothing reloads or restarts.
  assert.deepEqual(first.calls.split('\n').filter(line => /^(?:networkctl|systemctl) /.test(line)),
    ['networkctl status eth0 --no-pager']);
  const again = fresh.run();
  assert.equal(again.status, 0, again.stderr);
  assert.doesNotMatch(again.calls, /canaveral-mesh\.conf|keep-dhcp\.conf/);

  const refused = (lab, pattern, overrides) => {
    const result = lab.run(overrides);
    assert.equal(result.status, 1, result.stderr);
    assert.match(result.stderr, pattern);
    assert.doesNotMatch(result.calls, /apt-get|canaveral-lab-guest|tee /);
  };
  for (const [name, other] of [[manager, uplink], [uplink, manager]]) {
    const foreign = guest();
    mkdirSync(dirname(foreign.path(name)), { recursive: true });
    writeFileSync(foreign.path(name), 'foreign\n');
    refused(foreign, /refusing to replace foreign/);
    assert.equal(read(foreign.path(name)), 'foreign\n');
    assert.ok(!existsSync(foreign.path(other)));
  }
  const linked = guest();
  mkdirSync(dirname(linked.path(uplink)), { recursive: true });
  symlinkSync('/dev/null', linked.path(uplink));
  refused(linked, /refusing to replace foreign/);
  assert.equal(readlinkSync(linked.path(uplink)), '/dev/null');
  assert.ok(!existsSync(linked.path(manager)));

  const overridden = guest();
  refused(overridden, /eth0 does not use the expected/, {
    LAB_TEST_NETWORK_FILE: overridden.path('network/10-netplan-eth0.network'),
  });
  const absent = guest();
  unlinkSync(absent.network);
  refused(absent, /eth0 does not use the expected/);
  for (const lab of [overridden, absent]) {
    assert.ok(!existsSync(lab.path(manager)) && !existsSync(lab.path(uplink)));
  }
});

test('phase1 reserves the full six guests from the first create', t => {
  const lab = fixture(t, { freshHome: true });
  const create = env => lab.run(['create', 'cvl-lab-c1'], { ...phase1Env, ...env });
  mkdirSync(lab.home, { mode: 0o700 });
  writeFileSync(lab.path('.foreign'), '');
  assert.match(create().stderr, /not a lab-owned Lima home/);
  unlinkSync(lab.path('.foreign'));
  assert.match(create({ LAB_TEST_CPUS: '11' }).stderr, /four logical CPUs/);
  assert.match(create({ LAB_TEST_CPUS: 'unknown' }).stderr, /cannot read the host logical CPU count/);
  assert.match(create({ LAB_TEST_MEMORY_BYTES: String(32 * GiB), LAB_TEST_MEMORY_FREE: '74' }).stderr, /need 24 GiB of free memory/);
  assert.match(create({ LAB_TEST_LOAD: '12' }).stderr, /load below 12/);
  assert.match(create({ LAB_TEST_FREE_KIB: String(146 * KiBPerGiB - 1) }).stderr, /146 GiB free/);
  assert.ok(!lab.calls().includes('create'));
  const result = create({ LAB_TEST_CPUS: '12', LAB_TEST_MEMORY_BYTES: String(32 * GiB), LAB_TEST_MEMORY_FREE: '75', LAB_TEST_LOAD: '11.99' });
  assert.equal(result.status, 0, result.stderr);
});

test('phase1 accounts for active role sizes and other Lima homes', t => {
  const lab = fixture(t, { freshHome: true });
  const control = 'cvl-lab-c1';
  const host = 'cvl-lab-h1';
  const create = (name, env = {}) => lab.run(['create', name], { ...phase1Env, ...env });
  for (const name of [control, host]) {
    const result = create(name);
    assert.equal(result.status, 0, result.stderr);
  }
  for (const name of [control, host]) {
    writeFileSync(lab.path(name, '.test-status'), 'Running');
  }
  const other = join(realpathSync(lab.root), 'other home', control);
  mkdirSync(other, { recursive: true, mode: 0o700 });
  writeFileSync(join(other, 'lima.yaml'), template);
  writeFileSync(join(other, '.test-status'), 'Running');
  copyFileSync(lab.path(control, '.test-shape'), join(other, '.test-shape'));
  const active = [
    hostAgent(51, realpathSync(lab.path(control))),
    hostAgent(52, realpathSync(lab.path(host))),
    hostAgent(53, other),
  ];
  const env = { LAB_TEST_PS: active.join('\n'), LAB_TEST_MEMORY_FREE: '50', LAB_TEST_CPUS: '13' };
  assert.match(create('cvl-lab-h2', { ...env, LAB_TEST_CPUS: '12' }).stderr, /four logical CPUs/);
  assert.match(create('cvl-lab-h2', { ...env, LAB_TEST_MEMORY_FREE: '49' }).stderr, /need 18 GiB of free memory/);
  const running = lab.calls().filter(call => call === 'start').length;
  const restart = lab.run(['start', host], { ...phase1Env, ...env });
  assert.equal(restart.status, 0, restart.stderr);
  assert.equal(lab.calls().filter(call => call === 'start').length, running);
  const result = create('cvl-lab-h2', env);
  assert.equal(result.status, 0, result.stderr);

  assert.match(create('cvl-lab-c2', { ...env, LAB_TEST_PS: active.slice(1).join('\n') }).stderr, /cannot verify the active phase1 Lima inventory/);
  assert.match(create('cvl-lab-c2', { ...env, LAB_TEST_PS: [...active, hostAgent(54, other)].join('\n') }).stderr, /cannot verify the active phase1 Lima inventory/);
  for (const patch of ['.memory = null', '.dir = "/wrong"', 'empty', '., .', '.cpus = -1', '.status = "Stopped"']) {
    writeFileSync(join(other, '.test-patch'), patch);
    assert.match(create('cvl-lab-c2', env).stderr, /cannot account for active host virtual machines/, patch);
  }
});

test('phase1 credits allocated disk blocks and refuses unreadable inventories', t => {
  const lab = fixture(t, { freshHome: true });
  const first = lab.run(['create', 'cvl-lab-c1'], phase1Env);
  assert.equal(first.status, 0, first.stderr);
  const create = env => lab.run(['create', 'cvl-lab-c2'], { ...phase1Env, ...env });
  for (const patch of [
    'empty', '., .', 'del(.cpus)', '.memory = 2', '.disk = 16',
    '.status = "Unknown"', '.dir = "/wrong"', 'del(.config.nestedVirtualization)',
  ]) {
    assert.match(create({ LAB_TEST_INVENTORY_PATCH: patch }).stderr, /phase1 Lima inventory/, patch);
  }
  assert.match(create({ LAB_TEST_FAIL: 'list' }).stderr, /cannot list Lima instances/);
  assert.match(create({ LAB_TEST_PS_STATUS: '2' }).stderr, /cannot account for active host virtual machines/);
  assert.match(create({ LAB_TEST_PS: '51 /tmp/CanaveralVMHelper' }).stderr, /cannot account for active host virtual machines/);
  const disk = lab.path('cvl-lab-c1', 'diffdisk');
  symlinkSync(lab.path('cvl-lab-c1', 'lima.yaml'), disk);
  assert.match(create().stderr, /cannot size the phase1 disk/);
  unlinkSync(disk);
  writeFileSync(disk, '');
  const secondLink = join(lab.root, 'linked-disk');
  linkSync(disk, secondLink);
  assert.match(create().stderr, /cannot size the phase1 disk/);
  unlinkSync(secondLink);
  lab.executable('du', `#!/bin/sh
[ -z "\${LAB_TEST_DU_FAILURE:-}" ] || exit 2
printf '%s\\t%s\\n' ${KiBPerGiB} "$2"
`);
  assert.match(create({ LAB_TEST_DU_FAILURE: '1' }).stderr, /cannot size the phase1 disk/);
  assert.match(create({ LAB_TEST_FREE_KIB: String(145 * KiBPerGiB - 1) }).stderr, /145 GiB free/);
  const result = create({ LAB_TEST_FREE_KIB: String(145 * KiBPerGiB) });
  assert.equal(result.status, 0, result.stderr);
});

test('phase1 keeps profiles separate and validates stored roles on restart', async t => {
  const legacy = fixture(t);
  for (const profile of ['default', 'cluster']) {
    const create = legacy.run(['create', 'cvl-lab-c1'], { CANAVERAL_LAB_PROFILE: profile });
    assert.equal(create.status, 0, create.stderr);
    const before = legacy.calls().length;
    assert.match(legacy.run(['create', 'cvl-lab-h1'], phase1Env).stderr, /fresh dedicated/);
    assert.equal(legacy.calls().length, before);
    assert.equal(legacy.run(['destroy', 'cvl-lab-c1'], { CANAVERAL_LAB_PROFILE: profile }).status, 0);
  }
  const lab = fixture(t, { freshHome: true });
  const name = 'cvl-lab-h1';
  const interrupted = await lab.interrupt(['create', name], { ...phase1Env, LAB_TEST_HANG: 'create' });
  assert.equal(interrupted.status, 143, interrupted.stderr);
  assert.match(read(lab.path('.canaveral-lab-pending', name)), /profile phase1\nnested true\nrole host\nstate interrupted/);
  const before = lab.calls().length;
  for (const profile of ['default', 'cluster']) {
    const env = { CANAVERAL_LAB_PROFILE: profile };
    for (const [verb, guest] of [['create', 'cvl-lab-c1'], ['start', name], ['clean', name]]) {
      assert.match(lab.run([verb, guest], env).stderr, /dedicated capacity profile/);
    }
  }
  assert.equal(lab.calls().length, before);
  const cleaned = lab.run(['clean', name], phase1Env);
  assert.equal(cleaned.status, 0, cleaned.stderr);
  const created = lab.run(['create', name], phase1Env);
  assert.equal(created.status, 0, created.stderr);
  const owner = lab.path(name, '.canaveral-lab-owner');
  const stamp = read(owner);
  for (const edited of [stamp.replace('role host', 'role control'), stamp.replace('phase1', 'default'), stamp.replace('nested true', 'nested false')]) {
    writeFileSync(owner, edited);
    assert.match(lab.run(['start', name], phase1Env).stderr, /invalid phase1 profile, role or ownership/);
    assert.match(lab.run(['create', 'cvl-lab-c1'], phase1Env).stderr, /invalid phase1 profile, role or ownership/);
  }
  writeFileSync(owner, stamp);
  writeFileSync(lab.path(name, '.test-patch'), '.config.nestedVirtualization = false');
  assert.match(lab.run(['start', name], phase1Env).stderr, /nested virtualisation/);
  assert.equal(stateOf(lab.path(name)), 'state config-refused');
  unlinkSync(lab.path(name, '.test-patch'));
  for (const verb of ['start', 'stop', 'destroy']) {
    const result = lab.run([verb, name], phase1Env);
    assert.equal(result.status, 0, result.stderr);
  }
});

test('cluster provisioning supplies network tools and persists IPv4 forwarding', t => {
  const lab = fixture(t);
  const provision = fileURLToPath(new URL('./provision.sh', import.meta.url));
  lab.executable('sudo', `#!/bin/bash
printf '%s\\n' "$@" >> "$LAB_TEST_PROVISION"
case "$2" in
  tee) cat >> "$LAB_TEST_PROVISION" ;;
  install) exit 47 ;;
esac
`);
  const provisionCalls = profile => {
    const calls = join(lab.root, profile);
    const result = spawnSync('bash', [provision, profile], {
      env: {
        ...process.env,
        PATH: `${join(lab.root, 'bin')}:${process.env.PATH}`,
        LAB_TEST_PROVISION: calls,
      },
      encoding: 'utf8',
    });
    assert.equal(result.status, 47, result.stderr);
    return readFileSync(calls, 'utf8').trim().split('\n');
  };
  const cluster = provisionCalls('cluster');
  const standard = provisionCalls('default');
  for (const name of ['iproute2', 'iputils-ping', 'kmod', 'nftables', 'tcpdump', 'wireguard-tools', 'xxd']) {
    assert.ok(cluster.includes(name));
    assert.ok(standard.includes(name));
  }
  for (const name of ['e2fsprogs', 'util-linux', 'conntrack', 'iputils-arping']) {
    assert.ok(cluster.includes(name));
    assert.ok(!standard.includes(name));
  }
  const sysctl = '/etc/sysctl.d/90-canaveral-lab-mesh.conf';
  const tee = cluster.indexOf('tee');
  assert.ok(tee >= 0);
  assert.deepEqual(cluster.slice(tee, tee + 3), ['tee', sysctl, 'net.ipv4.ip_forward = 1']);
  const apply = cluster.indexOf('sysctl');
  assert.ok(apply > tee);
  assert.deepEqual(cluster.slice(apply, apply + 3), ['sysctl', '-p', sysctl]);
  assert.ok(!standard.includes(sysctl));
  // Cluster guests keep the networkd restart rehearsal without the drop-ins.
  assert.doesNotMatch([...cluster, ...standard].join('\n'), /\/etc\/systemd\/network/);
});

test('HTTP forwarding uses only an owned guest and one foreground loopback tunnel', t => {
  const lab = fixture(t);
  const instance = lab.instance('cvl-lab-a');
  writeFileSync(join(instance, 'ssh.known_hosts'), '');
  writeFileSync(join(lab.root, 'identity'), '');
  lab.executable('limactl', `#!/bin/sh\njq -cn --arg identity "${join(lab.root, 'identity')}" --arg address "\${LAB_TEST_SSH_ADDRESS:-127.0.0.1}" '{status:"Running",sshAddress:$address,sshLocalPort:22022,IdentityFile:$identity,config:{user:{name:"guest"}}}'\n`);
  lab.executable('ssh', '#!/bin/sh\nprintf "%s\\0" ssh "$@" >> "$LAB_TEST_CALLS"\nexit 47\n');
  assert.equal(lab.run(['forward', 'cvl-lab-a', '0', '8080']).status, 2);
  assert.equal(lab.run(['forward', 'cvl-lab-a', '18080', '65536']).status, 2);
  assert.equal(lab.run(['forward', 'cvl-lab-foreign', '18080', '8080']).status, 1);
  const command = ['forward', 'cvl-lab-a', '18080', '8080'];
  assert.match(lab.run(command, { LAB_TEST_SSH_ADDRESS: '0.0.0.0' }).stderr, /loopback SSH/);
  assert.deepEqual(lab.calls(), []);
  assert.equal(lab.run(command).status, 47);
  const ssh = lab.calls();
  assert.deepEqual(ssh.slice(0, 5), ['ssh', '-F', '/dev/null', '-N', '-T']);
  assert.deepEqual(ssh.slice(-3), ['-L', '127.0.0.1:18080:127.0.0.1:8080', 'guest@127.0.0.1']);
  assert.ok(ssh.includes('ExitOnForwardFailure=yes'));
  assert.ok(ssh.includes('StrictHostKeyChecking=yes'));
  assert.ok(!ssh.includes('-f'));
});

test('runtime installation is sent only to an owned guest', t => {
  const lab = fixture(t);
  assert.equal(lab.run(['container-runtime', 'cvl-lab-foreign']).status, 1);
  assert.deepEqual(lab.calls(), []);
  lab.instance('cvl-lab-a');
  assert.equal(lab.run(['container-runtime', 'cvl-lab-a']).status, 0);
  assert.deepEqual(lab.calls(), ['--tty=false', 'shell', '--workdir', '/opt/canaveral-lab/source', 'cvl-lab-a', 'bash', '-s']);
});

test('run preserves arguments, stdout, stderr and the guest exit status', t => {
  const lab = fixture(t);
  lab.instance('cvl-lab-a');
  lab.instance('cvl-lab-b');
  const args = ['command', '--flag', "one 'argument'; $HOME", ''];
  for (const [name, options, entry] of [
    ['cvl-lab-a', [], ['env']],
    ['cvl-lab-b', ['--root'], ['sudo', '-n', '--', 'env']],
  ]) {
    const result = lab.run(['run', name, ...options, '--', ...args], { LAB_TEST_COMMAND_STATUS: '23' });
    assert.equal(result.status, 23);
    assert.equal(result.stdout, 'guest stdout\n');
    assert.equal(result.stderr, 'guest stderr\n');
    const calls = lab.calls();
    const envStart = calls.lastIndexOf(name) + 1;
    assert.deepEqual(calls.slice(envStart, envStart + entry.length), entry);
    assert.ok(calls.includes('CARGO_TARGET_DIR=/opt/canaveral-lab/target'));
    assert.deepEqual(calls.slice(-args.length), args);
  }
});

test('sync archives source edits without Git metadata or ignored build products', t => {
  const lab = fixture(t);
  lab.instance('cvl-lab-a');
  const worktree = join(lab.root, 'worktree with spaces');
  mkdirSync(worktree);
  assert.equal(spawnSync('git', ['init', '-q', worktree]).status, 0);
  writeFileSync(join(worktree, '.gitignore'), 'target/\n');
  writeFileSync(join(worktree, 'source file'), 'edited\n');
  mkdirSync(join(worktree, 'target'));
  writeFileSync(join(worktree, 'target', 'build-product'), 'omit\n');
  const synced = lab.run(['sync', 'cvl-lab-a', worktree]);
  assert.equal(synced.status, 0, synced.stderr);
  const members = spawnSync('tar', ['-tf', lab.archive], { encoding: 'utf8' });
  assert.equal(members.status, 0, members.stderr);
  assert.deepEqual(members.stdout.trim().split('\n').sort(), ['./.gitignore', './source file']);
});

// The paths each native suite needs from REF (invariant IV).
const suiteFiles = {
  'networks-native': {
    'rust-toolchain.toml': '', 'Cargo.lock': '',
    'src/core/networking/workloads/Cargo.toml': '[features]\nnative-fixture = []\n',
    'src/core/networking/workloads/tests/project_network_native.rs': '',
  },
  'mesh-native': {
    'rust-toolchain.toml': '', 'Cargo.lock': '', 'tools/ci/package-lock.json': '',
    'tools/ci/check-coverage.mjs': '', 'tools/ci/linux-mesh.coverage.mjs': '',
    'tools/ci/linux-mesh-fixture.test.mjs': '', 'tools/lab/mesh/test-linux.sh': '',
    'src/apps/daemon/tests/mesh_linux_wire.rs': '',
  },
  'executor-native': {
    'tools/ci/package-lock.json': '', 'tools/ci/host-executor-fixture.sh': '',
  },
};

function commitFixture(lab, files) {
  const worktree = join(lab.root, 'fixture source');
  rmSync(worktree, { recursive: true, force: true });
  mkdirSync(worktree);
  const git = (...args) => {
    const result = spawnSync('git', args, { cwd: worktree, encoding: 'utf8' });
    assert.equal(result.status, 0, result.stderr);
    return result.stdout.trim();
  };
  git('init', '-q');
  for (const [path, content] of Object.entries({ fixture: 'pinned\n', ...files })) {
    mkdirSync(join(worktree, path, '..'), { recursive: true });
    writeFileSync(join(worktree, path), content);
  }
  git('add', '.');
  const tree = git('write-tree');
  const ref = git('-c', 'user.name=Lab Fixture', '-c', 'user.email=lab@example.invalid',
    '-c', 'commit.gpgsign=false', 'commit-tree', tree, '-m', 'Fixture source');
  writeFileSync(join(worktree, 'fixture'), 'unsynced edit\n');
  return { worktree, ref };
}

function runPinnedFixture(t, verb, files = suiteFiles[verb]) {
  const lab = fixture(t);
  const name = 'cvl-lab-a';
  lab.instance(name);
  const { worktree, ref } = commitFixture(lab, files);
  const result = lab.run([verb, name, worktree, ref]);
  assert.equal(result.status, 0, result.stderr);
  const source = spawnSync('tar', ['-xOf', lab.archive, 'fixture'], { encoding: 'utf8' });
  assert.equal(source.status, 0, source.stderr);
  assert.equal(source.stdout, 'pinned\n');
  const calls = lab.calls();
  assert.deepEqual(calls.filter(arg => ['shell', 'start', 'stop'].includes(arg)), ['shell', 'shell']);
  assert.equal(calls[calls.lastIndexOf(name) + 1], 'env');
  return calls;
}

test('networks-native dispatches the packet fixture command to a pinned guest snapshot', t => {
  const calls = runPinnedFixture(t, 'networks-native');
  assert.deepEqual(calls.slice(calls.indexOf('CNV_NETWORK_FIXTURE=1')), [
    'CNV_NETWORK_FIXTURE=1', 'cargo', 'test', '-p', 'canaveral-network',
    '--features', 'native-fixture', '--test', 'project_network_native', '--locked',
  ]);
});

test('mesh-native dispatches the mesh wire job commands to a pinned guest snapshot', t => {
  const calls = runPinnedFixture(t, 'mesh-native');
  assert.deepEqual(calls.slice(-6, -4), ['bash', '-ec']);
  assert.deepEqual(calls.slice(-3), ['--', 'tools/ci', 'tools/lab/mesh']);
  assert.deepEqual(calls.at(-4).trim().split('\n').map(line => line.trim()), [
    'npm --prefix "$1" ci --ignore-scripts --no-audit --no-fund',
    'node --test "$1/linux-mesh-fixture.test.mjs"',
    'bash "$2/test-linux.sh"',
    'cargo test -p canaverald --locked --test mesh_linux_wire -- --ignored --nocapture',
    'node "$1/check-coverage.mjs" --job core/linux-mesh-wire',
  ]);
});

test('executor-native dispatches the enrolled host fixture command with guest scratch space', t => {
  const calls = runPinnedFixture(t, 'executor-native');
  assert.deepEqual(calls.slice(-5, -3), ['bash', '-ec']);
  assert.deepEqual(calls.slice(-2), ['--', 'tools/ci']);
  assert.deepEqual(calls.at(-3).trim().split('\n').map(line => line.trim()), [
    'npm --prefix "$1" ci --ignore-scripts --no-audit --no-fund',
    'scratch=$(mktemp -d)',
    'trap \'rmdir -- "$scratch"\' EXIT',
    'TMPDIR="$scratch" bash "$1/host-executor-fixture.sh"',
  ]);
});

test('native suites accept a Git snapshot from before the directory move', t => {
  for (const [verb, suffix] of [
    ['networks-native', ['--test', 'project_network_native', '--locked']],
    ['mesh-native', ['--', 'script/ci', 'script/mesh']],
    ['executor-native', ['--', 'script/ci']],
  ]) {
    const files = Object.fromEntries(Object.entries(suiteFiles[verb]).map(([path, text]) => [
      path.replace(/^tools\/ci\//, 'script/ci/')
        .replace(/^tools\/lab\/mesh\//, 'script/mesh/')
        .replace(/^src\/apps\/daemon\//, 'crates/canaverald/')
        .replace(/^src\/core\/networking\/workloads\//, 'crates/canaveral-network/'),
      text,
    ]));
    assert.deepEqual(runPinnedFixture(t, verb, files).slice(-suffix.length), suffix);
  }
});

// Invariant IV: a ref without a suite's files fails before the guest changes.
test('native suites refuse a ref that lacks their files before syncing', t => {
  const lab = fixture(t);
  lab.instance('cvl-lab-a');
  for (const [verb, files] of Object.entries(suiteFiles)) {
    const { worktree, ref } = commitFixture(lab, {});
    const result = lab.run([verb, 'cvl-lab-a', worktree, ref]);
    assert.equal(result.status, 1, verb);
    for (const path of Object.keys(files)) assert.ok(result.stderr.includes(path), `${verb}: ${path}`);
    assert.match(result.stderr, /Use a newer ref\. Nothing was synced/);
    const unknown = lab.run([verb, 'cvl-lab-a', worktree, 'no-such-ref']);
    assert.match(unknown.stderr, /cannot resolve REF/);
  }
  const { worktree, ref } = commitFixture(lab, {
    ...suiteFiles['networks-native'], 'src/core/networking/workloads/Cargo.toml': '[features]\n',
  });
  assert.match(lab.run(['networks-native', 'cvl-lab-a', worktree, ref]).stderr, /Cargo feature native-fixture/);
  assert.deepEqual(lab.calls(), []);
  assert.equal(existsSync(lab.archive), false);

  const guest = join(lab.root, 'guest source');
  mkdirSync(guest);
  lab.executable('uname', '#!/bin/sh\necho aarch64\n');
  lab.executable('curl', '#!/bin/sh\nprintf "%s\\0" curl "$@" >> "$LAB_TEST_CALLS"\nexit 1\n');
  const runtime = spawnSync('bash', [fileURLToPath(new URL('./container-runtime.sh', import.meta.url))], {
    cwd: guest, env: { ...process.env, PATH: `${join(lab.root, 'bin')}:${process.env.PATH}`, LAB_TEST_CALLS: join(lab.root, 'calls') }, encoding: 'utf8',
  });
  assert.equal(runtime.status, 1);
  assert.match(runtime.stderr, /lacks src\/core\/compute\/backends\/container\/runtime-pins\.json/);
  assert.deepEqual(lab.calls(), []);
});

test('runtime fixtures download from the pin file and refuse a wrong size or digest', t => {
  const lab = fixture(t);
  const source = path => fileURLToPath(new URL(`../../${path}`, import.meta.url));
  const pinPath = 'src/core/compute/backends/container/runtime-pins.json';
  const pins = JSON.parse(readFileSync(source(pinPath), 'utf8'));
  const guest = join(lab.root, 'guest');
  mkdirSync(join(guest, 'src/core/compute/backends/container'), { recursive: true });
  lab.executable('uname', '#!/bin/sh\necho aarch64\n');
  // macOS sha256sum cannot check a list on stdin; shasum can on both systems.
  lab.executable('sha256sum', '#!/bin/sh\nexec shasum -a 256 "$@"\n');
  // Records its arguments and writes four bytes in place of the release asset.
  lab.executable('curl', `#!/bin/bash
printf '%s\\0' "$@" > "$LAB_TEST_CALLS"
while [[ $1 != --output ]]; do shift; done
printf 'fake' > "$2"
`);
  const env = {
    ...process.env, PATH: `${join(lab.root, 'bin')}:${process.env.PATH}`,
    LAB_TEST_CALLS: join(lab.root, 'calls'), downloads: lab.root,
  };
  // The hosted fixture needs root, so run only its pin download function.
  const [hosted] = readFileSync(source('tools/ci/container-fixture.sh'), 'utf8')
    .match(/^pins=[\s\S]*?^}$/m);
  const scripts = [
    [source('tools/lab/container-runtime.sh')],
    ['-c', `set -euo pipefail\n${hosted}\nfetch_pin containerd`],
  ];
  const [containerd] = pins.aarch64;
  for (const args of scripts) {
    const run = pin => {
      writeFileSync(join(guest, pinPath), JSON.stringify({ ...pins, aarch64: [{ ...containerd, ...pin }] }));
      return spawnSync('bash', args, { cwd: guest, env, encoding: 'utf8' });
    };
    const sha256 = createHash('sha256').update('fake').digest('hex');
    // The digest matches, so only the pinned size can refuse this download.
    const size = run({ sha256 });
    assert.notEqual(size.status, 0);
    assert.ok(lab.calls().includes(containerd.url));
    assert.doesNotMatch(size.stdout, /containerd: /);
    const digest = run({ bytes: 4 });
    assert.notEqual(digest.status, 0);
    assert.match(digest.stdout, /containerd: FAILED/);
    assert.match(run({ bytes: 4, sha256 }).stdout, /containerd: OK/);
  }
});

test('project probe validates arguments before Lima and runs only in an owned guest', t => {
  const lab = fixture(t);
  const service = '0bed92ad-3c8b-41c8-a49d-1d723669b988';
  const namespace = `org-${'a'.repeat(32)}`;
  const help = lab.script('project-probe.sh', ['--help']);
  assert.equal(help.status, 0);
  assert.match(help.stdout, /Usage:.*SERVICE_ID/);
  for (const args of [
    [], ['cvl-lab-a', namespace], ['cvl-lab-a', 'org-A', service],
    ['cvl-lab-a', namespace, 'svc'], ['cvl-lab-a', namespace, service, '0'],
    ['cvl-lab-a', namespace, service, '3601'], ['cvl-lab-a', namespace, service, '5', '0'],
    ['cvl-lab-a', namespace, service, '5', '0.09'], ['cvl-lab-a', namespace, service, '5', '10.001'],
    ['cvl-lab-a', namespace, service, '5', '0.2500'], ['cvl-lab-a', namespace, service, '5', '.5'],
    ['cvl-lab-a', namespace, service, '5', '11'], ['cvl-lab-a', namespace, service, '5', '1', 'extra'],
    ['cvl-lab-', namespace, service],
  ]) {
    assert.equal(lab.script('project-probe.sh', args).status, 2, args.join(' '));
  }
  assert.equal(lab.script('project-probe.sh', ['cvl-lab-a', namespace, service], {
    CANAVERAL_LAB_CONTAINERD_SOCKET: 'relative.sock',
  }).status, 2);
  lab.instance('cvl-lab-foreign', 'foreign');
  const foreign = lab.script('project-probe.sh', ['cvl-lab-foreign', namespace, service]);
  assert.equal(foreign.status, 1);
  assert.match(foreign.stderr, /not owned/);
  assert.deepEqual(lab.calls(), []);
  lab.instance('cvl-lab-a');
  assert.equal(lab.script('project-probe.sh', ['cvl-lab-a', namespace, service, '3']).status, 0);
  const calls = lab.calls();
  const guest = calls.indexOf('cvl-lab-a');
  assert.deepEqual(calls.slice(guest + 1, guest + 4), ['sudo', '-n', '--']);
  assert.deepEqual(calls.slice(-9), ['bash', '-s', '--', namespace, service, '3', '3000',
    '/var/lib/canaveral-host/run/containerd.sock', '/opt/canaveral-container-runtime/bin/ctr']);
  for (const [queries, interval, milliseconds] of [['1200', '0.25', '250'], ['3600', '10', '10000'], ['1', '0.1', '100'], ['2', '08.5', '8500']]) {
    assert.equal(lab.script('project-probe.sh', ['cvl-lab-a', namespace, service, queries, interval]).status, 0);
    assert.deepEqual(lab.calls().slice(-6, -2), [namespace, service, queries, milliseconds]);
  }
});

test('HTTP capture requires DNS, GET and 200 and never overwrites evidence', t => {
  const lab = fixture(t);
  lab.executable('tcpdump', '#!/bin/sh\nprintf "%s\\n" "$LAB_TEST_DECODED"\n');
  const output = join(lab.root, 'evidence');
  const help = lab.script('capture-http.sh', ['--help']);
  assert.equal(help.status, 0);
  assert.match(help.stdout, /UDP 53/);
  for (const args of [
    [], ['cvl-lab-a', output], ['cvl-lab-a', output, '10.81.0.256'],
    ['cvl-lab-a', output, '10.81.0'], ['cvl-lab-a', output, '10.81.0.194', '9'],
    ['cvl-lab-a', output, '10.81.0.194', '601'], ['cvl-lab-a', '', '10.81.0.194'],
  ]) {
    assert.equal(lab.script('capture-http.sh', args).status, 2, args.join(' '));
  }
  assert.equal(existsSync(output), false);
  lab.instance('cvl-lab-foreign', 'foreign');
  assert.equal(lab.script('capture-http.sh', ['cvl-lab-foreign', join(lab.root, 'foreign'), '10.81.0.194']).status, 1);
  assert.deepEqual(lab.calls(), []);
  lab.instance('cvl-lab-a');
  const query = 'IP 10.81.0.195.40521 > 10.81.0.193.53: 38982+ A? svc-x.cnv. (62)';
  const answer = 'IP 10.81.0.193.53 > 10.81.0.195.40521: 38982* 1/0/0 A 10.81.0.194 (78)';
  const http = `${query}\n${answer}\nGET / HTTP/1.1\nHTTP/1.1 200 OK`;
  const dnsOnly = lab.script('capture-http.sh', ['cvl-lab-a', join(lab.root, 'dns-only'), '10.81.0.194', '30'], {
    LAB_TEST_DECODED: `${query}\n${answer}`,
  });
  assert.equal(dnsOnly.status, 1);
  assert.match(dnsOnly.stderr, /lacks: GET HTTP\/1\.1 200 OK/);
  assert.deepEqual(lab.calls().slice(-5), ['bash', '-s', '--', '10.81.0.194', '30']);
  const complete = lab.script('capture-http.sh', ['cvl-lab-a', output, '10.81.0.194'], { LAB_TEST_DECODED: http });
  assert.equal(complete.status, 0, complete.stderr);
  assert.match(complete.stdout, /HTTP\/1\.1 200 OK/);
  assert.equal(lab.calls().at(-1), '120');
  const before = lab.calls().length;
  const again = lab.script('capture-http.sh', ['cvl-lab-a', output, '10.81.0.194'], { LAB_TEST_DECODED: http });
  assert.equal(again.status, 1);
  assert.equal(lab.calls().length, before);
});

test('Apple rehearsal requires caller-provided signing before host operations', () => {
  const apple = fileURLToPath(new URL('./apple', import.meta.url));
  assert.match(spawnSync(apple, ['--help'], { encoding: 'utf8' }).stdout, /Usage:/);
  assert.equal(spawnSync(apple, [], { encoding: 'utf8' }).status, 2);
  const env = { ...process.env, CNV_APPLE_SIGN_IDENTITY: '' };
  const missing = spawnSync(apple, ['/missing', 'HEAD', '/missing'], { env, encoding: 'utf8' });
  assert.equal(missing.status, 1);
  assert.match(missing.stderr, /CNV_APPLE_SIGN_IDENTITY is required/);
  const adhoc = spawnSync(apple, ['/missing', 'HEAD', '/missing'], {
    env: { ...env, CNV_APPLE_SIGN_IDENTITY: '-' }, encoding: 'utf8',
  });
  assert.equal(adhoc.status, 1);
  assert.match(adhoc.stderr, /development signing identity is required/);
});

test('Apple rehearsal validates relay modes before signing', () => {
  const apple = fileURLToPath(new URL('./apple', import.meta.url));
  const env = { ...process.env, CNV_APPLE_SIGN_IDENTITY: '' };
  for (const mode of ['exchange', 'half-close', 'late-close', 'control', 'all']) {
    const result = spawnSync(apple, ['/missing', 'HEAD', '/missing', mode], { env, encoding: 'utf8' });
    assert.equal(result.status, 1);
    assert.match(result.stderr, /CNV_APPLE_SIGN_IDENTITY is required/);
  }
  const invalid = spawnSync(apple, ['/missing', 'HEAD', '/missing', 'invalid'], { env, encoding: 'utf8' });
  assert.equal(invalid.status, 2);
  assert.match(invalid.stderr, /exchange\|half-close\|late-close\|control\|all/);
});

test('Apple Linux boot names the executable init, vsock hook and echo helper in its overlay', () => {
  const runner = readFileSync(new URL('./apple-rehearsal.rs', import.meta.url), 'utf8');
  const script = readFileSync(new URL('./apple', import.meta.url), 'utf8');
  const init = runner.match(/\brdinit=(\/[^"\s]+)/)?.[1];
  assert.equal(init, '/cvl-lab-init');
  const hook = '/scripts/local-bottom/cvl-lab-vsock';
  const echo = '/cvl-lab-echo';
  for (const guestPath of [init, hook]) {
    assert.ok(script.includes(`cat > "$work/overlay${guestPath}" <<'GUEST'`));
  }
  assert.ok(script.includes(`chmod 0755 "$work/overlay${init}" "$work/overlay${hook}"`));
  assert.ok(script.includes(`\\n${hook}\\n' >> /scripts/local-bottom/ORDER`));
  assert.ok(script.includes(`-o "$work/overlay${echo}"`));
  assert.ok(script.includes(`\n${echo} </dev/null`));
});

test('Apple readiness requires root mount followed by guest userspace', () => {
  const rule = fileURLToPath(new URL('./apple-ready.awk', import.meta.url));
  const check = input => spawnSync('awk', ['-f', rule], { input, encoding: 'utf8' }).status;
  const mounted = '[1.467] EXT4-fs (vda1): mounted filesystem uuid ro\n';
  const systemd = '[1.535] systemd[1]: systemd 255.4 running in system mode\n';
  assert.equal(check(systemd + mounted), 1);
  assert.equal(check(mounted + 'Linux version 6.8\n'), 1);
  assert.equal(check(mounted + systemd), 0);
  assert.equal(check(mounted + 'CANAVERAL_LAB_GUEST_READY\n'), 0);
});

test('macOS rehearsal budgets the restore, guest disk and free-space floor', () => {
  const apple = fileURLToPath(new URL('./apple', import.meta.url));
  const plan = (free, restore) => spawnSync(apple, ['macos-plan', free, restore], { encoding: 'utf8' });
  assert.equal(plan('69206016', '0').status, 0);
  assert.equal(plan('69206016', '1').status, 1);
  assert.equal(plan('69206017', '1').status, 0);
  assert.equal(plan('69206017', '1025').status, 1);
  assert.equal(plan('69206018', '1025').status, 0);
  assert.match(plan('69206016', '3G').stderr, /plan expects free KiB and IPSW bytes/);
});

test('macOS split budget reserves the internal IPSW copy and the external floor', () => {
  const apple = fileURLToPath(new URL('./apple', import.meta.url));
  const plan = (internal, external) => spawnSync(apple, [
    'macos-split-plan', internal, external, '25595954706',
  ], { encoding: 'utf8' });
  assert.equal(plan('94202066', '147849216').status, 0);
  assert.match(plan('94202065', '147849216').stderr, /split disk budget/);
  assert.match(plan('94202066', '147849215').stderr, /split disk budget/);
});

test('macOS slot provisioning keeps the full supplied root inventory', (t) => {
  const root = mkdtempSync('/tmp/cvl-slot-roots-test.');
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const file = join(root, 'roots.json');
  const apple = fileURLToPath(new URL('./apple', import.meta.url));
  const run = join(root, 'run');
  const inventory = text => {
    writeFileSync(file, text, { mode: 0o600 });
    return spawnSync(apple, ['macos-slot-roots', file, run], { encoding: 'utf8' });
  };
  const merged = inventory(JSON.stringify({ roots: ['/other pool', '/older', run] }));
  assert.equal(merged.status, 0, merged.stderr);
  assert.deepEqual(JSON.parse(merged.stdout).roots, ['/older', '/other pool', run].sort());
  assert.deepEqual(JSON.parse(inventory('{"roots":[]}').stdout), { roots: [run] });
  assert.equal(inventory('{"roots":["relative"]}').status, 5);
  assert.equal(inventory('{"roots":["/valid",null]}').status, 5);
  assert.equal(inventory('{"roots":[]} {"roots":[]}').status, 5);
});

// The preflight runs against an owned temporary HOME, never the account's own.
function slotFixture(t) {
  const home = mkdtempSync('/tmp/cvl-slot-preflight-test.');
  const directory = join(home, '.canaveral-macos-slots');
  const anchors = `${directory}.ownership`;
  t.after(() => {
    for (const path of [directory, anchors]) {
      if (existsSync(path) && !lstatSync(path).isSymbolicLink()) chmodSync(path, 0o700);
    }
    rmSync(home, { recursive: true, force: true });
  });
  const id = n => n === 0 ? '00000000-0000-0000-0000-000000000000'
    : `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
  const record = {
    host: id(1), journalID: id(2), sequence: 3, boot: id(4), roots: ['/private-root-marker'], reservations: [],
  };
  const reservation = {
    run: { instance: { id: id(5), installation: id(6), ownership: id(7) }, generation: id(8) },
    session: { host: id(1), boot: id(4) }, directory: '/private-instance-marker', started: false,
  };
  const paths = {
    directory, anchors,
    journal: join(directory, 'slots.json'),
    anchor: join(anchors, 'owners.json'),
    lock: join(anchors, 'lock'),
  };
  const write = (path, value) => writeFileSync(path,
    typeof value === 'string' ? value : JSON.stringify(value), { mode: 0o600 });
  const reset = (value = record) => {
    for (const path of [directory, anchors]) {
      rmSync(path, { recursive: true, force: true });
      mkdirSync(path, { mode: 0o700 });
    }
    write(paths.journal, value);
    write(paths.anchor, value);
    write(paths.lock, '');
  };
  const host = fileURLToPath(new URL('./apple-host', import.meta.url));
  const run = (args = [], env = {}) => spawnSync(host, ['slot-preflight', ...args], {
    env: { PATH: process.env.PATH, HOME: home, ...env }, encoding: 'utf8',
  });
  // Every path, mode, link target and byte, to prove nothing was written.
  const snapshot = (path = home) => {
    const info = lstatSync(path);
    const entry = [path, info.mode, info.mtimeMs];
    if (info.isSymbolicLink()) return [entry];
    if (info.isFile()) return [[...entry, info.mode & 0o400 ? readFileSync(path, 'base64') : null]];
    if ((info.mode & 0o500) !== 0o500) return [entry];
    return [entry, ...readdirSync(path).sort().flatMap(name => snapshot(join(path, name)))];
  };
  const refused = message => {
    const before = snapshot();
    const result = run();
    assert.equal(result.status, 1, result.stdout + result.stderr);
    assert.match(result.stdout, message);
    assert.match(result.stdout, /not eligible for helper verification/);
    assert.doesNotMatch(result.stdout + result.stderr, /private-|00000000-|c(?:nv|vl)-slot-preflight/);
    assert.deepEqual(snapshot(), before);
    return result;
  };
  return { home, paths, record, reservation, id, write, reset, run, snapshot, refused };
}

test('macOS slot preflight accepts a matching empty record only for helper verification', (t) => {
  const slots = slotFixture(t);
  slots.reset();
  const before = slots.snapshot();
  const result = slots.run();
  assert.equal(result.status, 0, result.stdout + result.stderr);
  assert.match(result.stdout, /eligible for helper verification only/);
  assert.match(result.stdout, /Not checked: kernel watermark.*grants no admission/);
  assert.doesNotMatch(result.stdout + result.stderr, /private-|00000000-|c(?:nv|vl)-slot-preflight/);
  assert.deepEqual(slots.snapshot(), before);
  assert.equal(slots.run(['--repair']).status, 2);
  assert.equal(slots.run([], { HOME: 'relative' }).status, 2);
  assert.deepEqual(slots.snapshot(), before);
});

test('macOS slot preflight refuses legacy, disagreeing, invalid and reserved records', (t) => {
  const slots = slotFixture(t);
  const { paths, record, reservation, id, write, reset, refused } = slots;
  for (const field of ['journalID', 'boot']) {
    for (const value of [undefined, null, id(0)]) {
      reset({ ...record, [field]: value });
      const result = refused(/Anchor \(owners\.json\) is a legacy record/);
      assert.match(result.stdout, /Journal \(slots\.json\) is a legacy record/);
    }
  }
  reset({ ...record, reservations: [reservation] });
  refused(/Anchor \(owners\.json\) holds reservations/);
  for (const change of [{ sequence: 4 }, { roots: [] }, { boot: id(9) }, { journalID: id(9) }]) {
    reset();
    write(paths.journal, { ...record, ...change });
    refused(/Journal and anchor disagree/);
  }
  const invalid = [
    '', '{', '{}', '[]', 'private-marker', `${JSON.stringify(record)} {}`,
    { ...record, sequence: 0 }, { ...record, sequence: 1.5 }, { ...record, host: id(0) },
    { ...record, roots: null }, { ...record, reservations: null }, { ...record, reservations: [{}] },
    { ...record, reservations: [reservation, reservation, reservation] },
    { ...record, reservations: [{ ...reservation, session: { host: id(9), boot: id(4) } }] },
  ];
  for (const value of invalid) {
    for (const [path, label] of [[paths.journal, /Journal \(slots\.json\) is empty, incomplete/],
      [paths.anchor, /Anchor \(owners\.json\) is empty, incomplete/]]) {
      reset();
      write(path, value);
      refused(label);
    }
  }
});

test('macOS slot preflight refuses missing, linked, shared and unreadable entries', (t) => {
  const slots = slotFixture(t);
  const { home, paths, reset, refused } = slots;
  const entries = [
    ['directory', /Journal directory/], ['anchors', /Ownership directory/], ['journal', /Journal \(slots\.json\)/],
    ['anchor', /Anchor \(owners\.json\)/], ['lock', /Ownership lock/],
  ];
  const expect = (label, problem) => new RegExp(`${label.source} ${problem}`);
  refused(/Journal directory is missing[\s\S]*Ownership directory is missing/);
  for (const [name, label] of entries) {
    const path = paths[name];
    const directory = name === 'directory' || name === 'anchors';
    reset();
    rmSync(path, { recursive: true });
    refused(expect(label, 'is missing'));

    reset();
    const moved = join(home, 'moved');
    renameSync(path, moved);
    symlinkSync(moved, path);
    refused(expect(label, 'is a symlink'));
    rmSync(moved, { recursive: true });
    refused(expect(label, 'is a symlink'));
    // Node 24 can leave a dangling directory link behind on recursive removal.
    unlinkSync(path);

    reset();
    rmSync(path, { recursive: true });
    if (directory) writeFileSync(path, '', { mode: 0o600 });
    else mkdirSync(path, { mode: 0o700 });
    refused(expect(label, directory ? 'is not a directory' : 'is not a regular file'));

    reset();
    chmodSync(path, directory ? 0o750 : 0o640);
    refused(expect(label, 'is accessible to group or other accounts'));

    // Root passes access checks whatever the mode says.
    if (process.getuid() !== 0) {
      reset();
      chmodSync(path, 0o000);
      refused(expect(label, 'is unreadable'));
      chmodSync(path, directory ? 0o700 : 0o600);
    }
  }
});

test('Apple evidence keeps only helper lifecycle events for the requested PID', () => {
  const filter = fileURLToPath(new URL('./apple-events.jq', import.meta.url));
  const events = [
    { timestamp: 't1', processID: 42, eventMessage: 'installer callback succeeded; state=2 progress=1.0', path: '/private/data' },
    { timestamp: 't2', processID: 42, eventMessage: 'install guest-stop delegate called' },
    { timestamp: 't3', processID: 42, eventMessage: 'checking for install halt; framework state=1' },
    { timestamp: 't4', processID: 42, eventMessage: 'launcher loss source: control pipe ended' },
    { timestamp: 't5', processID: 42, eventMessage: 'installer callback succeeded; state=2 progress=/private/data' },
    { timestamp: 't6', processID: 11, eventMessage: 'installer callback succeeded; state=2 progress=1.0' },
    { timestamp: 't7', processID: 42, eventMessage: 'framework stop proof persisted' },
  ];
  const collect = category => {
    const result = spawnSync('jq', ['-c', '--argjson', 'pid', '42', '--arg', 'category', category, '-f', filter], {
      input: events.map(event => JSON.stringify(event)).join('\n'), encoding: 'utf8',
    });
    assert.equal(result.status, 0, result.stderr);
    return result.stdout.trim().split('\n').map(line => JSON.parse(line));
  };
  assert.deepEqual(collect('install'), events.slice(0, 3).map(({ timestamp, processID, eventMessage }) =>
    ({ timestamp, processID, category: 'install', eventMessage })));
  assert.deepEqual(collect('fence').map(event => event.timestamp), ['t4', 't7']);
});

test('macOS host budget reserves each guest and enforces the load bound', () => {
  const host = fileURLToPath(new URL('./apple-host', import.meta.url));
  const budget = (free, load, guests) => spawnSync(host, [
    'budget', '34359738368', free, load, guests,
  ], { encoding: 'utf8' });
  const atFloor = budget('90', '11.99', '2');
  assert.equal(atFloor.status, 0, atFloor.stderr);
  assert.match(atFloor.stdout, /Projected after 2 guest\(s\) at 8 GiB: 40\.00%/);
  assert.equal(budget('89', '11.99', '2').status, 1);
  assert.equal(budget('89', '11.99', '1').status, 0);
  assert.equal(budget('90', '12', '2').status, 1);
  assert.equal(budget('90', 'unknown', '2').status, 2);
});

function installerPlanFixture(t, fromDisk = false) {
  const lab = fixture(t);
  const host = fileURLToPath(new URL('./apple-host', import.meta.url));
  const image = join(lab.root, 'restore image.ipsw');
  writeFileSync(image, 'fixture', { mode: 0o444 });
  mkdirSync(lab.path('one'));
  mkdirSync(lab.path('two'));
  lab.executable('sysctl', `#!/bin/sh
case "$2" in
  hw.logicalcpu) echo "\${PLAN_CPUS:-13}" ;;
  hw.memsize) echo 34359738368 ;;
  vm.loadavg) echo "{ \${PLAN_LOAD:-2.00} 2.00 2.00 }" ;;
  kern.hv_support) echo 1 ;;
  kern.memorystatus_vm_pressure_level) echo "\${PLAN_PRESSURE:-1}" ;;
  *) exit 2 ;;
esac
`);
  lab.executable('ps', `#!/bin/sh
[ "$PLAN_INVENTORY" != fail ] || exit 1
[ "$PLAN_INVENTORY" != empty ] || exit 0
printf '%s\\n' "101 limactl hostagent --pidfile $PLAN_HOME/one/ha.pid" \\
  "102 limactl hostagent --pidfile $PLAN_HOME/two/ha.pid"
`);
  lab.executable('limactl', `#!/bin/sh
case "$4" in
  one) cpus=2 ;;
  two) cpus=3 ;;
  *) exit 2 ;;
esac
printf '{"name":"%s","cpus":%s,"memory":2147483648,"vmType":"vz"}\\n' "\${PLAN_NAME:-$4}" "$cpus"
`);
  lab.executable('stat', `#!/bin/sh
case "$2:$3" in
  '%d:/private/tmp') echo 1 ;;
  '%d %Lp %z:'*) echo "\${PLAN_DEVICE:-2} \${PLAN_MODE:-444} \${PLAN_BYTES:-7}" ;;
  *) exit 2 ;;
esac
`);
  lab.executable('df', `#!/bin/sh
echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'
case "$2" in
  /private/tmp) echo "/dev/disk1s1 100000000 10000000 \${PLAN_INTERNAL_KIB:-69206017} 30% /System/Volumes/Data" ;;
  *) echo "/dev/disk2s1 200000000 10000000 \${PLAN_EXTERNAL_KIB:-147849216} 20% /Volumes/External" ;;
esac
`);
  lab.executable('diskutil', `#!/bin/sh
case "$3" in
  /dev/disk1s1) echo true ;;
  /dev/disk2s1) echo false ;;
  *) exit 2 ;;
esac
`);
  lab.executable('plutil', '#!/bin/sh\ncat\n');
  const source = fromDisk ? ['--from-disk', image] : [image];
  return (overrides, ...args) => spawnSync(host, ['installer-plan', ...source, ...args], {
    env: { ...process.env, PATH: `${join(lab.root, 'bin')}:${process.env.PATH}`, PLAN_HOME: lab.home, ...overrides },
    encoding: 'utf8',
  });
}

test('macOS installer plan accounts for active Lima CPUs and checks the exact headroom boundary', (t) => {
  const plan = installerPlanFixture(t);
  const exact = plan({});
  assert.equal(exact.status, 0, exact.stderr);
  assert.match(exact.stdout, /13 logical CPUs, 5 active Lima vCPUs, 4 guest vCPUs, 4 reserved for the host \(13 required\)/);
  assert.match(exact.stdout, /Projected after 1 guest/);
  assert.match(exact.stdout, /Internal: 69206017 KiB available, 69206017 required\. External: 147849216 KiB available, 147849216 required/);

  const below = plan({ PLAN_CPUS: '12', PLAN_LOAD: '12', PLAN_INTERNAL_KIB: '69206016' });
  assert.equal(below.status, 1);
  assert.match(below.stderr, /CPU budget must leave four logical CPUs/);
  assert.match(below.stderr, /memory and load budget/);
  assert.match(below.stderr, /split disk budget/);
  assert.match(below.stdout, /12 logical CPUs.*13 required/);
  assert.match(below.stdout, /Internal: 69206016 KiB available, 69206017 required/);
  assert.match(plan({ PLAN_MODE: '644' }).stderr, /must be read-only/);
  assert.equal(plan({ PLAN_PRESSURE: '2' }).status, 1);
  assert.match(plan({ PLAN_DEVICE: '1' }).stderr, /must be on a separate filesystem/);
});

test('macOS installer compact plan preserves host reserves for a 2 CPU 4 GiB guest', (t) => {
  const plan = installerPlanFixture(t);
  const limits = { PLAN_CPUS: '11', LAB_TEST_MEMORY_FREE: '53' };
  const compact = overrides => plan({ ...limits, ...overrides }, '--compact');
  const fit = compact({});
  assert.equal(fit.status, 0, fit.stderr);
  assert.match(fit.stdout, /5 active Lima vCPUs, 2 guest vCPUs, 4 reserved for the host \(11 required\)/);
  assert.match(fit.stdout, /at 4 GiB: 40\.50%/);
  assert.equal(plan(limits).status, 1);
  assert.equal(compact({ PLAN_CPUS: '10' }).status, 1);
  assert.equal(compact({ LAB_TEST_MEMORY_FREE: '52' }).status, 1);
  assert.equal(compact({ PLAN_PRESSURE: '2' }).status, 1);
  assert.equal(compact({ PLAN_LOAD: '12' }).status, 1);
  assert.equal(compact({ PLAN_INTERNAL_KIB: '69206016' }).status, 1);
  assert.equal(compact({ PLAN_INVENTORY: 'fail' }).status, 1);
  assert.equal(plan({}, '--small').status, 2);
  assert.equal(plan({}, '--compact', '--compact').status, 2);
});

test('macOS installer disk copy reserves a full guest disk without staging another IPSW', (t) => {
  const plan = installerPlanFixture(t, true);
  const limits = { PLAN_BYTES: String(40 * GiB), PLAN_INTERNAL_KIB: '69206016' };
  const copy = overrides => plan({ ...limits, ...overrides }, '--compact');
  const fit = copy({});
  assert.equal(fit.status, 0, fit.stderr);
  assert.match(fit.stdout, /Restored disk: 42949672960 bytes. No IPSW staging/);
  assert.match(fit.stdout, /69206016 required.*147849216 required/);
  assert.equal(plan(limits).status, 0);
  assert.equal(installerPlanFixture(t)({ ...limits, PLAN_BYTES: '1' }).status, 1);
  assert.equal(copy({ PLAN_INTERNAL_KIB: '69206015' }).status, 1);
  assert.equal(copy({ PLAN_EXTERNAL_KIB: '147849215' }).status, 1);
  assert.equal(copy({ PLAN_BYTES: String(40 * GiB - 1) }).status, 1);
  assert.equal(copy({ PLAN_BYTES: String(40 * GiB + 1) }).status, 1);
  assert.equal(copy({ PLAN_MODE: '600' }).status, 1);
  assert.equal(copy({ PLAN_DEVICE: '1' }).status, 1);
  assert.equal(copy({ PLAN_INVENTORY: 'fail' }).status, 1);
  assert.equal(copy({ PLAN_CPUS: '10' }).status, 1);
  assert.equal(copy({ LAB_TEST_MEMORY_FREE: '52' }).status, 1);
});

test('macOS installer plan fails closed when host inventory cannot be collected', (t) => {
  const plan = installerPlanFixture(t);
  assert.equal(plan({ PLAN_INVENTORY: 'empty' }).status, 1);
  assert.equal(plan({ PLAN_NAME: 'other' }).status, 1);
  const result = plan({ PLAN_INVENTORY: 'fail' });
  assert.equal(result.status, 1);
  assert.match(result.stderr, /cannot account for active VMs/);
  assert.match(result.stdout, /Projected after 1 guest/);
  assert.match(result.stdout, /Internal: .* External: /);
});

test('macOS split disk guard checks both volumes even when the internal check fails', (t) => {
  const root = mkdtempSync('/tmp/cvl-split-disk-test.');
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const disk = fileURLToPath(new URL('./apple-disk', import.meta.url));
  writeFileSync(join(root, 'df'), '#!/bin/sh\nprintf "header\\nvolume size used %s capacity mount\\n" "$2"\n', { mode: 0o755 });
  const env = { ...process.env, PATH: `${root}:${process.env.PATH}` };
  const sample = (internal, external) => spawnSync(disk, ['sample', internal, external], { env, encoding: 'utf8' });
  assert.equal(sample('15728640', '104857600').status, 0);
  assert.match(sample('15728640', '104857599').stderr, /100 GiB running floor \(external\)/);
  const both = sample('15728639', '104857599');
  assert.equal(both.status, 1);
  assert.match(both.stdout, /internal available KiB: 15728639/);
  assert.match(both.stdout, /external available KiB: 104857599/);
  assert.match(both.stderr, /15 GiB running floor \(internal\)/);
});

test('macOS disk guard refuses low or unreadable space and records samples', (t) => {
  const root = mkdtempSync('/tmp/cvl-disk-test.');
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const disk = fileURLToPath(new URL('./apple-disk', import.meta.url));
  const free = join(root, 'free');
  const marker = join(root, 'started');
  const log = join(root, 'disk.log');
  writeFileSync(join(root, 'df'), '#!/bin/sh\nprintf "header\\nvolume size used %s capacity mount\\n" "$(cat "$FREE")"\n', { mode: 0o755 });
  const env = { ...process.env, FREE: free, PATH: `${root}:${process.env.PATH}` };
  const watch = () => spawnSync(disk, [
    'watch', root, log, process.execPath, '-e', `
      const { writeFileSync } = require('node:fs');
      process.on('SIGTERM', () => {
        writeFileSync(process.argv[1], 'stopped');
        process.exit(0);
      });
      writeFileSync(process.argv[1], 'started');
      writeFileSync(process.env.FREE, '15728639');
      setInterval(() => {}, 1000);
    `, marker,
  ], { env, encoding: 'utf8', timeout: 29000 });
  writeFileSync(free, 'invalid');
  const malformed = spawnSync(disk, ['sample', root], { env, encoding: 'utf8' });
  assert.equal(malformed.status, 1);
  assert.match(malformed.stderr, /Cannot read available disk space/);
  writeFileSync(free, '15728639');
  assert.equal(watch().status, 1);
  assert.equal(existsSync(marker), false);
  writeFileSync(free, '15728640');
  const stopped = watch();
  assert.ifError(stopped.error);
  assert.equal(stopped.status, 1);
  assert.equal(readFileSync(marker, 'utf8'), 'stopped');
  assert.match(readFileSync(log, 'utf8'), /15728640[\s\S]+15728639[\s\S]+below the 15 GiB/);
});

test('macOS restore fetch requires caller-provided signing before host operations', () => {
  const apple = fileURLToPath(new URL('./apple', import.meta.url));
  const env = { ...process.env };
  delete env.CNV_APPLE_SIGN_IDENTITY;
  const run = spawnSync(apple, ['macos-fetch', '/absent'], { env, encoding: 'utf8' });
  assert.equal(run.status, 1);
  assert.match(run.stderr, /CNV_APPLE_SIGN_IDENTITY is required/);
});


// Each platform registers its own test name, so the per-platform coverage
// jobs cannot satisfy one platform's capability with the other's branch.
if (process.platform === 'darwin') {
  test('macOS restore staging clones on one volume and refuses to replace a destination', (t) => {
    const root = mkdtempSync('/tmp/cvl-clone-test.');
    t.after(() => rmSync(root, { recursive: true, force: true }));
    const swift = fileURLToPath(new URL('./apple-restore.swift', import.meta.url));
    const tool = join(root, 'apple-restore');
    const build = spawnSync('swiftc', ['-parse-as-library', '-module-cache-path', join(root, 'cache'), swift, '-o', tool], { encoding: 'utf8' });
    assert.equal(build.status, 0, build.stderr);
    const source = join(root, 'source');
    const destination = join(root, 'destination');
    writeFileSync(source, 'source data');
    const clone = () => spawnSync(tool, ['clone', source, destination], { encoding: 'utf8' });
    const staged = clone();
    assert.equal(staged.status, 0, staged.stderr);
    assert.match(staged.stdout, /same volume and clonefile succeeded/);
    assert.equal(readFileSync(destination, 'utf8'), 'source data');
    writeFileSync(destination, 'existing data');
    const refused = clone();
    assert.equal(refused.status, 1);
    assert.match(refused.stderr, /clonefile failed/);
    assert.equal(readFileSync(destination, 'utf8'), 'existing data');
    assert.equal(readFileSync(source, 'utf8'), 'source data');
  });
} else {
  test('macOS restore rehearsal is refused off macOS before host operations', () => {
    const apple = fileURLToPath(new URL('./apple', import.meta.url));
    const run = spawnSync(apple, ['source', 'ref', 'evidence', 'macos', 'image', 'a'.repeat(64)], {
      env: { ...process.env, CNV_APPLE_SIGN_IDENTITY: 'fixture' }, encoding: 'utf8',
    });
    assert.equal(run.status, 1);
    assert.match(run.stderr, /non-root user on an Apple silicon Mac/);
  });
}

// The workload helper runs the real receiver through the stubbed lab shell.
// Its sudo step runs the privileged branch with guest paths confined to a
// fixture directory, and the managed CLI is a model of the API that writes
// a secret into every error and warning it prints.
const workloadGuestText = read(fileURLToPath(new URL('./phase1-workload-guest.sh', import.meta.url)));
const workloadIds = { org: '40000000-0000-4000-8000-000000000001', project: '40000000-0000-4000-8000-000000000002',
  image: '40000000-0000-4000-8000-000000000003', vm: '40000000-0000-4000-8000-000000000004' };
const workloadInstallation = '30000000-0000-4000-8000-000000000001';
const workloadSecret = 'cnv_session_secret_fixture';
const zeroAmounts = { cpuMillicores: 0, memoryBytes: 0, diskBytes: 0, gpuMemoryBytes: 0 };
const labVmResources = { cpuMillicores: 1000, memoryBytes: 402653184, diskBytes: 1048576, gpuMemoryBytes: 0 };
const labHostBudget = { cpuMillicores: 1500, memoryBytes: 1073741824, diskBytes: 1073741824, gpuMemoryBytes: 0 };
const labVmSpec = image => ({ schemaVersion: 1, name: 'lab-vm', workload: { kind: 'vm', config: {
  architecture: 'aarch64', boot: { platform: 'linux', image: { id: image } }, resources: labVmResources,
  volumes: [], secrets: [] } } });
const workloadNode = guest => '20000000-0000-4000-8000-00000000000' +
  ({ 'cvl-lab-h1': 5, 'cvl-lab-h2': 6 }[guest] ?? guest.slice(-1));
const workloadAddress = guest => '192.168.104.' + (guest.startsWith('cvl-lab-c') ? '2' : '3') + guest.slice(-1);

async function workloadApiModel() {
  const { readFileSync, writeFileSync, existsSync } = await import('node:fs');
  const path = process.env.LAB_WORKLOAD_STATE;
  const s = JSON.parse(readFileSync(path, 'utf8'));
  const argv = process.argv.slice(2);
  if (argv.slice(0, 5).join(' ') !== '--output json --api http://127.0.0.1:7401 --session-file' ||
      argv[5] !== s.session || !existsSync(argv[5])) process.exit(2);
  const args = argv.slice(6);
  const line = args.join(' ');
  s.calls.push(line);
  const save = () => writeFileSync(path, JSON.stringify(s));
  const ok = value => { save(); console.log(JSON.stringify(value)); process.exit(0); };
  const problem = (status, code, exit) => {
    save();
    console.error(`warning: session ${s.secret}`);
    console.error(JSON.stringify({ type: `urn:canaveral:problem:${code}`, title: `${s.secret} at ${s.session}`, status, code }));
    process.exit(exit);
  };
  const refusal = (s.refusals ?? []).find(rule => line.startsWith(rule.prefix));
  if (refusal) {
    if (refusal.raw) { save(); console.error(refusal.raw); process.exit(refusal.exit); }
    problem(refusal.status, refusal.code, refusal.exit);
  }
  const input = file => {
    if (!file.startsWith(s.operator + '/request.') || !existsSync(file)) process.exit(2);
    s.inputs.push(file);
    return JSON.parse(readFileSync(file, 'utf8'));
  };
  const missing = () => problem(404, 'not_found', 4);
  const node = id => s.nodes.find(entry => entry.id === id);
  const minus = (a, b) => Object.fromEntries(Object.keys(a).map(key => [key, a[key] - b[key]]));
  const zero = { cpuMillicores: 0, memoryBytes: 0, diskBytes: 0, gpuMemoryBytes: 0 };
  if (args[0] === 'node') {
    if (line === 'node list') ok({ items: s.nodes, nextCursor: null, watchCursor: null });
    const found = node(args[2]) ?? missing();
    if (args[1] === 'show') ok(found);
    if (args[1] === 'usage') {
      const configured = found.cluster.budgets.permanent;
      const reserved = s.reserved[found.id] ?? zero;
      ok({ ledgerRevision: 7, headroom: found.cluster.budgets.headroom,
        ephemeral: { configured: zero, reserved: zero, free: zero },
        permanent: { configured, reserved, free: minus(configured, reserved) } });
    }
    if (args[1] === 'update' && args[3] === '--version' && args[5] === '--budgets-file') {
      if (Number(args[4]) !== found.version) problem(412, 'precondition_failed', 5);
      found.cluster.budgets = input(args[6]);
      found.version += 1;
      ok(found);
    }
  }
  if (args[0] === 'org') {
    if (args[1] === 'show') ok(s.orgs[args[2]] ?? missing());
    if (args[1] === 'create' && args[3] === '--id' && args[5] === '--self-owner' && args.length === 6) {
      s.orgs[args[4]] = { id: args[4], name: args[2], state: 'active', memberCount: 1, projectCount: 0,
        ownerSetup: { secret: s.secret } };
      ok({ organisation: s.orgs[args[4]], firstOwnerId: s.secret });
    }
  }
  if (args[0] === 'project' && args[1] === '--organisation') {
    if (args[3] === 'show') ok(s.projects[`${args[2]}/${args[4]}`] ?? missing());
    if (args[3] === 'create' && args[5] === '--id' && args.length === 7) {
      s.projects[`${args[2]}/${args[6]}`] = { id: args[6], name: args[4], version: 1,
        project: { organisationId: args[2], projectId: args[6] } };
      ok(s.projects[`${args[2]}/${args[6]}`]);
    }
  }
  if (args[0] === 'permanent' && args[1] === '--organisation' && args[3] === '--project' && args[5] === 'vm') {
    const key = `${args[2]}/${args[4]}/${args[7]}`;
    if (args[6] === 'show') ok(s.vms[key] ?? missing());
    if (args[6] === 'create' && args[8] === '--spec' && args.length === 10) {
      s.vms[key] = { id: args[7], project: { organisationId: args[2], projectId: args[4] }, spec: input(args[9]),
        generation: 1, version: 1, state: 'desired', managedBy: 'api', drift: null,
        conditions: [{ type: 'Scheduled', reason: 'Accepted', message: s.secret }], observed: [] };
      ok(s.vms[key]);
    }
  }
  process.exit(2);
}

function workloadFixture(t, { voters = 2 } = {}) {
  const { lab, env, guests } = deployFixture(t, false, { voters });
  const guest = join(lab.root, 'g');
  const at = (...parts) => join(guest, ...parts);
  const base = at('opt/canaveral-lab-managed');
  const operator = at('var/lib/canaveral-core/lab-operator');
  const daemon = '#!/bin/sh\n# managed canaverald fixture\nexit 2\n';
  const cli = '#!/bin/sh\nexec node "$LAB_WORKLOAD_API" "$@"\n';
  const manifest = JSON.stringify({ binaries: [
    { name: 'canaverald', sha256: stageHash(daemon) }, { name: 'canaveral', sha256: stageHash(cli) },
  ] });
  const pin = stageHash(manifest);
  const runtime = lab.path('cvl-lab-c1', 'runtimes', pin);
  mkdirSync(runtime, { mode: 0o700 });
  writeFileSync(join(runtime, 'phase1.json'), manifest);
  for (const dir of [base, operator, at('usr/lib/canaveral-core'), at('proc/4242')]) mkdirSync(dir, { recursive: true });
  chmodSync(base, 0o755);
  chmodSync(operator, 0o700);
  writeFileSync(at('usr/lib/canaveral-core/canaverald'), daemon, { mode: 0o755 });
  symlinkSync(at('usr/lib/canaveral-core/canaverald'), at('proc/4242/exe'));
  writeFileSync(join(base, 'canaveral'), cli);
  // Match the installer even when the test runner has a private umask.
  chmodSync(join(base, 'canaveral'), 0o755);
  const stamp = (build = pin, address = workloadAddress('cvl-lab-c1')) =>
    writeFileSync(join(base, 'owner'), JSON.stringify({ build_sha256: build, guest: 'cvl-lab-c1', address }) + '\n');
  stamp();
  const identity = (nodeId = workloadNode('cvl-lab-c1')) => writeFileSync(at('var/lib/canaveral-core/identity.json'),
    JSON.stringify({ installationId: workloadInstallation, nodeId, epoch: 1, replicated: true }));
  identity();
  writeFileSync(join(operator, 'session.json'), workloadSecret + '\n');

  const receipt = {
    status: 'deployed', commit: 'b'.repeat(40), target: 'linux-arm64', voters, installation_id: workloadInstallation,
    build_sha256: pin, bootstrap_options: { ordinaryRenewal: true, protectedHostFailover: true },
    guests: guests.map(name => ({
      guest: name, expected_role: name.startsWith('cvl-lab-c') ? 'control' : 'host',
      node_id: workloadNode(name), boot_id: workloadNode(name).replace(/^2/, '1'),
      management_ipv4: workloadAddress(name), service_state: 'active',
      ...(name.startsWith('cvl-lab-h') && {
        placement: { host: { nodeId: workloadNode(name) }, image_pins: 1, roster_loaded: true },
      }),
    })),
  };
  const receiptPath = join(lab.root, 'receipt.json');
  const writeReceipt = value => writeFileSync(receiptPath, JSON.stringify(value));
  writeReceipt(receipt);
  const descriptorPath = join(lab.root, 'vm-media.json');
  writeFileSync(descriptorPath, JSON.stringify({
    project: { organisationId: workloadIds.org, projectId: workloadIds.project }, image: workloadIds.image,
    kernel: '/unused/Image', kernel_sha256: 'c'.repeat(64), busybox: '/unused/busybox', busybox_sha256: 'd'.repeat(64),
  }));

  const statePath = join(lab.root, 'api.json');
  const node = name => ({
    id: workloadNode(name), name, version: 3, createdAt: 1, inventory: {},
    cluster: {
      state: 'active', roles: { control: name.startsWith('cvl-lab-c'), host: name.startsWith('cvl-lab-h') ? ['vm'] : [] },
      placement: { draining: false, fenced: false },
      budgets: { ephemeral: { ...zeroAmounts, cpuMillicores: 250 }, headroom: { ...zeroAmounts, memoryBytes: 536870912 },
        permanent: { ...zeroAmounts }, failoverReserve: null },
    },
  });
  const state = () => JSON.parse(read(statePath));
  const setState = change => {
    const value = state();
    change(value);
    writeFileSync(statePath, JSON.stringify(value));
  };
  writeFileSync(statePath, JSON.stringify({
    session: join(operator, 'session.json'), operator, secret: workloadSecret, calls: [], inputs: [],
    nodes: guests.map(node), reserved: {}, orgs: {}, projects: {}, vms: {}, refusals: [],
  }));
  const api = join(lab.root, 'api.mjs');
  writeFileSync(api, `await (${workloadApiModel})();\n`);

  // The privileged branch with guest paths confined to the fixture.
  const original = join(lab.root, 'workload-guest.sh');
  writeFileSync(original, workloadGuestText);
  const privileged = join(lab.root, 'workload-privileged.sh');
  writeFileSync(privileged, workloadGuestText.replaceAll('$EUID == 0', '1 == 1')
    .replaceAll(/\/(?:opt|var|run|usr|etc|proc)\//g, match => '$LAB_GUEST' + match));
  lab.executable('sudo', '#!/bin/bash\n[[ $1 == -n && $2 == -- && $3 == /bin/bash && $4 == -c ]] || exit 2\n' +
    'printf %s "$5" | cmp -s - "$LAB_WORKLOAD_ORIGINAL" || exit 3\nshift 5\n' +
    'exec /bin/bash -c "$(cat "$LAB_WORKLOAD_PRIVILEGED")" "$@"\n');
  lab.executable('runuser', '#!/bin/sh\n[ "$1 $2 $3" = "-u canaveral-core --" ] || exit 2\nshift 3\nexec "$@"\n');
  // The Mac side shares these tools, so each answers only its guest calls.
  lab.executable('id', '#!/bin/sh\nif [ "$*" = "-g canaveral-core" ]; then echo 1001; else exec /usr/bin/id "$@"; fi\n');
  lab.executable('chown', '#!/bin/sh\n[ "$1" = canaveral-core:1001 ] || exit 2\necho "$2" >> "$LAB_GUEST/chowned"\n');
  lab.executable('ip', '#!/bin/sh\n[ "$*" = "-j -4 addr show scope global" ] || exit 2\n' +
    'printf \'[{"addr_info":[{"local":"10.0.2.15"},{"local":"%s"}]}]\\n\' "${LAB_TEST_ADDRESS:-' +
    workloadAddress('cvl-lab-c1') + '}"\n');
  lab.executable('systemctl', '#!/bin/sh\ncase "$*" in\n' +
    '"show -p ActiveState --value canaveral-core.service") echo "${LAB_TEST_ACTIVE:-active}" ;;\n' +
    '"show -p MainPID --value canaveral-core.service") echo 4242 ;;\n' +
    '"show -p FragmentPath --value canaveral-core.service") echo "$LAB_GUEST/etc/systemd/system/canaveral-core.service" ;;\n' +
    '*) exit 2 ;;\nesac\n');
  // GNU stat as root would report it: the fixture's files belong to root,
  // the operator directory to the daemon account.
  const mode = process.platform === 'darwin' ? '/usr/bin/stat -f %Lp' : '/usr/bin/stat -c %a';
  const size = process.platform === 'darwin' ? '/usr/bin/stat -f %z' : '/usr/bin/stat -c %s';
  lab.executable('stat', `#!/bin/bash\n[[ $1 == -c ]] || exit 2\nfile=\${!#}\ncase $2 in\n` +
    `  %a) exec ${mode} "$file" ;;\n  %s) exec ${size} "$file" ;;\n` +
    `  %u:%a) echo "0:$(${mode} "$file")" ;;\n  %U:%a) echo "canaveral-core:$(${mode} "$file")" ;;\n  *) exit 2 ;;\nesac\n`);
  const workloadEnv = { ...env, LAB_GUEST: guest, LAB_WORKLOAD_API: api, LAB_WORKLOAD_STATE: statePath,
    LAB_WORKLOAD_ORIGINAL: original, LAB_WORKLOAD_PRIVILEGED: privileged };
  const args = (verb, ...extra) => [verb, receiptPath, descriptorPath, workloadIds.vm, ...extra];
  const run = (verb, extra = [], overrides = {}) => lab.run(args(verb, ...extra), { ...workloadEnv, ...overrides });
  const guestEnv = { ...process.env, PATH: join(lab.root, 'bin') + ':' + process.env.PATH, ...workloadEnv };
  // The receiver as lab shell starts it in c1's instance directory.
  const guestRun = (operation, rest = [], overrides = {}, identityArgs = []) => spawnSync('/bin/bash', [
    '-c', workloadGuestText, 'phase1-workload-guest', pin, 'cvl-lab-c1', '198.18.124.1',
    workloadAddress('cvl-lab-c1'), workloadInstallation, workloadNode('cvl-lab-c1'), ...identityArgs, operation, ...rest,
  ], { cwd: lab.path('cvl-lab-c1'), encoding: 'utf8', env: { ...guestEnv, ...overrides } });
  return { lab, env: workloadEnv, guestEnv, guests, pin, receipt, receiptPath, writeReceipt, descriptorPath, at, base,
    operator, cli, stamp, identity, state, setState, run, args, guestRun };
}

const assertPrivate = (result, label = '') => {
  for (const text of [result.stdout, result.stderr]) {
    assert.ok(!text.includes(workloadSecret), `${label}: leaked the session or CLI error text`);
    assert.ok(!text.includes('lab-operator') && !text.includes('session.json'), `${label}: leaked an operator path`);
  }
};
const workloadCalls = lab => lab.calls().filter(call => call === 'phase1-workload-guest');

test('phase1 workload derives the VM workload ID and checks receipts, slots and budgets', async () => {
  const { parseArgs, workloadPlan, checkRoster, checkCreate, vmResources, initialBudget } =
    await import('./phase1-workload.mjs');
  const { vmWorkloadId } = await import('./phase1-workload-id.mjs');
  assert.deepEqual(vmResources, labVmResources);
  assert.deepEqual(initialBudget, labHostBudget);
  const checked = ['cvl-lab-c1:control', 'cvl-lab-h1:host', 'cvl-lab-h2:host'];
  const argv = ['create', 'r.json', 'd.json', workloadIds.vm, '', ...checked];
  assert.equal(parseArgs(argv).prepareHost, undefined);
  for (const invalid of [
    ['status', 'r.json', 'd.json', workloadIds.vm, 'cvl-lab-h1', ...checked],
    ['create', 'r.json', 'd.json', workloadIds.vm, 'cvl-lab-c1', ...checked],
    ['create', 'r.json', 'd.json', 'ABCDEF00-0000-4000-8000-000000000004', '', ...checked],
    ['create', 'r.json', 'd.json', '00000000-0000-0000-0000-000000000000', '', ...checked],
    ['create', 'r.json', 'd.json', workloadIds.vm, '', ...checked, 'cvl-lab-h2:host'],
    ['delete', 'r.json', 'd.json', workloadIds.vm, '', ...checked],
  ]) assert.throws(() => parseArgs(invalid), undefined, invalid.join(' '));

  const guests = ['cvl-lab-c1', 'cvl-lab-h1', 'cvl-lab-h2'];
  const receipt = {
    status: 'deployed', commit: 'b'.repeat(40), voters: 1, installation_id: workloadInstallation,
    build_sha256: 'a'.repeat(64), guests: guests.map(guest => ({
      guest, expected_role: guest === 'cvl-lab-c1' ? 'control' : 'host', node_id: workloadNode(guest),
      boot_id: workloadNode(guest).replace(/^2/, '1'), management_ipv4: workloadAddress(guest),
      ...(guest !== 'cvl-lab-c1' && { placement: { host: { nodeId: workloadNode(guest) }, image_pins: 1, roster_loaded: true } }),
    })),
  };
  const descriptor = { project: { organisationId: workloadIds.org, projectId: workloadIds.project }, image: workloadIds.image };
  const options = { ...parseArgs(argv) };
  const plan = workloadPlan(receipt, descriptor, options);
  assert.equal(plan.workloadId, vmWorkloadId(workloadIds.org, workloadIds.project, workloadIds.vm));
  assert.notEqual(plan.workloadId, workloadIds.vm);
  const change = (edit, pattern) => {
    const copy = structuredClone(receipt);
    edit(copy);
    assert.throws(() => workloadPlan(copy, descriptor, options), pattern);
  };
  change(value => { delete value.voters; }, /records 1 to 4 voters/);
  change(value => { value.voters = 2; }, /2-voter deployment receipt/);
  change(value => { value.guests[2].node_id = value.guests[1].node_id; }, /1-voter deployment receipt/);
  change(value => { delete value.guests[2].placement; }, /--vm-media/);
  change(value => { value.guests[1].placement.host.nodeId = workloadNode('cvl-lab-h2'); }, /--vm-media/);
  assert.throws(() => workloadPlan(receipt, descriptor, { ...options, checked: options.checked.slice(1) }),
    /checked slots do not match/);
  assert.throws(() => workloadPlan(receipt, { ...descriptor, image: 'image' }, options), /descriptor/);

  const node = (guest, patch = {}) => ({
    id: workloadNode(guest), state: 'active', draining: false, fenced: false, permanent: { ...zeroAmounts },
    roles: { control: guest === 'cvl-lab-c1', host: guest === 'cvl-lab-c1' ? [] : ['vm'] }, ...patch,
  });
  const nodes = guests.map(guest => node(guest));
  const hosts = checkRoster(plan, nodes);
  assert.deepEqual(hosts.map(host => [host.guest, host.healthy]), [['cvl-lab-h1', true], ['cvl-lab-h2', true]]);
  const other = '20000000-0000-4000-8000-000000000009';
  assert.equal(checkRoster(plan, [...nodes, { ...node('cvl-lab-h1'), id: other, state: 'removed' }]).length, 2);
  assert.throws(() => checkRoster(plan, [...nodes, { ...node('cvl-lab-h1'), id: other }]), /outside the deployment receipt/);
  assert.throws(() => checkRoster(plan, [node('cvl-lab-c1', { roles: { control: true, host: ['vm'] } }), ...nodes.slice(1)]),
    /cvl-lab-c1: the live node or its roles differ/);
  assert.throws(() => checkRoster(plan, nodes.slice(0, 2)), /cvl-lab-h2/);
  assert.equal(checkRoster(plan, [nodes[0], node('cvl-lab-h1', { fenced: true }), nodes[2]])[0].healthy, false);

  assert.throws(() => checkCreate(plan, hosts), /--prepare-host=cvl-lab-h1/);
  const prepared = { ...plan, prepare: plan.hosts[0] };
  assert.equal(checkCreate(prepared, hosts).guest, 'cvl-lab-h1');
  assert.equal(checkCreate(prepared, checkRoster(plan, [nodes[0], node('cvl-lab-h1', { permanent: labHostBudget }), nodes[2]])).guest, 'cvl-lab-h1');
  assert.throws(() => checkCreate(prepared, checkRoster(plan, [nodes[0],
    node('cvl-lab-h1', { permanent: { ...labHostBudget, cpuMillicores: 2000 } }), nodes[2]])), /different permanent budget/);
  assert.throws(() => checkCreate(prepared, checkRoster(plan, [nodes[0], node('cvl-lab-h1', { draining: true }), nodes[2]])),
    /not an active, undrained and unfenced VM host/);
  assert.equal(checkCreate(plan, checkRoster(plan, [nodes[0], nodes[1], node('cvl-lab-h2', { permanent: labVmResources })])),
    undefined);
});

test('phase1 workload validates arguments, profile and receipt topology before any guest command', t => {
  const { lab, run, args, env, receipt, writeReceipt } = workloadFixture(t);
  for (const invalid of [
    ['workload'], args('workload').slice(0, 3), [...args('workload').slice(0, 3), 'not-a-uuid'],
    args('workload', '--prepare-host=cvl-lab-c1'), args('workload', '--prepare-host=cvl-lab-h1', '--prepare-host=cvl-lab-h2'),
    args('workload', '--voters=2'), args('workload-status', '--prepare-host=cvl-lab-h1'),
  ]) {
    const result = lab.run(invalid, env);
    assert.equal(result.status, 2, invalid.join(' '));
    assert.match(result.stderr, /workload|prepare-host/, invalid.join(' '));
  }
  assert.match(run('workload', [], { CANAVERAL_LAB_PROFILE: 'default' }).stderr, /workload requires the phase1 profile/);

  writeReceipt({ ...receipt, voters: undefined });
  assert.match(run('workload').stderr, /workload requires a deployment receipt that records 1 to 4 voters/);
  // A 3-voter receipt asks lab to check cvl-lab-c3, which this lab lacks.
  writeReceipt({ ...receipt, voters: 3 });
  assert.match(run('workload').stderr, /instance is not owned by this harness: cvl-lab-c3/);
  writeReceipt({ ...receipt, guests: receipt.guests.map(({ placement, ...slot }) => slot) });
  const unpinned = run('workload-status');
  assert.equal(unpinned.status, 1);
  assert.match(unpinned.stderr, /lab workload-status: Deploy with --vm-media/);
  assert.deepEqual(workloadCalls(lab), []);
});

test('phase1 commands refuse a receipt or a phase1 home with previous cnv-lab- slots before any guest command', t => {
  const { lab, run, receipt, receiptPath, writeReceipt } = workloadFixture(t);
  const before = homeTree(lab.home);
  // An old name as a whole value, or embedded in one, such as a disk label
  // or a Lima hostname.
  for (const legacy of [
    { ...receipt, guests: receipt.guests.map(slot => ({ ...slot, guest: slot.guest.replace('cvl-lab-', 'cnv-lab-') })) },
    { ...receipt, guests: receipt.guests.map((slot, i) => (i ? slot : { ...slot, disk: 'UUID=cnv-lab-h1' })) },
    { ...receipt, guests: receipt.guests.map((slot, i) => (i ? slot : { ...slot, hostname: 'lima-cnv-lab-c1' })) },
  ]) {
    writeReceipt(legacy);
    for (const verb of ['workload', 'workload-status']) {
      const result = run(verb);
      assert.equal(result.status, 1, verb);
      assert.match(result.stderr, new RegExp(`^lab: ${receiptPath.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')} names guests of the previous cnv-lab- prefix\\.$`, 'm'));
      assert.match(result.stderr, legacyAdvice);
    }
  }
  assert.deepEqual(homeTree(lab.home), before);
  writeReceipt(receipt);
  mkdirSync(lab.path('cnv-lab-c3'), { mode: 0o700 });
  const mixed = run('workload-status');
  assert.equal(mixed.status, 1);
  assert.match(mixed.stderr, /^lab: refusing Lima home .*: it holds state of the previous cnv-lab- guest prefix: cnv-lab-c3\.$/m);
  assert.match(mixed.stderr, legacyAdvice);
  rmSync(lab.path('cnv-lab-c3'), { recursive: true });
  assert.deepEqual(homeTree(lab.home), before);
  assert.deepEqual(workloadCalls(lab), []);
});

test('phase1 workload checks ownership, readiness and running configuration of every receipt slot', t => {
  const { lab, run } = workloadFixture(t);
  writeFileSync(lab.path('cvl-lab-h2', '.canaveral-lab-state'), 'state interrupted\n');
  assert.match(run('workload').stderr, /workload requires a provisioned, ready guest: cvl-lab-h2/);
  writeFileSync(lab.path('cvl-lab-h2', '.canaveral-lab-state'), 'state ready\n');
  writeFileSync(lab.path('cvl-lab-c2', '.test-status'), 'Stopped');
  assert.match(run('workload-status').stderr, /workload-status requires a running guest with loopback SSH: cvl-lab-c2/);
  rmSync(lab.path('cvl-lab-c2', '.test-status'));
  writeFileSync(lab.path('cvl-lab-h1', '.test-patch'), '.config.mounts = [{location: "/"}]');
  assert.match(run('workload').stderr, /workload refuses an altered guest configuration: cvl-lab-h1/);
  rmSync(lab.path('cvl-lab-h1', '.test-patch'));
  writeFileSync(lab.path('cvl-lab-c1', '.canaveral-lab-owner'), 'token ' + 'cd'.repeat(16) + '\n');
  assert.match(run('workload').stderr, /instance is not owned by this harness: cvl-lab-c1/);
  assert.deepEqual(workloadCalls(lab), []);
});

test('phase1 workload prepares one host budget, declares the VM through c1 and keeps the session there', async t => {
  const { vmWorkloadId } = await import('./phase1-workload-id.mjs');
  const { lab, run, state, operator, at } = workloadFixture(t);
  const [h1, h2] = ['cvl-lab-h1', 'cvl-lab-h2'].map(workloadNode);
  const { org, project, vm, image } = workloadIds;
  const first = run('workload', ['--prepare-host=cvl-lab-h1']);
  assert.equal(first.status, 0, first.stderr);
  assertPrivate(first, 'create');
  const created = JSON.parse(first.stdout);
  assert.deepEqual(created, {
    status: 'declared', build_sha256: created.build_sha256, voters: 2, protectedHostFailover: true,
    organisationId: org, projectId: project, imageId: image, vmId: vm,
    workloadId: vmWorkloadId(org, project, vm),
    budget: { guest: 'cvl-lab-h1', nodeId: h1, permanent: labHostBudget, result: 'set' },
    organisation: 'created', project: 'created',
    vm: { status: 'created', generation: 1, state: 'desired', conditions: [{ type: 'Scheduled', reason: 'Accepted' }], observed: [] },
  });
  assert.doesNotMatch(first.stdout, /ready|running/i);
  const model = state();
  assert.deepEqual(model.calls.map(call => call.replace(/request\.\w+/, 'request')), [
    'node list',
    `node show ${h1}`, `node update ${h1} --version 3 --budgets-file ${operator}/request`, `node show ${h1}`,
    `org show ${org}`, `org create labvm --id ${org} --self-owner`, `org show ${org}`,
    `project --organisation ${org} show ${project}`, `project --organisation ${org} create labvm --id ${project}`,
    `project --organisation ${org} show ${project}`,
    `permanent --organisation ${org} --project ${project} vm show ${vm}`,
    `permanent --organisation ${org} --project ${project} vm create ${vm} --spec ${operator}/request`,
    `permanent --organisation ${org} --project ${project} vm show ${vm}`,
  ]);
  const budgets = id => model.nodes.find(node => node.id === id).cluster.budgets;
  assert.deepEqual(budgets(h1), { ephemeral: { ...zeroAmounts, cpuMillicores: 250 },
    headroom: { ...zeroAmounts, memoryBytes: 536870912 }, permanent: labHostBudget, failoverReserve: null });
  assert.deepEqual(budgets(h2).permanent, zeroAmounts);
  assert.deepEqual(model.vms[`${org}/${project}/${vm}`].spec, labVmSpec(image));
  // Both inputs were readable by the daemon account and are gone.
  assert.deepEqual(read(at('chowned')).trim().split('\n'), model.inputs);
  assert.deepEqual(readdirSync(operator), ['session.json']);
  assert.ok(lab.calls().includes(workloadAddress('cvl-lab-c1')) && lab.calls().includes(workloadInstallation));

  const again = run('workload');
  assert.equal(again.status, 0, again.stderr);
  const repeated = JSON.parse(again.stdout);
  assert.deepEqual([repeated.organisation, repeated.project, repeated.vm.status, repeated.budget],
    ['exists', 'exists', 'exists', undefined]);
  assert.ok(!state().calls.slice(model.calls.length).some(call => / (create|update) /.test(call)));

  const survivor = run('workload', ['--prepare-host=cvl-lab-h2']);
  assert.equal(survivor.status, 0, survivor.stderr);
  assert.equal(JSON.parse(survivor.stdout).budget.result, 'set');
  const kept = run('workload', ['--prepare-host=cvl-lab-h1']);
  assert.equal(JSON.parse(kept.stdout).budget.result, 'kept');
  const after = state();
  assert.deepEqual(after.nodes.filter(node => node.cluster.roles.host.length).map(node => node.cluster.budgets.permanent),
    [labHostBudget, labHostBudget]);
  assert.equal(after.calls.filter(call => call.startsWith('node update')).length, 2);
});

test('phase1 workload refuses unbudgeted hosts, a nonzero budget and a different existing VM', t => {
  const { lab, run, state, setState, guestRun, pin } = workloadFixture(t);
  const { org, project, vm, image } = workloadIds;
  const h1 = workloadNode('cvl-lab-h1');
  const unbudgeted = run('workload');
  assert.equal(unbudgeted.status, 1);
  assert.match(unbudgeted.stderr, /No healthy VM host has a permanent budget for the VM\. Pass --prepare-host=cvl-lab-h1/);
  assert.deepEqual(state().calls, ['node list']);

  const foreign = { ...labHostBudget, memoryBytes: 2147483648 };
  setState(value => { value.nodes.find(node => node.id === h1).cluster.budgets.permanent = foreign; });
  assert.match(run('workload', ['--prepare-host=cvl-lab-h1']).stderr, /cvl-lab-h1 already has a different permanent budget/);
  // The receiver refuses too, if the budget changed after the Mac checked it.
  const raced = guestRun('create', [org, project, image, vm, h1]);
  assert.equal(raced.status, 1);
  assert.match(raced.stderr, /refusing to replace a nonzero permanent budget on the host/);
  assert.ok(!state().calls.some(call => call.startsWith('node update') || call.includes(' create ')));
  assertPrivate(raced, 'raced budget');

  setState(value => {
    value.nodes.find(node => node.id === h1).cluster.budgets.permanent = labHostBudget;
    value.orgs[org] = { id: org, name: 'labvm', state: 'active' };
    value.projects[`${org}/${project}`] = { id: project, name: 'labvm', project: { organisationId: org, projectId: project } };
    const spec = labVmSpec(image);
    spec.workload.config.resources = { ...labVmResources, memoryBytes: 268435456 };
    value.vms[`${org}/${project}/${vm}`] = { id: vm, project: { organisationId: org, projectId: project }, spec,
      generation: 4, state: 'desired', conditions: [], observed: [] };
  });
  const different = run('workload');
  assert.equal(different.status, 1);
  assert.match(different.stderr, /the existing VM has a different spec/);
  assert.ok(!state().calls.some(call => call.includes(' create ')));

  setState(value => { value.orgs[org].name = 'someone-else'; });
  assert.match(run('workload').stderr, /the organisation exists with a different identity or name/);
  assert.equal(pin.length, 64);
  assert.ok(!lab.calls().includes('status'));
});

test('phase1 workload guest verifies the managed c1 deployment before it uses the session', t => {
  const { lab, guestEnv, guestRun, stamp, identity, base, at, cli, state, pin } = workloadFixture(t);
  const refused = (pattern, overrides, label, rest = [], operation = 'inventory') => {
    const result = guestRun(operation, rest, overrides);
    assert.equal(result.status, 1, `${label}: ${result.stderr}`);
    assert.match(result.stderr, pattern, label);
    assert.deepEqual(state().calls, [], `${label}: the CLI ran`);
  };
  const passed = guestRun('inventory');
  assert.equal(passed.status, 0, passed.stderr);
  assert.equal(JSON.parse(passed.stdout).nodes.length, 4);
  writeFileSync(lab.root + '/api.json', JSON.stringify({ ...state(), calls: [] }));

  refused(/invalid workload operation or arguments/, {}, 'extra argument', ['surplus']);
  refused(/invalid workload operation/, {}, 'unknown operation', [], 'delete');
  stamp('e'.repeat(64));
  refused(/owner, address or build differs/, {}, 'owner build');
  stamp(pin, '192.168.104.29');
  refused(/owner, address or build differs/, {}, 'owner address');
  stamp();
  refused(/management address differs/, { LAB_TEST_ADDRESS: '192.168.104.29' }, 'address');
  writeFileSync(join(base, 'canaveral'), cli + '# changed\n');
  refused(/managed CLI differs/, {}, 'CLI digest');
  writeFileSync(join(base, 'canaveral'), cli);
  chmodSync(join(base, 'canaveral'), 0o775);
  refused(/managed CLI differs/, {}, 'CLI mode');
  chmodSync(join(base, 'canaveral'), 0o755);
  writeFileSync(at('usr/lib/canaveral-core/canaverald'), '#!/bin/sh\n# other daemon\n');
  refused(/installed daemon differs/, {}, 'daemon');
  writeFileSync(at('usr/lib/canaveral-core/canaverald'), '#!/bin/sh\n# managed canaverald fixture\nexit 2\n');
  refused(/managed daemon is not active/, { LAB_TEST_ACTIVE: 'inactive' }, 'inactive');
  identity(workloadNode('cvl-lab-c2'));
  refused(/system identity differs/, {}, 'identity');
  identity();
  renameSync(at('var/lib/canaveral-core/lab-operator/session.json'), at('session.json'));
  refused(/operator session is missing/, {}, 'session');
  renameSync(at('session.json'), at('var/lib/canaveral-core/lab-operator/session.json'));
  writeFileSync(lab.path('cvl-lab-c1', 'runtimes', pin, 'phase1.json'), '{}');
  refused(/staged phase1.json digest differs/, {}, 'manifest');
  chmodSync(lab.path('cvl-lab-c1', 'runtimes', pin), 0o755);
  refused(/private staged runtime/, {}, 'runtime mode');
  // The unprivileged branch reached sudo only through the exact streamed text.
  const wrong = spawnSync('/bin/bash', ['-c', 'exec sudo -n -- /bin/bash -c "echo other" x'],
    { env: guestEnv, encoding: 'utf8' });
  assert.equal(wrong.status, 3);
});

test('phase1 workload maps only an API 404 to not found and never prints CLI error text', t => {
  const { run, setState, state, guestRun } = workloadFixture(t);
  const { org, project, vm, image } = workloadIds;
  const refuse = rule => setState(value => { value.refusals = [rule]; value.calls = []; });
  setState(value => { value.nodes.find(node => node.id === workloadNode('cvl-lab-h1')).cluster.budgets.permanent = labHostBudget; });
  for (const [rule, pattern] of [
    [{ prefix: 'org show', status: 403, code: 'forbidden', exit: 3 }, /could not read the organisation \(forbidden\)/],
    [{ prefix: 'org show', status: 400, code: 'not_found', exit: 2 }, /could not read the organisation \(unknown\)/],
    [{ prefix: 'org show', status: 404, code: 'not_found', exit: 7 }, /could not read the organisation \(unknown\)/],
    [{ prefix: 'org show', raw: `panic: ${workloadSecret}`, exit: 101 }, /could not read the organisation \(unknown\)/],
    [{ prefix: 'org create', status: 503, code: 'outcome_unknown', exit: 8 }, /could not create the organisation \(outcome_unknown\)/],
    [{ prefix: 'node list', status: 401, code: 'unauthenticated', exit: 3 }, /could not list the nodes \(unauthenticated\)/],
  ]) {
    refuse(rule);
    const result = run('workload');
    assert.equal(result.status, 1, JSON.stringify(rule));
    assert.match(result.stderr, pattern, JSON.stringify(rule));
    assertPrivate(result, JSON.stringify(rule));
  }
  refuse({ prefix: 'none' });
  const absent = guestRun('status', [org, project, vm, image]);
  assert.equal(absent.status, 0, absent.stderr);
  assert.deepEqual(JSON.parse(absent.stdout).organisation, { found: false });
  assert.deepEqual(JSON.parse(absent.stdout).vm, { found: false });
  assert.ok(!state().calls.some(call => call.startsWith('project') || call.startsWith('permanent')));
  setState(value => {
    value.orgs[org] = { id: org, name: 'labvm', state: 'active' };
    value.projects[`${org}/${project}`] = { id: project, name: 'labvm', project: { organisationId: org, projectId: project } };
  });
  const noVm = guestRun('status', [org, project, vm, image]);
  assert.equal(noVm.status, 0, noVm.stderr);
  assert.deepEqual(JSON.parse(noVm.stdout).vm, { found: false });
  refuse({ prefix: 'permanent', status: 409, code: 'conflict', exit: 5 });
  const vmRefused = guestRun('status', [org, project, vm, image]);
  assert.equal(vmRefused.status, 1);
  assert.match(vmRefused.stderr, /could not read the VM \(conflict\)/);
  assertPrivate(vmRefused, 'status');
});

test('phase1 workload-status reports host roles, actual usage and replica observations without claiming readiness', async t => {
  const { vmWorkloadId } = await import('./phase1-workload-id.mjs');
  const { run, setState } = workloadFixture(t);
  const [h1, h2] = ['cvl-lab-h1', 'cvl-lab-h2'].map(workloadNode);
  const { org, project, vm, image } = workloadIds;
  assert.equal(run('workload', ['--prepare-host=cvl-lab-h1']).status, 0);
  const declared = JSON.parse(run('workload-status').stdout);
  assert.equal(declared.status, 'observed');
  assert.deepEqual(declared.vm.observed, []);
  assert.deepEqual(declared.hosts[0].usage.permanent.reserved, zeroAmounts);

  setState(value => {
    value.reserved[h1] = labVmResources;
    value.vms[`${org}/${project}/${vm}`].observed = [{ replica: 0, state: 'ready', generation: 1, permitId: 9,
      restarts: 0, exits: 0, sequence: 3, stopEvidence: { secret: value.secret } }];
    value.nodes.find(node => node.id === h2).cluster.placement.fenced = true;
  });
  const result = run('workload-status');
  assert.equal(result.status, 0, result.stderr);
  assertPrivate(result, 'status');
  const status = JSON.parse(result.stdout);
  assert.equal(status.workloadId, vmWorkloadId(org, project, vm));
  assert.equal(status.vmId, vm);
  assert.equal(status.imageId, image);
  assert.deepEqual(status.hosts, [
    { guest: 'cvl-lab-h1', nodeId: h1, state: 'active', roles: { control: false, host: ['vm'] }, draining: false,
      fenced: false, healthy: true, permanentBudget: labHostBudget,
      usage: { ledgerRevision: 7, permanent: { configured: labHostBudget, reserved: labVmResources,
        free: { cpuMillicores: 500, memoryBytes: 671088640, diskBytes: 1072693248, gpuMemoryBytes: 0 } } } },
    { guest: 'cvl-lab-h2', nodeId: h2, state: 'active', roles: { control: false, host: ['vm'] }, draining: false,
      fenced: true, healthy: false, permanentBudget: zeroAmounts,
      usage: { ledgerRevision: 7, permanent: { configured: zeroAmounts, reserved: zeroAmounts, free: zeroAmounts } } },
  ]);
  assert.deepEqual(status.organisation, { found: true, matches: true, state: 'active' });
  assert.deepEqual(status.project, { found: true, matches: true });
  assert.deepEqual(status.vm, { found: true, matches: true, specMatches: true, generation: 1, state: 'desired',
    conditions: [{ type: 'Scheduled', reason: 'Accepted' }],
    observed: [{ replica: 0, state: 'ready', generation: 1, restarts: 0, exits: 0 }] });

  setState(value => {
    value.nodes.push({ ...value.nodes.at(-1), id: '20000000-0000-4000-8000-000000000009' });
  });
  const extra = run('workload-status');
  assert.equal(extra.status, 1);
  assert.match(extra.stderr, /The live roster holds a node outside the deployment receipt/);
  setState(value => {
    value.nodes.at(-1).cluster.state = 'removed';
    value.nodes.find(node => node.id === workloadNode('cvl-lab-c2')).cluster.roles.control = false;
  });
  assert.match(run('workload-status').stderr, /cvl-lab-c2: the live node or its roles differ from the deployment receipt/);
});

// Invariant IV for the Apple examples: the ref is checked before any build.
test('Apple rehearsal refuses a ref without the VM driver types before building', t => {
  const lab = fixture(t);
  const apple = fileURLToPath(new URL('./apple', import.meta.url));
  const evidence = join(lab.root, 'evidence');
  mkdirSync(evidence, { mode: 0o700 });
  const env = { ...process.env, PATH: `${join(lab.root, 'bin')}:${process.env.PATH}`, CNV_APPLE_SIGN_IDENTITY: 'Apple Development: fixture' };
  const rehearse = (worktree, ref, extra = []) => spawnSync(apple, [worktree, ref, evidence, ...extra], { env, encoding: 'utf8' });
  const older = commitFixture(lab, { 'src/core/compute/backends/vm/Cargo.toml': '', 'src/core/compute/backends/vm/src/lib.rs': 'pub struct VmSpec;\n' });
  const linux = rehearse(older.worktree, older.ref);
  assert.equal(linux.status, 1);
  assert.match(linux.stderr, /lacks: SupervisorToken in src\/core\/compute\/backends\/vm\/src\. Use a newer ref\./);
  const macos = rehearse(older.worktree, older.ref, ['macos', join(lab.root, 'restore.ipsw'), 'a'.repeat(64)]);
  assert.match(macos.stderr, /SupervisorToken.*MacOsInstallation.*MacOsRestoreImage.*MacOsRestoreStaging/);
  const bare = commitFixture(lab, {});
  assert.match(rehearse(bare.worktree, bare.ref).stderr, /lacks: src\/core\/compute\/backends\/vm\/Cargo\.toml/);
  const current = commitFixture(lab, {
    'src/core/compute/backends/vm/Cargo.toml': '',
    'src/core/compute/backends/vm/src/lib.rs': 'pub struct SupervisorToken;\npub struct MacOsRestoreImage;\npub enum MacOsRestoreStaging {}\n',
    'src/core/compute/backends/vm/providers/apple/mod.rs': 'pub struct MacOsInstallation;\n',
  });
  writeFileSync(join(evidence, 'existing'), '');
  const passed = rehearse(current.worktree, current.ref);
  assert.equal(passed.status, 1);
  assert.doesNotMatch(passed.stderr, /lacks/);
  assert.match(passed.stderr, /evidence directory must be empty/);
});
