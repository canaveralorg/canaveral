// Offline tests for guest transfer ownership. limactl is a shell stub, and
// each case runs in its own Node process so its signals reach nothing else.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

const module_ = new URL('./phase1-transfer.mjs', import.meta.url).href;

// The guest name is the seventh argument. Every stub records its PID; a quick
// guest answers at once, and the others wait, for at most 20 s, for a release.
const limactl = `#!/bin/sh
echo $$ > "$STUB_DIR/$7.pid"
case $7 in
  quick*) ;;
  *) n=0; while [ ! -e "$STUB_DIR/release" ] && [ $n -lt 400 ]; do sleep 0.05; n=$((n + 1)); done ;;
esac
echo '{"ok":true}'
`;

const prelude = `
import assert from 'node:assert/strict';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { setTimeout as sleep } from 'node:timers/promises';
import { transfer } from ${JSON.stringify(module_)};
const warnings = [];
process.on('warning', warning => warnings.push(warning.name));
const dir = process.env.STUB_DIR;
const start = guest => transfer(guest, 'soak-guest', [], [], 15_000);
const listeners = () => ['SIGTERM', 'SIGINT'].map(signal => process.listenerCount(signal));
const running = async guests => {
  while (!guests.every(guest => existsSync(dir + '/' + guest + '.pid') && readFileSync(dir + '/' + guest + '.pid', 'utf8'))) {
    await sleep(10);
  }
};
const gone = guest => assert.throws(() => process.kill(Number(readFileSync(dir + '/' + guest + '.pid', 'utf8')), 0), { code: 'ESRCH' });
const failed = { message: 'Guest transfer or verification failed.' };
const held = prefix => Array.from({ length: 14 }, (_, i) => prefix + i);
`;

function drive(t, body) {
  const root = mkdtempSync(join(tmpdir(), 'phase1-transfer-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const bin = join(root, 'bin');
  mkdirSync(bin);
  writeFileSync(join(bin, 'limactl'), limactl, { mode: 0o755 });
  const result = spawnSync(process.execPath, ['--input-type=module', '-e', prelude + body], { encoding: 'utf8',
    timeout: 60_000, env: { ...process.env, PATH: bin + ':' + process.env.PATH, STUB_DIR: root } });
  assert.equal(result.status, 0, result.stderr || `ended by ${result.signal}`);
}

test('phase1 guest transfers share one listener per signal across more than eleven in flight', t => {
  drive(t, `
const guests = held('held');
const all = guests.map(start);
assert.deepEqual(listeners(), [1, 1]);
await running(guests);
assert.deepEqual(await start('quick'), { ok: true });
assert.deepEqual(listeners(), [1, 1], 'kept while others are in flight');
writeFileSync(dir + '/release', '');
assert.deepEqual(await Promise.all(all), guests.map(() => ({ ok: true })));
assert.deepEqual(listeners(), [0, 0]);
await sleep(0);
assert.deepEqual(warnings, []);
`);
});

test('phase1 guest transfers are all cancelled by SIGTERM or SIGINT and register again afterwards', t => {
  drive(t, `
for (const [signal, other] of [['SIGTERM', 'SIGINT'], ['SIGINT', 'SIGTERM']]) {
  const guests = held(signal);
  const all = guests.map(start);
  await running(guests);
  process.kill(process.pid, signal);
  for (const result of await Promise.allSettled(all)) {
    assert.equal(result.status, 'rejected');
    assert.equal(result.reason.message, failed.message);
  }
  guests.forEach(gone);
  assert.deepEqual(listeners(), [0, 0], signal + ' then ' + other);
}
// A signal owner outside this module keeps the process alive past the first
// signal. A transfer started after it is owned again.
process.on('SIGTERM', () => {});
const first = start('before');
await running(['before']);
process.kill(process.pid, 'SIGTERM');
await assert.rejects(first, failed);
const later = start('after');
assert.deepEqual(listeners(), [2, 1]);
await running(['after']);
process.kill(process.pid, 'SIGTERM');
await assert.rejects(later, failed);
gone('after');
assert.deepEqual(listeners(), [1, 0]);
assert.deepEqual(warnings, []);
`);
});
