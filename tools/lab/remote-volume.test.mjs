// Offline tests for the NVMe over TCP storage handover rehearsal. Nothing here
// starts Lima, a guest, a kernel module or a network connection. A fake guest
// models what the target, the two initiators and the first host's open file
// descriptor do, and answers in the real record grammar, so the parser, the
// assessments, the evidence and the cleanup run as they do live. The real guest
// script is exercised only through its pure predicates and its refusals, which
// happen before it touches anything.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  assessAttempt, assessConnect, assessDenied, assessExposure, assessPreflight, assessRegions, assessWithdraw, claim, confirmToken,
  createEvidence, exitCodes, expectedRegions, hostnqnFor, main, nqnFor, parseArgs, parseRecords, pattern, roles, sha256, trialSource, VolumeError,
  volumeBytes,
} from './remote-volume.mjs';

const guestPath = fileURLToPath(new URL('./remote-volume-guest.sh', import.meta.url));
const guestText = readFileSync(guestPath, 'utf8');
const env = { CANAVERAL_LAB_HOME: '/fixture/lab-home', CANAVERAL_LAB_PROFILE: 'cluster' };
const secondaryUuid = '00000000-0000-4000-8000-0000000000aa';
const scratch = [];
const scratchDir = prefix => { const dir = mkdtempSync(join(tmpdir(), prefix)); scratch.push(dir); return dir; };

// ------------------------------------------------------------ fake guest
class Refusal extends Error {}
class GuestFailure extends Error {}

function records(run, role, verb, facts, status = true) {
  const body = Object.entries({ verb, run, role, ...facts }).map(([k, v]) => `${k}=${v}`);
  return `${body.join('\n')}\n${status ? 'status=ok\n' : ''}`;
}

