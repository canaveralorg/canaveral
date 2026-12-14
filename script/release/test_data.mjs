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
  const record = { target, commit, versions, binaries, state_format: stateFormat, test_data: true };
  writeFileSync(join(directory, BUILD_RECORD), JSON.stringify(record, null, 2) + '\n');
  return record;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { values } = parseArgs({ options: { builds: { type: 'string' }, target: { type: 'string' }, version: { type: 'string' }, 'state-format': { type: 'string' } } });
  const { builds, target, version, 'state-format': line } = values;
  if (!builds || !Object.hasOwn(TARGETS, target ?? '') || !version || !line) {
    console.error('Usage: test_data.mjs --builds <directory> --target <os-arch> --version <version> --state-format "<output of canaverald --state-format-version>"');
    process.exitCode = 2;
  } else writePlaceholderBuild({ builds, target, version, commit: cleanCommit(), stateFormat: parseStateFormat(line + '\n') });
}
