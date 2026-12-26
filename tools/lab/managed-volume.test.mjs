import assert from 'node:assert/strict';
import test from 'node:test';
import { spawnSync } from 'node:child_process';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { check, main, serviceSpec, volumeSpec } from './managed-volume.mjs';

const run = '0123456789abcdef';
const node = '10000000-0000-4000-8000-000000000001';
const volume = '10000000-0000-4000-8000-000000000002';
const image = '10000000-0000-4000-8000-000000000003';
const uuid = n => `20000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const payload = serviceSpec('seed', volume, image, 'aarch64', run).workload.config.containers[0].args[1];
const shells = ['/bin/sh', '/bin/dash'].filter(existsSync);
const volumeMount = '40 30 7:3 / /data rw,nosuid,nodev,noexec,relatime - ext4 /proc/self/fd/9 rw';

// The payload with its three fixed paths moved into a scratch directory, a
// `sleep` that fails, so the final hold returns, and an `fsync` that records.
function guest(t, shell = '/bin/sh') {
  const root = mkdtempSync(join(tmpdir(), 'managed-volume-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const data = join(root, 'data');
  for (const name of ['data', 'kernel', 'bin']) mkdirSync(join(root, name));
  writeFileSync(join(root, 'bin', 'sleep'), '#!/bin/sh\nexit 1\n');
  chmodSync(join(root, 'bin', 'sleep'), 0o755);
  const flushed = join(root, 'flushed');
  const flush = status => {
    writeFileSync(join(root, 'bin', 'fsync'), `#!/bin/sh\necho "$1" >>'${flushed}'\nexit ${status}\n`);
    chmodSync(join(root, 'bin', 'fsync'), 0o755);
  };
  flush(0);
  let script = payload;
  for (const [line, path] of [['data=/data', data], ['mounts=/proc/self/mountinfo', join(root, 'mountinfo')],
    ['kernel=/proc/sys/kernel/random', join(root, 'kernel')]]) {
    assert.ok(script.includes(`\n${line}\n`), line);
    script = script.replace(line, `${line.split('=')[0]}='${path}'`);
  }
  let instances = 0;
  const start = (stage, { boot = uuid(900), value, owner = run, mount = volumeMount } = {}) => {
    writeFileSync(join(root, 'mountinfo'), `30 1 254:1 / / ro - erofs root ro\n${mount}\n`);
    writeFileSync(join(root, 'kernel', 'boot_id'), boot + '\n');
    writeFileSync(join(root, 'kernel', 'uuid'), uuid(++instances) + '\n');
    const out = spawnSync(shell, ['-c', script, 'managed-volume', stage, owner, ...(value ? [value] : [])],
      { encoding: 'utf8', env: { PATH: `${join(root, 'bin')}:/usr/bin:/bin` }, timeout: 30_000 });
    assert.equal(out.stderr, '');
    return { code: out.status, stdout: out.stdout, line: JSON.parse(out.stdout) };
  };
  const flushes = () => readFileSync(flushed, 'utf8').trim().split('\n');
  return { data, start, flush, flushes, file: join(data, 'value') };
}

const capture = (stdout, extra) => [{
  replica: 0, state: 'running', ...extra,
  members: [{ member: 'probe', stdout: { text: stdout.replaceAll('\n', '\\u{a}'), truncated: false }, stderr: { text: '', truncated: false } }],
}];

function lifecycle(t, shell) {
  const g = guest(t, shell);
  mkdirSync(join(g.data, 'lost+found'));
  const seed = g.start('seed');
  assert.deepEqual([seed.code, seed.line.status, seed.line.device], [0, 'seeded', '7:3']);
  const value = seed.line.value;
  const written = readFileSync(g.file, 'utf8');
  const exit = g.start('restart', { value });
  assert.deepEqual([exit.code, exit.line.status], [1, 'restarting']);
  const restart = g.start('restart', { value });
  const revision = g.start('revision', { value });
  const reboot = g.start('revision', { value, boot: uuid(901) });
  for (const later of [restart, revision, reboot])
    assert.deepEqual([later.code, later.line.status, later.line.value], [0, 'read', value]);
  assert.equal(restart.line.previous, exit.line.instance);
  assert.equal(readFileSync(g.file, 'utf8'), written);
  return { seed: capture(seed.stdout), restart: capture(restart.stdout), revision: capture(revision.stdout),
    reboot: capture(reboot.stdout) };
}

