import assert from 'node:assert/strict';
import test from 'node:test';
import { TARGETS } from './assets.mjs';
import { checkFinalSigning, developerIdAuthority, machoSignature } from './signing.mjs';
import { codeSignature, placeholderBinary, withCodeSignature } from './test-data.mjs';

const macho = kind => withCodeSignature(placeholderBinary('macos-arm64', 'canaverald'), codeSignature(kind));

test('the Mach-O signature is read from LC_CODE_SIGNATURE', () => {
  assert.equal(machoSignature(macho('adhoc')), 'adhoc');
  assert.equal(machoSignature(macho('signed')), 'signed');
  assert.throws(() => machoSignature(placeholderBinary('macos-arm64', 'canaverald')), /unsigned\. macOS on Apple silicon needs at least an ad-hoc signature/);
  // A CodeDirectory without CS_ADHOC needs a CMS signature.
  assert.throws(() => machoSignature(macho('none')), /malformed code signature/);
  assert.throws(() => machoSignature(placeholderBinary('linux-x86_64', 'canaverald')), /not a 64-bit Mach-O/);
});

test('a malformed code signature is refused', () => {
  const bytes = macho('adhoc'), end = 32 + bytes.readUInt32LE(20), offset = bytes.readUInt32LE(end - 8);
  const broken = change => { const copy = Buffer.from(bytes); change(copy); return () => machoSignature(copy); };
  assert.throws(broken(copy => copy.writeUInt32BE(0xdeadbeef, offset)), /no SuperBlob/);
  assert.throws(broken(copy => copy.writeUInt32LE(copy.length, end - 8)), /no SuperBlob/);
  assert.throws(broken(copy => copy.writeUInt32BE(1000, offset + 8)), /SuperBlob length/);
  assert.throws(broken(copy => copy.writeUInt32BE(copy.readUInt32BE(offset + 24), offset + 16)), /holds no expected blob/);
  assert.throws(broken(copy => copy.writeUInt32LE(4, end - 12)), /load command size/);
});

test('only a Developer ID Application authority counts', () => {
  const calls = [];
  const codesign = output => (command, args) => { calls.push([command, ...args]); return output; };
  assert.equal(developerIdAuthority(codesign('Executable=/b/canaverald\nAuthority=Developer ID Application: Example (TEAM123456)\nAuthority=Developer ID Certification Authority\n'), '/b/canaverald'), true);
  assert.equal(developerIdAuthority(codesign('Authority=Apple Development: Someone (ABCDE12345)\n'), '/b/canaverald'), false);
  assert.equal(developerIdAuthority(codesign('Signature=adhoc\n'), '/b/canaverald'), false);
  assert.equal(developerIdAuthority(codesign('Note: Authority=Developer ID Application: x\n'), '/b/canaverald'), false);
  assert.deepEqual(calls[0], ['codesign', '-dv', '--verbose=2', '/b/canaverald']);
});

test('a final release needs Developer ID signed macOS binaries', () => {
  const release = (version, signature) => ({ version, targets: Object.values(TARGETS).map(({ os, arch }) => ({ os, arch, ...(os === 'macos' ? { signature } : {}) })) });
  checkFinalSigning(release('0.10.0-rc.1', 'adhoc'));
  checkFinalSigning(release('0.10.0-rc.1', 'developer-id'));
  checkFinalSigning(release('0.10.0', 'developer-id'));
  assert.throws(() => checkFinalSigning(release('0.10.0', 'adhoc')), /Release 0\.10\.0 is final, but its macos-arm64 binaries are not Developer ID signed\. A final release needs Developer ID signing/);
  assert.throws(() => checkFinalSigning(release('1.0.0', undefined)), /needs Developer ID signing/);
});