// What the storage does. `faults` break one property at a time.
function fakeLab(run, faults = {}) {
  const tags = ['base0', 'base1', 'base2', 'base3']; // what each region of the scratch file holds
  const exported = {};
  const logs = new Map();
  const calls = [];
  const emitted = new Map(); // verb -> keys, for the script parity test
  let uuids = 0;
  const others = ['192.168.104.2'];
  const hashes = () => Object.fromEntries(tags.map((tag, i) => [`r${i}`, sha256(pattern(run, tag))]));
  const bump = key => logs.set(key, (logs.get(key) ?? 0) + 1);
  const logged = (kind, tag, hostnqn) => logs.get(`${kind}:${tag}:${kind === 'not-allowed' ? hostnqn : ''}`) ?? 0;
  const live = role => exported[role]?.enabled === true;
  const refuse = slug => { throw Object.assign(new Refusal(slug), { slug }); };
  const verbs = {
    preflight: ({ role }) => {
      if (faults.hostname?.[role]) refuse('hostname');
      return {
        hostname: roles[role].hostname, kernel: '6.8.0-147-generic', nvme_cli: 'nvme_version_2.8__git_2.8_',
        overlay: roles[role].address, marker: 'ok',
        ...(role === 'target' ? { nvmet_clean: '1', fs: 'ext2_ext3', other_ipv4: others.join(',') } : { nvme_tcp: '1' }),
      };
    },
    'target-prepare': () => ({ volume_bytes: String(volumeBytes), ...hashes() }),
    'target-export': ({ args: [tag, hostnqn] }) => {
      exported[tag] = { hostnqn, uuid: `00000000-0000-4000-8000-00000000000${++uuids}`, enabled: true };
      return {
        nqn: nqnFor(run, tag), hostnqn, ns_uuid: exported[tag].uuid, allow_any_host: '0', allowed_hosts: hostnqn, ns_enabled: '1',
        listeners: faults.listeners ?? '10.77.0.1:4420',
      };
    },
    'target-exposure': () => ({
      listeners: '10.77.0.1:4420', other_ipv4: others.join(','), closed_local: ['127.0.0.1', ...others].join(','),
      open_local: faults.openLocal ?? '',
    }),
    'target-read': () => ({ volume_bytes: String(volumeBytes), ...hashes() }),
    'target-log': ({ args: [kind, tag, hostnqn] }) => ({ kind, matches: String(logged(kind, tag, hostnqn)) }),
    'target-withdraw': ({ args: [tag] }) => {
      delete exported[tag]; // the kernel removes the subsystem: a later connect names an unknown NQN
      return {
        [`${tag}_acl_removed`]: '1', [`${tag}_ns_disabled`]: '1', [`${tag}_ns_disabled_ns`]: '1766000000000000000',
        [`${tag}_unlinked`]: '1', [`${tag}_removed`]: '1', [`${tag}_order`]: 'acl-ns-unlink-remove', listeners: '',
      };
    },
    'initiator-probe': ({ args: [csv] }) => ({
      reachable: '1', closed: csv === 'none' ? '' : csv, open: faults.probeOpen ?? '',
    }),
    'initiator-attempt': ({ role, args: [tag, hostnqn] }) => {
      const e = exported[tag];
      const allowed = e && e.hostnqn === hostnqn && e.enabled;
      const result = allowed || (faults.allowSecondEarly && role === 'second') ? 'connected' : 'refused';
      if (!e) bump(`invalid-subsystem:${tag}:`);
      else if (!allowed && !faults.noRefusalLog) bump(`not-allowed:${tag}:${hostnqn}`);
      return {
        before: '', after: result === 'connected' ? 'nvme9' : '', connect_rc: result === 'connected' ? '0' : '1', result,
        ...(result === 'connected' ? { new_controllers: 'nvme9' } : {}),
      };
    },
    'initiator-connect': ({ role, args: [uuid, hostnqn] }) => {
      assert.equal(exported[role].uuid, uuid);
      return {
        nqn: nqnFor(run, role), controller: 'nvme0', device: 'nvme0n1', ctrl_state: 'live', ctrl_transport: 'tcp',
        ctrl_address: `traddr=10.77.0.1,trsvcid=4420,src_addr=${roles[role].address}`, ctrl_hostnqn: hostnqn, ns_uuid: uuid,
        size_bytes: String(volumeBytes), oncs: '0x5f', reservations: faults.reservations ?? 'absent',
      };
    },
    'initiator-write': ({ role, args: [region, tag] }) => {
      if (!live(role)) throw new GuestFailure('write on a withdrawn export');
      tags[Number(region)] = tag;
      return { region, flushed: '1', sha: sha256(pattern(run, tag)) };
    },
    'initiator-read': ({ role }) => {
      if (!live(role)) throw new GuestFailure('read on a withdrawn export');
      return hashes();
    },
    'holder-start': () => ({ holder_fd: '/dev/nvme0n1', holder_alive: '1', holder_write: faults.noControl ? '' : 'flushed' }),
    'holder-attempt': ({ args: [n] }) => {
      const region = n === '1' ? 1 : 3;
      const tag = `stale${n}`;
      const base = { attempt_n: n, attempt_region: String(region) };
      if (faults.stale === 'hang') return { ...base, attempt: 'hung', attempt_rc: 'none', attempt_err: 'none' };
      if (faults.stale === 'lands') { tags[region] = tag; return { ...base, attempt: 'ok', attempt_rc: '0', attempt_err: '' }; }
      if (faults.stale === 'silent') tags[region] = tag; // reported as an error, yet it reached the file
      return { ...base, attempt: 'error', attempt_rc: '1', attempt_err: 'pwrite:EIO' };
    },
    'initiator-state': () => ({
      controller: 'nvme0', ctrl_state: faults.stillLive ? 'live' : 'connecting', subsystems: '0', holder_alive: '1',
    }),
    'initiator-teardown': () => ({ residue: 'none' }),
    cleanup: ({ role }) => ({ cleanup: 'run-dir', residue: faults.residue?.[role] ?? 'none' }),
  };
  const runner = async request => {
    const { role, verb } = request;
    calls.push({ role, verb, args: request.args });
    if (faults.failOn === verb) return { code: 1, stdout: records(run, role, verb, {}, false), stderr: 'boom: no space left on device\n', timedOut: false };
    if (faults.timeoutOn === verb) return { code: null, stdout: '', stderr: '', timedOut: true, aborted: false };
    if (faults.abortOn === verb) {
      process.emit('SIGINT');
      return { code: null, stdout: '', stderr: '', timedOut: false, aborted: true };
    }
    let facts;
    try {
      facts = verbs[verb](request);
    } catch (error) {
      if (error instanceof Refusal) {
        return { code: 2, stdout: records(run, role, verb, { refused: error.slug }, false), stderr: `refused: ${error.message}\n`, timedOut: false };
      }
      if (error instanceof GuestFailure) return { code: 1, stdout: records(run, role, verb, {}, false), stderr: `${error.message}\n`, timedOut: false };
      throw error;
    }
    facts.boot = '4284665f-404b-476a-bb78-e49c457690a' + Object.keys(roles).indexOf(role);
    facts.uptime = '10.05';
    if (verb === 'target-read') Object.assign(facts, faults.clock);
    emitted.set(verb, new Set([...(emitted.get(verb) ?? []), ...Object.keys(facts)]));
    let stdout = records(run, role, verb, facts);
    if (faults.truncateOn === verb) stdout = stdout.slice(0, -1);
    if (faults.repeatOn === verb) stdout = stdout.replace('status=ok\n', 'verb=again\nstatus=ok\n');
    if (faults.noStatusOn === verb) stdout = stdout.replace('status=ok\n', '');
    if (faults.otherRunOn === verb) stdout = stdout.replace(`run=${run}`, 'run=ffffffffffffffff');
    return { code: 0, stdout, stderr: '', timedOut: false, aborted: false };
  };
  return { runner, calls, emitted };
}

