import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { appendFileSync, chmodSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, symlinkSync, utimesSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { pack, unpack } from './archive.mjs';
import { EXTRA_ASSETS, RECORD, STD_NOTICES, SUMS, TARGETS, archiveName, coveredAssets, sbomName } from './assets.mjs';
import { REGISTRY, combine, lockChecksums, parseTree } from './cargo.mjs';
import { createLicenses } from './licenses.mjs';
import { ROOT, checkPlatformFloor, checkRelease, describeBuild, elfVersionNeeds, machoMinimums, macosSignature, packageRelease, parseRecord, parseStateFormat, verifyRelease } from './package.mjs';
import { createSbom } from './sbom.mjs';
import { codeSignature, placeholderBinary, withCodeSignature, writePlaceholderBuild } from './test-data.mjs';
import { rustStdNotices, toolchainChannel } from './toolchain.mjs';

const VERSION = '0.10.0-rc.1', COMMIT = 'a'.repeat(40);
const FORMAT = { schema: 50, raft: 47, snapshot: 'CNVSNP42' };
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');
const STD = { version: '1.99.1', bytes: Buffer.from('<p>Rust standard library notices</p>\n') };
const STD_RECORD = { version: STD.version, notices: { name: STD_NOTICES, sha256: sha256(STD.bytes) } };

function temporary(t) {
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-release-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  return directory;
}

/** A source tree with two registry packages, and placeholder builds for every target. */
function fixture(t, { version = VERSION } = {}) {
  const root = temporary(t), builds = join(root, 'builds');
  writeFileSync(join(root, 'LICENSE'), 'MIT License\n');
  // The files copied into every release, as the repository has them.
  for (const path of Object.values(EXTRA_ASSETS)) cpSync(join(ROOT, path), join(root, path));
  writeFileSync(join(root, 'THIRD_PARTY_NOTICES.md'), '# Third-party notices\n');
  for (const name of ['alpha', 'beta']) {
    mkdirSync(join(root, name));
    writeFileSync(join(root, name, 'LICENSE'), `Licence of ${name}\n`);
  }
  for (const target of Object.keys(TARGETS)) writePlaceholderBuild({ builds, target, version, commit: COMMIT, stateFormat: FORMAT });
  const item = (name, version, registry, license = 'MIT') => ({ name, version, license, source: registry ? REGISTRY : null, manifest_path: join(root, name, 'Cargo.toml'), repository: null, license_file: null });
  const closure = combine(
    { packages: [item('canaverald', '0.1.0'), item('canaveral-cli', '0.1.0'), item('alpha', '1.0.0', true, 'MIT/Apache-2.0'), item('beta', '2.0.0', true), item('unused', '1.0.0', true)] },
    {
      canaverald: parseTree(`0 canaverald v0.1.0 (${root})\n1 alpha v1.0.0\n2 beta v2.0.0\n1 beta v2.0.0 (*)\n`),
      canaveral: parseTree(`0 canaveral-cli v0.1.0 (${root})\n1 beta v2.0.0\n`),
    },
    new Map([['alpha@1.0.0', '1'.repeat(64)], ['beta@2.0.0', '2'.repeat(64)]]),
  );
  const run = (output, overrides = {}) => packageRelease({ builds, output: join(root, output), version, commit: COMMIT, candidateRun: 'test-1', allowTestData: true, root, closureOf: () => closure, stdNotices: () => STD, ...overrides });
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
  assert.deepEqual(files.map(file => [file.name, file.mode]), [['canaverald', 0o755], ['canaveral', 0o755], ['LICENSE', 0o644], [STD_NOTICES, 0o644], ['THIRD_PARTY_LICENSES.txt', 0o644], ['THIRD_PARTY_NOTICES.md', 0o644]].map(([name, mode]) => [prefix + name, mode]));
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
  // The Sigstore bundle signs SHA256SUMS, so it sits beside it unlisted; nothing else may.
  broken(at => writeFileSync(join(at, 'SHA256SUMS.sigstore.json'), '{}'))();
  assert.throws(broken(at => writeFileSync(join(at, 'SHA256SUMS.sig'), '')), /SHA256SUMS\.sig is not listed in SHA256SUMS/);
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
  assert.throws(() => verify('out', { extras: {}, detached: ['SHA256SUMS.sigstore.json'] }), /does not list exactly the files/);
});

