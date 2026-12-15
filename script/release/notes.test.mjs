import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { TARGETS, archiveName, sbomName } from './assets.mjs';
import { checkCompatibility, commitMessages, readCommit, renderNotes } from './notes.mjs';

const body = wire => `## What\n\nText.\n\n## Wire and export changes\n\n${wire}\n\n## Checks\n\n- None of this belongs in the notes.\n\n🤖 Generated\n`;

test('groups each commit once', () => {
  const notes = renderNotes([
    'feat: add volumes (#5)\n\n' + body('None.'),
    'feat(cli): print usage (#4)\n\n' + body('- The CLI adds `node usage`.\n  It is read-only.'),
    'fix: keep the lease (#3)',
    'refactor!: drop the old socket (#2)',
    'chore: update dependencies (#1)\n\nBREAKING CHANGE: the minimum system\nis now newer.\n\nCo-authored-by: Someone <a@example.com>',
    'docs: describe volumes',
    'Revert "feat: add shares"',
  ]);
  assert.equal(notes, `## Compatibility changes

- **cli:** print usage (#4)

  - The CLI adds \`node usage\`.
    It is read-only.

- drop the old socket (#2)

- update dependencies (#1)

  the minimum system
  is now newer.

## Features

- add volumes (#5)

## Fixes

- keep the lease (#3)

## Other changes

- describe volumes
- Revert "feat: add shares"
`);
  assert.match(renderNotes(['fix: one thing']), /^## Compatibility changes\n\nNone\.\n\n## Fixes\n/);
});

test('reads the wire section up to its end', () => {
  const details = wire => readCommit('feat: x\n\n' + body(wire)).compatibility;
  for (const none of ['None.', 'none', 'None. Documentation only.', '<!-- fill in -->\nNone.', '<!-- fill in -->']) assert.deepEqual(details(none), [], none);
  assert.deepEqual(details('None to the API; the CLI drops `x`.'), ['None to the API; the CLI drops `x`.']);
  assert.deepEqual(details('```sh\n## not a heading\n```\nEnd.'), ['```sh\n## not a heading\n```\nEnd.']);
  // The section can be the last one before GitHub's trailers.
  assert.deepEqual(readCommit('feat: x\n\n## Wire and export changes\n\nNew route.\n\n---------\n\nCo-authored-by: A <a@example.com>').compatibility, ['New route.']);
  assert.deepEqual(readCommit('feat: x\n\nBREAKING-CHANGE: one\nBREAKING CHANGE: two\nRefs: #1').compatibility, ['one', 'two']);
});

test('the pull request template is not a compatibility change as written', () => {
  // GitHub puts the pull request body, with the template's comments, into the squash commit.
  const template = readFileSync(new URL('../../.github/pull_request_template.md', import.meta.url), 'utf8');
  const wire = /^## Wire and export changes\n\n([\s\S]*?)\n\n## /m.exec(template)?.[1];
  assert.match(wire, /^<!--[\s\S]*-->\n\nNone\.$/);
  assert.deepEqual(readCommit('feat: x (#1)\n\n' + template).compatibility, []);
  assert.deepEqual(readCommit('feat: x\n\n' + body(wire)).compatibility, []);
  assert.deepEqual(readCommit('feat: x\n\n' + body(wire.replace(/None\.$/, 'New route.'))).compatibility, ['New route.']);
});

test('reads first-parent commits between two revisions', t => {
  const root = mkdtempSync(join(tmpdir(), 'canaveral-notes-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const git = (...args) => execFileSync('git', ['-c', 'user.name=Test', '-c', 'user.email=test@example.com', '-c', 'commit.gpgsign=false', '-c', 'core.hooksPath=/dev/null', ...args], { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] });
  const commit = message => git('commit', '--allow-empty', '-m', message);
  git('init', '-b', 'main');
  commit('feat: first');
  git('tag', 'v0.1.0');
  git('switch', '-c', 'side');
  commit('fix: on the side');
  git('switch', 'main');
  commit('fix: second');
  git('merge', '--no-ff', 'side', '-m', 'chore: merge side');
  const read = (from, to) => commitMessages({ root, from, to }).map(message => message.trim());
  assert.deepEqual(read('v0.1.0', 'HEAD'), ['chore: merge side', 'fix: second']);
  assert.throws(() => read('HEAD', 'v0.1.0'), /not an ancestor/);
  assert.throws(() => read('HEAD', 'HEAD'), /no commits/);
});

function release(version, state_format) {
  const file = name => ({ name, sha256: '0'.repeat(64), size: 1 });
  return {
    schema_version: 1, version, commit: 'a'.repeat(40), candidate_run: '1',
    targets: Object.entries(TARGETS).map(([target, { os, arch }]) => ({ os, arch, archive: file(archiveName(version, target)), sbom: file(sbomName(version, target)), binaries: [file('canaverald'), file('canaveral')], state_format })),
  };
}

test('the compatibility gate wants every format change explained', () => {
  const previous = release('0.10.0', { schema: 50, raft: 47, snapshot: 'CNVSNP42' });
  const same = release('0.10.1', previous.targets[0].state_format), changed = release('0.11.0', { schema: 52, raft: 47, snapshot: 'CNVSNP43' });
  const gate = (next, notes) => () => checkCompatibility({ previous, next, notes });
  const section = text => `## Compatibility changes\n\n${text}\n\n## Features\n\n- x\n`;
  gate(same, section('None.'))();

  let message;
  try { gate(changed, section('None.'))(); } catch (error) { message = error.message; }
  assert.match(message, /Add under "## Compatibility changes"/);
  assert.match(message, /- State format: schema 50 to 52\. </);
  assert.match(message, /- State format: snapshot CNVSNP42 to CNVSNP43\. </);
  assert.doesNotMatch(message, /raft/);

  const why = 'The upgrade migrates existing state. Older releases cannot open it.';
  // The suggested lines count only once their placeholder is replaced.
  const suggested = message.split('\n').slice(1).join('\n');
  assert.throws(gate(changed, section(suggested)), /schema 50 to 52/);
  gate(changed, section(suggested.replace(/<.*>/g, why)))();
  assert.throws(gate(changed, section('- State format: schema 50 to 52.')), /schema 50 to 52/);
  assert.throws(gate(changed, section('None.') + suggested.replace(/<.*>/g, why)), /schema 50 to 52/);

  // Two pull requests each describe one step, and Git wrapped one line.
  const steps = renderNotes([
    `feat: b\n\n## Wire and export changes\n\nState format: schema 51 to 52. ${why}\nState format: snapshot CNVSNP42\nto CNVSNP43. ${why}`,
    `feat: a\n\n## Wire and export changes\n\nState format: schema 50 to 51. ${why}`,
  ]);
  gate(changed, steps)();
  assert.throws(gate(changed, steps.replace('50 to 51', '49 to 51')), /schema 50 to 52/);
  assert.throws(gate(release('0.10.0-rc.9', previous.targets[0].state_format), ''), /does not follow 0\.10\.0/);
});