async function execute(faults = {}, { cleanupRun, runnerSpy } = {}) {
  const dir = scratchDir('remote-volume-');
  const evidence = join(dir, 'evidence');
  let lab;
  const stderr = [];
  const write = process.stderr.write;
  process.stderr.write = chunk => { stderr.push(String(chunk)); return true; };
  try {
    const argv = [`--confirm=${confirmToken}`, ...(cleanupRun ? [`--cleanup=${cleanupRun}`] : []), evidence];
    const code = await main(argv, env, {
      runnerFor: run => {
        lab = fakeLab(run, faults);
        return request => {
          runnerSpy?.(evidence);
          return lab.runner(request);
        };
      },
    });
    const result = existsSync(join(evidence, 'result.json')) ? JSON.parse(readFileSync(join(evidence, 'result.json'), 'utf8')) : null;
    const events = existsSync(join(evidence, 'events.jsonl'))
      ? readFileSync(join(evidence, 'events.jsonl'), 'utf8').trim().split('\n').map(line => JSON.parse(line)) : [];
    return { code, result, events, lab, evidence, dir, stderr: stderr.join('') };
  } finally {
    process.stderr.write = write;
  }
}
const verbsOf = lab => lab.calls.map(call => `${call.role}:${call.verb}`);
const cleanupRoles = lab => lab.calls.filter(call => call.verb === 'cleanup').map(call => call.role);

// ------------------------------------------------------------ the happy path
test('a full rehearsal passes only on exact read-back and cleans every guest afterwards', async () => {
  const { code, result, events, lab, evidence } = await execute();
  assert.equal(code, exitCodes.passed, JSON.stringify(result?.failure));
  assert.equal(result.status, 'passed');
  assert.deepEqual(result.cleanup, { clean: true, residues: { first: 'none', second: 'none', target: 'none' } });
  assert.deepEqual(result.stale_write_attempts, { stale1: 'pwrite:EIO', stale2: 'pwrite:EIO' });
  for (const name of [
    'second-host-denied-while-first-holds-it', 'first-host-flushed-and-read-back', 'target-holds-first-bytes-exactly',
    'storage-side-withdrawal', 'stale-write-1-absent-on-target', 'second-host-reads-exact-old-bytes-and-no-stale-bytes',
    'target-holds-new-flushed-bytes', 'stale-write-2-absent-on-target', 'first-host-denied-new-nqn',
    'first-host-cannot-reattach-old-nqn', 'final-read-back-second-host', 'final-read-back-target', 'overlay-only-exposure',
  ]) assert.ok(result.checks.includes(name), name);
  assert.deepEqual(cleanupRoles(lab), ['first', 'second', 'target']);
  assert.equal(lab.calls.at(-1).verb, 'cleanup');
  // The order is the claim: withdraw before any stale attempt, the stale attempt before the handover read.
  const order = verbsOf(lab);
  const at = entry => order.indexOf(entry);
  assert.ok(at('first:initiator-connect') < at('second:initiator-attempt') && at('second:initiator-attempt') < at('target:target-withdraw'));
  assert.ok(at('first:initiator-write') < at('target:target-withdraw'));
  assert.ok(at('first:holder-start') < at('target:target-withdraw'));
  assert.ok(at('target:target-withdraw') < at('first:holder-attempt'));
  assert.ok(at('first:holder-attempt') < at('second:initiator-connect'));
  const retired = at('first:initiator-teardown');
  assert.ok(retired > at('second:initiator-write'));
  assert.ok(lab.calls.slice(retired + 1).some(call => call.role === 'first' && call.verb === 'initiator-attempt' && call.args[0] === 'first'));
  // No request to the first host between the withdrawal and the second host's attach asks it to disconnect.
  const between = lab.calls.slice(at('target:target-withdraw'), at('second:initiator-connect'));
  assert.ok(!between.some(call => call.role === 'first' && call.verb === 'initiator-teardown'));
  // Evidence: run.json first, ordered events, claim recorded, nothing about the host's lab home.
  const run = JSON.parse(readFileSync(join(evidence, 'run.json'), 'utf8'));
  assert.equal(run.status, 'passed');
  assert.deepEqual(events.map(event => event.seq), events.map((_, i) => i));
  assert.ok(events.some(event => event.kind === 'facts' && event.verb === 'target-withdraw'));
  assert.ok(result.claim.does_not_prove.some(line => /reservations/i.test(line)));
  assert.ok(result.claim.does_not_prove.some(line => /Production must not rely/.test(line)));
  assert.ok(!readFileSync(join(evidence, 'events.jsonl'), 'utf8').includes(env.CANAVERAL_LAB_HOME));
});

test('a hung write or a failed seek cannot establish writer exclusion even with exact read-back', async () => {
  assert.equal((await execute({ noControl: true })).code, exitCodes.failed);
  const { code } = await execute({ stale: 'hang' });
  assert.equal(code, exitCodes.inconclusive);
  assert.throws(() => assessAttempt({ attempt_n: '1', attempt_region: '1', attempt: 'error',
    attempt_rc: '1', attempt_err: 'dd:cannot_seek' }, 1), /positional write/);
});

