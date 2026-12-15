/**
 * The code signature of macOS binaries, and the rule that a final release
 * needs Developer ID signing. A release candidate may ship macOS binaries with
 * the linker's ad-hoc signature; see docs/core/releasing.md.
 */
import { spawnSync } from 'node:child_process';
import { parseVersion } from './version.mjs';

const LC_CODE_SIGNATURE = 0x1d;
const SUPERBLOB = 0xfade0cc0, CODE_DIRECTORY = 0xfade0c02, BLOB_WRAPPER = 0xfade0b01;
const SLOT_CODE_DIRECTORY = 0, SLOT_SIGNATURE = 0x10000;
const CS_ADHOC = 0x2;
/** The values `signature` takes in build.json and release.json. */
export const SIGNATURES = ['adhoc', 'developer-id'];

/**
 * The kind of code signature of a 64-bit Mach-O binary: 'adhoc' when its
 * CodeDirectory carries CS_ADHOC, 'signed' when it has a non-empty CMS
 * signature. Throws when it has no signature at all, since macOS on Apple
 * silicon runs no unsigned code.
 */
export function machoSignature(bytes) {
  const fail = what => { throw new Error(`A binary has a malformed code signature: ${what}.`); };
  const inside = (offset, length, end = bytes.length) => Number.isSafeInteger(offset) && offset >= 0 && offset + length <= end;
  if (!inside(0, 32) || bytes.readUInt32LE(0) !== 0xfeedfacf) throw new Error('A binary is not a 64-bit Mach-O executable.');
  // Load commands are little-endian; the signature blobs are big-endian.
  const count = bytes.readUInt32LE(16), end = 32 + bytes.readUInt32LE(20);
  if (end > bytes.length) fail('load commands past the end');
  let signature;
  for (let index = 0, at = 32; index < count; index++) {
    if (!inside(at, 8, end)) fail('load command past the end');
    const command = bytes.readUInt32LE(at), size = bytes.readUInt32LE(at + 4);
    if (size < 8 || !inside(at, size, end)) fail('load command size');
    if (command === LC_CODE_SIGNATURE) {
      if (size < 16) fail('LC_CODE_SIGNATURE size');
      signature = { offset: bytes.readUInt32LE(at + 8), size: bytes.readUInt32LE(at + 12) };
    }
    at += size;
  }
  if (!signature) throw new Error('A binary is unsigned. macOS on Apple silicon needs at least an ad-hoc signature.');
  const { offset, size } = signature;
  if (!inside(offset, size) || size < 12 || bytes.readUInt32BE(offset) !== SUPERBLOB) fail('no SuperBlob');
  const length = bytes.readUInt32BE(offset + 4), slots = bytes.readUInt32BE(offset + 8);
  if (length > size || length < 12 + slots * 8) fail('SuperBlob length');
  const blob = (type, magic) => {
    for (let slot = 0; slot < slots; slot++) {
      const entry = offset + 12 + slot * 8;
      if (bytes.readUInt32BE(entry) !== type) continue;
      const at = offset + bytes.readUInt32BE(entry + 4);
      if (!inside(at, 8, offset + length) || bytes.readUInt32BE(at) !== magic) fail(`slot ${type} holds no expected blob`);
      const blobLength = bytes.readUInt32BE(at + 4);
      if (blobLength < 8 || !inside(at, blobLength, offset + length)) fail(`slot ${type} length`);
      return { at, length: blobLength };
    }
    return null;
  };
  const directory = blob(SLOT_CODE_DIRECTORY, CODE_DIRECTORY);
  if (!directory || directory.length < 16) fail('no CodeDirectory');
  if (bytes.readUInt32BE(directory.at + 12) & CS_ADHOC) return 'adhoc';
  const cms = blob(SLOT_SIGNATURE, BLOB_WRAPPER);
  if (cms && cms.length > 8) return 'signed';
  fail('a CodeDirectory without CS_ADHOC and without a CMS signature');
}

/** Run a command and resolve to what it printed on both streams; a failure throws. */
export function runCommand(command, args) {
  const result = spawnSync(command, args, { encoding: 'utf8', timeout: 30_000 });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`${command} ${args.join(' ')} exited with ${result.status}: ${result.stderr.trim()}`);
  return result.stdout + result.stderr;
}

/**
 * Whether `codesign` names a Developer ID Application certificate as the
 * signing authority of `path`. codesign prints the details on stderr; `exec`
 * returns both streams.
 */
export function developerIdAuthority(exec, path) {
  return /^Authority=Developer ID Application: /m.test(exec('codesign', ['-dv', '--verbose=2', path]));
}

/** Refuse a final release, a version without -rc.N, unless every macOS target is Developer ID signed. */
export function checkFinalSigning(release) {
  if (parseVersion(release.version).rc !== undefined) return;
  const unsigned = release.targets.filter(item => item.os === 'macos' && item.signature !== 'developer-id').map(item => `${item.os}-${item.arch}`);
  if (unsigned.length) throw new Error(`Release ${release.version} is final, but its ${unsigned.join(', ')} binaries are not Developer ID signed. A final release needs Developer ID signing of the macOS binaries; candidates (-rc.N) may be ad-hoc signed.`);
}
