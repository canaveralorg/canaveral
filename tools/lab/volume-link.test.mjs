import assert from 'node:assert/strict';
import test from 'node:test';
import { spawnSync } from 'node:child_process';
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const path = name => fileURLToPath(new URL(name, import.meta.url));

function execute(command, overrides = {}) {
  const dir = mkdtempSync(join(tmpdir(), 'cvl-links-'));
  const calls = join(dir, 'calls');
  try {
    copyFileSync(path('./volume-link.sh'), join(dir, 'link'));
    writeFileSync(calls, '');
    writeFileSync(join(dir, 'lab'), [
      '#!/usr/bin/env bash',
      'set -euo pipefail',
      '[[ $1 == run && $2 == cvl-lab-vol-"$9" && $3 == --root && $4 == -- && $5 == bash && $6 == -ec && $8 == volume-link ]] || exit 5',
      'slot=$9 verb=${10}',
      'shift 10',
      'echo "$slot $verb $*" >>"$CALLS"',
      'if [[ $slot:$verb == "$FAIL_STEP" ]]; then exit 6; fi',
      'case $slot:$verb in',
      '  a:preflight) echo 192.168.104.11/24 ;;',
      '  b:preflight) echo "$B_ADDRESS" ;;',
      '  c:preflight) echo 192.168.104.13/24 ;;',
      "  *:open) printf '%043d=\\n' \"$1\" ;;",
      '  *:peer|*:check|*:idle|*:close) ;;',
      '  *) exit 7 ;;',
      'esac',
    ].join('\n'), { mode: 0o700 });
    const result = spawnSync('bash', [join(dir, 'link'), command], { encoding: 'utf8',
      env: { ...process.env, CALLS: calls, FAIL_STEP: '', B_ADDRESS: '192.168.104.12/24',
        CANAVERAL_LAB_HOME: dir, CANAVERAL_LAB_PROFILE: 'cluster', ...overrides } });
    return { result, calls: readFileSync(calls, 'utf8').trim().split('\n').filter(Boolean).map(s => s.trim()) };
  } finally { rmSync(dir, { recursive: true, force: true }); }
}

test('storage links require a dedicated home and three distinct private addresses before creation', () => {
  for (const bad of [{ CANAVERAL_LAB_HOME: 'relative' }, { CANAVERAL_LAB_PROFILE: 'default' }]) {
    const { result, calls } = execute('up', bad);
    assert.equal(result.status, 2);
    assert.deepEqual(calls, []);
  }
  for (const address of ['192.168.104.11/24', '192.168.104.13/24', '192.168.104.255/24', '192.168.1.1/24',
    '192.168.104.12/24\n192.168.104.13/24']) {
    const { result, calls } = execute('up', { B_ADDRESS: address });
    assert.notEqual(result.status, 0);
    assert.ok(calls.every(step => step.endsWith('preflight')));
  }
});
test('storage links use one peer per other guest and verify all three links', () => {
  const { result, calls } = execute('up');
  assert.equal(result.status, 0, result.stderr);
  assert.deepEqual(calls.slice(0, 6), ['a preflight', 'b preflight', 'c preflight', 'a open 1', 'b open 2', 'c open 3']);
  const peers = calls.filter(step => step.includes(' peer '));
  assert.equal(peers.length, 6);
  for (const [i, slot] of ['a', 'b', 'c'].entries()) {
    for (const target of [1, 2, 3].filter(n => n !== i + 1)) {
      assert.ok(peers.includes(slot + ' peer ' + String(target).padStart(43, '0') + '= ' + target + ' 192.168.104.1' + target));
    }
  }
  assert.deepEqual(calls.slice(-3), ['a check 2', 'b check 3', 'c check 1']);
});
test('storage link rollback covers only attempted links and teardown refuses a busy guest', () => {
  for (const [step, expected] of [['b:open', ['a close', 'b close']], ['a:peer', ['a close', 'b close', 'c close']],
    ['b:check', ['a close', 'b close', 'c close']]]) {
    const { result, calls } = execute('up', { FAIL_STEP: step });
    assert.notEqual(result.status, 0);
    assert.deepEqual(calls.filter(s => s.endsWith('close')), expected);
  }
  for (const slot of ['a', 'b', 'c']) {
    const { result, calls } = execute('down', { FAIL_STEP: slot + ':idle' });
    assert.notEqual(result.status, 0);
    assert.ok(calls.every(step => step.endsWith('idle')));
  }
  assert.deepEqual(execute('down').calls, ['a idle', 'b idle', 'c idle', 'a close', 'b close', 'c close']);
});
test('storage driver setup rejects unrelated guests and checks packages before loading either module', () => {
  const script = path('./volume-driver-guest.sh');
  for (const args of [[], ['disposable-lab-volume-guests', 'd'], ['no', 'a']]) {
    assert.equal(spawnSync('bash', [script, ...args]).status, 2);
  }
  const lines = readFileSync(script, 'utf8');
  assert.match(lines, /\/etc\/canaveral-lab-guest/);
  assert.match(lines, /linux-headers-\$kernel/);
  assert.match(lines, /signed-by=\$scratch\/linbit\.gpg/);
  assert.match(lines, /sha256sum --strict -c[\s\S]*dpkg-deb -x[\s\S]*SPAAS=false[\s\S]*insmod/);
  assert.equal(lines.match(/^[a-f0-9]{64}  drbd-(?:dkms|utils)_.*\.deb$/gm)?.length, 2);
  assert.doesNotMatch(lines, /(?:modprobe -r|rmmod|dkms install|--force|apt-key)/);
});
