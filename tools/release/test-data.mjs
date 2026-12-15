#!/usr/bin/env node
/** Placeholder builds for tests and local runs. They carry valid headers, cannot run and are marked as test data. */
import { createHash } from 'node:crypto';
import { mkdirSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { BINARIES, TARGETS } from './assets.mjs';
import { BUILD_RECORD, cleanCommit, parseStateFormat } from './package.mjs';

export function placeholderBinary(target, name) {
  const header = Buffer.alloc(64);
  if (TARGETS[target].os === 'linux') {
    header.write('\x7fELF\x02\x01\x01', 'latin1');
    header.writeUInt16LE(TARGETS[target].arch === 'arm64' ? 183 : 62, 18);
  } else {
    header.writeUInt32LE(0xfeedfacf, 0);
    header.writeUInt32LE(0x0100000c, 4);
  }
  return Buffer.concat([header, Buffer.from(`TEST DATA, not a ${name} binary for ${target}.\n`)]);
}

/**
 * A code signature SuperBlob as the linker or codesign writes it, for tests:
 * 'adhoc' has CS_ADHOC and an empty CMS wrapper, 'signed' a non-empty CMS
 * signature, and 'none' neither.
 */
export function codeSignature(kind) {
  const blob = (magic, body) => {
    const header = Buffer.alloc(8);
    header.writeUInt32BE(magic, 0);
    header.writeUInt32BE(8 + body.length, 4);
    return Buffer.concat([header, body]);
  };
  // CodeDirectory: version, flags, then the rest of its fixed fields.
  const directory = Buffer.alloc(36);
  directory.writeUInt32BE(0x20400, 0);
  directory.writeUInt32BE(kind === 'adhoc' ? 0x2 : 0x10000, 4);
  const blobs = [[0, blob(0xfade0c02, directory)], [0x10000, blob(0xfade0b01, kind === 'signed' ? Buffer.from('CMS signature') : Buffer.alloc(0))]];
  const header = Buffer.alloc(12 + 8 * blobs.length);
  let offset = header.length;
  blobs.forEach(([type, bytes], index) => {
    header.writeUInt32BE(type, 12 + index * 8);
    header.writeUInt32BE(offset, 16 + index * 8);
    offset += bytes.length;
  });
  header.writeUInt32BE(0xfade0cc0, 0);
  header.writeUInt32BE(offset, 4);
  header.writeUInt32BE(blobs.length, 8);
  return Buffer.concat([header, ...blobs.map(([, bytes]) => bytes)]);
}

/**
 * Add an LC_CODE_SIGNATURE load command to a 64-bit Mach-O header and
 * append `signature` as its data, as test data.
 */
export function withCodeSignature(macho, signature) {
  const count = macho.readUInt32LE(16), size = macho.readUInt32LE(20), end = 32 + size;
  const command = Buffer.alloc(16);
  command.writeUInt32LE(0x1d, 0);
  command.writeUInt32LE(16, 4);
  const bytes = Buffer.concat([macho.subarray(0, end), command, macho.subarray(end)]);
  bytes.writeUInt32LE(count + 1, 16);
  bytes.writeUInt32LE(size + 16, 20);
  bytes.writeUInt32LE(bytes.length, end + 8);
  bytes.writeUInt32LE(signature.length, end + 12);
  return Buffer.concat([bytes, signature]);
}

/** Write one target's placeholder binaries and the build record that marks them. */
export function writePlaceholderBuild({ builds, target, version, commit, stateFormat }) {
  const directory = join(builds, target), versions = {};
  mkdirSync(directory, { recursive: true });
  const binaries = BINARIES.map(name => {
    const bytes = placeholderBinary(target, name);
    writeFileSync(join(directory, name), bytes, { mode: 0o755 });
    versions[name] = version;
    return { name, sha256: createHash('sha256').update(bytes).digest('hex'), size: bytes.length };
  });
  // Placeholders carry no signature; they stand for the ad-hoc signature a candidate build has.
  const signature = TARGETS[target].os === 'macos' ? { signature: 'adhoc' } : {};
  const record = { target, commit, versions, binaries, ...signature, state_format: stateFormat, test_data: true };
  writeFileSync(join(directory, BUILD_RECORD), JSON.stringify(record, null, 2) + '\n');
  return record;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { values } = parseArgs({ options: { builds: { type: 'string' }, target: { type: 'string' }, version: { type: 'string' }, 'state-format': { type: 'string' } } });
  const { builds, target, version, 'state-format': line } = values;
  if (!builds || !Object.hasOwn(TARGETS, target ?? '') || !version || !line) {
    console.error('Usage: test-data.mjs --builds <directory> --target <os-arch> --version <version> --state-format "<output of canaverald --state-format-version>"');
    process.exitCode = 2;
  } else writePlaceholderBuild({ builds, target, version, commit: cleanCommit(), stateFormat: parseStateFormat(line + '\n') });
}
