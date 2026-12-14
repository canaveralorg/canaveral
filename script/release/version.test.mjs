import assert from 'node:assert/strict';
import test from 'node:test';
import { compareVersions, parseVersion, versionFromTag } from './version.mjs';

test('accepts final releases and release candidates only', () => {
  for (const version of ['0.10.0', '0.10.0-rc.1', '1.0.0-rc.12', '10.20.30']) {
    assert.equal(parseVersion(version).version, version);
    assert.equal(versionFromTag('v' + version), version);
  }
  for (const version of ['', 'v0.10.0', '0.10', '0.10.0.1', '00.1.0', '0.01.0', '0.10.0-rc', '0.10.0-rc1', '0.10.0-rc.0', '0.10.0-rc.01', '0.10.0-beta.1', '0.10.0-rc.1.2', ' 0.10.0', '0.10.0\n', '99999999999999999999.0.0', undefined]) {
    assert.throws(() => parseVersion(version), /^Error: Version/, String(version));
  }
  assert.throws(() => versionFromTag('0.10.0'), /does not start with v/);
  assert.throws(() => versionFromTag('vv0.10.0'), /is not X\.Y\.Z/);
});

test('refuses build metadata with its reason', () => {
  for (const version of ['0.10.0+1', '0.10.0-rc.1+build.5']) {
    assert.throws(() => parseVersion(version), /installer ignores it/);
    assert.throws(() => versionFromTag('v' + version), /installer ignores it/);
  }
});

test('orders versions as the installer does', () => {
  const ordered = ['0.9.0', '0.10.0-rc.1', '0.10.0-rc.2', '0.10.0-rc.10', '0.10.0', '0.10.1-rc.1', '0.10.1', '0.11.0', '1.0.0-rc.1', '1.0.0'];
  ordered.forEach((left, i) => ordered.forEach((right, j) => assert.equal(compareVersions(left, right), Math.sign(i - j), `${left} ${right}`)));
});