// ------------------------------------------------------- fail-closed paths
test('a stale write reported as successful, or that reaches the file while reported as an error, fails the run and still cleans up', async () => {
  const lands = await execute({ stale: 'lands' });
  assert.equal(lands.code, exitCodes.failed);
  assert.match(lands.result.failure.message, /reported success after withdrawal/);
  assert.deepEqual(cleanupRoles(lands.lab), ['first', 'second', 'target']);
  const silent = await execute({ stale: 'silent' });
  assert.equal(silent.code, exitCodes.failed);
  assert.match(silent.result.failure.message, /region 1 does not hold the expected bytes/);
  assert.deepEqual(cleanupRoles(silent.lab), ['first', 'second', 'target']);
  assert.ok(!verbsOf(silent.lab).includes('second:initiator-connect'));
});

test('the second host connecting early, a missing refusal log, or a live controller after withdrawal each fail closed', async () => {
  const early = await execute({ allowSecondEarly: true });
  assert.equal(early.code, exitCodes.failed);
  assert.match(early.result.failure.message, /connect succeeded/);
  assert.ok(!verbsOf(early.lab).includes('target:target-withdraw'), 'nothing is withdrawn after a failed denial');
  const silent = await execute({ noRefusalLog: true });
  assert.equal(silent.code, exitCodes.inconclusive);
  assert.match(silent.result.failure.message, /did not log the refusal/);
  const live = await execute({ stillLive: true });
  assert.equal(live.code, exitCodes.failed);
  assert.match(live.result.failure.message, /still live after withdrawal/);
});

test('exposure beyond the overlay address fails: a wildcard listener, an open local address or an open probe', async () => {
  for (const faults of [{ listeners: '0.0.0.0:4420' }, { openLocal: '192.168.104.2' }, { probeOpen: '192.168.104.2' }]) {
    const { code, result, lab } = await execute(faults);
    assert.equal(code, exitCodes.failed, JSON.stringify(faults));
    assert.ok(!verbsOf(lab).includes('first:initiator-connect'));
    assert.deepEqual(cleanupRoles(lab), ['first', 'second', 'target']);
    assert.ok(result.failure.message);
  }
});

test('reservations are neither used nor assumed: advertised fails and unknown is inconclusive', async () => {
  assert.equal((await execute({ reservations: 'advertised' })).code, exitCodes.failed);
  assert.equal((await execute({ reservations: 'unknown' })).code, exitCodes.inconclusive);
});

test('a guard refusal stops before anything is created and touches no guest that refused', async () => {
  const { code, result, lab } = await execute({ hostname: { first: true } });
  assert.equal(code, exitCodes.refused);
  assert.equal(result.status, 'refused');
  assert.ok(!verbsOf(lab).includes('target:target-prepare'));
  // Only guests that passed their guards are cleaned: the target did, the first did not, the second was never asked.
  assert.deepEqual(cleanupRoles(lab), ['target']);
});

test('truncated, repeated, unanswered, missing-status and timed-out output is inconclusive, never a pass', async () => {
  for (const faults of [
    { truncateOn: 'target-read' }, { repeatOn: 'target-read' }, { otherRunOn: 'target-read' }, { noStatusOn: 'target-read' },
    { timeoutOn: 'target-read' },
    { clock: { boot: '4284665f-404b-476a-bb78-e49c457690a1' } },
    { clock: { boot: '4284665f-404b-476a-bb78-e49c457690a4' } },
    { clock: { boot: '00000000-0000-0000-0000-000000000000' } },
    { clock: { uptime: '10.04' } }, { clock: { uptime: 'invalid' } },
  ]) {
    const { code, result, lab } = await execute(faults);
    assert.equal(code, exitCodes.inconclusive, JSON.stringify(faults));
    assert.equal(result.status, 'inconclusive');
    assert.deepEqual(cleanupRoles(lab), ['first', 'second', 'target']);
  }
});

test('a failure keeps the guest\'s exit status and stderr tail, and a timeout is recorded as such', async () => {
  const broken = await execute({ failOn: 'target-prepare' });
  assert.equal(broken.code, exitCodes.failed);
  const failed = broken.events.find(event => event.kind === 'failure' && event.verb === 'target-prepare');
  assert.equal(failed.exit, 1);
  assert.match(failed.stderr, /no space left/);
  assert.equal(failed.outcome, 'failed');
  assert.equal(broken.events.filter(event => event.kind === 'failure').at(-1).outcome, 'failed');
  const timeout = await execute({ timeoutOn: 'initiator-write' });
  const timedOut = timeout.events.find(event => event.kind === 'failure' && event.verb === 'initiator-write');
  assert.equal(timedOut.message, 'timed out');
  assert.equal(timedOut.outcome, 'inconclusive');
});

test('an interrupt aborts the step, then cleans every guest the run touched', async () => {
  const { code, result, lab, stderr } = await execute({ abortOn: 'target-withdraw' });
  assert.equal(code, exitCodes.interrupted);
  assert.equal(result.status, 'interrupted');
  assert.deepEqual(cleanupRoles(lab), ['first', 'second', 'target']);
  assert.match(stderr, /interrupted/);
  assert.equal(listenerCount(), 0, 'the signal handlers are removed');
});
const listenerCount = () => process.listeners('SIGINT').filter(fn => fn.toString().includes('onSignal')).length;

