import assert from 'node:assert/strict';
import test from 'node:test';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { spawnSync } from 'node:child_process';
import { sha256 } from './remote-volume.mjs';
import { blockDigest, main, record } from './replicated-volume.mjs';

const env = { CANAVERAL_LAB_PROFILE: 'cluster', CANAVERAL_LAB_HOME: '/private/lab' };
const confirm = '--confirm=disposable-lab-volume-guests';
const ids = ['a', 'b', 'c'];
const id = slot => ids.indexOf(slot);
const baseBoot = 'ae194d92-c22e-43e8-be08-35c8507265e';
function status(run, slot, { leader, blank, partition, open }) {
  const role = s => (s === leader || (s === 'a' && partition && open)) ? 'Primary' : 'Secondary';
  const disk = s => s === 'c' ? 'Diskless' : blank ? 'Inconsistent' : 'UpToDate';
  const endpoint = s => ({ address: '10.77.0.' + (1 + id(s)), port: 7789, family: 'ipv4' });
  return { name: 'cvl-' + run, 'node-id': id(slot), role: role(slot),
    devices: [{ minor: 71, volume: 0, 'disk-state': disk(slot), open: open && slot === 'a', quorum: !partition || slot !== 'a' }],
    connections: ids.filter(s => s !== slot).map(s => {
      const connected = !partition || (s !== 'a' && slot !== 'a');
      return { 'peer-node-id': id(s), 'connection-state': connected ? 'Connected' : 'Connecting',
        'peer-role': connected ? role(s) : 'Unknown',
        paths: [{ this_host: endpoint(slot), remote_host: endpoint(s), established: connected }],
        peer_devices: [{ volume: 0, 'peer-disk-state': connected ? disk(s) : 'DUnknown',
          'replication-state': connected ? 'Established' : 'Off', 'out-of-sync': blank ? 4 : 0 }] };
    }) };
}

async function trial(change = () => {}, cleanup = false) {
  const root = mkdtempSync(join(tmpdir(), 'cvl-drbd-'));
  const dir = join(root, 'run');
  const calls = [];
  const state = { blank: true, partition: false, open: false, leader: null, newData: false, healed: false, down: 0 };
  const runnerFor = run => async ({ role, verb }) => {
    const slot = ({ target: 'a', first: 'b', second: 'c' })[role];
    calls.push(slot + ':' + verb);
    const block = s => blockDigest(run, state.newData && (s === 'b' || state.healed) ? 'second' : 'first');
    const result = { slot, verb, code: 0, state, value: verb, run };
    switch (verb) {
      case 'preflight': result.value = 'ready'; break;
      case 'prepare': result.value = 'prepared'; break;
      case 'status': result.value = status(run, slot, state); break;
      case 'seed': state.blank = false; result.value = 'seeded'; break;
      case 'primary': state.leader = slot; break;
      case 'hold': state.open = true; result.value = block(slot); break;
      case 'isolate': state.partition = true; result.value = 'isolated'; break;
      case 'reject-1': case 'reject-2': result.value = 'pwrite:EIO'; break;
      case 'read': case 'raw': result.value = block(slot); break;
      case 'replace': state.newData = true; result.value = block(slot); break;
      case 'release': state.open = false; result.value = 'released'; break;
      case 'secondary': if (state.leader === slot) state.leader = null; break;
      case 'heal': state.healed = true; state.partition = false; result.value = 'healed'; break;
      case 'down': state.down++; break;
      case 'cleanup': result.value = 'clean'; break;
      case 'up': break;
      default: assert.fail('unknown operation');
    }
    change(result);
    const value = typeof result.value === 'object' ? JSON.stringify(result.value) : result.value;
    const line = [run, slot, verb, baseBoot + slot, calls.length + '.00', value].join(' ') + '\n';
    return { code: result.code, stdout: line, stderr: '', timedOut: result.timedOut, aborted: result.aborted };
  };
  try {
    const command = [confirm, ...(cleanup ? ['--cleanup=0123456789abcdef'] : []), dir];
    const code = await main(command, env, { runnerFor, maxSamples: 1 });
    const data = JSON.parse(readFileSync(join(dir, 'result.json'), 'utf8'));
    return { code, data, calls };
  } finally { rmSync(root, { force: true, recursive: true }); }
}