test('every release carries the install script byte for byte', t => {
  const { root, run, verify } = fixture(t);
  assert.deepEqual(EXTRA_ASSETS, { 'install.sh': 'tools/release/install.sh' });
  run('out');
  const script = readFileSync(join(ROOT, 'tools/release/install.sh'));
  assert.ok(readFileSync(join(root, 'out', 'install.sh')).equals(script));
  assert.match(readFileSync(join(root, 'out', SUMS), 'utf8'), new RegExp(`^${sha256(script)}  install\\.sh$`, 'm'));
  verify('out');
  // A changed script no longer matches SHA256SUMS.
  appendFileSync(join(root, 'out', 'install.sh'), '\n');
  assert.throws(() => verify('out'), /install\.sh does not match SHA256SUMS/);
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
  const schema = JSON.parse(readFileSync(new URL('./release.schema.json', import.meta.url), 'utf8'));
  assert.equal(schema.$id, 'https://github.com/canaveralorg/canaveral/blob/main/tools/release/release.schema.json');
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
  const sbom = JSON.parse(createSbom({ name: 'canaveral-test', version: VERSION, binaries, closure, std: STD_RECORD }));
  assert.match(sbom.serialNumber, /^urn:uuid:[0-9a-f]{8}-[0-9a-f]{4}-8[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
  assert.deepEqual(sbom.components.map(item => item['bom-ref']), ['pkg:cargo/alpha@1.0.0', 'pkg:cargo/beta@2.0.0', 'canaveral', 'canaverald', 'rust-std@1.99.1']);
  assert.deepEqual(sbom.components[0], { type: 'library', 'bom-ref': 'pkg:cargo/alpha@1.0.0', name: 'alpha', version: '1.0.0', hashes: [{ alg: 'SHA-256', content: '1'.repeat(64) }], licenses: [{ expression: 'MIT OR Apache-2.0' }], purl: 'pkg:cargo/alpha@1.0.0' });
  assert.equal(sbom.components[3].hashes[0].content, binaries[0].sha256);
  const edges = Object.fromEntries(sbom.dependencies.map(item => [item.ref, item.dependsOn]));
  assert.deepEqual(edges, { 'canaveral-test': ['canaveral', 'canaverald'], canaverald: ['pkg:cargo/alpha@1.0.0', 'pkg:cargo/beta@2.0.0', 'rust-std@1.99.1'], canaveral: ['pkg:cargo/beta@2.0.0', 'rust-std@1.99.1'], 'pkg:cargo/alpha@1.0.0': ['pkg:cargo/beta@2.0.0'], 'pkg:cargo/beta@2.0.0': [], 'rust-std@1.99.1': [] });
  assert.deepEqual(sbom.components[4], { type: 'library', 'bom-ref': 'rust-std@1.99.1', name: 'rust-std', version: '1.99.1', licenses: [{ license: { name: `Rust standard library notices in ${STD_NOTICES}` } }], properties: [{ name: 'canaveral:notices:sha256', value: sha256(STD.bytes) }] });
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

/** A rustc that reports `version` and a sysroot below `root`. */
const fakeRustc = (root, version = 'rustc 1.99.1 (58cf8f9c3 2026-10-13)\n') => args => args[0] === '--version' ? version : `${join(root, 'sysroot')}\n`;

test('the standard library notices come from the pinned toolchain', t => {
  const root = temporary(t), docs = join(root, 'sysroot', 'share', 'doc', 'rust');
  writeFileSync(join(root, 'rust-toolchain.toml'), '[toolchain]\nchannel = "1.99.1"\nprofile = "minimal"\n');
  mkdirSync(docs, { recursive: true });
  writeFileSync(join(docs, 'COPYRIGHT-library.html'), STD.bytes);
  assert.deepEqual(rustStdNotices(root, fakeRustc(root)), STD);
  for (const version of ['rustc 1.99.10 (0 2026-12-01)\n', 'rustc 1.100.0 (0 2026-12-01)\n', 'rustc 1.99.1\n', '']) {
    assert.throws(() => rustStdNotices(root, fakeRustc(root, version)), /not the pinned channel 1\.99\.1/);
  }
  rmSync(join(docs, 'COPYRIGHT-library.html'));
  symlinkSync(join(root, 'rust-toolchain.toml'), join(docs, 'COPYRIGHT-library.html'));
  assert.throws(() => rustStdNotices(root, fakeRustc(root)), /share\/doc\/rust\/COPYRIGHT-library\.html, so the standard library notices are missing/);
  rmSync(join(docs, 'COPYRIGHT-library.html'));
  assert.throws(() => rustStdNotices(root, fakeRustc(root)), /notices are missing/);
  writeFileSync(join(root, 'rust-toolchain.toml'), '[toolchain]\nprofile = "minimal"\n');
  assert.throws(() => rustStdNotices(root, fakeRustc(root)), /does not pin a channel/);
  // Only an exact version names one standard library.
  assert.match(toolchainChannel(readFileSync(join(ROOT, 'rust-toolchain.toml'), 'utf8')), /^\d+\.\d+\.\d+$/);
});

test('every archive and SBOM carries the standard library notices', t => {
  const { root, run } = fixture(t);
  const release = run('out');
  for (const target of release.targets) {
    const files = unpack(readFileSync(join(root, 'out', target.archive.name)));
    assert.ok(files.find(file => file.name.endsWith('/' + STD_NOTICES)).bytes.equals(STD.bytes));
    const sbom = JSON.parse(readFileSync(join(root, 'out', target.sbom.name), 'utf8'));
    assert.deepEqual(sbom.components.find(item => item.name === 'rust-std').properties, [{ name: 'canaveral:notices:sha256', value: sha256(STD.bytes) }]);
  }
  // Without the toolchain's notices nothing is packaged.
  writeFileSync(join(root, 'rust-toolchain.toml'), '[toolchain]\nchannel = "1.99.1"\n');
  assert.throws(() => run('missing', { stdNotices: () => rustStdNotices(root, fakeRustc(root)) }), /notices are missing/);
  assert.throws(() => run('other', { stdNotices: () => rustStdNotices(root, fakeRustc(root, 'rustc 1.98.0 (0 2026-09-01)\n')) }), /not the pinned channel/);
  assert.ok(!existsSync(join(root, 'missing')) && !existsSync(join(root, 'other')));
});

/**
 * A 64-bit little-endian ELF executable whose SHT_GNU_verneed section needs
 * `needs`, as library name to symbol versions, with its string table. A `bss`
 * size adds an SHT_NOBITS section of that size, which takes no file space.
 */
function elf(needs, machine = 62, { bss = 0 } = {}) {
  const names = [];
  const string = text => { const at = Buffer.concat(names).length + 1; names.push(Buffer.from(text + '\0', 'latin1')); return at; };
  const entries = Object.entries(needs).map(([file, versions], index, all) => {
    const entry = Buffer.alloc(16 + 16 * versions.length);
    entry.writeUInt16LE(1, 0);
    entry.writeUInt16LE(versions.length, 2);
    entry.writeUInt32LE(string(file), 4);
    entry.writeUInt32LE(16, 8);
    entry.writeUInt32LE(index < all.length - 1 ? entry.length : 0, 12);
    for (const [position, version] of versions.entries()) {
      entry.writeUInt32LE(string(version), 16 + 16 * position + 8);
      entry.writeUInt32LE(position < versions.length - 1 ? 16 : 0, 16 + 16 * position + 12);
    }
    return entry;
  });
  const strings = Buffer.concat([Buffer.alloc(1), ...names]), verneed = Buffer.concat(entries);
  const header = Buffer.alloc(64);
  header.write('\x7fELF\x02\x01\x01', 'latin1');
  header.writeUInt16LE(2, 16);
  header.writeUInt16LE(machine, 18);
  const count = bss ? 4 : 3, table = Buffer.alloc(count * 64), tableOffset = 64 + strings.length + verneed.length;
  const section = (index, type, offset, size, link = 0, info = 0) => {
    table.writeUInt32LE(type, index * 64 + 4);
    table.writeBigUInt64LE(BigInt(offset), index * 64 + 24);
    table.writeBigUInt64LE(BigInt(size), index * 64 + 32);
    table.writeUInt32LE(link, index * 64 + 40);
    table.writeUInt32LE(info, index * 64 + 44);
  };
  section(1, 3, 64, strings.length);
  section(2, 0x6ffffffe, 64 + strings.length, verneed.length, 1, entries.length);
  if (bss) section(3, 8, tableOffset, bss);
  header.writeBigUInt64LE(BigInt(tableOffset), 0x28);
  header.writeUInt16LE(64, 0x3a);
  header.writeUInt16LE(count, 0x3c);
  return Buffer.concat([header, strings, verneed, table]);
}

const LC_BUILD_VERSION = 0x32, LC_VERSION_MIN_MACOSX = 0x24, LC_UUID = 0x1b;
const packed = (major, minor, patch = 0) => major << 16 | minor << 8 | patch;
/** A 64-bit arm64 Mach-O executable with the given load commands, each `[command, ...words]`. */
function macho(commands) {
  const bodies = commands.map(([command, ...words]) => {
    const body = Buffer.alloc(8 + 4 * words.length);
    body.writeUInt32LE(command, 0);
    body.writeUInt32LE(body.length, 4);
    words.forEach((word, index) => body.writeUInt32LE(word, 8 + 4 * index));
    return body;
  });
  const header = Buffer.alloc(32);
  header.writeUInt32LE(0xfeedfacf, 0);
  header.writeUInt32LE(0x0100000c, 4);
  header.writeUInt32LE(2, 12);
  header.writeUInt32LE(bodies.length, 16);
  header.writeUInt32LE(Buffer.concat(bodies).length, 20);
  return Buffer.concat([header, ...bodies]);
}
const buildVersion = (major, minor, patch = 0, platform = 1) => [LC_BUILD_VERSION, platform, packed(major, minor, patch), packed(26, 0), 0];
const UUID = [LC_UUID, 1, 2, 3, 4];

test('a Linux binary may need no glibc newer than the floor', () => {
  const debian = elf({ 'libc.so.6': ['GLIBC_2.2.5', 'GLIBC_2.4', 'GLIBC_2.34', 'GLIBC_2.36', 'GLIBC_PRIVATE'], 'libgcc_s.so.1': ['GCC_4.2.0', 'GCC_14.0'] });
  assert.deepEqual(elfVersionNeeds(debian), ['GCC_14.0', 'GCC_4.2.0', 'GLIBC_2.2.5', 'GLIBC_2.34', 'GLIBC_2.36', 'GLIBC_2.4', 'GLIBC_PRIVATE']);
  for (const target of ['linux-x86_64', 'linux-arm64']) checkPlatformFloor('canaverald', debian, target);
  // Versions compare by number, and every library that glibc provides counts.
  const newer = elf({ 'libc.so.6': ['GLIBC_2.17'], 'libm.so.6': ['GLIBC_2.29', 'GLIBC_2.38'], 'libpthread.so.0': ['GLIBC_2.37'] });
  assert.throws(() => checkPlatformFloor('canaverald', newer, 'linux-arm64'), { message: 'canaverald for linux-arm64 needs glibc 2.38, newer than the oldest supported glibc 2.36. Build it against glibc 2.36.' });
  assert.throws(() => checkPlatformFloor('canaveral', elf({ 'libc.so.6': ['GLIBC_2.36.1'] }), 'linux-x86_64'), /needs glibc 2\.36\.1/);
  // A static binary has section headers and needs nothing.
  assert.deepEqual(elfVersionNeeds(elf({})), []);
  checkPlatformFloor('canaverald', elf({}), 'linux-x86_64');
  // A .bss section takes memory but no file space, so its size may pass the end of the file.
  const bss = elf({ 'libc.so.6': ['GLIBC_2.36'], 'libm.so.6': ['GLIBC_2.29'] }, 62, { bss: 0x10000 });
  assert.deepEqual(elfVersionNeeds(bss), ['GLIBC_2.29', 'GLIBC_2.36']);
  checkPlatformFloor('canaverald', bss, 'linux-x86_64');
  // Without section headers the requirement is unknown, which only placeholders may be.
  const stripped = placeholderBinary('linux-x86_64', 'canaverald');
  assert.equal(elfVersionNeeds(stripped), null);
  assert.throws(() => checkPlatformFloor('canaverald', stripped, 'linux-x86_64'), /has no section headers/);
  checkPlatformFloor('canaverald', stripped, 'linux-x86_64', { testData: true });
});

test('a malformed ELF section table is refused', () => {
  const good = elf({ 'libc.so.6': ['GLIBC_2.36'], 'libm.so.6': ['GLIBC_2.29'] });
  const broken = change => { const bytes = Buffer.from(good); change(bytes); return () => elfVersionNeeds(bytes); };
  const tableOffset = Number(good.readBigUInt64LE(0x28)), verneedOffset = Number(good.readBigUInt64LE(tableOffset + 2 * 64 + 24));
  assert.throws(broken(bytes => bytes.writeBigUInt64LE(BigInt(good.length), 0x28)), /malformed ELF section table/);
  assert.throws(broken(bytes => bytes.writeBigUInt64LE(2n ** 63n, 0x28)), /malformed ELF section table/);
  assert.throws(broken(bytes => bytes.writeUInt16LE(40, 0x3a)), /malformed ELF section table/);
  assert.throws(broken(bytes => bytes.writeUInt32LE(7, tableOffset + 2 * 64 + 40)), /malformed ELF section table/);
  assert.throws(broken(bytes => bytes.writeBigUInt64LE(BigInt(good.length), tableOffset + 2 * 64 + 32)), /malformed ELF section table/);
  assert.throws(broken(bytes => bytes.writeUInt32LE(3, tableOffset + 2 * 64 + 44)), /malformed ELF section table/);
  assert.throws(broken(bytes => bytes.writeUInt32LE(0, verneedOffset + 12)), /malformed ELF section table/);
  assert.throws(broken(bytes => bytes.writeUInt32LE(1000, verneedOffset + 8)), /malformed ELF section table/);
  assert.throws(broken(bytes => bytes.writeUInt32LE(1000, verneedOffset + 16 + 8)), /malformed ELF section table/);
  assert.throws(broken(bytes => bytes.writeUInt16LE(2, verneedOffset + 2)), /malformed ELF section table/);
  assert.throws(() => elfVersionNeeds(good.subarray(0, 0x30)), /malformed ELF section table/);
  // A string table that holds no file bytes cannot be read.
  assert.throws(broken(bytes => bytes.writeUInt32LE(8, tableOffset + 64 + 4)), /malformed ELF section table/);
});

test('a macOS binary may need no macOS newer than the floor', () => {
  for (const command of [buildVersion(15, 0), buildVersion(11, 0), buildVersion(14, 5, 1), [LC_VERSION_MIN_MACOSX, packed(10, 15), 0]]) {
    checkPlatformFloor('canaverald', macho([UUID, command]), 'macos-arm64');
  }
  assert.deepEqual(machoMinimums(macho([UUID, buildVersion(14, 5, 1), [LC_VERSION_MIN_MACOSX, packed(10, 15), 0]])), [[14, 5, 1], [10, 15, 0]]);
  assert.throws(() => checkPlatformFloor('canaverald', macho([buildVersion(26, 0)]), 'macos-arm64'), { message: 'canaverald for macos-arm64 needs macOS 26.0, newer than the oldest supported macOS 15.0. Build it with MACOSX_DEPLOYMENT_TARGET=15.0.' });
  assert.throws(() => checkPlatformFloor('canaveral', macho([buildVersion(15, 0, 1)]), 'macos-arm64'), /needs macOS 15\.0\.1,/);
  assert.throws(() => checkPlatformFloor('canaveral', macho([buildVersion(15, 0), buildVersion(15, 1)]), 'macos-arm64'), /needs macOS 15\.1,/);
  assert.throws(() => checkPlatformFloor('canaveral', macho([[LC_VERSION_MIN_MACOSX, packed(15, 4), 0]]), 'macos-arm64'), /needs macOS 15\.4,/);
  assert.throws(() => checkPlatformFloor('canaveral', macho([buildVersion(15, 0, 0, 2)]), 'macos-arm64'), /built for Apple platform 2, not macOS/);
  // Without a version command the requirement is unknown, which only placeholders may be.
  assert.throws(() => checkPlatformFloor('canaverald', macho([UUID]), 'macos-arm64'), /has no LC_BUILD_VERSION/);
  checkPlatformFloor('canaverald', placeholderBinary('macos-arm64', 'canaverald'), 'macos-arm64', { testData: true });
});

test('malformed Mach-O load commands are refused', () => {
  const good = macho([UUID, buildVersion(15, 0)]);
  const broken = change => { const bytes = Buffer.from(good); change(bytes); return () => machoMinimums(bytes); };
  assert.throws(broken(bytes => bytes.writeUInt32LE(good.length, 20)), /malformed Mach-O load command/);
  assert.throws(broken(bytes => bytes.writeUInt32LE(3, 16)), /malformed Mach-O load command/);
  assert.throws(broken(bytes => bytes.writeUInt32LE(4, 32 + 4)), /malformed Mach-O load command/);
  assert.throws(broken(bytes => bytes.writeUInt32LE(1000, 32 + 4)), /malformed Mach-O load command/);
  assert.throws(broken(bytes => bytes.writeUInt32LE(16, 32 + 24 + 4)), /malformed Mach-O load command/);
  assert.throws(() => machoMinimums(good.subarray(0, 18)), /malformed Mach-O load command/);
});

test('package and describe refuse binaries above the platform floors', t => {
  const { root, builds, run } = fixture(t);
  /** Replace one target's placeholders with a real-looking build of these binaries. */
  const rebuild = (target, bytes) => {
    const directory = join(builds, target), record = JSON.parse(readFileSync(join(directory, 'build.json'), 'utf8'));
    for (const name of ['canaverald', 'canaveral']) writeFileSync(join(directory, name), bytes);
    record.binaries = record.binaries.map(file => ({ ...file, sha256: sha256(bytes), size: bytes.length }));
    delete record.test_data;
    writeFileSync(join(directory, 'build.json'), JSON.stringify(record, null, 2) + '\n');
  };
  rebuild('linux-x86_64', elf({ 'libc.so.6': ['GLIBC_2.36'] }));
  rebuild('linux-arm64', elf({ 'libc.so.6': ['GLIBC_2.17'] }, 183));
  rebuild('macos-arm64', macho([buildVersion(15, 0)]));
  assert.equal(run('good', { allowTestData: false }).test_data, undefined);
  rebuild('linux-arm64', elf({ 'libc.so.6': ['GLIBC_2.39'] }, 183));
  assert.throws(() => run('glibc'), /canaverald for linux-arm64 needs glibc 2\.39/);
  rebuild('linux-arm64', elf({}, 183));
  rebuild('macos-arm64', macho([buildVersion(26, 0)]));
  assert.throws(() => run('macos'), /canaverald for macos-arm64 needs macOS 26\.0/);
  rebuild('macos-arm64', macho([UUID]));
  assert.throws(() => run('unknown'), /has no LC_BUILD_VERSION/);
  for (const name of ['glibc', 'macos', 'unknown']) assert.ok(!existsSync(join(root, name)));
  // describe checks before it runs anything.
  rebuild('macos-arm64', macho([buildVersion(26, 0)]));
  assert.throws(() => describeBuild({ directory: join(builds, 'macos-arm64'), target: 'macos-arm64', commit: COMMIT }), /canaverald for macos-arm64 needs macOS 26\.0/);
  rebuild('linux-x86_64', elf({ 'libc.so.6': ['GLIBC_2.38'] }));
  assert.throws(() => describeBuild({ directory: join(builds, 'linux-x86_64'), target: 'linux-x86_64', commit: COMMIT }), /needs glibc 2\.38/);
});

/** Mark one target's placeholder build as signed with `signature`, as describe records it. */
function recordSignature(builds, target, signature) {
  const path = join(builds, target, 'build.json'), record = JSON.parse(readFileSync(path, 'utf8'));
  record.signature = signature;
  writeFileSync(path, JSON.stringify(record, null, 2) + '\n');
}

test('describe records the macOS signature and refuses one without Developer ID', t => {
  const signed = kind => withCodeSignature(macho([buildVersion(15, 0)]), codeSignature(kind));
  const calls = [];
  const codesign = authority => (command, args) => { calls.push([command, ...args]); return `Executable=${args.at(-1)}\nAuthority=${authority}\n`; };
  const files = kinds => kinds.map((kind, index) => ({ name: ['canaverald', 'canaveral'][index], path: `/build/${index}`, bytes: signed(kind) }));
  assert.equal(macosSignature(files(['adhoc', 'adhoc']), codesign('unused')), 'adhoc');
  assert.deepEqual(calls, [], 'an ad-hoc signature needs no codesign');
  assert.equal(macosSignature(files(['signed', 'signed']), codesign('Developer ID Application: Example (TEAM123456)')), 'developer-id');
  assert.deepEqual(calls.map(call => call.slice(0, 3)), [['codesign', '-dv', '--verbose=2'], ['codesign', '-dv', '--verbose=2']]);
  assert.throws(() => macosSignature(files(['signed', 'signed']), codesign('Apple Development: Someone (ABCDE12345)')), /canaverald is signed, but not with a Developer ID Application certificate/);
  assert.throws(() => macosSignature(files(['adhoc', 'signed']), codesign('Developer ID Application: Example (TEAM123456)')), /signed differently: adhoc and developer-id/);
  // describe reads the signature before it runs a binary.
  const { builds } = fixture(t), directory = join(builds, 'macos-arm64');
  for (const name of ['canaverald', 'canaveral']) writeFileSync(join(directory, name), signed('signed'));
  assert.throws(() => describeBuild({ directory, target: 'macos-arm64', commit: COMMIT, exec: codesign('Apple Development: Someone (ABCDE12345)') }), /not with a Developer ID Application certificate/);
  for (const name of ['canaverald', 'canaveral']) writeFileSync(join(directory, name), macho([buildVersion(15, 0)]));
  assert.throws(() => describeBuild({ directory, target: 'macos-arm64', commit: COMMIT }), /is unsigned/);
});

test('a candidate may be ad-hoc signed and a final release may not', t => {
  const candidate = fixture(t);
  const release = candidate.run('out');
  assert.deepEqual(release.targets.map(item => item.signature), [undefined, undefined, 'adhoc']);
  candidate.verify('out');

  const final = fixture(t, { version: '0.10.0' });
  assert.throws(() => final.run('adhoc'), /Release 0\.10\.0 is final, but its macos-arm64 binaries are not Developer ID signed/);
  assert.ok(!existsSync(join(final.root, 'adhoc')));
  recordSignature(final.builds, 'macos-arm64', 'developer-id');
  assert.equal(final.run('signed').targets[2].signature, 'developer-id');
  final.verify('signed', { version: '0.10.0' });
  // Verify, and so publish, refuse a final release that records ad-hoc binaries, even with consistent checksums.
  const copy = join(final.root, 'edited');
  cpSync(join(final.root, 'signed'), copy, { recursive: true });
  const record = JSON.parse(readFileSync(join(copy, RECORD), 'utf8'));
  record.targets[2].signature = 'adhoc';
  writeFileSync(join(copy, RECORD), JSON.stringify(record, null, 2) + '\n');
  resum(copy);
  assert.throws(() => final.verify('edited'), /is final, but its macos-arm64 binaries are not Developer ID signed/);
});

test('only macOS targets record a signature', t => {
  const { builds, run } = fixture(t);
  const release = run('out');
  const changed = change => { const copy = structuredClone(release); change(copy); return () => checkRelease(copy); };
  assert.throws(changed(copy => { copy.targets[0].signature = 'adhoc'; }), /records a signature for linux-x86_64; only macOS targets have one/);
  assert.throws(changed(copy => { delete copy.targets[2].signature; }), /must record the signature of the macos-arm64 binaries/);
  assert.throws(changed(copy => { copy.targets[2].signature = 'signed'; }), /signature must be one of adhoc, developer-id/);
  recordSignature(builds, 'linux-arm64', 'adhoc');
  assert.throws(() => run('linux'), /records a signature for linux-arm64/);
});