test('cleanup residue turns a pass into a failure and names where it is', async () => {
  const { code, result } = await execute({ residue: { target: 'listener' } });
  assert.equal(code, exitCodes.failed);
  assert.equal(result.status, 'failed');
  assert.equal(result.cleanup.residues.target, 'listener');
  assert.match(result.failure.message, /residue/);
});

test('cleanup-only mode asks each guest to clean and does nothing else', async () => {
  const { code, lab, result, evidence } = await execute({}, { cleanupRun: '0123456789abcdef' });
  assert.equal(code, exitCodes.cleaned);
  const header = JSON.parse(readFileSync(join(evidence, 'run.json'), 'utf8'));
  for (const record of [result, header]) {
    assert.equal(record.mode, 'cleanup');
    assert.equal(record.status, 'cleaned');
    assert.equal(record.claim, null);
  }
  assert.deepEqual(verbsOf(lab), ['first:cleanup', 'second:cleanup', 'target:cleanup']);
  assert.equal(result.cleanup.clean, true);
});

// ---------------------------------------------------------- arguments
test('opt-in, profile, lab home and a new evidence directory are required before any guest call', async () => {
  const calls = [];
  const revision = 'ab'.repeat(20);
  const status = (edits, head = revision) => ([verb]) => verb === 'rev-parse' ? head : edits;
  assert.deepEqual(trialSource({}, null, status('')), { revision, dirty: false });
  assert.throws(() => trialSource({}, null, status(' M guest.sh')), /clean checkout/);
  assert.throws(() => trialSource({}, null, status('?? new.mjs')), /clean checkout/);
  assert.throws(() => trialSource({}, null, status('', 'HEAD')), /clean checkout/);
  assert.equal(trialSource({ cleanupRun: '0123456789abcdef' }, null, () => assert.fail('cleanup requires git')), null);
  const probe = argv => main(argv, env, { runnerFor: () => () => { calls.push(1); throw new Error('no guest call'); } });
  const quiet = async fn => {
    const write = process.stderr.write;
    process.stderr.write = () => true;
    try { return await fn(); } finally { process.stderr.write = write; }
  };
  const dir = scratchDir('remote-volume-args-');
  assert.equal(await quiet(() => probe([join(dir, 'e')])), exitCodes.refused);
  assert.equal(await quiet(() => probe(['--confirm=yes', join(dir, 'e')])), exitCodes.refused);
  assert.equal(await quiet(() => main([`--confirm=${confirmToken}`, join(dir, 'e')], { ...env, CANAVERAL_LAB_PROFILE: 'phase1' })), exitCodes.refused);
  assert.equal(await quiet(() => main([`--confirm=${confirmToken}`, join(dir, 'e')], { CANAVERAL_LAB_PROFILE: 'cluster' })), exitCodes.refused);
  assert.equal(await quiet(() => main([`--confirm=${confirmToken}`, join(dir, 'e')], { ...env, CANAVERAL_LAB_HOME: 'relative' })), exitCodes.refused);
  assert.equal(calls.length, 0);
  for (const bad of [[], ['a', 'b'], ['--cleanup=xyz', 'e'], ['--wipe=1', 'e'], ['--cleanup=0123456789abcdef', '--cleanup=0123456789abcdef', 'e']]) {
    assert.throws(() => parseArgs([`--confirm=${confirmToken}`, ...bad], env), VolumeError);
  }
  assert.deepEqual(parseArgs([`--confirm=${confirmToken}`, 'e'], env), { evidenceDir: 'e', cleanupRun: undefined });
  assert.throws(() => createEvidence(dir), /EEXIST/);
  assert.equal(await quiet(() => main([`--confirm=${confirmToken}`, dir], env, { runnerFor: () => () => { calls.push(1); } })), exitCodes.refused);
  assert.equal(calls.length, 0);
});

test('run.json is written before the first guest call', async () => {
  let first;
  await execute({}, { runnerSpy: evidence => { first ??= existsSync(join(evidence, 'run.json')); } });
  assert.equal(first, true);
});

// --------------------------------------------------- pure assessments
test('region bytes are distinct per tag and per run, and the digests are stable', () => {
  const run = '0123456789abcdef';
  assert.equal(pattern(run, 'first').length, 4096);
  assert.notEqual(sha256(pattern(run, 'first')), sha256(pattern(run, 'second')));
  assert.notEqual(sha256(pattern(run, 'first')), sha256(pattern('fedcba9876543210', 'first')));
  const expected = expectedRegions(run, 'second');
  assert.equal(expected.length, 4);
  assert.deepEqual(expected, ['first', 'base1', 'second', 'base3'].map(tag => sha256(pattern(run, tag))));
  assert.throws(() => assessRegions({ r0: expected[0], r1: expected[1], r2: 'x', r3: expected[3] }, expected, 'case'), /region 2/);
});