test('replicated volume checks both physical copies before healing and after stopping', async () => {
  const { code, calls, data } = await trial();
  assert.equal(code, 0);
  assert.equal(data.checkpoints.length, 7);
  assert.deepEqual(calls.slice(calls.indexOf('a:reject-2'), calls.indexOf('a:reject-2') + 4),
    ['a:reject-2', 'a:raw', 'b:raw', 'b:read']);
  assert.deepEqual(calls.slice(-8), ['c:down', 'b:down', 'a:down', 'a:raw', 'b:raw', 'a:cleanup', 'b:cleanup', 'c:cleanup']);
  assert.ok(calls.indexOf('a:reject-1') < calls.indexOf('b:primary'));
  assert.ok(calls.indexOf('b:replace') < calls.indexOf('a:reject-2'));
  assert.ok(calls.indexOf('a:release') < calls.indexOf('a:heal'));
  assert.ok(data.cleanup.clean);
});
test('replicated volume requires the right disk, both peer views and a diskless vote', async () => {
  for (const breakView of [
    v => { v.devices[0].minor++; },
    v => { v.connections[0].paths[0].remote_host.address = '127.0.0.1'; },
    v => { v.connections[1] = v.connections[0]; },
    v => { v.connections[0].peer_devices[0]['out-of-sync']++; },
    v => { v.connections[1]['connection-state'] = 'Connecting'; },
    v => { v.connections[1].peer_devices[0]['peer-disk-state'] = 'UpToDate'; },
    v => { v.connections[0].paths[0].established = false; },
  ]) {
    const result = await trial(({ slot, state, value, verb }) => {
      if (slot === 'a' && verb === 'status' && !state.blank) breakView(value);
    });
    assert.notEqual(result.code, 0);
    assert.ok(!result.calls.includes('a:hold'));
  }
});
test('replicated volume requires quorum on the replacement and its loss on the old primary', async () => {
  for (const expected of ids) {
    const result = await trial(({ slot, state, value, verb }) => {
      if (verb === 'status' && slot === expected && state.partition) value.devices[0].quorum = slot === 'a';
    });
    assert.equal(result.code, 3);
    assert.ok(!result.calls.includes('b:primary'));
  }
});
test('replicated volume refuses a closed writer, hung write or error outside pwrite', async () => {
  for (const verb of ['reject-1', 'reject-2']) {
    for (const value of ['open:EIO', 'fsync:EIO', 'pwrite:ENOSPC', 'written', '']) {
      assert.equal((await trial(event => { if (event.verb === verb) event.value = value; })).code, value ? 1 : 3);
    }
    assert.equal((await trial(event => { if (event.verb === verb) event.timedOut = true; })).code, 3);
  }
  assert.equal((await trial(({ verb, state, value, slot }) => {
    if (verb === 'status' && state.open && slot === 'a') value.devices[0].open = false;
  })).code, 3);
});
test('replicated volume catches stale bytes even if a later resync would mask them', async () => {
  for (const point of ['before', 'isolated', 'after', 'offline']) {
    const result = await trial(event => {
      const { state: s, verb, slot, run } = event;
      if (verb !== 'raw') return;
      if ((point === 'before' && !s.partition && !s.healed && slot === 'b') ||
          (point === 'isolated' && s.newData && s.partition && slot === 'a') ||
          (point === 'after' && s.healed && !s.down && slot === 'b') ||
          (point === 'offline' && s.down === 3 && slot === 'a')) event.value = blockDigest(run, 'stale');
    });
    assert.equal(result.code, 1);
    assert.ok(result.data.cleanup.clean);
  }
});
test('replicated volume rejects a stale boot, alias guest, wrong run or malformed record', () => {
  const run = '0123456789abcdef';
  const line = [run, 'a', 'up', baseBoot + 'a', '34.90', 'up\n'].join(' ');
  const boots = {};
  assert.equal(record(line, 'a', 'up', run, boots), 'up');
  for (const bad of [line + line, line.trim(), line.replace('34.90', '31.21'), line.replace(baseBoot + 'a', baseBoot + 'b'),
    line.replace('34.90', 'NaN'), line.replace(' a ', ' c '), line.replace(' up ', ' raw '), line.replace(run, run.replace('a', 'b'))]) {
    assert.throws(() => record(bad, 'a', 'up', run, boots));
  }
  assert.throws(() => record(line.replace(' a ', ' b '), 'b', 'up', run, boots));
});
test('replicated volume refuses a guest before preparation and cleans failures on every touched guest', async () => {
  const refuse = await trial(event => { if (event.slot === 'c' && event.verb === 'preflight') event.code = 2; });
  assert.equal(refuse.code, 2);
  assert.deepEqual(refuse.calls, ['a:preflight', 'b:preflight', 'c:preflight']);
  const interrupt = await trial(event => { if (event.verb === 'isolate') event.aborted = true; });
  assert.equal(interrupt.code, 4);
  assert.deepEqual(interrupt.calls.slice(-3), ['a:cleanup', 'b:cleanup', 'c:cleanup']);
  const residue = await trial(event => { if (event.verb === 'cleanup' && event.slot === 'b') event.code = 1; });
  assert.equal(residue.code, 1);
  assert.deepEqual(residue.data.cleanup, { clean: false, residues: ['b'] });
  const clean = await trial(undefined, true);
  assert.equal(clean.code, 0);
  assert.equal(clean.data.status, 'cleaned');
  assert.equal(clean.data.claim, null);
  assert.deepEqual(clean.calls, ['a:cleanup', 'b:cleanup', 'c:cleanup']);
});
test('replicated volume uses the guest byte pattern and refuses an unmarked machine', () => {
  const path = new URL('./replicated-volume-guest.sh', import.meta.url);
  const guest = readFileSync(path, 'utf8');
  const run = '0123456789abcdef';
  const pattern = guest.slice(guest.indexOf('pattern()'), guest.indexOf('digest()'));
  for (const name of ['first', 'second', 'stale']) {
    const data = spawnSync('/bin/bash', ['-ec', 'run=$1\n' + pattern + '\npattern "$2"', 'pattern', run, name]);
    assert.equal(data.status, 0);
    assert.equal(data.stdout.length, 4096);
    assert.equal(sha256(data.stdout), blockDigest(run, name));
  }
  for (const args of [['prepare', run, 'target', 'wrong'], ['up', 'invalid', 'second', confirm.slice(10)],
    ['seed', run, 'third', confirm.slice(10)], ['preflight', run, 'first', confirm.slice(10)]]) {
    const child = spawnSync('/bin/bash', ['-ec', guest, 'guest', ...args], { encoding: 'utf8' });
    assert.notEqual(child.status, 0);
    assert.match(child.stderr, /^replica guest refused: (arguments|slot|guest)/);
  }
  assert.doesNotMatch(guest, /--force|--discard-my-data|--overwrite-data-of-peer/);
});
