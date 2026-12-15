import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { MANIFEST, ROOT, checkGoldens, compareWithTag, freezeGoldens, main, markedText, readManifest, updateGoldens } from './goldens.mjs';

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
  assert.match(main(['check'], root), /^2 goldens match script\/release\/goldens\.json, not frozen\.$/);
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
  assert.deepEqual(checkGoldens(root), ['Golden store-first-release: crates/store/tests/fixtures/first-release.json is missing. If the file moved, update its path in script/release/goldens.json, never its sha256.']);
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
  git('commit', '-q', '-am', 'freeze');
  git('tag', 'v0.10.0-rc.1');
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
