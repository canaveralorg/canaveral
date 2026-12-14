/** Describe built binaries, assemble a release directory from them and verify one. */
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { lstatSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { pack, unpack } from './archive.mjs';
import { BINARIES, DETACHED_ASSETS, EXTRA_ASSETS, RECORD, SUMS, TARGETS, archiveName, archiveRoot, coveredAssets, sbomName } from './assets.mjs';
import { dependencyClosure } from './cargo.mjs';
import { createLicenses } from './licenses.mjs';
import { createSbom } from './sbom.mjs';
import { check } from './schema.mjs';
import { parseVersion } from './version.mjs';

export const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
export const BUILD_RECORD = 'build.json';

const json = value => Buffer.from(JSON.stringify(value, null, 2) + '\n');

/** Parse a record this tooling wrote. Any other formatting fails, and with it repeated fields that parsers read differently. */
export function parseRecord(bytes) {
  const value = JSON.parse(bytes.toString('utf8'));
  if (!json(value).equals(bytes)) throw new Error('A record was not written by the release tooling.');
  return value;
}
const same = (left, right) => JSON.stringify(left) === JSON.stringify(right);
const describeFile = (name, bytes) => ({ name, sha256: createHash('sha256').update(bytes).digest('hex'), size: bytes.length });

function readRegular(path) {
  if (!lstatSync(path).isFile()) throw new Error(`${path} must be a regular file.`);
  return readFileSync(path);
}

/** Refuse a binary built for another system, such as swapped build directories. */
export function checkExecutable(bytes, target) {
  const { os, arch } = TARGETS[target];
  const matches = bytes.length >= 20 && (os === 'linux'
    ? bytes.readUInt32BE(0) === 0x7f454c46 && bytes[4] === 2 && bytes[5] === 1 && bytes.readUInt16LE(18) === { x86_64: 62, arm64: 183 }[arch]
    : bytes.readUInt32LE(0) === 0xfeedfacf && bytes.readUInt32LE(4) === 0x0100000c);
  if (!matches) throw new Error(`A binary is not an executable for ${target}.`);
}

/** Parse the line `canaverald --state-format-version` prints, as `canaveral-install` does. */
export function parseStateFormat(output) {
  const match = /^schema=([1-9]\d{0,9}) raft=([1-9]\d{0,9}) snapshot=([A-Z0-9]{1,16})\n$/.exec(output);
  if (!match) throw new Error('canaverald --state-format-version printed an unexpected line.');
  return { schema: Number(match[1]), raft: Number(match[2]), snapshot: match[3] };
}

/** The commit of a checkout whose tracked files are unchanged. */
export function cleanCommit(root = ROOT) {
  const git = args => execFileSync('git', args, { cwd: root, encoding: 'utf8' }).trim();
  if (git(['status', '--porcelain', '--untracked-files=no'])) throw new Error('The checkout has uncommitted changes, so no commit describes it.');
  return git(['rev-parse', 'HEAD']);
}

/**
 * Write build.json next to freshly built binaries. Run this on the target's
 * own system: it asks the binaries for their version and state format, and
 * ties the answers to their digests.
 */
export function describeBuild({ directory, target, commit, privatePaths = [homedir(), ROOT] }) {
  if (!Object.hasOwn(TARGETS, target)) throw new Error(`Unknown release target ${target}.`);
  const run = (name, argument) => execFileSync(resolve(directory, name), [argument], { encoding: 'utf8', env: {}, timeout: 30_000 });
  const binaries = [], versions = {};
  for (const name of BINARIES) {
    const bytes = readRegular(join(directory, name));
    checkExecutable(bytes, target);
    for (const path of privatePaths) if (bytes.includes(path)) throw new Error(`${name} contains a path of the build machine. Build with --remap-path-prefix.`);
    binaries.push(describeFile(name, bytes));
    versions[name] = new RegExp(`^${name} (\\S+)\\n$`).exec(run(name, '--version'))?.[1];
    if (!versions[name]) throw new Error(`${name} --version printed an unexpected line.`);
  }
  const record = { target, commit, versions, binaries, state_format: parseStateFormat(run('canaverald', '--state-format-version')) };
  writeFileSync(join(directory, BUILD_RECORD), json(record));
  return record;
}

function readBuild(directory, target, version, commit) {
  const record = parseRecord(readRegular(join(directory, BUILD_RECORD)));
  if (record.target !== target) throw new Error(`The build in the ${target} directory is for ${record.target}.`);
  if (record.commit !== commit) throw new Error(`The ${target} build is of commit ${record.commit}, not ${commit}.`);
  const files = BINARIES.map(name => ({ name, bytes: readRegular(join(directory, name)) }));
  if (!same(files.map(file => describeFile(file.name, file.bytes)), record.binaries)) throw new Error(`The ${target} binaries changed after they were described.`);
  for (const { name, bytes } of files) {
    checkExecutable(bytes, target);
    // The installer compares the version compiled into the daemon.
    if (record.versions?.[name] !== version) throw new Error(`The ${target} ${name} reports version ${record.versions?.[name]}, not ${version}.`);
  }
  return { record, files };
}

/**
 * Build the complete release directory. `builds` holds one directory per
 * target with the binaries and their build.json. Each input is read once, so
 * the recorded digests are those of the packed bytes.
 */
export function packageRelease({ builds, output, version, commit, candidateRun, allowTestData = false, root = ROOT, extras = EXTRA_ASSETS, closureOf = target => dependencyClosure(root, target) }) {
  parseVersion(version);
  const license = readRegular(join(root, 'LICENSE')), notices = readRegular(join(root, 'THIRD_PARTY_NOTICES.md'));
  const assets = new Map(Object.entries(extras).map(([name, path]) => [name, readRegular(join(root, path))]));
  const release = { schema_version: 1, version, commit, candidate_run: candidateRun, targets: [] };
  for (const [target, { os, arch }] of Object.entries(TARGETS)) {
    const { record, files } = readBuild(join(builds, target), target, version, commit);
    if (record.test_data) {
      if (!allowTestData) throw new Error(`The ${target} build is test data.`);
      release.test_data = true;
    }
    const closure = closureOf(target), prefix = archiveRoot(version, target) + '/';
    const archive = pack([
      ...files.map(({ name, bytes }) => ({ name: prefix + name, mode: 0o755, bytes })),
      { name: prefix + 'LICENSE', mode: 0o644, bytes: license },
      { name: prefix + 'THIRD_PARTY_LICENSES.txt', mode: 0o644, bytes: createLicenses(closure, notices.toString('utf8')) },
      { name: prefix + 'THIRD_PARTY_NOTICES.md', mode: 0o644, bytes: notices },
    ]);
    const sbom = createSbom({ name: archiveRoot(version, target), version, binaries: record.binaries, closure });
    assets.set(archiveName(version, target), archive).set(sbomName(version, target), sbom);
    release.targets.push({
      os, arch,
      archive: describeFile(archiveName(version, target), archive),
      sbom: describeFile(sbomName(version, target), sbom),
      binaries: record.binaries,
      state_format: record.state_format,
    });
  }
  checkRelease(release);
  assets.set(RECORD, json(release));
  const sums = coveredAssets(version, extras).map(name => `${describeFile(name, assets.get(name)).sha256}  ${name}\n`).join('');
  mkdirSync(output);
  try {
    for (const [name, bytes] of [...assets, [SUMS, sums]]) writeFileSync(join(output, name), bytes, { flag: 'wx', mode: 0o644 });
    return verifyRelease({ directory: output, version, commit, allowTestData, extras, detached: [] });
  } catch (error) {
    rmSync(output, { recursive: true });
    throw error;
  }
}

/** Check a release record on its own: its schema, names, targets and one state format. */
export function checkRelease(release) {
  check(release);
  const targets = release.targets.map(item => `${item.os}-${item.arch}`);
  if (!same(targets, Object.keys(TARGETS))) throw new Error(`${RECORD} must list the targets ${Object.keys(TARGETS).join(', ')}.`);
  for (const [index, item] of release.targets.entries()) {
    if (item.archive.name !== archiveName(release.version, targets[index]) || item.sbom.name !== sbomName(release.version, targets[index])) throw new Error(`${RECORD} names the wrong files for ${targets[index]}.`);
    if (!same(item.binaries.map(file => file.name), BINARIES)) throw new Error(`${RECORD} must list ${BINARIES.join(' and ')} for ${targets[index]}.`);
    if (!same(item.state_format, release.targets[0].state_format)) throw new Error('The targets were built with different state formats.');
  }
  return release;
}

function checkArchive(bytes, target, version) {
  const name = `${target.os}-${target.arch}`, prefix = archiveRoot(version, name) + '/';
  const files = unpack(bytes);
  const expected = [...BINARIES, 'LICENSE', 'THIRD_PARTY_LICENSES.txt', 'THIRD_PARTY_NOTICES.md'].map(file => prefix + file);
  if (!same(files.map(file => file.name), expected)) throw new Error(`${target.archive.name} has missing or extra files.`);
  for (const [index, binary] of target.binaries.entries()) {
    if (files[index].mode !== 0o755 || !same(describeFile(binary.name, files[index].bytes), binary)) throw new Error(`${binary.name} in ${target.archive.name} differs from ${RECORD}.`);
  }
}

/**
 * Check a release directory: exactly the expected files, each matching
 * SHA256SUMS, and archives, SBOMs and binaries matching release.json. This
 * proves the files belong together, not who made them; the signature does.
 */
export function verifyRelease({ directory, version, commit, allowTestData = false, extras = EXTRA_ASSETS, detached = DETACHED_ASSETS }) {
  const found = readdirSync(directory).sort();
  const sums = new Map();
  for (const line of readRegular(join(directory, SUMS)).toString('latin1').split(/(?<=\n)/)) {
    const match = /^([0-9a-f]{64}) {2}([A-Za-z0-9][A-Za-z0-9._-]*)\n$/.exec(line);
    if (!match || sums.has(match[2])) throw new Error(`${SUMS} has an invalid or repeated line.`);
    sums.set(match[2], match[1]);
  }
  for (const name of sums.keys()) if (!found.includes(name)) throw new Error(`${name} is missing.`);
  for (const name of found) if (name !== SUMS && !sums.has(name) && !detached.includes(name)) throw new Error(`${name} is not listed in ${SUMS}.`);
  const contents = new Map();
  for (const [name, sha256] of sums) {
    const bytes = readRegular(join(directory, name));
    if (describeFile(name, bytes).sha256 !== sha256) throw new Error(`${name} does not match ${SUMS}.`);
    contents.set(name, bytes);
  }
  if (!contents.has(RECORD)) throw new Error(`${SUMS} does not list ${RECORD}.`);
  const release = checkRelease(parseRecord(contents.get(RECORD)));
  if (version !== undefined && release.version !== version) throw new Error(`This is release ${release.version}, not ${version}.`);
  if (commit !== undefined && release.commit !== commit) throw new Error(`This release is of commit ${release.commit}, not ${commit}.`);
  if (release.test_data && !allowTestData) throw new Error('This directory holds test data, not a release.');
  if (!same([...sums.keys()], coveredAssets(release.version, extras))) throw new Error(`${SUMS} does not list exactly the files of release ${release.version}.`);
  for (const target of release.targets) {
    for (const file of [target.archive, target.sbom]) if (!same(describeFile(file.name, contents.get(file.name)), file)) throw new Error(`${file.name} differs from ${RECORD}.`);
    checkArchive(contents.get(target.archive.name), target, release.version);
  }
  return release;
}
