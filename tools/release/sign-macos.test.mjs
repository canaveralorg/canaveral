import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { existsSync, linkSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';

const SCRIPT = fileURLToPath(new URL('./sign-macos.sh', import.meta.url));
const run = promisify(execFile);
const skip = process.platform === 'win32' && 'the signing script runs on macOS';
const IDENTITY = '0123456789ABCDEF0123456789ABCDEF01234567';
const PROFILE = 'release profile';
const SIGNING_KEYCHAIN = '/example/signing keychain';
const NOTARY_KEYCHAIN = '/example/notary keychain';
const TOOLS = ['security', 'codesign', 'ditto', 'xcrun'];

function fixture(t) {
  const directory = mkdtempSync(join(realpathSync(tmpdir()), 'canaveral-sign-macos-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const log = join(directory, 'calls');
  const env = {
    PATH: process.env.PATH,
    TMPDIR: directory,
    MACOS_SIGNING_IDENTITY: IDENTITY,
    MACOS_NOTARY_PROFILE: PROFILE,
    MACOS_SIGNING_KEYCHAIN: SIGNING_KEYCHAIN,
    MACOS_NOTARY_KEYCHAIN: NOTARY_KEYCHAIN,
    MOCK_LOG: log,
    MOCK_IDENTITIES: `  1) ${'F'.repeat(40)} "Developer ID Application: Other"\n  2) ${IDENTITY} "Developer ID Application: Example"\n     2 valid identities found`,
    MOCK_NOTARY: '{"id":"submission","status":"Accepted"}',
  };
  const mock = `#!/usr/bin/env node
const assert = require('node:assert/strict');
const { appendFileSync, existsSync, readdirSync, readFileSync, writeFileSync } = require('node:fs');
const { basename, join } = require('node:path');
const [file, ...args] = process.argv.slice(1);
const tool = basename(file);
appendFileSync(process.env.MOCK_LOG, JSON.stringify([tool, ...args]) + '\\n');
switch (tool) {
  case 'security':
    assert.equal(args[0], 'find-identity');
    console.log(process.env.MOCK_IDENTITIES);
    break;
  case 'codesign':
    if (args[0] === '--force') {
      for (const binary of args.slice(-2)) writeFileSync(binary, 'signed ' + basename(binary));
    } else if (args.at(-1).endsWith('/' + process.env.MOCK_INVALID_BINARY)) {
      process.exitCode = 1;
    }
    break;
  case 'ditto':
    assert.deepEqual(readdirSync(args[2]).sort(), ['canaveral', 'canaverald']);
    for (const name of readdirSync(args[2])) {
      assert.equal(readFileSync(join(args[2], name), 'utf8'), 'signed ' + name);
    }
    writeFileSync(args[3], 'archive');
    break;
  case 'xcrun':
    assert.ok(existsSync(args[2]));
    console.log(process.env.MOCK_NOTARY);
    process.exitCode = Number(process.env.MOCK_NOTARY_EXIT ?? 0);
    break;
}
`;
  for (const tool of TOOLS) {
    const path = join(directory, tool);
    writeFileSync(path, mock, { mode: 0o755 });
    env[`${tool.toUpperCase()}_BIN`] = path;
  }
  const binaries = ['canaverald', 'canaveral'].map(name => join(directory, name));
  for (const binary of binaries) writeFileSync(binary, 'unsigned', { mode: 0o755 });
  return {
    binaries,
    directory,
    sign: (overrides = {}, args = binaries) => run('bash', [SCRIPT, ...args], { cwd: directory, env: { ...env, ...overrides } }),
    calls: () => existsSync(log) ? readFileSync(log, 'utf8').trimEnd().split('\n').map(line => JSON.parse(line)) : [],
    work: () => readdirSync(directory).filter(name => name.startsWith('sign-macos.')),
  };
}

test('signs and strictly verifies both binaries before submitting them using a Keychain profile', { skip }, async t => {
  const { sign, binaries, calls, work } = fixture(t);
  const { stdout } = await sign();
  assert.match(stdout, /Accepted submission ID submission/);
  assert.match(stdout, /notarised both release binaries/);
  const made = calls();
  assert.deepEqual(made.slice(0, 4), [
    ['security', 'find-identity', '-v', '-p', 'codesigning', SIGNING_KEYCHAIN],
    ['codesign', '--force', '--options', 'runtime', '--timestamp', '--sign', IDENTITY, '--keychain', SIGNING_KEYCHAIN, ...binaries],
    ...binaries.map(binary => ['codesign', '--verify', '--strict', '--verbose=2', '-R', `anchor apple generic and certificate leaf = H"${IDENTITY}"`, binary]),
  ]);
  assert.equal(made.length, 6);
  assert.deepEqual(made[4].slice(0, 3), ['ditto', '-c', '-k']);
  assert.deepEqual(made[5], ['xcrun', 'notarytool', 'submit', made[4][4], '--keychain-profile', PROFILE, '--wait', '--output-format', 'json', '--keychain', NOTARY_KEYCHAIN]);
  assert.deepEqual(work(), []);
});

test('accepts relative paths in either order and defaults to the Keychain search list', { skip }, async t => {
  const { sign, binaries, calls } = fixture(t);
  await sign({ MACOS_SIGNING_KEYCHAIN: '', MACOS_NOTARY_KEYCHAIN: '' }, ['canaveral', 'canaverald']);
  const made = calls();
  assert.deepEqual(made[0], ['security', 'find-identity', '-v', '-p', 'codesigning']);
  assert.deepEqual(made[1].slice(-2), [...binaries].reverse());
  assert.ok(made.every(call => !call.includes('--keychain')));
});

test('rejects invalid configuration and unexpected or aliased binaries before using any Apple tool', { skip }, async t => {
  const { sign, calls, directory, binaries } = fixture(t);
  await assert.rejects(sign({ MACOS_SIGNING_IDENTITY: 'Developer ID Application' }), /SHA-1 fingerprint/);
  await assert.rejects(sign({ MACOS_NOTARY_PROFILE: '' }), /MACOS_NOTARY_PROFILE/);
  await assert.rejects(sign({}, [binaries[0]]), /Usage/);
  await assert.rejects(sign({}, [binaries[0], binaries[0]]), /one canaverald and one canaveral/);
  rmSync(binaries[1]);
  await assert.rejects(sign(), /non-empty executable file/);
  symlinkSync(binaries[0], join(directory, 'canaveral'));
  await assert.rejects(sign(), /non-empty executable file/);
  rmSync(binaries[1]);
  linkSync(binaries[0], binaries[1]);
  await assert.rejects(sign(), /distinct files/);
  assert.deepEqual(calls(), []);
});

test('refuses another Developer ID identity or a matching non-Developer ID identity', { skip }, async t => {
  const { sign, calls } = fixture(t);
  await assert.rejects(sign({ MOCK_IDENTITIES: `  1) ${'F'.repeat(40)} "Developer ID Application: Other"\n  2) ${IDENTITY} "Apple Development: Example"` }), /configured Developer ID Application identity is unavailable/);
  assert.equal(calls().length, 1);
});

test('does not archive or submit if either strict signature verification fails', { skip }, async t => {
  const { sign, calls } = fixture(t);
  await assert.rejects(sign({ MOCK_INVALID_BINARY: 'canaveral' }));
  assert.deepEqual(calls().map(call => call[0]), ['security', 'codesign', 'codesign', 'codesign']);
});

test('requires a successful notarytool exit and a top-level Accepted status', { skip }, async t => {
  const { sign, work } = fixture(t);
  await assert.rejects(sign({ MOCK_NOTARY: '{"status":"Accepted"}' }), /submission ID/);
  await assert.rejects(sign({ MOCK_NOTARY_EXIT: '1' }), /notarytool submit failed/);
  await assert.rejects(sign({ MOCK_NOTARY: '{"status":"Invalid","nested":{"status":"Accepted"}}' }), /did not report an Accepted status/);
  await assert.rejects(sign({ MOCK_NOTARY: 'not JSON' }), /did not report an Accepted status/);
  assert.deepEqual(work(), []);
});