test('managed volume help scopes the volume and uses permanent service commands', () => {
  const tool = join(import.meta.dirname, 'managed-volume.mjs');
  const help = spawnSync(process.execPath, [tool, '--help'], { encoding: 'utf8' });
  assert.equal(help.status, 0, help.stderr);
  assert.equal(help.stderr, '');
  const commands = help.stdout.split('\n').map(line => line.trim()).filter(line => line.startsWith('cvl '));
  const scope = '--organisation ORG_ID --project PROJECT_ID';
  assert.deepEqual(commands, [
    `cvl volume ${scope} create VOLUME_ID --spec VOLUME_SPEC`,
    `cvl permanent ${scope} service create SERVICE_ID --spec SEED_SPEC`,
    `cvl permanent ${scope} service edit SERVICE_ID --version VERSION --spec SPEC`,
    `cvl --output json permanent ${scope} service logs SERVICE_ID`,
  ]);
});

test('managed volume probe writes once and rereads through restart, revision and reboot', t => {
  for (const shell of shells) {
    const result = check(run, lifecycle(t, shell));
    assert.equal(result.payload, 'consistent');
    assert.equal(result.acceptance, 'not-assessed');
    assert.equal(result.stillRequired.length, 3);
  }
});

test('managed volume specs declare one volume at /data within the command limits', () => {
  assert.deepEqual(volumeSpec(node), { sizeBytes: 16777216, placement: { kind: 'local', nodeId: node } });
  for (const [stage, policy] of [['seed', 'never'], ['restart', 'always'], ['revision', 'always']]) {
    const spec = serviceSpec(stage, volume, image, 'aarch64', run, stage === 'seed' ? undefined : uuid(1));
    const [container, ...more] = spec.workload.config.containers;
    assert.equal(more.length, 0);
    assert.deepEqual(container.volumes, [{ id: volume, destination: '/data' }]);
    assert.equal(container.restartPolicy, policy);
    const words = [...container.command, ...container.args];
    assert.ok(words.every(word => Buffer.byteLength(word) <= 4096));
    assert.ok(Buffer.byteLength(words.join('')) <= 16384);
    assert.ok(Buffer.byteLength(JSON.stringify(spec, null, 2)) <= 16384);
  }
  assert.throws(() => serviceSpec('revision', volume, image, 'aarch64', run), /value/);
  assert.throws(() => serviceSpec('seed', volume, image, 'arm64', run), /ARCHITECTURE/);
  assert.throws(() => serviceSpec('seed', volume, image, 'aarch64', 'run one'), /RUN/);
  assert.throws(() => main(['seed', volume]), /Usage/);
});

