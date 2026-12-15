/** Describe built binaries, assemble a release directory from them and verify one. */
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { lstatSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { pack, unpack } from './archive.mjs';
import { BINARIES, DETACHED_ASSETS, EXTRA_ASSETS, RECORD, STD_NOTICES, SUMS, TARGETS, archiveName, archiveRoot, coveredAssets, sbomName } from './assets.mjs';
import { dependencyClosure } from './cargo.mjs';
import { createLicenses } from './licenses.mjs';
import { createSbom } from './sbom.mjs';
import { checkFinalSigning, developerIdAuthority, machoSignature, runCommand } from './signing.mjs';
import { check } from './schema.mjs';
import { rustStdNotices } from './toolchain.mjs';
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

const SHT_NOBITS = 8, SHT_GNU_VERNEED = 0x6ffffffe;
const LC_VERSION_MIN_MACOSX = 0x24, LC_BUILD_VERSION = 0x32, PLATFORM_MACOS = 1;
const parseDotted = text => text.split('.').map(Number);
function compareDotted(left, right) {
  for (let index = 0; index < Math.max(left.length, right.length); index++) {
    const difference = (left[index] ?? 0) - (right[index] ?? 0);
    if (difference) return Math.sign(difference);
  }
  return 0;
}

/** Bounds-checked little-endian reads that fail with one message. */
function reader(bytes, what) {
  const fail = () => { throw new Error(`A binary has a malformed ${what}.`); };
  const at = (offset, length) => Number.isSafeInteger(offset) && offset >= 0 && offset + length <= bytes.length ? offset : fail();
  return {
    fail,
    u16: offset => bytes.readUInt16LE(at(offset, 2)),
    u32: offset => bytes.readUInt32LE(at(offset, 4)),
    u64: offset => {
      const value = bytes.readBigUInt64LE(at(offset, 8));
      return value <= BigInt(Number.MAX_SAFE_INTEGER) ? Number(value) : fail();
    },
  };
}

/**
 * The symbol versions a 64-bit little-endian ELF binary needs from its shared
 * libraries, read from its SHT_GNU_verneed sections and their string tables.
 * Null when the binary has no section headers.
 */
export function elfVersionNeeds(bytes) {
  const { fail, u16, u32, u64 } = reader(bytes, 'ELF section table');
  const tableOffset = u64(0x28);
  if (tableOffset === 0) return null;
  if (u16(0x3a) !== 64) fail();
  // With 0xff00 sections or more, the first section header holds the count.
  const count = u16(0x3c) || u64(tableOffset + 32);
  if (tableOffset + count * 64 > bytes.length) fail();
  const type = index => u32(tableOffset + index * 64 + 4);
  // Only a section that is read must lie in the file: an SHT_NOBITS section
  // such as .bss holds no file bytes, and its size is a memory size.
  const contents = index => {
    const at = tableOffset + index * 64;
    const offset = u64(at + 24), size = u64(at + 32);
    if (type(index) === SHT_NOBITS || offset + size > bytes.length) fail();
    return { offset, size, link: u32(at + 40), info: u32(at + 44) };
  };
  const needs = new Set();
  for (let index = 0; index < count; index++) {
    if (type(index) !== SHT_GNU_VERNEED) continue;
    const verneed = contents(index);
    if (verneed.link >= count) fail();
    const strings = contents(verneed.link);
    const string = offset => {
      const end = offset < strings.size ? bytes.indexOf(0, strings.offset + offset) : -1;
      if (end < 0 || end >= strings.offset + strings.size) fail();
      return bytes.toString('latin1', strings.offset + offset, end);
    };
    const inside = (offset, length) => offset + length <= verneed.size ? verneed.offset + offset : fail();
    // Each Verneed entry names a library and links to its Vernaux entries.
    for (let file = 0, entry = 0; file < verneed.info; file++) {
      const at = inside(entry, 16), versions = u16(at + 2), next = u32(at + 12);
      for (let version = 0, aux = entry + u32(at + 8); version < versions; version++) {
        const auxAt = inside(aux, 16), auxNext = u32(auxAt + 12);
        needs.add(string(u32(auxAt + 8)));
        if (!auxNext && version < versions - 1) fail();
        aux += auxNext;
      }
      if (!next && file < verneed.info - 1) fail();
      entry += next;
    }
  }
  return [...needs].sort();
}

/**
 * The oldest macOS a 64-bit Mach-O binary declares it runs on, from every
 * LC_BUILD_VERSION and LC_VERSION_MIN_MACOSX load command, as `[major, minor,
 * patch]` lists.
 */
export function machoMinimums(bytes) {
  const { fail, u32 } = reader(bytes, 'Mach-O load command');
  const count = u32(16), end = 32 + u32(20);
  if (end > bytes.length) fail();
  const minimums = [];
  for (let index = 0, at = 32; index < count; index++) {
    if (at + 8 > end) fail();
    const command = u32(at), size = u32(at + 4);
    if (size < 8 || at + size > end) fail();
    let version;
    if (command === LC_BUILD_VERSION) {
      if (size < 24) fail();
      if (u32(at + 8) !== PLATFORM_MACOS) throw new Error(`A binary is built for Apple platform ${u32(at + 8)}, not macOS.`);
      version = u32(at + 12);
    } else if (command === LC_VERSION_MIN_MACOSX) {
      if (size < 16) fail();
      version = u32(at + 8);
    }
    if (version !== undefined) minimums.push([version >>> 16, version >>> 8 & 0xff, version & 0xff]);
    at += size;
  }
  return minimums;
}

/**
 * Refuse a binary that needs a newer system than the oldest its target
 * supports: a GLIBC_ symbol version above the glibc floor on Linux, or a
 * minimum macOS above the macOS floor. Placeholder test data carries no
 * version information and is allowed to lack it.
 */
export function checkPlatformFloor(name, bytes, target, { testData = false } = {}) {
  const item = TARGETS[target];
  if (item.os === 'linux') {
    const needs = elfVersionNeeds(bytes);
    if (needs === null) {
      if (testData) return;
      throw new Error(`${name} for ${target} has no section headers, so its glibc requirement cannot be checked.`);
    }
    const above = needs.map(need => /^GLIBC_(\d+(?:\.\d+)+)$/.exec(need)?.[1]).filter(version => version && compareDotted(parseDotted(version), parseDotted(item.glibc)) > 0);
    if (above.length) {
      const newest = above.sort((left, right) => compareDotted(parseDotted(left), parseDotted(right))).at(-1);
      throw new Error(`${name} for ${target} needs glibc ${newest}, newer than the oldest supported glibc ${item.glibc}. Build it against glibc ${item.glibc}.`);
    }
  } else {
    const minimums = machoMinimums(bytes);
    if (!minimums.length) {
      if (testData) return;
      throw new Error(`${name} for ${target} has no LC_BUILD_VERSION, so its oldest macOS cannot be checked.`);
    }
    const newest = minimums.sort(compareDotted).at(-1);
    if (compareDotted(newest, parseDotted(item.macos)) > 0) {
      const shown = newest[2] ? newest.join('.') : newest.slice(0, 2).join('.');
      throw new Error(`${name} for ${target} needs macOS ${shown}, newer than the oldest supported macOS ${item.macos}. Build it with MACOSX_DEPLOYMENT_TARGET=${item.macos}.`);
    }
  }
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
 * The signature of a target's macOS binaries as build.json records it:
 * 'adhoc' for the linker's signature, 'developer-id' when codesign names a
 * Developer ID Application authority. A CMS signature by anyone else, and
 * binaries signed differently, are refused.
 */
export function macosSignature(files, exec = runCommand) {
  const kinds = new Set(files.map(({ name, path, bytes }) => {
    const kind = machoSignature(bytes);
    if (kind === 'signed' && !developerIdAuthority(exec, path)) throw new Error(`${name} is signed, but not with a Developer ID Application certificate.`);
    return kind === 'signed' ? 'developer-id' : kind;
  }));
  if (kinds.size !== 1) throw new Error(`The macOS binaries are signed differently: ${[...kinds].sort().join(' and ')}.`);
  return [...kinds][0];
}

/**
 * Write build.json next to freshly built binaries. Run this on the target's
 * own system: it asks the binaries for their version and state format, and
 * ties the answers to their digests. For macOS it records the signature;
 * `exec` runs codesign.
 */
export function describeBuild({ directory, target, commit, privatePaths = [homedir(), ROOT], exec = runCommand }) {
  if (!Object.hasOwn(TARGETS, target)) throw new Error(`Unknown release target ${target}.`);
  const run = (name, argument) => execFileSync(resolve(directory, name), [argument], { encoding: 'utf8', env: {}, timeout: 30_000 });
  const binaries = [], versions = {}, files = [];
  for (const name of BINARIES) {
    const bytes = readRegular(join(directory, name));
    checkExecutable(bytes, target);
    for (const path of privatePaths) if (bytes.includes(path)) throw new Error(`${name} contains a path of the build machine. Build with --remap-path-prefix.`);
    checkPlatformFloor(name, bytes, target);
    files.push({ name, path: resolve(directory, name), bytes });
    binaries.push(describeFile(name, bytes));
  }
  // The signature is read before anything runs.
  const signature = TARGETS[target].os === 'macos' ? { signature: macosSignature(files, exec) } : {};
  for (const name of BINARIES) {
    versions[name] = new RegExp(`^${name} (\\S+)\\n$`).exec(run(name, '--version'))?.[1];
    if (!versions[name]) throw new Error(`${name} --version printed an unexpected line.`);
  }
  const record = { target, commit, versions, binaries, ...signature, state_format: parseStateFormat(run('canaverald', '--state-format-version')) };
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
    checkPlatformFloor(name, bytes, target, { testData: record.test_data === true });
    // The installer compares the version compiled into the daemon.
    if (record.versions?.[name] !== version) throw new Error(`The ${target} ${name} reports version ${record.versions?.[name]}, not ${version}.`);
  }
  return { record, files };
}

/**
 * Build the complete release directory. `builds` holds one directory per
 * target with the binaries and their build.json. Each input is read once, so
 * the recorded digests are those of the packed bytes. `stdNotices` returns
 * the standard library notices of the pinned Rust toolchain.
 */
export function packageRelease({ builds, output, version, commit, candidateRun, allowTestData = false, root = ROOT, extras = EXTRA_ASSETS, closureOf = target => dependencyClosure(root, target), stdNotices = () => rustStdNotices(root) }) {
  parseVersion(version);
  const license = readRegular(join(root, 'LICENSE')), notices = readRegular(join(root, 'THIRD_PARTY_NOTICES.md'));
  const std = stdNotices();
  const stdRecord = { version: std.version, notices: { name: STD_NOTICES, sha256: describeFile(STD_NOTICES, std.bytes).sha256 } };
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
      { name: prefix + STD_NOTICES, mode: 0o644, bytes: std.bytes },
      { name: prefix + 'THIRD_PARTY_LICENSES.txt', mode: 0o644, bytes: createLicenses(closure, notices.toString('utf8')) },
      { name: prefix + 'THIRD_PARTY_NOTICES.md', mode: 0o644, bytes: notices },
    ]);
    const sbom = createSbom({ name: archiveRoot(version, target), version, binaries: record.binaries, closure, std: stdRecord });
    assets.set(archiveName(version, target), archive).set(sbomName(version, target), sbom);
    release.targets.push({
      os, arch,
      archive: describeFile(archiveName(version, target), archive),
      sbom: describeFile(sbomName(version, target), sbom),
      binaries: record.binaries,
      state_format: record.state_format,
      // checkRelease requires it for macOS and refuses it for Linux.
      ...(record.signature !== undefined ? { signature: record.signature } : {}),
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

/**
 * Check a release record on its own: its schema, names, targets, one state
 * format, a signature for each macOS target and Developer ID signing for a
 * final release.
 */
export function checkRelease(release) {
  check(release);
  const targets = release.targets.map(item => `${item.os}-${item.arch}`);
  if (!same(targets, Object.keys(TARGETS))) throw new Error(`${RECORD} must list the targets ${Object.keys(TARGETS).join(', ')}.`);
  for (const [index, item] of release.targets.entries()) {
    if (item.archive.name !== archiveName(release.version, targets[index]) || item.sbom.name !== sbomName(release.version, targets[index])) throw new Error(`${RECORD} names the wrong files for ${targets[index]}.`);
    if (!same(item.binaries.map(file => file.name), BINARIES)) throw new Error(`${RECORD} must list ${BINARIES.join(' and ')} for ${targets[index]}.`);
    if (!same(item.state_format, release.targets[0].state_format)) throw new Error('The targets were built with different state formats.');
    if (item.os === 'macos' && item.signature === undefined) throw new Error(`${RECORD} must record the signature of the ${targets[index]} binaries.`);
    if (item.os !== 'macos' && item.signature !== undefined) throw new Error(`${RECORD} records a signature for ${targets[index]}; only macOS targets have one.`);
  }
  checkFinalSigning(release);
  return release;
}

function checkArchive(bytes, target, version) {
  const name = `${target.os}-${target.arch}`, prefix = archiveRoot(version, name) + '/';
  const files = unpack(bytes);
  const expected = [...BINARIES, 'LICENSE', STD_NOTICES, 'THIRD_PARTY_LICENSES.txt', 'THIRD_PARTY_NOTICES.md'].map(file => prefix + file);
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
