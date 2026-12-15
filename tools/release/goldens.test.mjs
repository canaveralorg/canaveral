import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { MANIFEST, ROOT, checkFrozen, checkGoldens, compareWithTag, freezeGoldens, main, markedText, readManifest, updateGoldens } from './goldens.mjs';

const SOURCE = `fn current_frame_golden() {
    // golden:begin wire-frame
    const FRAME: &str = "434e5656";
    // golden:end wire-frame
    assert!(true);
}
`;

/** A git repository with one file golden, one marked golden and a manifest of their hashes. */
function repository(t) {
  const root = mkdtempSync(join(tmpdir(), 'canaveral-goldens-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const write = (path, text) => { mkdirSync(dirname(join(root, path)), { recursive: true }); writeFileSync(join(root, path), text); };
  write('crates/store/tests/fixtures/first-release.json', '{"schema":50}\n');
  write('crates/store/src/wire.rs', SOURCE);
  write(MANIFEST, JSON.stringify({ frozen_at: null, goldens: [
    { name: 'store-first-release', path: 'crates/store/tests/fixtures/first-release.json', sha256: '0'.repeat(64) },
    { name: 'wire-frame', path: 'crates/store/src/wire.rs', marker: 'wire-frame', sha256: '0'.repeat(64) },
  ] }, null, 2) + '\n');
  updateGoldens(root);
  const git = (...args) => execFileSync('git', ['-C', root, '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', '-c', 'commit.gpgsign=false', '-c', 'tag.gpgsign=false', ...args], { stdio: ['ignore', 'pipe', 'pipe'] });
  git('init', '-q');
  git('add', '-A');
  git('commit', '-q', '-m', 'goldens');
  return { root, write, git, read: path => readFileSync(join(root, path), 'utf8') };
}

test('a clean tree checks and the repository goldens match their manifest', t => {
  const { root } = repository(t);
  assert.deepEqual(checkGoldens(root), []);
  assert.match(main(['check'], root), /^2 goldens match tools\/release\/goldens\.json, not frozen\.$/);
  // The checked-in manifest lists goldens that exist and match.
  assert.deepEqual(checkGoldens(ROOT), []);
  assert.ok(readManifest(ROOT).goldens.length >= 12);
});

test('drift in a file or between markers fails', t => {
  const { root, write } = repository(t);
  write('crates/store/tests/fixtures/first-release.json', '{"schema":51}\n');
  write('crates/store/src/wire.rs', SOURCE.replace('434e5656', '434e5657'));
  assert.deepEqual(checkGoldens(root).map(problem => problem.split(' (')[0]), ['Golden store-first-release', 'Golden wire-frame']);
  // Code outside the markers may change.
  write('crates/store/tests/fixtures/first-release.json', '{"schema":50}\n');
  write('crates/store/src/wire.rs', SOURCE.replace('assert!(true);', 'assert!(1 + 1 == 2);'));
  assert.deepEqual(checkGoldens(root), []);
  assert.throws(() => main(['check', '--against'], root), /Usage/);
});

test('a moved golden is found again by updating its path, not its hash', t => {
  const { root, read } = repository(t);
  mkdirSync(join(root, 'crates/volume/tests/fixtures'), { recursive: true });
  renameSync(join(root, 'crates/store/tests/fixtures/first-release.json'), join(root, 'crates/volume/tests/fixtures/first-release.json'));
  assert.deepEqual(checkGoldens(root), ['Golden store-first-release: crates/store/tests/fixtures/first-release.json is missing. If the file moved, update its path in tools/release/goldens.json, never its sha256.']);
  writeFileSync(join(root, MANIFEST), read(MANIFEST).replace('crates/store/tests', 'crates/volume/tests'));
  assert.deepEqual(checkGoldens(root), []);
});

test('a missing marker names the golden', t => {
  const { root, write } = repository(t);
  write('crates/store/src/wire.rs', SOURCE.replace('    // golden:end wire-frame\n', ''));
  assert.deepEqual(checkGoldens(root), ['Golden wire-frame: crates/store/src/wire.rs has no single golden:begin and golden:end wire-frame pair. If the constant moved, move its markers or update the path, never the sha256.']);
  assert.deepEqual(markedText(SOURCE + SOURCE, 'wire-frame'), { problem: 'has no single golden:begin and golden:end wire-frame pair' });
  assert.deepEqual(markedText(SOURCE, 'wire-frame'), { text: '    const FRAME: &str = "434e5656";\n' });
});

test('frozen goldens are never updated, and freezing needs a clean check', t => {
  const { root, write, read } = repository(t);
  write('crates/store/src/wire.rs', SOURCE.replace('434e5656', '434e5657'));
  assert.throws(() => freezeGoldens(root, 'v0.10.0-rc.1'), /cannot be frozen:\nGolden wire-frame/);
  assert.equal(readManifest(root).frozen_at, null);
  write('crates/store/src/wire.rs', SOURCE);
  assert.throws(() => freezeGoldens(root, '0.10.0-rc.1'), /tag/i);
  assert.match(main(['freeze', 'v0.10.0-rc.1'], root), /Froze 2 goldens at v0\.10\.0-rc\.1/);
  assert.equal(readManifest(root).frozen_at, 'v0.10.0-rc.1');
  const before = read(MANIFEST);
  write('crates/store/src/wire.rs', SOURCE.replace('434e5656', '434e5657'));
  assert.throws(() => updateGoldens(root), /frozen at v0\.10\.0-rc\.1; their hashes are never updated/);
  assert.equal(read(MANIFEST), before);
  assert.match(checkGoldens(root)[0], /changed, but the goldens are frozen at v0\.10\.0-rc\.1\. A frozen golden is never edited/);
  assert.throws(() => freezeGoldens(root, 'v0.10.0-rc.2'), /frozen at v0\.10\.0-rc\.1 already/);
});

test('the goldens are compared with their bytes at the tag', t => {
  const { root, write, git, read } = repository(t);
  assert.deepEqual(compareWithTag(root, 'v0.10.0-rc.1'), { tagged: false, problems: [] });
  assert.match(main(['check', '--against-tag', 'v0.10.0-rc.1'], root), /v0\.10\.0-rc\.1 is not yet tagged\./);
  freezeGoldens(root, 'v0.10.0-rc.1');
  const preMoveManifest = 'script/release/goldens.json';
  write(preMoveManifest, read(MANIFEST));
  git('rm', '-q', '-f', MANIFEST);
  git('add', preMoveManifest);
  git('commit', '-q', '-m', 'freeze using the pre-move layout');
  git('tag', 'v0.10.0-rc.1');
  write(MANIFEST, read(preMoveManifest));
  assert.deepEqual(compareWithTag(root, 'v0.10.0-rc.1'), { tagged: true, problems: [] });
  // A golden moved after the tag is still compared, through the manifest at the tag.
  mkdirSync(join(root, 'crates/volume/tests/fixtures'), { recursive: true });
  renameSync(join(root, 'crates/store/tests/fixtures/first-release.json'), join(root, 'crates/volume/tests/fixtures/first-release.json'));
  writeFileSync(join(root, MANIFEST), read(MANIFEST).replace('crates/store/tests', 'crates/volume/tests'));
  assert.deepEqual(compareWithTag(root, 'v0.10.0-rc.1').problems, []);
  // A manifest hash edited to match edited bytes is caught against the tag.
  write('crates/volume/tests/fixtures/first-release.json', '{"schema":51}\n');
  const manifest = readManifest(root);
  manifest.goldens[0].sha256 = 'f'.repeat(64);
  assert.deepEqual(compareWithTag(root, 'v0.10.0-rc.1', manifest).problems, ['Golden store-first-release differs from its bytes at v0.10.0-rc.1. A frozen golden is never edited.']);
});

test('check holds the freeze against the tag when a golden and its hash are edited together', t => {
  const { root, write, git, read } = repository(t);
  freezeGoldens(root, 'v0.10.0-rc.1');
  git('commit', '-q', '-am', 'freeze');
  // Before the tag exists the frozen check passes and says so.
  assert.match(main(['check'], root), /frozen at v0\.10\.0-rc\.1\. v0\.10\.0-rc\.1 is not yet tagged\./);
  git('tag', 'v0.10.0-rc.1');
  assert.match(main(['check'], root), /2 goldens match tools\/release\/goldens\.json, frozen at v0\.10\.0-rc\.1\.$/);
  // Edit the marked golden and rewrite its hash so the manifest alone agrees.
  const pristine = read(MANIFEST);
  write('crates/store/src/wire.rs', SOURCE.replace('434e5656', '434e5657'));
  const edited = readManifest(root);
  edited.goldens[1].sha256 = createHash('sha256').update(markedText(SOURCE.replace('434e5656', '434e5657'), 'wire-frame').text).digest('hex');
  writeFileSync(join(root, MANIFEST), JSON.stringify(edited, null, 2) + '\n');
  assert.deepEqual(checkGoldens(root), []);
  // `check` compares with the frozen_at tag without being asked, and with --against-tag.
  assert.throws(() => main(['check'], root), /^Error: Golden wire-frame differs from its bytes at v0\.10\.0-rc\.1\. A frozen golden is never edited\.$/);
  assert.throws(() => main(['check', '--against-tag', 'v0.10.0-rc.1'], root), /Golden wire-frame differs from its bytes at v0\.10\.0-rc\.1/);
  // Unfreezing in the same change does not escape --against-tag.
  writeFileSync(join(root, MANIFEST), JSON.stringify({ ...edited, frozen_at: null }, null, 2) + '\n');
  assert.deepEqual(checkFrozen(root).problems, []);
  assert.throws(() => main(['check', '--against-tag', 'v0.10.0-rc.1'], root), /Golden wire-frame differs from its bytes at v0\.10\.0-rc\.1/);
  // Nor does dropping the golden from the manifest.
  write('crates/store/src/wire.rs', SOURCE);
  writeFileSync(join(root, MANIFEST), pristine);
  const dropped = readManifest(root);
  dropped.goldens = dropped.goldens.filter(entry => entry.name !== 'wire-frame');
  writeFileSync(join(root, MANIFEST), JSON.stringify(dropped, null, 2) + '\n');
  assert.throws(() => main(['check'], root), /Golden wire-frame is listed at v0\.10\.0-rc\.1 but no longer in tools\/release\/goldens\.json\. A frozen golden is never removed\./);
});