test('assessments reject what the claim cannot cover', () => {
  const good = { hostname: roles.first.hostname, kernel: '6.8.0-147-generic', nvme_cli: 'nvme_version_2.8__git_2.8_', overlay: '10.77.0.2', marker: 'ok', nvme_tcp: '1' };
  assert.doesNotThrow(() => assessPreflight('first', good));
  for (const patch of [{ hostname: 'lima-cvl-lab-vol-c' }, { kernel: '6.8.0-146-generic' }, { nvme_cli: 'nvme_version_2.9' },
    { overlay: '10.77.0.3' }, { marker: 'no' }, { nvme_tcp: '0' }]) {
    assert.throws(() => assessPreflight('first', { ...good, ...patch }), VolumeError, JSON.stringify(patch));
  }
  assert.throws(() => assessPreflight('target', { ...good, hostname: roles.target.hostname, overlay: '10.77.0.1', nvmet_clean: '1', fs: 'tmpfs', other_ipv4: '' }), /filesystem/);
  assert.throws(() => assessPreflight('target', { ...good, hostname: roles.target.hostname, overlay: '10.77.0.1', nvmet_clean: '1', fs: 'xfs', other_ipv4: '10.77.0.9' }), /address list/);
  const wd = Object.fromEntries(['acl_removed', 'ns_disabled', 'unlinked', 'removed'].map(k => [`first_${k}`, '1']));
  assert.throws(() => assessWithdraw({ ...wd, first_order: 'acl-ns-unlink-remove', first_ns_disabled_ns: '1766000000000000000', first_ns_disabled: '0' }, 'first'), /ns_disabled/);
  assert.throws(() => assessWithdraw({ ...wd, first_order: 'ns-acl-unlink-remove', first_ns_disabled_ns: '1766000000000000000' }, 'first'), /in order/);
  assert.throws(() => assessAttempt({ attempt_n: '2', attempt_region: '3', attempt: 'ok' }, 2), /success/);
  assert.throws(() => assessAttempt({ attempt_n: '1', attempt_region: '1', attempt: 'maybe' }, 1), /unknown/);
  assert.throws(() => assessAttempt({ attempt_n: '1', attempt_region: '1', attempt: 'hung' }, 1), /positional write/);
  const attempt = { result: 'refused', before: '', after: '', connect_rc: '1' };
  assert.doesNotThrow(() => assessDenied(attempt, { matches: '0' }, { matches: '1' }, 'case'));
  assert.throws(() => assessDenied(attempt, { matches: '1' }, { matches: '1' }, 'case'), /did not log/);
  assert.throws(() => assessDenied({ ...attempt, after: 'nvme3' }, { matches: '0' }, { matches: '1' }, 'case'), /ambiguous/);
  assert.throws(() => assessDenied({ ...attempt, result: 'ambiguous' }, { matches: '0' }, { matches: '1' }, 'case'), /ambiguous/);
  const base = { nqn: nqnFor('0123456789abcdef', 'first'), device: 'nvme0n1', controller: 'nvme0', ctrl_state: 'live', ctrl_transport: 'tcp',
    ctrl_hostnqn: hostnqnFor(secondaryUuid), ctrl_address: 'traddr=10.77.0.1,trsvcid=4420,src_addr=10.77.0.2', ns_uuid: secondaryUuid,
    size_bytes: String(volumeBytes), reservations: 'absent' };
  const context = { run: '0123456789abcdef', role: 'first', hostnqn: hostnqnFor(secondaryUuid), nsUuid: secondaryUuid };
  assert.doesNotThrow(() => assessConnect(base, context));
  for (const patch of [{ ctrl_address: 'traddr=192.168.104.3,trsvcid=4420' }, { ctrl_address: 'traddr=10.77.0.1,trsvcid=4420,src_addr=10.77.0.3' },
    { ctrl_transport: 'rdma' }, { size_bytes: '1' }, { ns_uuid: '00000000-0000-4000-8000-000000000001' }, { nqn: nqnFor('0123456789abcdef', 'second') }]) {
    assert.throws(() => assessConnect({ ...base, ...patch }, context), VolumeError, JSON.stringify(patch));
  }
  const probes = { first: { reachable: '1', closed: '192.168.104.2', open: '' } };
  const target = { listeners: '10.77.0.1:4420', open_local: '', closed_local: '127.0.0.1,192.168.104.2' };
  assert.doesNotThrow(() => assessExposure(target, probes, ['192.168.104.2']));
  assert.throws(() => assessExposure({ ...target, closed_local: '127.0.0.1' }, probes, ['192.168.104.2']), /local address/);
  assert.throws(() => assessExposure(target, { first: { ...probes.first, reachable: '0' } }, ['192.168.104.2']), /cannot reach/);
});

