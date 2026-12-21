// Offline tests for the recovery pair helper. No lab, machine or network.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { EXIT, MESSAGES, run, selectRecoveryPair } from './recovery-pair.mjs';

const script = fileURLToPath(new URL('./recovery-pair.mjs', import.meta.url));
const n = k => `10000000-0000-0000-0000-00000000000${k}`;
const SECRET = 'private-test-field-must-not-be-echoed';

// Ascending IDs by slot; every returner lists the lower slots as voters.
function input({ ids = [1, 2, 3, 4], sets = {}, peers = {}, leader } = {}) {
  const id = i => n(ids[i - 1]);
  const checkpoints = {};
  for (const i of [2, 3, 4]) {
    const lower = Array.from({ length: i - 1 }, (_, k) => id(k + 1));
    checkpoints[`c${i}`] = { voter_sets: sets[i] ?? [lower], peers: peers[i] ?? [...lower, id(i)] };
  }
  return { voters: [1, 2, 3, 4].map(i => ({ slot: `c${i}`, nodeId: id(i) })), checkpoints, ...(leader && { leader }) };
}
const cli = (text, args = []) => spawnSync(process.execPath, [script, ...args], { input: text, encoding: 'utf8' });

test('recovery pair lists all eligible ordered pairs before the election', () => {
  const r = selectRecoveryPair(input());
  assert.deepEqual(r.pairs, [['c1', 'c2'], ['c1', 'c3'], ['c2', 'c3'], ['c1', 'c4'], ['c2', 'c4'], ['c3', 'c4']]);
});

test('recovery pair refuses when only c1 is trusted and its ID is highest', () => {
  const only = { ids: [4, 1, 2, 3], sets: { 2: [[n(4)]], 3: [[n(4)]], 4: [[n(4)]] },
    peers: { 2: [n(4), n(1)], 3: [n(4), n(2)], 4: [n(4), n(3)] } };
  assert.equal(selectRecoveryPair(input(only)).kind, 'none');
  const r = run(JSON.stringify(input(only)));
  assert.equal(r.code, EXIT.none);
  assert.equal(r.stderr, `${MESSAGES.none}\n`);
});

test('recovery pair accepts c1 with a lower ID in the same checkpoints', () => {
  const only = { sets: { 2: [[n(1)]], 3: [[n(1)]], 4: [[n(1)]] } };
  assert.deepEqual(selectRecoveryPair(input(only)).pairs, [['c1', 'c2'], ['c1', 'c3'], ['c1', 'c4']]);
});

test('recovery pair needs a new leader if every eligible pair contains it', () => {
  const joint = { sets: { 2: [[n(1)]], 3: [[n(1)], [n(1), n(2)]], 4: [[n(1)], [n(1), n(2)]] }, leader: 'c2' };
  assert.equal(selectRecoveryPair(input(joint)).kind, 'leader-change');
  const r = run(JSON.stringify(input(joint)));
  assert.equal(r.code, EXIT.leaderChange);
  assert.equal(r.stdout, '');
  assert.equal(r.stderr, `${MESSAGES.leaderChange}\n`);
});

test('recovery pair switches candidates to keep the current leader out', () => {
  const r = selectRecoveryPair(input({ leader: 'c2' }));
  assert.deepEqual(r, { kind: 'chosen', winner: 'c1', returner: 'c3', firstLoss: 'c4', secondLoss: 'c2' });
  const out = run(JSON.stringify(input({ leader: 'c2' })));
  assert.equal(out.code, 0);
  assert.deepEqual(JSON.parse(out.stdout), { winner: 'c1', returner: 'c3', firstLoss: 'c4', secondLoss: 'c2' });
});

test('recovery pair always puts the current leader second among the losses', () => {
  for (const leader of ['c1', 'c2', 'c3', 'c4']) {
    const r = selectRecoveryPair(input({ leader }));
    assert.equal(r.kind, 'chosen');
    assert.equal(r.secondLoss, leader);
    assert.equal(new Set([r.winner, r.returner, r.firstLoss, r.secondLoss]).size, 4);
  }
});

test('recovery pair accepts a checkpoint from before the returning voter was promoted', () => {
  // c2 only knows c1 as voter; its own ID is not in the roster.
  const r = selectRecoveryPair(input({ sets: { 2: [[n(1)]], 3: [[n(2)]], 4: [[n(3)]] } }));
  assert.ok(r.pairs.some(([w, x]) => w === 'c1' && x === 'c2'));
  assert.ok(r.pairs.some(([w, x]) => w === 'c2' && x === 'c3'));
});