test('a first write or restart mark that cannot be flushed is refused', t => {
  const g = guest(t);
  const seed = g.start('seed');
  assert.deepEqual(g.flushes(), [`${g.file}.new`, g.data]);
  g.start('restart', { value: seed.line.value });
  assert.deepEqual(g.flushes().slice(2), [join(g.data, 'restart'), g.data]);

  const failing = guest(t);
  failing.flush(1);
  const refused = failing.start('seed');
  assert.deepEqual([refused.code, refused.line.reason], [3, 'write-failed']);
  assert.ok(!existsSync(failing.file));
  failing.flush(0);
  assert.equal(failing.start('seed').line.reason, 'not-fresh');
  // The container's seccomp rules refuse sync(2).
  assert.doesNotMatch(payload.replace(/^#.*$/gm, ''), /\bsync\b/);
});

test('later stages refuse missing, corrupt, wrong-run or replaced data and never recreate it', t => {
  const g = guest(t);
  const value = g.start('seed').line.value;
  const good = readFileSync(g.file, 'utf8');
  const cases = [
    ['missing', null],
    ['corrupt', ''],
    ['corrupt', good.slice(0, -10)],
    ['corrupt', good + 'tail'],
    ['corrupt', good.replace('managed-volume-1', 'other')],
    ['wrong-run', good.replace(run, 'fedcba9876543210')],
    ['changed', good.replace(value, uuid(77))],
  ];
  for (const [reason, content] of cases) {
    if (content === null) rmSync(g.file);
    else writeFileSync(g.file, content);
    for (const stage of ['restart', 'revision']) {
      const out = g.start(stage, { value });
      assert.deepEqual([out.code, out.line.status, out.line.reason], [3, 'refused', reason]);
      assert.deepEqual(readdirSync(g.data), content === null ? [] : ['value']);
      if (content !== null) assert.equal(readFileSync(g.file, 'utf8'), content);
    }
  }
  const again = g.start('seed');
  assert.deepEqual([again.code, again.line.reason], [3, 'not-fresh']);
  assert.equal(readFileSync(g.file, 'utf8'), good.replace(value, uuid(77)));
});

test('a plain or fixed directory, another filesystem or data in the image is not a volume', t => {
  const empty = guest(t);
  const refused = empty.start('seed', { mount: '' });
  assert.deepEqual([refused.code, refused.line.reason], [3, 'not-a-volume']);
  assert.deepEqual(readdirSync(empty.data), []);
  const g = guest(t);
  const value = g.start('seed').line.value;
  const mounts = [
    '',
    volumeMount.replace('7:3 /', '254:2 /var/lib/pilot'),
    volumeMount.replace('7:3 /', '7:3 /kept'),
    volumeMount.replace('7:3', '254:2'),
    volumeMount.replace('- ext4', '- tmpfs'),
    volumeMount.replace('rw,', 'ro,'),
    volumeMount.replace(',noexec', ''),
    volumeMount.replace(' /data ', ' /other '),
    `${volumeMount}\n41 40 0:50 / /data rw - tmpfs tmpfs rw`,
  ];
  for (const mount of mounts) {
    // The data is there and correct, as it would be in an image or a copy.
    for (const stage of ['seed', 'restart', 'revision']) {
      const out = g.start(stage, { value, mount });
      assert.deepEqual([out.code, out.line.reason], [3, 'not-a-volume'], mount);
    }
    assert.deepEqual(readdirSync(g.data), ['value']);
  }
});

test('managed volume check rejects incomplete or inconsistent stages', t => {
  const good = lifecycle(t);
  const edit = (stage, change) => {
    const copy = structuredClone(good);
    const stream = copy[stage][0].members[0].stdout;
    const line = JSON.parse(stream.text.split('\\u{a}')[0]);
    change(line);
    stream.text = JSON.stringify(line) + '\\u{a}';
    return copy;
  };
  const seedLine = good.seed[0].members[0].stdout.text;
  const cases = [
    [edit('seed', line => { line.status = 'read'; }), /first write/],
    [{ ...good, seed: capture((seedLine + seedLine).replaceAll('\\u{a}', '\n')) }, /first write/],
    [{ ...good, restart: good.revision }, /another run or stage/],
    [edit('restart', line => { line.status = 'restarting'; }), /no reread/],
    [edit('restart', line => { delete line.previous; }), /earlier instance/],
    [edit('restart', line => { line.previousBoot = uuid(5); }), /earlier instance/],
    [edit('revision', line => { line.value = uuid(6); }), /value the seed wrote/],
    [edit('revision', line => { line.run = 'fedcba9876543210'; }), /another run/],
    [edit('revision', line => { line.status = 'refused'; line.reason = 'missing'; }), /refused, missing/],
    [edit('revision', line => { line.device = '254:2'; }), /incomplete/],
    [{ ...good, reboot: good.revision }, /did not boot again/],
    [edit('reboot', line => { line.instance = JSON.parse(seedLine.split('\\u{a}')[0]).instance; }), /same instance/],
    [{ ...good, reboot: [{ replica: 0, state: 'tail_gone' }] }, /no output/],
    [{ ...good, reboot: capture('not json\n') }, /unreadable/],
    [{ ...good, reboot: capture('') }, /nothing printed/],
  ];
  for (const [captures, why] of cases) assert.throws(() => check(run, captures), why);
  assert.throws(() => check('fedcba9876543210', good), /another run/);
});
