import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';
import { checkRange, checkResume, localEndpoint } from './media-playback.mjs';

test('media playback accepts only an exact partial response at both source offsets', () => {
  const size = 40 << 20;
  const length = 128 << 10;
  for (const start of [0, size / 2]) {
    const end = start + length - 1;
    const valid = 'bytes ' + start + '-' + end + '/' + size;
    const reply = (range, code = 206, bytes = length) => ({
      status: code, headers: new Headers({ 'Content-Range': range, 'Content-Length': String(bytes) }),
    });
    checkRange(reply(valid), start, length, size);
    for (const bad of [reply(valid, 200), reply(valid, 206, length + 1), reply('bytes */' + size),
      reply('bytes ' + (start + 1) + '-' + (end + 1) + '/' + size),
      reply('bytes ' + start + '-' + end + '/' + (size + 1))]) {
      assert.throws(() => checkRange(bad, start, length, size), /range response/);
    }
    assert.throws(() => checkRange(reply(valid), size - 1, length, size), /range bounds/);
  }
});
test('media playback needs a later generation and the saved item and position in both API views', () => {
  const saved = { id: 'm', generation: '7', ticks: 99000000 };
  const entry = (id, ticks) => ({ Id: id, UserData: { PlaybackPositionTicks: ticks } });
  const result = ({ generation = '8', item = 'm', current = saved.ticks, listed = saved.ticks,
    resumeItem = 'm', position = saved.ticks, present = true } = {}) => checkResume(saved, generation, { Id: item },
    position, { PlaybackPositionTicks: current }, { Items: present ? [entry(resumeItem, listed)] : [] });
  result();
  for (const bad of [{ generation: '7' }, { generation: '6' }, { generation: '09' }, { generation: 'bad' },
    { item: 'n' }, { current: 0 }, { current: saved.ticks + 1 }, { listed: saved.ticks - 1 }, { resumeItem: 'n' },
    { position: saved.ticks + 1 }, { present: false }]) assert.throws(() => result(bad));
});
test('media playback keeps requests on loopback and refuses outside the disposable guest', () => {
  assert.equal(localEndpoint('/health').href, 'http://127.0.0.1:8096/health');
  for (const path of ['//example.org/', 'http://127.0.0.1:80/', 'http://guest@127.0.0.1:8096/',
    '/foo?other', '/bar#tail', 'https://127.0.0.1:8096/']) assert.throws(() => localEndpoint(path), /URL/);
  const target = fileURLToPath(new URL('./media-playback.mjs', import.meta.url));
  for (const args of [['init'], ['status', 'wrong-guest'], ['unauthorised', 'disposable-guest']]) {
    const result = spawnSync(process.execPath, [target, ...args], { encoding: 'utf8' });
    assert.equal(result.status, 1);
    assert.equal(result.stdout, '');
    assert.equal(result.stderr, 'Media check stopped at preflight (check failed).\n');
  }
});
test('directory replica requires a live task and read-only media before serving on guest loopback', () => {
  const path = fileURLToPath(new URL('./directory-replica.sh', import.meta.url));
  const script = readFileSync(path, 'utf8');
  assert.match(script, /mount_flags media ro/);
  const dir = mkdtempSync(join(tmpdir(), 'replica-start-'));
  try {
    mkdirSync(join(dir, 'run'));
    const functions = script.slice(script.indexOf('cancel_start()'), script.indexOf('healthy()'));
    const launch = generation => spawnSync('bash', ['-c', [
      'set -euo pipefail', 'root="$PWD"; service=cvl-pilot', functions,
      'mount_flags() { :; }; mountpoint() { :; }; findmnt() { echo ext4; }; stat() { echo 0:0:700; }',
      'systemd-run() { :; }; systemctl() { SECONDS=1000; }',
      'start ' + generation + ' image@sha256:' + '1'.repeat(64),
    ].join('\n')], { cwd: dir, encoding: 'utf8' });
    // The owner is still pulling at the deadline, so there is no running marker.
    const timeout = launch(8);
    assert.equal(timeout.status, 1);
    assert.match(timeout.stderr, /Launch cancelled/);
    assert.ok(existsSync(join(dir, 'run/cancel-8')));
    assert.ok(!existsSync(join(dir, 'run/closed-8')));
    assert.doesNotMatch(launch(8).stderr, /Launch cancelled/);
  } finally { rmSync(dir, { recursive: true, force: true }); }
  assert.match(script, /NetworkNamespacePath=\/proc\/\$pid\/ns\/net/);
  assert.match(script, /--socket-property=ListenStream=127\.0\.0\.1:8096/);
  const listen = script.slice(script.indexOf('listen()'), script.indexOf('stop()'));
  assert.ok(listen.indexOf('healthy "$pid"') >= 0 && listen.indexOf('healthy "$pid"') < listen.indexOf('systemd-run'));
  const check = script.slice(script.indexOf('healthy()'), script.indexOf('listen()'));
  const probe = (body, task, status) => spawnSync('bash', ['-c', [
    'set -euo pipefail', check, 'task() { echo "$current"; }',
    'nsenter() { echo "$response"; return "$rc"; }', 'healthy 42',
  ].join('\n')], { env: { ...process.env, response: body, current: String(task), rc: String(status) } }).status;
  assert.equal(probe('Healthy', 42, 0), 0);
  assert.notEqual(probe('Unhealthy', 42, 0), 0);
  assert.notEqual(probe('Healthy', 42, 22), 0);
  assert.notEqual(probe('Healthy', 43, 0), 0);
  assert.notEqual(spawnSync('bash', [path, 'not-the-token', 'prepare', 'local']).status, 0);
});
test('media access requires an interactive owner and never prints or passes a code in arguments', () => {
  const script = fileURLToPath(new URL('./media-connect.sh', import.meta.url));
  const command = readFileSync(script, 'utf8');
  assert.match(command, /read -rs code/);
  assert.match(command, /printf '%s\\n' "\$code" \| limactl/);
  assert.doesNotMatch(command, /(?:node|limactl).*"\$code"|\/private\/admin/);
  const result = spawnSync('bash', [script], { input: '123456\n', encoding: 'utf8' });
  assert.equal(result.status, 2);
  assert.doesNotMatch(result.stdout + result.stderr, /123456/);
});