test('recovery pair excludes joint rosters, missing voters, missing peers and reversed IDs', () => {
  const joint = selectRecoveryPair(input({ sets: { 2: [[n(1)], [n(1), n(2)]] } }));
  assert.ok(!joint.pairs.some(([, r]) => r === 'c2'));
  const noWinnerVoter = selectRecoveryPair(input({ sets: { 2: [[n(3)]] }, peers: { 2: [n(3), n(2)] } }));
  assert.ok(!noWinnerVoter.pairs.some(([, r]) => r === 'c2'));
  const allPairs = selectRecoveryPair(input()).pairs;
  const missingWinner = selectRecoveryPair(input({ peers: { 2: [n(2)] } }));
  assert.deepEqual(missingWinner.pairs, allPairs.filter(([, r]) => r !== 'c2'));
  const missingReturner = selectRecoveryPair(input({ peers: { 2: [n(1)] } }));
  assert.deepEqual(missingReturner.pairs, allPairs.filter(([, r]) => r !== 'c2'));
  // Even c1 cannot pair with c4 when c4 knows c1 but lacks a peer for fellow voter c2.
  const missingVoterPeer = selectRecoveryPair(input({ sets: { 4: [[n(1), n(2)]] }, peers: { 4: [n(1), n(4)] } }));
  assert.deepEqual(missingVoterPeer.pairs, allPairs.filter(([, r]) => r !== 'c4'));
  const higher = selectRecoveryPair(input({ ids: [1, 3, 2, 4] }));
  assert.ok(!higher.pairs.some(([w, r]) => w === 'c2' && r === 'c3'));
});

test('recovery pair rejects malformed projections', () => {
  const good = input();
  const mutate = f => { const x = structuredClone(good); f(x); return x; };
  const cases = [
    null, [], 'x', {},
    mutate(x => { x.extra = 1; }),
    mutate(x => { delete x.checkpoints; }),
    mutate(x => { x.leader = 'c5'; }),
    mutate(x => { x.leader = 'C1'; }),
    mutate(x => { x.voters.pop(); }),
    mutate(x => { x.voters[1].slot = 'c3'; }),
    mutate(x => { x.voters[0].extra = 1; }),
    mutate(x => { x.voters[0].nodeId = 'A0000000-0000-0000-0000-000000000009'; }),
    mutate(x => { x.voters[0].nodeId = '00000000-0000-0000-0000-000000000000'; }),
    mutate(x => { x.voters[1].nodeId = x.voters[0].nodeId; }),
    mutate(x => { x.checkpoints.c1 = x.checkpoints.c2; }),
    mutate(x => { delete x.checkpoints.c4; }),
    mutate(x => { x.checkpoints.c2.extra = []; }),
    mutate(x => { x.checkpoints.c2.voter_sets = []; }),
    mutate(x => { x.checkpoints.c2.voter_sets = [[n(1)], [n(1)], [n(1)]]; }),
    mutate(x => { x.checkpoints.c2.voter_sets = [[]]; }),
    mutate(x => { x.checkpoints.c2.voter_sets = [n(1)]; }),
    mutate(x => { x.checkpoints.c2.voter_sets = [[n(1), n(1)]]; }),
    mutate(x => { x.checkpoints.c2.peers = [n(1), n(1)]; }),
    mutate(x => { x.checkpoints.c2.peers = [n(1), n(7)]; }),
    mutate(x => { x.checkpoints.c2.peers = 'x'; }),
    mutate(x => { x.checkpoints.c2.voter_sets = [[n(7)]]; }),
  ];
  for (const c of cases) {
    assert.throws(() => selectRecoveryPair(c), { message: MESSAGES.invalid });
    const r = run(JSON.stringify(c));
    assert.equal(r.code, EXIT.invalid);
    assert.equal(r.stdout, '');
  }
});

test('recovery pair CLI keeps rejected input private', () => {
  const withSecret = { ...input(), password: SECRET };
  const idSecret = input(); idSecret.voters[0].nodeId = SECRET;
  const leaderSecret = { ...input(), leader: SECRET };
  const texts = [JSON.stringify(withSecret), JSON.stringify(idSecret), JSON.stringify(leaderSecret),
    `{"token":"${SECRET}"`, '', SECRET, `[${JSON.stringify(SECRET)}]`, 'x'.repeat(70_000) + SECRET];
  for (const text of texts) {
    const r = cli(text);
    assert.equal(r.status, EXIT.invalid);
    assert.equal(r.stdout, '');
    assert.equal(r.stderr, `${MESSAGES.invalid}\n`);
    assert.ok(!(r.stdout + r.stderr).includes(SECRET));
  }
  const arg = cli(JSON.stringify(input()), [SECRET]);
  assert.equal(arg.status, EXIT.invalid);
  assert.ok(!arg.stderr.includes(SECRET));
});

test('recovery pair CLI accepts exactly 64 KiB and rejects a longer valid projection', () => {
  const padded = JSON.stringify(input()).padEnd(64 * 1024);
  assert.equal(cli(padded).status, EXIT.ok);
  const tooLarge = cli(padded + ' ');
  assert.equal(tooLarge.status, EXIT.invalid);
  assert.equal(tooLarge.stdout, '');
  assert.equal(tooLarge.stderr, `${MESSAGES.invalid}\n`);
});

test('recovery pair CLI emits slot names and distinguishes the four outcomes', () => {
  const first = cli(JSON.stringify(input()));
  assert.equal(first.status, 0);
  assert.equal(first.stderr, '');
  assert.equal(first.stdout.trim().split('\n').length, 1);
  assert.deepEqual(Object.keys(JSON.parse(first.stdout)), ['pairs']);
  assert.ok(!first.stdout.includes('10000000'));
  const second = cli(JSON.stringify(input({ leader: 'c3' })));
  assert.equal(second.status, 0);
  assert.deepEqual(JSON.parse(second.stdout), { winner: 'c1', returner: 'c2', firstLoss: 'c4', secondLoss: 'c3' });
  assert.ok(!second.stdout.includes('10000000'));
  assert.equal(new Set(Object.values(EXIT)).size, 4);
});
