import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { TARGETS, archiveName, sbomName } from './assets.mjs';
import { checkCompatibility, commitMessages, readCommit, readSupport, renderNotes, renderReleaseNotes, renderSupport, renderVerify } from './notes.mjs';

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
    targets: Object.entries(TARGETS).map(([target, { os, arch }]) => ({ os, arch, archive: file(archiveName(version, target)), sbom: file(sbomName(version, target)), binaries: [file('canaverald'), file('canaveral')], state_format, ...(os === 'macos' ? { signature: 'developer-id' } : {}) })),
  };
}

test('only the published image manifest precedes the first core state format', t => {
  const dir = mkdtempSync(join(tmpdir(), 'release-baseline-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const legacy = readFileSync(new URL('./fixtures/v0.9.0.json', import.meta.url));
  const format = { schema: 50, raft: 47, snapshot: 'CNVSNP42' };
  const first = release('0.10.0-rc.1', format);
  const run = (tag, previous, next) => {
    writeFileSync(join(dir, 'previous'), previous);
    writeFileSync(join(dir, 'next'), JSON.stringify(next, null, 2) + '\n');
    writeFileSync(join(dir, 'notes'), '## Compatibility changes\n\nNone.\n');
    return execFileSync(process.execPath, [fileURLToPath(new URL('./cli.mjs', import.meta.url)), 'gate', '--previous', 'previous', '--next', 'next',
      '--notes', 'notes', '--previous-tag', tag], { cwd: dir, encoding: 'utf8', stdio: 'pipe' });
  };
  assert.match(run('v0.9.0', legacy, first), /no core state formats/);
  assert.throws(() => run('v0.9.0', legacy + ' ', first), /differs from the published/);
  assert.throws(() => run('v0.9.0', legacy, { version: first.version }), /schema_version/);
  assert.throws(() => run('v0.8.0', legacy, first), /schema_version/);
  assert.throws(() => run('v0.9.0', legacy, release('0.10.0-rc.2', format)), /schema_version/);
});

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

const SUPPORT = readSupport();

test('support.json names the supported targets once and only known ones', () => {
  assert.deepEqual(SUPPORT, { scope: 'single-node install', supported: ['linux-x86_64', 'macos-arm64'], trial_once: ['linux-arm64'], otherwise: 'preview: fixture evidence only' });
  const support = change => () => { const copy = structuredClone(SUPPORT); change(copy); return readSupport(JSON.stringify(copy)); };
  assert.throws(support(copy => { copy.supported.push('windows-arm64'); }), /unknown target windows-arm64; the targets are linux-x86_64, linux-arm64, macos-arm64/);
  assert.throws(support(copy => { copy.trial_once = ['macos-x86_64']; }), /unknown target macos-x86_64/);
  assert.throws(support(copy => { copy.trial_once = ['linux-x86_64']; }), /lists a target twice/);
  assert.throws(support(copy => { copy.supported = []; }), /supports no target/);
  assert.throws(support(copy => { copy.extra = 1; }), /exactly the keys/);
  assert.throws(support(copy => { copy.otherwise = ''; }), /otherwise must be a text/);
});

const arm64Build = /^- Linux arm64 \(`linux-arm64`\): builds, not trialled$/m;
const hostedPass = { trials: { 'linux-arm64': { ok: true, runner: 'ubuntu-24.04-arm' } } };
const hostedFailure = { trials: { 'linux-arm64': { ok: false, runner: 'ubuntu-24.04-arm' } } };
const trial = '`trial record` ([record](installer-trial.md), `0123abcd`)';
const built = '`builds, not trialled` (hosted smoke; pending a `trial record`)';
const installerEvidence = cell => `## Matrix

| Family | linux-x86_64 | linux-arm64 | macos-arm64 |
| --- | --- | --- | --- |
| \`installer\` | ${trial} | ${cell} | \`not claimed\` |
| \`daemon\` | \`not claimed\` | ${trial} | \`not claimed\` |
`;

test('hosted smoke results do not establish Linux arm64 support', () => {
  const evidence = installerEvidence(built);
  for (const candidate of [hostedPass, hostedFailure, undefined, { trials: { 'linux-arm64': { status: 'not-trialled' } } }]) {
    assert.match(renderSupport({ version: '0.10.0', support: SUPPORT, candidate, evidence }), arm64Build);
  }
});

test('a recorded installer trial establishes Linux arm64 support', () => {
  for (const detail of ['`physical`', '`linux-arm64-vm`, `boot-before=100`, `boot-after=200`']) {
    const evidence = installerEvidence(trial.slice(0, -1) + ', ' + detail + ')');
    assert.match(renderSupport({ version: '0.10.0', support: SUPPORT, candidate: hostedFailure, evidence }), arm64Build);
    for (const candidate of [hostedPass, undefined]) {
      assert.match(renderSupport({ version: '0.10.0', support: SUPPORT, candidate, evidence }), /^- Linux arm64 \(`linux-arm64`\): supported \(one trial run\)$/m);
    }
  }
});

test('a record that only Linear holds does not establish support in the notes', () => {
  const linear = '[record](https://linear.app/seventwo/document/run-0123456789ab)';
  const notes = detail => renderSupport({ version: '0.10.0', support: SUPPORT, candidate: hostedPass, evidence: installerEvidence(`\`trial record\` (${detail}, \`0123abcd\`, \`physical\`)`) });
  assert.match(notes(linear), arm64Build);
  assert.match(notes(linear + ', [result](trial.json)'), /^- Linux arm64 \(`linux-arm64`\): supported \(one trial run\)$/m);
});

test('the verify section names the release tag', () => {
  const text = renderVerify('0.10.0-rc.2');
  assert.ok(text.includes('--certificate-identity https://github.com/seventwo-studio/canaveral/.github/workflows/release.yaml@refs/tags/v0.10.0-rc.2 \\\n'));
  assert.ok(text.includes('--certificate-oidc-issuer https://token.actions.githubusercontent.com'));
  assert.match(text, /^sha256sum --check --ignore-missing SHA256SUMS/m);
  assert.match(text, /^shasum -a 256 --check --ignore-missing SHA256SUMS/m);
  assert.throws(() => renderVerify('0.10.0+1'), /build metadata/);
});

test('the release notes keep the commit sections and add support and verification', () => {
  const notes = renderReleaseNotes({
    version: '0.10.0-rc.1', messages: ['feat: add volumes (#5)', 'fix: keep the lease (#3)'],
    candidate: hostedPass, evidence: installerEvidence(built),
  });
  assert.equal(notes, `## Compatibility changes

None.

## Features

- add volumes (#5)

## Fixes

- keep the lease (#3)

## Support

These statuses apply to a single-node install of Canaveral 0.10.0-rc.1.

- Linux x86-64 (\`linux-x86_64\`): supported
- Linux arm64 (\`linux-arm64\`): builds, not trialled
- macOS on Apple silicon (\`macos-arm64\`): supported

Clustering, joining machines, Canaveral OS, virtual machines, containers, the mesh and capabilities are preview: fixture evidence only. [Evidence](https://github.com/seventwo-studio/canaveral/blob/v0.10.0-rc.1/docs/evidence.md) lists what each has been shown to do.

## Verify this release

Check the signature over \`SHA256SUMS\`, then the files you downloaded, in their directory:

\`\`\`sh
cosign verify-blob --bundle SHA256SUMS.sigstore.json \\
  --certificate-identity https://github.com/seventwo-studio/canaveral/.github/workflows/release.yaml@refs/tags/v0.10.0-rc.1 \\
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \\
  SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS        # Linux
shasum -a 256 --check --ignore-missing SHA256SUMS    # macOS
\`\`\`
`);
  // renderNotes is unchanged for its callers.
  assert.ok(notes.startsWith(renderNotes(['feat: add volumes (#5)', 'fix: keep the lease (#3)'])));
});

test('from 0.10.0-rc.1 a changed state format must be migrated forward', () => {
  const format = { schema: 50, raft: 47, snapshot: 'CNVSNP42' }, next = { schema: 51, raft: 47, snapshot: 'CNVSNP42' };
  const section = text => `## Compatibility changes\n\n- ${text}\n`;
  const kept = 'State format: schema 50 to 51. The upgrade migrates existing state. Older releases cannot open it.';
  const dropped = 'State format: schema 50 to 51. The upgrade discards existing state; reinstall from scratch.';
  // After the promise: a statement without the sentence is refused, naming the promise.
  for (const previous of ['0.10.0-rc.1', '0.10.0', '0.11.2']) {
    const gate = notes => () => checkCompatibility({ previous: release(previous, format), next: release('0.12.0', next), notes });
    gate(section(kept))();
    assert.throws(gate(section(dropped)), /promises forward state migration from 0\.10\.0-rc\.1[\s\S]*must say "The upgrade migrates existing state\."[\s\S]*- State format: schema 50 to 51\. The upgrade discards/);
  }
  // Before it, the gate only wants the change described.
  checkCompatibility({ previous: release('0.9.5', format), next: release('0.10.0-rc.1', next), notes: section(dropped) });
  // An unchanged format needs no statement at all.
  checkCompatibility({ previous: release('0.10.0', format), next: release('0.10.1', format), notes: section('None.') });
});
