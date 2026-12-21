#!/usr/bin/env node
// Offline choice of the winner/returner pair for the clocked four-voter
// return rehearsal (D106). It only reads projections the operator pipes in
// and prints one pair choice. It starts nothing, reaches no machine and
// proves nothing: the store test's own frozen-store checks stay the authority
// (see parse_pair and pinned_pair_survivor in lab_return.rs).
//
// Input, one JSON object on stdin, no credentials:
//   { voters: [{slot:'c1',nodeId}, ... c4],
//     checkpoints: { c2:{voter_sets:[[id...]],peers:[id...]}, c3:..., c4:... },
//     leader?: 'cN' }          // only known after the timing rollout
// Output, one JSON object on stdout, never an ID:
//   without leader  {"pairs":[["c1","c2"],...]}
//   with leader     {"winner":"c1","returner":"c2","firstLoss":"c3","secondLoss":"c4"}
// Exits: 0 chosen, 2 invalid input, 3 no eligible pair, 4 eligible only if
// the leader changes. Messages are fixed text; input is never echoed.
import { readSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

export const SLOTS = ['c1', 'c2', 'c3', 'c4'];
export const EXIT = { ok: 0, invalid: 2, none: 3, leaderChange: 4 };
export const MESSAGES = {
  invalid: 'recovery pair: the input is invalid',
  none: 'recovery pair: no eligible pair',
  leaderChange: 'recovery pair: a pair is eligible only if the leader changes',
};
const MAX_BYTES = 64 * 1024;
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

class InvalidInput extends Error {}
const bad = () => { throw new InvalidInput(MESSAGES.invalid); };

const plain = value => value !== null && typeof value === 'object' && !Array.isArray(value)
  && Object.getPrototypeOf(value) === Object.prototype;
const exactKeys = (value, required, optional = []) => {
  if (!plain(value)) bad();
  const keys = Object.keys(value);
  if (!required.every(k => keys.includes(k)) || !keys.every(k => required.includes(k) || optional.includes(k))) bad();
};
const id = value => (typeof value === 'string' && UUID.test(value) && value !== '00000000-0000-0000-0000-000000000000' ? value : bad());
const idList = (value, min, max) => {
  if (!Array.isArray(value) || value.length < min || value.length > max) bad();
  const ids = value.map(id);
  if (new Set(ids).size !== ids.length) bad();
  return ids;
};

/** Validate the projections; throws on anything unexpected. */
function parse(input) {
  exactKeys(input, ['voters', 'checkpoints'], ['leader']);
  if (!Array.isArray(input.voters) || input.voters.length !== SLOTS.length) bad();
  const ids = {};
  input.voters.forEach((voter, i) => {
    exactKeys(voter, ['slot', 'nodeId']);
    if (voter.slot !== SLOTS[i]) bad();
    ids[voter.slot] = id(voter.nodeId);
  });
  if (new Set(Object.values(ids)).size !== SLOTS.length) bad();
  const known = new Set(Object.values(ids));
  exactKeys(input.checkpoints, SLOTS.slice(1));
  const checkpoints = {};
  for (const slot of SLOTS.slice(1)) {
    const checkpoint = input.checkpoints[slot];
    exactKeys(checkpoint, ['voter_sets', 'peers']);
    // One set is a stable roster, two a joint one; anything else is malformed.
    if (!Array.isArray(checkpoint.voter_sets) || checkpoint.voter_sets.length < 1 || checkpoint.voter_sets.length > 2) bad();
    const voterSets = checkpoint.voter_sets.map(set => idList(set, 1, SLOTS.length));
    const peers = idList(checkpoint.peers, 0, SLOTS.length);
    // A peer or voter that is not one of this lab's four nodes is stale.
    if (![...voterSets.flat(), ...peers].every(x => known.has(x))) bad();
    checkpoints[slot] = { voterSets, peers: new Set(peers) };
  }
  if (input.leader !== undefined && !SLOTS.includes(input.leader)) bad();
  return { ids, checkpoints, leader: input.leader };
}

/** The ordered pairs the returner's last stable admission supports. */
function eligiblePairs({ ids, checkpoints }) {
  const pairs = [];
  for (const returner of SLOTS.slice(1)) {
    const { voterSets, peers } = checkpoints[returner];
    if (voterSets.length !== 1) continue;
    const [voters] = voterSets;
    for (const winner of SLOTS) {
      if (winner >= returner || ids[winner] >= ids[returner]) continue;
      // Bounded and known by construction (parse); the winner votes and is
      // a peer, as is the returner itself. The roster may predate the
      // returner's own promotion, so it need not list the returner.
      if (voters.includes(ids[winner]) && peers.has(ids[winner]) && peers.has(ids[returner])
        && voters.every(x => peers.has(x))) pairs.push([winner, returner]);
    }
  }
  return pairs;
}

/**
 * Pure choice. Returns {kind:'pairs',pairs}, {kind:'chosen',...},
 * {kind:'none'} or {kind:'leader-change'}; throws on invalid input.
 */
export function selectRecoveryPair(input) {
  const parsed = parse(input);
  const pairs = eligiblePairs(parsed);
  if (parsed.leader === undefined) return pairs.length ? { kind: 'pairs', pairs } : { kind: 'none' };
  if (!pairs.length) return { kind: 'none' };
  const pair = pairs.find(([w, r]) => w !== parsed.leader && r !== parsed.leader);
  if (!pair) return { kind: 'leader-change' };
  const firstLoss = SLOTS.find(s => s !== parsed.leader && !pair.includes(s));
  return { kind: 'chosen', winner: pair[0], returner: pair[1], firstLoss, secondLoss: parsed.leader };
}

/** CLI core: returns {code, stdout, stderr}; never echoes input. */
export function run(text, argv = []) {
  const fail = key => ({ code: EXIT[key], stdout: '', stderr: `${MESSAGES[key]}\n` });
  if (argv.length) return fail('invalid');
  let result;
  try {
    if (Buffer.byteLength(text) > MAX_BYTES) bad();
    result = selectRecoveryPair(JSON.parse(text));
  } catch {
    return fail('invalid');
  }
  if (result.kind === 'none') return fail('none');
  if (result.kind === 'leader-change') return fail('leaderChange');
  const out = result.kind === 'pairs' ? { pairs: result.pairs }
    : { winner: result.winner, returner: result.returner, firstLoss: result.firstLoss, secondLoss: result.secondLoss };
  return { code: EXIT.ok, stdout: `${JSON.stringify(out)}\n`, stderr: '' };
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  // Read one byte past the limit to distinguish an exact fit from a
  // truncated projection. Never buffer the rest of an oversized input.
  let text = '';
  try {
    const bytes = Buffer.alloc(MAX_BYTES + 1);
    let used = 0;
    while (used < bytes.length) {
      const count = readSync(0, bytes, used, bytes.length - used);
      if (count === 0) break;
      used += count;
    }
    if (used <= MAX_BYTES) text = bytes.toString('utf8', 0, used);
  } catch { /* treated as invalid */ }
  const { code, stdout, stderr } = run(text, process.argv.slice(2));
  process.stdout.write(stdout);
  process.stderr.write(stderr);
  process.exitCode = code;
}