test('record parsing refuses anything that is not a complete, unrepeated answer', () => {
  const want = { verb: 'target-read', run: '0123456789abcdef', role: 'target' };
  const ok = 'verb=target-read\nrun=0123456789abcdef\nrole=target\nr0=ab\nstatus=ok\n';
  assert.equal(parseRecords(ok, want).r0, 'ab');
  for (const bad of [ok.slice(0, -1), '', ok.replace('r0=ab', 'r0'), ok.replace('r0=ab', 'R0=ab'), ok.replace('r0=ab', 'r0=a b'), ok + 'r0=cd\n',
    ok.replace('role=target', 'role=first'), 'warning: oops\n' + ok]) {
    assert.throws(() => parseRecords(bad, want), VolumeError, JSON.stringify(bad));
  }
  assert.equal(parseRecords('verb=target-read\nrun=0123456789abcdef\nrole=target\nrefused=opt-in\n', want).refused, 'opt-in');
});

// ------------------------------------------------- the real guest script
const lib = (code, extra = {}) => spawnSync('bash', ['-c', `source "${guestPath}"; run=0123456789abcdef; ${code}`], {
  env: { ...process.env, CVLVOL_LIB: '1', ...extra }, encoding: 'utf8',
});
const holds = (fn, ...args) => lib(`${fn} ${args.map(arg => `'${arg}'`).join(' ')}`).status === 0;
const guest = (...args) => spawnSync('bash', ['--noprofile', '--norc', '-c', guestText, 'cvl-remote-volume', ...args], { encoding: 'utf8' });

test('guest script: syntax is valid and it does not use broad or host-affecting operations', () => {
  assert.equal(spawnSync('bash', ['-n', guestPath]).status, 0);
  const code = guestText.split('\n').filter(line => !line.trimStart().startsWith('#')).join('\n');
  for (const forbidden of [/disconnect-all/, /nvme disconnect -n/, /nvme disconnect (?!--device)/, /\brm -[a-z]*r/, /\bmkfs/, /\bwipefs/, /\blosetup/,
    /\biptables|\bnft\b|\bufw\b/, /\bip (link|addr|route) (add|del|set)/, /\bwg (set|syncconf)/, /\/dev\/(sd|vd|xvd)/, /\bsysctl -w/,
    /\bmount\b/, /\bsystemctl/, /--duplicate-connect=/, /\bkill -9 -1/, /\bpkill|\bkillall/]) {
    assert.doesNotMatch(code, forbidden, String(forbidden));
  }
  // Every disconnect names one controller.
  for (const line of code.split('\n').filter(l => /nvme disconnect/.test(l))) assert.match(line, /--device="\$c"/);
  assert.match(code, /readonly overlay_if=cvlvol0/);
  assert.match(code, /readonly target_address=10\.77\.0\.1/);
});

test('guest script: it emits every key the host reads', async () => {
  const { lab } = await execute();
  const keys = new Set();
  for (const set of lab.emitted.values()) for (const key of set) keys.add(key);
  assert.ok(keys.size > 40);
  for (const key of keys) {
    if (/^r[0-3]$/.test(key)) { assert.match(guestText, /emit "r\$i"/); continue; }
    const tagged = /^(first|second)_(.+)$/.exec(key);
    const pattern = tagged ? new RegExp(`emit "\\$\\{tag\\}_${tagged[2]}"`) : new RegExp(`emit "?${key}"? `);
    assert.match(guestText, pattern, key);
  }
  for (const verb of lab.emitted.keys()) assert.match(guestText, new RegExp(`\\b${verb}[:)]`), verb);
});

test('guest script: region bytes match the Mac\'s digests', () => {
  for (const tag of ['base0', 'base3', 'first', 'second', 'stale1', 'stale2']) {
    const out = spawnSync('bash', ['-c', `source "${guestPath}"; run=0123456789abcdef; pattern ${tag}`], { env: { ...process.env, CVLVOL_LIB: '1' } });
    assert.equal(out.status, 0, tag);
    assert.equal(sha256(out.stdout), sha256(pattern('0123456789abcdef', tag)), tag);
    assert.equal(out.stdout.length, 4096);
  }
});

