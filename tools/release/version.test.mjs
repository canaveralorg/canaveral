import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { checkWorkspaceVersion, compareVersions, parseVersion, versionFromTag, workspaceVersion } from './version.mjs';

const ROOT = fileURLToPath(new URL('../..', import.meta.url));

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

test('every crate of the repository carries the one workspace version', () => {
  // A new crate without version.workspace = true fails here.
  const version = workspaceVersion(ROOT);
  assert.equal(parseVersion(version).version, version);
  assert.equal(checkWorkspaceVersion(version, ROOT), version);
  assert.throws(() => checkWorkspaceVersion('99.0.0', ROOT), /does not match the workspace version/);
});

test('the workspace version is declared once and inherited by every member', t => {
  const root = mkdtempSync(join(tmpdir(), 'canaveral-version-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const write = (path, text) => {
    mkdirSync(join(root, path, '..'), { recursive: true });
    writeFileSync(join(root, path), text);
  };
  const workspace = (version, members = '"crates/a", "crates/b"') => write('Cargo.toml',
    `[workspace]\nmembers = [\n  ${members},\n]\nexclude = ["src/apps/console"]\n\n[workspace.package]\n${version}edition = "2021"\n\n[workspace.dependencies]\nversion = "9.9.9"\n`);
  workspace('version = "0.10.0-rc.2"\n');
  write('crates/a/Cargo.toml', '[package]\nname = "a"\nversion.workspace = true\n');
  write('crates/b/Cargo.toml', '[package]\nname = "b"\nversion = { workspace = true }\n\n[dependencies]\nversion = "1"\n');
  write('src/apps/console/Cargo.toml', '[package]\nname = "console"\nversion = "0.1.0"\n');
  assert.equal(workspaceVersion(root), '0.10.0-rc.2');
  assert.equal(checkWorkspaceVersion('0.10.0-rc.2', root), '0.10.0-rc.2');
  assert.throws(() => checkWorkspaceVersion('0.10.0-rc.1', root), /^Error: Version 0\.10\.0-rc\.1 does not match the workspace version 0\.10\.0-rc\.2/);
  assert.throws(() => checkWorkspaceVersion('0.10.0+1', root), /installer ignores it/);
  write('crates/b/Cargo.toml', '[package]\nname = "b"\nversion = "0.1.0"\n\n[dependencies]\nversion.workspace = true\n');
  assert.throws(() => workspaceVersion(root), /do not inherit the workspace version; give them version\.workspace = true: crates\/b\./);
  workspace('');
  assert.throws(() => workspaceVersion(root), /declares no \[workspace\.package\] version/);
  workspace('version = "0.10"\n');
  assert.throws(() => workspaceVersion(root), /is not X\.Y\.Z/);
});

test('the release command prints and checks the workspace version', () => {
  const run = (...args) => spawnSync(process.execPath, [fileURLToPath(new URL('./cli.mjs', import.meta.url)), 'version', ...args], { encoding: 'utf8' });
  const version = workspaceVersion(ROOT);
  assert.equal(run('--workspace').stdout, `${version}\n`);
  const matching = run(`v${version}`, '--matches-workspace');
  assert.equal(matching.status, 0);
  assert.equal(matching.stdout, `${version}\n`);
  const other = run('v99.0.0', '--matches-workspace');
  assert.equal(other.status, 1);
  assert.match(other.stderr, /does not match the workspace version/);
  assert.equal(run('v99.0.0').status, 0);
  assert.equal(run('--workspace', 'v99.0.0').status, 1);
});
