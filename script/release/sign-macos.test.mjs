import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { promisify } from 'node:util';
import { ROOT } from './package.mjs';

const SCRIPT = join(ROOT, 'script/release/sign-macos.sh');
const run = promisify(execFile);
const skip = process.platform === 'win32' && 'the signing script runs on macOS';
const SECRETS = {
  MACOS_DEVELOPER_ID_P12: Buffer.from('not a real certificate').toString('base64'),
  MACOS_DEVELOPER_ID_PASSWORD: 'dummy-p12-password',
  NOTARY_KEY_P8: '-----BEGIN PRIVATE KEY-----\ndummy\n-----END PRIVATE KEY-----',
  NOTARY_KEY_ID: 'DUMMYKEY01',
  NOTARY_ISSUER: '00000000-0000-0000-0000-000000000000',
};
const TOOLS = { SECURITY_BIN: 'security', CODESIGN_BIN: 'codesign', XCRUN_BIN: 'xcrun', DITTO_BIN: 'ditto' };

/**
 * Stubs for every tool in their own directory, each logging its name and
 * arguments. The real tool names on PATH are tripwires: reaching one fails
 * the test.
 */
function fixture(t, { notaryStatus = 'Accepted' } = {}) {
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-sign-macos-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const stubs = join(directory, 'stubs'), tripwires = join(directory, 'path'), log = join(directory, 'calls.log'), real = join(directory, 'real.log');
  mkdirSync(stubs);
  mkdirSync(tripwires);
  const write = (path, text) => { writeFileSync(path, text); chmodSync(path, 0o755); };
  for (const name of Object.values(TOOLS)) {
    const extra = {
      security: `if [ "$1" = find-identity ]; then echo '  1) 0123456789ABCDEF0123456789ABCDEF01234567 "Developer ID Application: Example (TEAM123456)"'; fi\n`,
      xcrun: `printf '{"id":"1","status":"${notaryStatus}","message":"Processing complete"}\\n'\n`,
      ditto: `: > "$4"\n`,
    }[name] ?? '';
    write(join(stubs, name), `#!/bin/sh\nprintf '%s %s\\n' "$0" "$*" >> '${log}'\n${extra}exit 0\n`);
    write(join(tripwires, name), `#!/bin/sh\necho "$0 $*" >> '${real}'\nexit 1\n`);
  }
  const binaries = ['canaverald', 'canaveral'].map(name => join(directory, name));
  for (const path of binaries) writeFileSync(path, 'binary');
  const sign = ({ unset = [], args = binaries } = {}) => {
    const env = { ...process.env, ...SECRETS, ...Object.fromEntries(Object.entries(TOOLS).map(([variable, name]) => [variable, join(stubs, name)])), PATH: `${tripwires}:${process.env.PATH}`, TMPDIR: directory };
    delete env.RUNNER_TEMP;
    for (const name of unset) delete env[name];
    return run('bash', [SCRIPT, ...args], { env });
  };
  const calls = () => existsSync(log) ? readFileSync(log, 'utf8').split('\n').filter(Boolean) : [];
  const reachedReal = () => existsSync(real) ? readFileSync(real, 'utf8') : '';
  return { sign, calls, reachedReal, stubs, binaries };
}

const tool = call => call.split(' ')[0].split('/').at(-1);
const words = call => call.split(' ').slice(1);

test('signing calls security, codesign, ditto and notarytool in order', { skip }, async t => {
  const { sign, calls, reachedReal, stubs, binaries } = fixture(t);
  const { stdout, stderr } = await sign();
  assert.match(stdout, /Signed with Developer ID and notarised/);
  const made = calls();
  for (const call of made) assert.ok(call.startsWith(stubs + '/'), call);
  assert.equal(reachedReal(), '');
  const order = made.map(tool);
  const first = name => order.indexOf(name), last = name => order.lastIndexOf(name);
  assert.ok(first('security') === 0 && last('security') === order.length - 1, order.join(' '));
  assert.ok(first('security') < first('codesign') && last('codesign') < first('ditto') && first('ditto') < first('xcrun') && first('xcrun') < last('security'), order.join(' '));
  const signing = made.find(call => tool(call) === 'codesign' && call.includes('--sign'));
  assert.deepEqual(words(signing).slice(0, 4), ['--force', '--options', 'runtime', '--timestamp']);
  assert.ok(signing.endsWith(`--sign 0123456789ABCDEF0123456789ABCDEF01234567 ${binaries.join(' ')}`), signing);
  for (const binary of binaries) assert.ok(made.some(call => tool(call) === 'codesign' && call.endsWith(`--verify --strict --verbose=2 ${binary}`)), binary);
  assert.ok(made.some(call => tool(call) === 'ditto' && words(call)[0] === '-c' && words(call)[1] === '-k'));
  const notary = made.find(call => tool(call) === 'xcrun');
  assert.deepEqual(words(notary).slice(0, 2), ['notarytool', 'submit']);
  assert.ok(notary.includes('--wait') && notary.includes(`--key-id ${SECRETS.NOTARY_KEY_ID}`) && notary.includes(`--issuer ${SECRETS.NOTARY_ISSUER}`), notary);
  assert.ok(!made.some(call => call.includes('stapler')), 'bare binaries are never stapled');
  assert.match(made.at(-1), /delete-keychain .*signing\.keychain-db$/);
  // No secret reaches the output.
  for (const value of Object.values(SECRETS)) assert.ok(!stdout.includes(value) && !stderr.includes(value), value);
});

test('a missing variable fails before any tool is called', { skip }, async t => {
  for (const name of Object.keys(SECRETS)) {
    const { sign, calls, reachedReal } = fixture(t);
    await assert.rejects(sign({ unset: [name] }), new RegExp(`Missing ${name}\\.`));
    assert.deepEqual(calls(), []);
    assert.equal(reachedReal(), '');
  }
  const { sign, calls } = fixture(t);
  await assert.rejects(sign({ args: ['/nonexistent/canaverald'] }), /No binary at \/nonexistent\/canaverald/);
  await assert.rejects(sign({ args: [] }), /Usage/);
  assert.deepEqual(calls(), []);
});

test('a notarisation that is not accepted fails and the keychain is still deleted', { skip }, async t => {
  const { sign, calls, reachedReal } = fixture(t, { notaryStatus: 'Invalid' });
  await assert.rejects(sign(), error => {
    assert.match(error.stderr, /Notarisation ended with status Invalid, not Accepted/);
    for (const value of Object.values(SECRETS)) assert.ok(!error.stdout.includes(value) && !error.stderr.includes(value), value);
    return true;
  });
  const made = calls();
  assert.equal(tool(made.at(-2)), 'xcrun');
  assert.match(made.at(-1), /security delete-keychain /);
  assert.equal(reachedReal(), '');
});