test('guest script: the marker, host, kernel, nvme-cli and overlay predicates', () => {
  for (const ok of ['regular file|0|0|600', 'regular empty file|0|0|600']) assert.ok(holds('marker_ok', ok), ok);
  for (const bad of ['', 'symbolic link|0|0|777', 'regular file|0|0|644', 'regular file|501|0|600', 'regular file|0|20|600', 'directory|0|0|700']) {
    assert.ok(!holds('marker_ok', bad), bad);
  }
  assert.ok(holds('host_ok', 'target', 'lima-cvl-lab-vol-a') && holds('host_ok', 'second', 'lima-cvl-lab-vol-c'));
  assert.ok(!holds('host_ok', 'first', 'lima-cvl-lab-vol-a') && !holds('host_ok', 'first', 'cvl-lab-vol-b') && !holds('host_ok', 'other', 'lima-cvl-lab-vol-b'));
  assert.ok(holds('kernel_ok', '6.8.0-147-generic') && !holds('kernel_ok', '6.8.0-146-generic') && !holds('kernel_ok', '6.11.0-147-generic'));
  assert.ok(holds('nvme_cli_ok', 'nvme version 2.8 (git 2.8)') && holds('nvme_cli_ok', 'nvme version 2.8') && !holds('nvme_cli_ok', 'nvme version 2.80') && !holds('nvme_cli_ok', 'nvme version 2.9'));
  const ip = (...lines) => lines.join('\n');
  const lima = '2: lima0    inet 192.168.104.2/24 metric 100 brd 192.168.104.255 scope global lima0\\       valid_lft forever';
  const overlay = n => `5: cvlvol0    inet 10.77.0.${n}/24 scope global cvlvol0\\       valid_lft forever preferred_lft forever`;
  assert.ok(holds('overlay_ok', 'first', ip(lima, overlay(2))));
  for (const bad of [ip(lima), ip(lima, overlay(3)), ip(lima, overlay(2), '5: cvlvol0    inet 10.99.0.9/24 scope global cvlvol0'),
    ip(lima, '6: wg9    inet 10.77.0.2/24 scope global wg9'), ip(lima, overlay(2), '6: wg9    inet 10.77.0.2/24 scope global wg9')]) {
    assert.ok(!holds('overlay_ok', 'first', bad), bad);
  }
  assert.ok(holds('wireguard_ok', '5: cvlvol0: <POINTOPOINT,NOARP,UP,LOWER_UP> mtu 1420 qdisc noqueue state UNKNOWN \\    link/none promiscuity 0 \\    wireguard addrgenmode none'));
  assert.ok(!holds('wireguard_ok', '5: cvlvol0: <POINTOPOINT,NOARP> mtu 1420 \\    wireguard addrgenmode none'));
  assert.ok(!holds('wireguard_ok', '5: cvlvol0: <BROADCAST,UP,LOWER_UP> mtu 1500 \\    dummy addrgenmode none'));
});

test('guest script: the listener must be the overlay address alone, and exposure lists are exact', () => {
  const line = local => `LISTEN 0      4096       ${local}      0.0.0.0:*`;
  assert.ok(holds('listener_ok', line('10.77.0.1:4420')));
  for (const bad of ['', line('0.0.0.0:4420'), line('[::]:4420'), line('127.0.0.1:4420'), `${line('10.77.0.1:4420')}\n${line('192.168.104.2:4420')}`,
    `${line('10.77.0.1:4420')}\n${line('[::]:4420')}`]) {
    assert.ok(!holds('listener_ok', bad), bad);
  }
  assert.ok(holds('listener_ok', `${line('10.77.0.1:4420')}\n${line('0.0.0.0:14420')}`), 'another port is not this one');
  assert.equal(lib(`listeners_of '${line('0.0.0.0:4420')}'`).stdout.trim(), '0.0.0.0:4420');
  const addrs = '1: lo    inet 127.0.0.1/8 scope host lo\n2: lima0    inet 192.168.104.2/24 scope global lima0\n5: cvlvol0    inet 10.77.0.1/24 scope global cvlvol0';
  assert.equal(lib(`other_addresses '${addrs}' target`).stdout.trim(), '192.168.104.2');
  assert.equal(lib('oncs_reservations 0x5f').stdout.trim(), 'absent');
  assert.equal(lib('oncs_reservations 0x7f').stdout.trim(), 'advertised');
  assert.equal(lib('oncs_reservations none').stdout.trim(), 'unknown');
  assert.equal(lib('nqn_for first').stdout, nqnFor('0123456789abcdef', 'first'));
  const bad = lib('emit "r 1" x');
  assert.equal(bad.status, 1);
  assert.equal(lib('emit r1 "a b"').status, 1);
});

test('guest script: every guard refuses with status 2 and a record the host can read, before any change', () => {
  const run = '0123456789abcdef';
  const cases = [
    [['preflight', run, 'target', 'no'], 'opt-in'],
    [['preflight', 'XYZ', 'target', confirmToken], 'run-id'],
    [['preflight', run, 'teapot', confirmToken], 'role'],
    [['target-prepare', run, 'target', ''], 'opt-in'],
    [['cleanup', run, 'target', 'no'], 'opt-in'],
    [['cleanup', run, 'second', confirmToken], process.getuid() === 0 ? 'hostname' : 'not-root'],
    [['target-withdraw', run, 'target', confirmToken, 'first'], process.getuid() === 0 ? 'hostname' : 'not-root'],
  ];
  for (const [args, slug] of cases) {
    const out = guest(...args);
    assert.equal(out.status, 2, args.join(' '));
    const facts = parseRecords(out.stdout, { verb: args[0], run: args[1], role: args[2] });
    assert.equal(facts.refused, slug, args.join(' '));
    assert.equal(facts.status, undefined);
  }
  assert.equal(guest('preflight', run, 'target').status, 2);
});

test('the claim names its limits', () => {
  assert.ok(claim.proves.length >= 3 && claim.does_not_prove.length >= 5);
  assert.ok(claim.does_not_prove.some(line => /spoof/.test(line)));
  assert.ok(claim.does_not_prove.some(line => /crashes|partitioned/.test(line)));
});

test.after(() => {
  for (const dir of scratch) rmSync(dir, { recursive: true, force: true });
});
