import assert from 'node:assert/strict';
import test from 'node:test';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { sha256 } from './remote-volume.mjs';
import { main as replicate } from './replicated-volume.mjs';
import { client, exercise, serviceScripts } from './volume-service.mjs';

const run = '0123456789abcdef';
const boot = '81071e73-d106-4b67-8169-bf236ad8a142';
const digest = '2b'.repeat(32);
const signal = new AbortController().signal;

function testClient(mutate) {
  const events = [];
  const invoke = async ({ role, verb, args, timeoutS }) => {
    const slot = ({ target: 'a', first: 'b', second: 'c' })[role];
    assert.equal(args.length, 1);
    assert.ok(timeoutS >= 90 && timeoutS <= 900);
    const data = { run, slot, verb, owner: args[0], boot, uptime: '5.10', result: 'played' };
    const output = { code: 0 };
    mutate?.(data, output);
    return { stdout: JSON.stringify(data) + '\n', ...output };
  };
  const ask = client({ run, signal, boots: { c: { boot, time: 5 } }, evidence: { event: (...v) => events.push(v) },
    invoke: { compute: invoke, attachment: invoke } });
  return { ask, events };
}

test('storage service binds results to the run, guest, storage owner, operation and clock', async () => {
  const probe = o => o.ask('compute', 'c', 'probe', 'b', 'played');
  const stage = facts => testClient(data => Object.assign(data, { result: 'staged' }, facts))
    .ask('compute', 'c', 'stage', 'a', 'staged');
  const media = sha256(readFileSync(new URL('./media-playback.mjs', import.meta.url)));
  await stage({ media_sha256: media, replica_sha256: digest });
  await assert.rejects(stage({ media_sha256: media }), /unverified/);
  await assert.rejects(stage({ media_sha256: media, replica_sha256: 'unverified' }), /unverified/);
  await assert.rejects(stage({ media_sha256: digest, replica_sha256: digest }), /unverified/);
  const success = testClient();
  await probe(success);
  assert.deepEqual(success.events.map(([name]) => name), ['step', 'checked']);
  for (const fields of [{ run: run.toUpperCase() }, { owner: 'a' }, { slot: 'a' }, { verb: 'stop' },
    { result: 'healthy' }, { boot: boot.replace('810', '910') }, { uptime: '4.99' }, { uptime: '5' },
    { uptime: 5.11 }, { uptime: '9'.repeat(500) + '.11' }]) {
    const bad = testClient(facts => Object.assign(facts, fields));
    await assert.rejects(probe(bad));
    assert.deepEqual(bad.events.map(([name]) => name), ['step']);
  }
  for (const fields of [{ owner: 'b' }, { run: 'other' }, { slot: 'a' }, { verb: 'attach' }]) {
    const bad = testClient(facts => Object.assign(facts, fields));
    await assert.rejects(bad.ask('attachment', 'c', 'detach', 'a'));
  }
});

test('storage service stops on incomplete, interrupted, duplicated or failed guest results', async () => {
  for (const fields of [{ stdout: '' }, { stdout: '{}\n{}\n' }, { code: null }, { code: 42 }, { timedOut: true }, { aborted: true }]) {
    const bad = testClient((_, out) => Object.assign(out, fields));
    await assert.rejects(bad.ask('compute', 'c', 'probe', 'a', 'played'));
    assert.equal(bad.events.length, 1);
  }
});

async function drive(calls, fail, secondDigest = digest) {
  const log = step => {
    calls.push(step);
    if (fail === step) throw new Error('injected');
  };
  await exercise({
    expect: async (slot, verb, expected) => log(slot + ':' + verb + '=' + expected),
    call: async (slot, verb) => {
      log(slot + ':' + verb);
      return slot === 'a' ? digest : secondDigest;
    },
    observe: step => log(step),
    settle: async (name, state) => {
      if (name.endsWith('-degraded') || name.endsWith('-played')) {
        const owner = name[0];
        assert.deepEqual(state, { primary: owner, isolated: owner === 'a' ? 'b' : 'a', held: owner });
      }
      log(name);
    },
    run: async (_kind, slot, verb, owner, expected) => {
      log(slot + ':' + verb + '/' + owner + (expected ? '=' + expected : ''));
    },
  });
}

test('storage service isolates each secondary during playback and unmounts before moving the export', async () => {
  const calls = [];
  await drive(calls);
  assert.deepEqual(calls, [
    'c:stage/a=staged',
    ...['a', 'b'].flatMap(s => {
      const t = s === 'a' ? 'b' : 'a';
      return [s + ':primary=primary', s + '-promoted', s + ':export/' + s, s + ':check-export/' + s,
        'c:attach/' + s, 'c:check-attach/' + s, 'c:mount/' + s + '=mounted',
        'c:check-attach/' + s + '=mounted', 'c:start/' + s + '=healthy',
        s + '-serving', t + ':cut-secondary=isolated', s + '-degraded', 'c:probe/' + s + '=played', s + '-played',
        t + ':heal=healed', s + '-rejoined', 'c:verify/' + s + '=healthy', 'c:stop/' + s + '=unmounted',
        'c:check-attach/' + s + '=unmounted', 'c:detach/' + s, s + ':withdraw/' + s, s + '-withdrawn', s + ':secondary=secondary', s + '-offline'];
    }),
    'c:down=down', 'b:down=down', 'a:down=down', 'a:cold', 'b:cold', 'equal-clean-filesystems', 'c:retire/b=clean',
  ]);
});

