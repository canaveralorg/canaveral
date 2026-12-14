import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { appendFileSync, chmodSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, symlinkSync, utimesSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { pack, unpack } from './archive.mjs';
import { RECORD, SUMS, TARGETS, archiveName, coveredAssets, sbomName } from './assets.mjs';
import { REGISTRY, combine, lockChecksums, parseTree } from './cargo.mjs';
import { createLicenses } from './licenses.mjs';
import { checkRelease, describeBuild, packageRelease, parseRecord, parseStateFormat, verifyRelease } from './package.mjs';
import { createSbom } from './sbom.mjs';
import { placeholderBinary, writePlaceholderBuild } from './test_data.mjs';

const VERSION = '0.10.0-rc.1', COMMIT = 'a'.repeat(40);
const FORMAT = { schema: 50, raft: 47, snapshot: 'CNVSNP42' };
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');

function temporary(t) {
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-release-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  return directory;
}

/** A source tree with two registry packages, and placeholder builds for every target. */
function fixture(t) {
  const root = temporary(t), builds = join(root, 'builds');
  writeFileSync(join(root, 'LICENSE'), 'MIT License\n');
  writeFileSync(join(root, 'THIRD_PARTY_NOTICES.md'), '# Third-party notices\n');
  for (const name of ['alpha', 'beta']) {
    mkdirSync(join(root, name));
    writeFileSync(join(root, name, 'LICENSE'), `Licence of ${name}\n`);
  }
  for (const target of Object.keys(TARGETS)) writePlaceholderBuild({ builds, target, version: VERSION, commit: COMMIT, stateFormat: FORMAT });
  const item = (name, version, registry, license = 'MIT') => ({ name, version, license, source: registry ? REGISTRY : null, manifest_path: join(root, name, 'Cargo.toml'), repository: null, license_file: null });
  const closure = combine(
    { packages: [item('canaverald', '0.1.0'), item('canaveral-cli', '0.1.0'), item('alpha', '1.0.0', true, 'MIT/Apache-2.0'), item('beta', '2.0.0', true), item('unused', '1.0.0', true)] },
    {
      canaverald: parseTree(`0 canaverald v0.1.0 (${root})\n1 alpha v1.0.0\n2 beta v2.0.0\n1 beta v2.0.0 (*)\n`),
      canaveral: parseTree(`0 canaveral-cli v0.1.0 (${root})\n1 beta v2.0.0\n`),
    },
    new Map([['alpha@1.0.0', '1'.repeat(64)], ['beta@2.0.0', '2'.repeat(64)]]),
  );
  const run = (output, overrides = {}) => packageRelease({ builds, output: join(root, output), version: VERSION, commit: COMMIT, candidateRun: 'test-1', allowTestData: true, root, closureOf: () => closure, ...overrides });
  const verify = (output, overrides = {}) => verifyRelease({ directory: join(root, output), allowTestData: true, ...overrides });
  return { root, builds, closure, run, verify };
}

/** Rewrite SHA256SUMS after a change, as someone without the signing identity could. */
function resum(directory) {
  const lines = readdirSync(directory).filter(name => name !== SUMS).sort().map(name => `${sha256(readFileSync(join(directory, name)))}  ${name}\n`);
  writeFileSync(join(directory, SUMS), lines.join(''));
}

test('two runs over the same inputs give the same bytes', t => {
  const { root, builds, run } = fixture(t);
  run('first');
  // Neither timestamps nor modes of the inputs may reach the output.
  for (const target of Object.keys(TARGETS)) {
    utimesSync(join(builds, target, 'canaverald'), 1, 1);
    chmodSync(join(builds, target, 'canaveral'), 0o700);
  }
  run('second');
  const names = readdirSync(join(root, 'first')).sort();
  assert.deepEqual(names, [...coveredAssets(VERSION), SUMS].sort());
  assert.deepEqual(readdirSync(join(root, 'second')).sort(), names);
  for (const name of names) assert.ok(readFileSync(join(root, 'first', name)).equals(readFileSync(join(root, 'second', name))), name);
});

test('an archive holds the binaries and licences without host details', t => {
  const { root, run } = fixture(t);
  const release = run('out');
  assert.deepEqual(release.targets.map(item => `${item.os}-${item.arch}`), Object.keys(TARGETS));
  const archive = join(root, 'out', archiveName(VERSION, 'linux-arm64')), prefix = `canaveral-${VERSION}-linux-arm64/`;
  const files = unpack(readFileSync(archive));
  assert.deepEqual(files.map(file => [file.name, file.mode]), [['canaverald', 0o755], ['canaveral', 0o755], ['LICENSE', 0o644], ['THIRD_PARTY_LICENSES.txt', 0o644], ['THIRD_PARTY_NOTICES.md', 0o644]].map(([name, mode]) => [prefix + name, mode]));
  assert.ok(files[0].bytes.equals(placeholderBinary('linux-arm64', 'canaverald')));
  for (const name of readdirSync(join(root, 'out'))) {
    const bytes = readFileSync(join(root, 'out', name));
    assert.ok(!(name.endsWith('.gz') ? Buffer.concat(unpack(bytes).map(file => file.bytes)) : bytes).includes(root), name);
  }
  // The system tar must read what users download.
  execFileSync('tar', ['-xzf', archive, '-C', root]);
  assert.ok(readFileSync(join(root, prefix, 'canaveral')).equals(placeholderBinary('linux-arm64', 'canaveral')));
});

test('verify accepts a complete directory and checks the expected identity', t => {
  const { verify, run } = fixture(t);
  run('out');
  assert.equal(verify('out', { version: VERSION, commit: COMMIT }).candidate_run, 'test-1');
  assert.throws(() => verify('out', { version: '0.10.0' }), /This is release 0\.10\.0-rc\.1/);
  assert.throws(() => verify('out', { commit: 'b'.repeat(40) }), /is of commit a+/);
  assert.throws(() => verify('out', { allowTestData: false }), /holds test data/);
});

test('verify fails on a missing, extra or altered asset', t => {
  const { root, run, verify } = fixture(t);
  run('good');
  const broken = change => {
    const directory = join(root, 'bad');
    rmSync(directory, { recursive: true, force: true });
    cpSync(join(root, 'good'), directory, { recursive: true });
    change(directory);
    return () => verify('bad');
  };
  for (const name of coveredAssets(VERSION)) {
    assert.throws(broken(at => rmSync(join(at, name))), { message: `${name} is missing.` });
    assert.throws(broken(at => appendFileSync(join(at, name), ' ')), { message: `${name} does not match SHA256SUMS.` });
    assert.throws(broken(at => { rmSync(join(at, name)); symlinkSync(join(root, 'good', name), join(at, name)); }), /must be a regular file/);
  }
  assert.throws(broken(at => rmSync(join(at, SUMS))), /ENOENT/);
  assert.throws(broken(at => writeFileSync(join(at, 'notes.txt'), '')), /notes\.txt is not listed in SHA256SUMS/);
  assert.throws(broken(at => writeFileSync(join(at, 'SHA256SUMS.sigstore.json'), '')), /is not listed in SHA256SUMS/);
  assert.throws(broken(at => appendFileSync(join(at, SUMS), readFileSync(join(at, SUMS), 'utf8').split('\n')[0] + '\n')), /invalid or repeated line/);
  assert.throws(broken(at => appendFileSync(join(at, SUMS), `${'0'.repeat(64)}  ../outside\n`)), /invalid or repeated line/);
});

test('verify compares consistent checksums with the release record', t => {
  const { root, run, verify } = fixture(t);
  const directory = join(root, 'out'), archive = join(directory, archiveName(VERSION, 'macos-arm64'));
  const attempt = change => {
    rmSync(directory, { recursive: true, force: true });
    run('out');
    change();
    resum(directory);
    return () => verify('out');
  };
  assert.throws(attempt(() => writeFileSync(join(directory, 'notes.txt'), '')), /does not list exactly the files/);
  assert.throws(attempt(() => rmSync(join(directory, sbomName(VERSION, 'macos-arm64')))), /does not list exactly the files/);
  assert.throws(attempt(() => appendFileSync(archive, ' ')), /differs from release\.json/);
  assert.throws(attempt(() => {
    // Both the checksums and the archive digest agree; the binary inside does not.
    const files = unpack(readFileSync(archive));
    const bytes = pack([{ ...files[0], bytes: Buffer.from('other') }, ...files.slice(1)]);
    writeFileSync(archive, bytes);
    const release = JSON.parse(readFileSync(join(directory, RECORD), 'utf8'));
    Object.assign(release.targets[2].archive, { sha256: sha256(bytes), size: bytes.length });
    writeFileSync(join(directory, RECORD), JSON.stringify(release, null, 2) + '\n');
  }), /canaverald in .*macos-arm64.* differs/);
});

test('the asset list takes later additions', t => {
  const { root, run, verify } = fixture(t);
  writeFileSync(join(root, 'install-source.sh'), '#!/bin/sh\n');
  const extras = { 'install.sh': 'install-source.sh' };
  run('out', { extras });
  assert.match(readFileSync(join(root, 'out', SUMS), 'utf8'), /  install\.sh\n/);
  writeFileSync(join(root, 'out', 'SHA256SUMS.sigstore.json'), '{}');
  verify('out', { extras, detached: ['SHA256SUMS.sigstore.json'] });
  assert.throws(() => verify('out', { detached: ['SHA256SUMS.sigstore.json'] }), /does not list exactly the files/);
});

test('package refuses builds that do not belong to the release', t => {
  const { root, builds, run } = fixture(t);
  const directory = join(builds, 'linux-arm64'), path = join(directory, 'build.json'), original = readFileSync(path, 'utf8');
  const attempt = change => {
    writeFileSync(path, JSON.stringify({ ...JSON.parse(original), ...change }, null, 2) + '\n');
    return () => run('out');
  };
  assert.throws(attempt({ commit: 'b'.repeat(40) }), /is of commit b+, not a+/);
  assert.throws(attempt({ target: 'linux-x86_64' }), /is for linux-x86_64/);
  assert.throws(attempt({ versions: { canaverald: '0.1.0', canaveral: VERSION } }), /canaverald reports version 0\.1\.0/);
  assert.throws(attempt({ state_format: { ...FORMAT, raft: 48 } }), /different state formats/);
  assert.throws(attempt({ state_format: { schema: 50, raft: 47 } }), /lacks snapshot/);
  assert.ok(!existsSync(join(root, 'out')));
  writeFileSync(path, original);
  assert.throws(() => run('out', { allowTestData: false }), /is test data/);
  assert.throws(() => run('out', { version: '0.10.0+1' }), /build metadata/);
  assert.throws(() => run('out', { candidateRun: '/home/user' }), /candidate_run does not match/);
  writePlaceholderBuild({ builds: join(root, 'swapped'), target: 'linux-x86_64', version: VERSION, commit: COMMIT, stateFormat: FORMAT });
  cpSync(join(root, 'swapped', 'linux-x86_64'), directory, { recursive: true });
  const record = { ...JSON.parse(readFileSync(path, 'utf8')), target: 'linux-arm64' };
  writeFileSync(path, JSON.stringify(record, null, 2) + '\n');
  assert.throws(() => run('out'), /not an executable for linux-arm64/);
  writeFileSync(path, original);
  assert.throws(() => run('out'), /changed after they were described/);
  mkdirSync(join(root, 'kept'));
  cpSync(join(builds, 'macos-arm64'), directory, { recursive: true });
  assert.throws(() => run('kept'));
  assert.ok(existsSync(join(root, 'kept')), 'an existing directory is never removed');
});

test('the release record follows its schema', t => {
  const { run } = fixture(t);
  const release = run('out');
  const changed = change => { const copy = structuredClone(release); change(copy); return () => checkRelease(copy); };
  assert.throws(changed(copy => { copy.schema_version = 2; }), /schema_version must be 1/);
  assert.throws(changed(copy => { copy.extra = 1; }), /unknown field extra/);
  assert.throws(changed(copy => { copy.version = '0.10.0+1'; }), /version does not match/);
  assert.throws(changed(copy => { copy.targets[0].archive.size = 1.5; }), /size must be of type integer/);
  assert.throws(changed(copy => { copy.targets[0].binaries.pop(); }), /must list canaverald and canaveral/);
  assert.throws(changed(copy => { copy.targets.pop(); }), /must list the targets/);
  assert.throws(changed(copy => { copy.targets[0].archive.name = 'other.tar.gz'; }), /names the wrong files/);
});

test('records are read in the exact form they are written', () => {
  assert.deepEqual(parseRecord(Buffer.from('{\n  "a": 1\n}\n')), { a: 1 });
  for (const text of ['{"a":1}', '{\n  "a": 2,\n  "a": 1\n}\n', '{\n  "a": 1\n}\n\n']) assert.throws(() => parseRecord(Buffer.from(text)), /not written by the release tooling/);
});

test('the state format line is read as the installer reads it', () => {
  assert.deepEqual(parseStateFormat('schema=50 raft=47 snapshot=CNVSNP42\n'), FORMAT);
  for (const line of ['', '50\n', 'schema=0 raft=47 snapshot=CNVSNP42\n', 'schema=50 raft=47 snapshot=cnvsnp42\n', 'schema=50 raft=47 snapshot=CNVSNP42 extra=1\n', 'schema=50  raft=47 snapshot=CNVSNP42\n']) {
    assert.throws(() => parseStateFormat(line), /unexpected line/);
  }
});

test('describe refuses the wrong target and build machine paths', t => {
  const { builds } = fixture(t);
  const directory = join(builds, 'macos-arm64');
  assert.throws(() => describeBuild({ directory, target: 'linux-arm64', commit: COMMIT }), /not an executable for linux-arm64/);
  assert.throws(() => describeBuild({ directory, target: 'macos-arm64', commit: COMMIT, privatePaths: ['not a canaverald'] }), /path of the build machine/);
  assert.throws(() => describeBuild({ directory, target: 'windows-arm64', commit: COMMIT }), /Unknown release target/);
});

test('the SBOM lists what is linked and where it came from', t => {
  const { closure } = fixture(t);
  const binaries = ['canaverald', 'canaveral'].map((name, index) => ({ name, sha256: String(index).repeat(64), size: 1 }));
  const sbom = JSON.parse(createSbom({ name: 'canaveral-test', version: VERSION, binaries, closure }));
  assert.match(sbom.serialNumber, /^urn:uuid:[0-9a-f]{8}-[0-9a-f]{4}-8[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
  assert.deepEqual(sbom.components.map(item => item['bom-ref']), ['pkg:cargo/alpha@1.0.0', 'pkg:cargo/beta@2.0.0', 'canaveral', 'canaverald']);
  assert.deepEqual(sbom.components[0], { type: 'library', 'bom-ref': 'pkg:cargo/alpha@1.0.0', name: 'alpha', version: '1.0.0', hashes: [{ alg: 'SHA-256', content: '1'.repeat(64) }], licenses: [{ expression: 'MIT OR Apache-2.0' }], purl: 'pkg:cargo/alpha@1.0.0' });
  assert.equal(sbom.components[3].hashes[0].content, binaries[0].sha256);
  const edges = Object.fromEntries(sbom.dependencies.map(item => [item.ref, item.dependsOn]));
  assert.deepEqual(edges, { 'canaveral-test': ['canaveral', 'canaverald'], canaverald: ['pkg:cargo/alpha@1.0.0', 'pkg:cargo/beta@2.0.0'], canaveral: ['pkg:cargo/beta@2.0.0'], 'pkg:cargo/alpha@1.0.0': ['pkg:cargo/beta@2.0.0'], 'pkg:cargo/beta@2.0.0': [] });
});

test('dependency facts come from Cargo and unknown sources fail', () => {
  const lock = 'version = 4\n\n[[package]]\nname = "alpha"\nversion = "1.0.0"\nchecksum = "abc"\n\n[[package]]\nname = "local"\nversion = "0.1.0"\n';
  assert.deepEqual([...lockChecksums(lock)], [['alpha@1.0.0', 'abc']]);
  assert.throws(() => parseTree('alpha\n'), /Unexpected cargo tree line/);
  const trees = { canaverald: parseTree('0 alpha v1.0.0\n') }, item = { name: 'alpha', version: '1.0.0', manifest_path: '/x/Cargo.toml', license: 'MIT' };
  assert.throws(() => combine({ packages: [] }, trees, new Map()), /does not describe alpha@1\.0\.0/);
  assert.throws(() => combine({ packages: [{ ...item, source: 'git+https://example.com' }] }, trees, new Map()), /does not come from crates\.io/);
  assert.throws(() => combine({ packages: [{ ...item, source: REGISTRY }] }, trees, new Map()), /no checksum/);
});

test('every linked package has licence terms', t => {
  const { root, closure } = fixture(t);
  const text = createLicenses(closure, '').toString();
  assert.match(text, /alpha 1\.0\.0\n  Licence: MIT OR Apache-2\.0\n  Source: https:\/\/crates\.io\/crates\/alpha\/1\.0\.0\n  Terms: text 1\n/);
  assert.match(text, /Licence of beta/);
  rmSync(join(root, 'alpha', 'LICENSE'));
  assert.throws(() => createLicenses(closure, '[alpha 1.0.1]'), /without a licence file.*alpha 1\.0\.0/);
  assert.match(createLicenses(closure, '[alpha 1.0.0]').toString(), /Terms: see THIRD_PARTY_NOTICES\.md/);
  // The standard text stands in for a package that offers Apache-2.0.
  writeFileSync(join(root, 'beta', 'LICENSE'), '  Apache License\n  Version 2.0, January 2004\n');
  assert.match(createLicenses(closure, '').toString(), /alpha 1\.0\.0\n.*\n.*\n  Terms: Apache-2\.0, text 1\n/);
});