test('storage service never advances past a failed step or retires mismatching cold filesystems', async () => {
  const all = [];
  await drive(all);
  for (const step of all) {
    const calls = [];
    await assert.rejects(drive(calls, step), /injected/);
    assert.deepEqual(calls, all.slice(0, all.indexOf(step) + 1));
  }
  for (const wrong of ['a'.repeat(64), '', digest.slice(1)]) {
    const calls = [];
    await assert.rejects(drive(calls, undefined, wrong), /cold filesystem/);
    assert.equal(calls.at(-1), 'b:cold');
  }
});

test('storage service requires idle consumers and both exports gone before cleanup on any guest', async () => {
  for (const blocked of [null, 'a', 'b', 'c', 'cleanup-a', 'cleanup-b', 'interrupt']) {
    const root = mkdtempSync(join(tmpdir(), 'cvl-service-'));
    const dir = join(root, 'evidence');
    const calls = [];
    const runnerFor = trial => async ({ role, verb, args }) => {
      const slot = ({ target: 'a', first: 'b', second: 'c' })[role];
      calls.push(slot + ':' + verb);
      assert.deepEqual(args, ['service']);
      assert.equal(trial, run);
      if (verb === 'cleanup' && blocked === 'cleanup-' + slot) return { code: 1 };
      if (verb === 'pre-clean' && blocked === 'interrupt') return { code: null, aborted: true };
      const value = verb === 'cleanup' ? 'clean' : slot === blocked ? 'busy' : 'idle';
      const clock = boot.slice(0, -1) + slot;
      return { code: 0, stdout: [run, slot, verb, clock, '5.00', value].join(' ') + '\n' };
    };
    try {
      const result = await replicate(['--confirm=disposable-lab-volume-guests', '--cleanup=' + run, dir],
        { CANAVERAL_LAB_PROFILE: 'cluster', CANAVERAL_LAB_HOME: '/private/lab' },
        { runnerFor, serviceFor: () => { return () => assert.fail('unexpected service start'); }, serviceClaim: 'test' });
      const evidence = JSON.parse(readFileSync(join(dir, 'result.json'), 'utf8'));
      assert.equal(result, blocked === 'interrupt' ? 4 : blocked ? 1 : 0);
      assert.equal(evidence.status, blocked === 'interrupt' ? 'interrupted' : blocked ? 'failed' : 'cleaned');
      assert.equal(evidence.claim, null);
      assert.equal(JSON.parse(readFileSync(join(dir, 'run.json'), 'utf8')).claim, null);
      assert.equal(evidence.cleanup.clean, !blocked);
      assert.deepEqual(evidence.cleanup.residues, blocked === 'cleanup-b' ? ['b', 'c'] : blocked ? ['a', 'b', 'c'] : []);
      const cleanup = calls.filter(step => step.endsWith(':cleanup'));
      if (blocked === 'cleanup-a') assert.deepEqual(cleanup, ['a:cleanup']);
      else if (blocked === 'cleanup-b') assert.deepEqual(cleanup, ['a:cleanup', 'b:cleanup']);
      else if (blocked) assert.deepEqual(cleanup, []);
      else assert.deepEqual(calls, ['a:pre-clean', 'b:pre-clean', 'c:pre-clean', 'a:cleanup', 'b:cleanup', 'c:cleanup']);
    } finally {
      rmSync(root, { force: true, recursive: true });
    }
  }
});

test('storage service embeds the exact guest guards, limits formatting to the first mount and refuses other guests', () => {
  const { attachment, compute } = serviceScripts();
  assert.ok(compute.includes(attachment));
  assert.ok(compute.includes(readFileSync(new URL('./directory-replica.sh', import.meta.url), 'utf8')));
  assert.equal(spawnSync('bash', ['-n'], { input: compute }).status, 0);
  const mount = compute.slice(compute.indexOf('mount_volume()'), compute.indexOf('idle()'));
  assert.ok(mount.indexOf('identify') >= 0);
  assert.ok(mount.indexOf('if [[ $owner == a ]]') < mount.indexOf('mkfs.ext4'));
  assert.match(mount, /! -e filesystem[\s\S]*wipefs --no-act[\s\S]*cmp -n 8388608[\s\S]*mkfs\.ext4[\s\S]*else[\s\S]*e2fsck -fn/);
  assert.equal(mount.match(/mkfs\.ext4/g)?.length, 1);
  for (const args of [['stage', run, 'first'], ['stage', run, 'second', 'not-confirmed', 'a'],
    ['mount', run, 'second', 'disposable-lab-volume-guests', 'c']]) {
    const result = spawnSync('bash', ['-c', compute, 'guest', ...args], { encoding: 'utf8' });
    assert.equal(result.status, 1);
    assert.equal(result.stdout, '');
    assert.match(result.stderr, /refused: arguments/);
  }
});
