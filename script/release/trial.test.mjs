import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { TARGETS } from './assets.mjs';
import { ROOT, packageRelease } from './package.mjs';
import { writePlaceholderBuild } from './test-data.mjs';
import { API, INSTALLED_PATHS, RESTART, STEPS, hostTarget, runTrial } from './trial.mjs';

const COMMIT = 'b'.repeat(40), TARGET = 'linux-x86_64';
const FORMAT = { schema: 50, raft: 47, snapshot: 'CNVSNP42' };
const TOKEN = 'cnv_setup_' + 'A'.repeat(43), SESSION = 'cnv_session_' + 'B'.repeat(43);
const ACCOUNT = '00000000-0000-4000-8000-000000000001';

function temporary(t) {
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-trial-test-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  return directory;
}

/** A packaged test-data release of `version` in a new directory. */
function release(t, version, format = FORMAT) {
  const root = temporary(t), builds = join(root, 'builds');
  for (const target of Object.keys(TARGETS)) writePlaceholderBuild({ builds, target, version, commit: COMMIT, stateFormat: format });
  packageRelease({
    builds, output: join(root, 'assets'), version, commit: COMMIT, candidateRun: 'trial-1', allowTestData: true, root: ROOT,
    closureOf: () => ({ roots: {}, packages: new Map() }), stdNotices: () => ({ version: '1.99.1', bytes: Buffer.from('notices\n') }),
  });
  return join(root, 'assets');
}

/**
 * A machine with the installer and daemon faked: `exec` answers the binaries
 * and `fetch` the API, sharing one installed state.
 */
function machine({ format = FORMAT, fail = {}, os = 'linux' } = {}) {
  const calls = [], requests = [];
  const host = { installed: null, running: false, accounts: new Map(), sessions: new Set(), setupUsed: false };
  const ok = stdout => ({ status: 0, stdout, stderr: '' });
  const serviceUser = os === 'linux' ? 'canaveral-core' : '_canaveral_core';
  const installedBinary = os === 'linux' ? '/usr/lib/canaveral-core/canaverald'
    : '/Library/Application Support/Canaveral Core/canaverald';
  const formatLine = `schema=${format.schema} raft=${format.raft} snapshot=${format.snapshot}\n`;
  const exec = async (file, args) => {
    calls.push([file, ...args]);
    const asService = file === 'sudo' && args[0] === '-n' && args[1] === '-u'
      && args[2] === serviceUser && args[3] === '--';
    const [program, ...rest] = file === 'sudo' ? args.slice(asService ? 4 : 1) : [file, ...args];
    if (rest[0] === 'status' || rest[0] === 'setup-credential') {
      if (!asService) {
        const title = rest[0] === 'status' ? 'store directory must be owned by this user with mode 0700'
          : 'pending setup credential is missing or is not owned by this user with mode 0600';
        return { status: 2, stdout: '', stderr: JSON.stringify({ code: 'local_error', title }) };
      }
      assert.equal(program, installedBinary);
      assert.deepEqual(rest.slice(1), rest[0] === 'status'
        ? ['--local', '--system', '--output', 'json']
        : ['--system', '--output', 'json']);
    }
    if (fail[rest[0]]) return { status: 1, stdout: '', stderr: fail[rest[0]] };
    const name = program.split('/').pop();
    const own = /canaveral-(\d[^/]*)-(?:linux|macos)/.exec(program)?.[1];
    if (rest[0] === '--version') return ok(`${name} ${fail.version ?? own}\n`);
    if (rest[0] === '--state-format-version') return ok(formatLine);
    if (rest[0] === 'install') {
      const change = host.installed === null ? 'installed' : host.installed === own ? 'verified' : 'upgraded';
      Object.assign(host, { installed: own, running: true });
      return ok(JSON.stringify({ change, setupCredentialFile: change === 'installed' ? '/var/lib/canaveral-core/operator-setup.token' : null }) + '\n');
    }
    if (rest[0] === 'status') return host.running ? ok('{}\n') : { status: 3, stdout: '', stderr: 'not running' };
    if (rest[0] === 'setup-credential') return ok(JSON.stringify({ setupCredential: host.setupUsed ? null : TOKEN }) + '\n');
    if (rest[0] === 'uninstall') {
      if (!fail.leaveFiles) Object.assign(host, { installed: null, running: false });
      return ok('');
    }
    if (program === 'test') return { status: host.installed !== null && INSTALLED_PATHS[os].includes(rest[1]) ? 0 : 1, stdout: '', stderr: '' };
    if (program === RESTART[os][0] && JSON.stringify(rest) === JSON.stringify(RESTART[os][1])) {
      if (host.installed === null) return { status: 5, stdout: '', stderr: 'no such service' };
      host.running = true;
      return ok('');
    }
    throw new Error(`Unexpected program ${file} ${args.join(' ')}`);
  };
  const fetch = async (url, { method, headers, body }) => {
    requests.push({ method, url, headers, body: body && JSON.parse(body) });
    if (!host.running) throw new TypeError('fetch failed');
    assert.ok(url.startsWith(API));
    const path = url.slice(API.length);
    if (method !== 'GET') assert.match(headers['operation-id'], /^[0-9a-f-]{36}$/);
    const reply = (status, value) => new Response(value === undefined ? '' : JSON.stringify(value), { status });
    const request = body && JSON.parse(body);
    if (method === 'PUT' && path === '/auth/setup') {
      if (request.token !== TOKEN || host.setupUsed) return reply(401, { code: 'invalid_credentials' });
      host.setupUsed = true;
      host.accounts.set(ACCOUNT, request.password);
      return reply(201, { id: ACCOUNT, displayName: request.displayName, operator: true });
    }
    if (method === 'PUT' && path.startsWith('/auth/sessions/')) {
      if (host.accounts.get(request.accountId) !== request.password || request.delivery !== 'bearer') return reply(401, { code: 'invalid_credentials' });
      host.sessions.add(SESSION);
      return reply(201, { delivery: 'bearer', token: SESSION, session: {} });
    }
    if (method === 'GET' && path === '/me') {
      if (!host.sessions.has(headers.authorization?.replace('Bearer ', ''))) return reply(401, { code: 'unauthenticated' });
      return reply(200, { account: { id: ACCOUNT }, memberships: [] });
    }
    return reply(404);
  };
  return { exec, fetch, calls, requests, host };
}

const results = record => Object.fromEntries(record.steps.map(step => [step.name, step.result]));
const options = (assets, fake, extra = {}) => ({ assets, target: TARGET, host: TARGET, allowTestData: true, exec: fake.exec, fetch: fake.fetch, sudo: true, sleep: async () => {}, attempts: 3, ...extra });

test('the trial installs, signs in and uninstalls a candidate', async t => {
  const assets = release(t, '0.10.0-rc.1'), fake = machine(), evidence = join(temporary(t), 'trial.json');
  const record = await runTrial(options(assets, fake, { evidence }));
  assert.equal(record.result, 'passed', JSON.stringify(record.steps));
  assert.deepEqual(record.steps.map(step => step.name), STEPS);
  assert.deepEqual(results(record), { verify: 'passed', unpack: 'passed', install: 'passed', versions: 'passed', 'sign-in': 'passed', restart: 'passed', upgrade: 'skipped', uninstall: 'passed' });
  for (const step of record.steps) assert.ok(Number.isInteger(step.duration_ms) && step.duration_ms >= 0);
  assert.deepEqual(JSON.parse(readFileSync(evidence, 'utf8')), record);
  assert.equal(record.version, '0.10.0-rc.1');
  assert.equal(record.commit, COMMIT);
  const rootCommands = fake.calls.filter(call => call[0] === 'sudo' && call[2] !== '-u').map(call => call[3]);
  for (const command of ['install', 'uninstall', 'restart']) assert.ok(rootCommands.includes(command), command);
  assert.ok(fake.calls.some(call => call[0] === 'sudo' && call[2] === '/usr/bin/systemctl' && call[3] === 'restart'));
  // The evidence names the archive it trialled, so the candidate record can match it.
  const packaged = JSON.parse(readFileSync(join(assets, 'release.json'), 'utf8'));
  assert.equal(record.archive_sha256, packaged.targets.find(item => item.os === 'linux' && item.arch === 'x86_64').archive.sha256);
  assert.ok(fake.calls.some(call => call[0].endsWith('/canaverald') && call[1] === '--state-format-version'));
  // The second session is the sign-in after the restart.
  assert.deepEqual(fake.requests.filter(request => request.method === 'PUT').map(request => request.url.slice(API.length).split('/').slice(0, 3).join('/')), ['/auth/setup', '/auth/sessions', '/auth/sessions']);
  assert.equal(fake.requests.find(request => request.url.includes('/auth/sessions/'))?.body.delivery, 'bearer');
  assert.equal(fake.host.installed, null);
});

test('a root caller still runs private probes as the service account', async t => {
  const assets = release(t, '0.10.0-rc.1'), fake = machine();
  const target = 'linux-arm64';
  const record = await runTrial(options(assets, fake, { target, host: target, sudo: false }));
  assert.equal(record.result, 'passed', JSON.stringify(record.steps));
  assert.deepEqual(fake.calls.filter(call => call[0] === 'sudo').map(call => call[6]), ['status', 'setup-credential', 'status']);
});

test('the trial upgrades from a previous release and keeps its state', async t => {
  const previous = release(t, '0.10.0-rc.1'), assets = release(t, '0.10.0-rc.2'), fake = machine();
  const record = await runTrial(options(assets, fake, { previousAssets: previous }));
  assert.equal(record.result, 'passed', JSON.stringify(record.steps));
  assert.equal(record.previous_version, '0.10.0-rc.1');
  const upgrade = record.steps.find(step => step.name === 'upgrade');
  assert.deepEqual(upgrade.detail, { from: '0.10.0-rc.1', to: '0.10.0-rc.2', state_format_change: false });
  // The earlier release is installed first, then the candidate over it.
  const installs = fake.calls.filter(call => call[3] === 'install');
  assert.match(installs[0][2], /canaveral-0\.10\.0-rc\.1-linux-x86_64\/canaverald$/);
  assert.match(installs[1][2], /canaveral-0\.10\.0-rc\.2-linux-x86_64\/canaverald$/);
  // The state format is the same, so the upgrade does not allow a change.
  assert.ok(installs.every(call => !call.includes('--allow-state-format-change')));
  // The account made before the upgrade signs in after the restart and the upgrade.
  assert.equal(fake.requests.filter(request => request.url.includes('/auth/sessions/')).length, 3);
  assert.equal(fake.calls.filter(call => call[6] === 'status').length, 3);
});

test('the trial refuses a later previous release and another target', async t => {
  const assets = release(t, '0.10.0-rc.1'), later = release(t, '0.10.0-rc.2');
  const first = await runTrial(options(assets, machine(), { previousAssets: later }));
  assert.equal(first.result, 'failed');
  assert.match(first.steps[0].error, /does not precede/);
  assert.deepEqual(Object.values(results(first)), ['failed', 'skipped', 'skipped', 'skipped', 'skipped', 'skipped', 'skipped', 'skipped']);
  const other = await runTrial(options(assets, machine(), { host: 'macos-arm64' }));
  assert.match(other.steps[0].error, /This machine is macos-arm64, not linux-x86_64/);
  const tampered = await runTrial(options(assets, machine(), { allowTestData: false }));
  assert.match(tampered.steps[0].error, /test data/);
});

test('a failed step still uninstalls and fails the trial', async t => {
  const assets = release(t, '0.10.0-rc.1');
  const wrongVersion = machine({ fail: { version: '0.9.0' } });
  const record = await runTrial(options(assets, wrongVersion));
  assert.equal(record.result, 'failed');
  assert.deepEqual(results(record), { verify: 'passed', unpack: 'passed', install: 'passed', versions: 'failed', 'sign-in': 'skipped', restart: 'skipped', upgrade: 'skipped', uninstall: 'passed' });
  assert.match(record.steps[3].error, /--version printed/);
  assert.equal(wrongVersion.host.installed, null);

  const stuck = machine({ fail: { status: 'starting' } });
  const waited = await runTrial(options(assets, stuck));
  assert.match(waited.steps.find(step => step.name === 'sign-in').error, /did not come up after 3 attempts/);
  assert.equal(stuck.requests.some(request => request.method === 'PUT'), false);
  assert.equal(results(waited).uninstall, 'passed');
});

test('the trial fails when uninstalling leaves files behind', async t => {
  const assets = release(t, '0.10.0-rc.1'), fake = machine({ fail: { leaveFiles: true } });
  const record = await runTrial(options(assets, fake));
  assert.equal(record.result, 'failed');
  assert.match(record.steps.at(-1).error, /Uninstalling left \/usr\/lib\/canaveral-core\/canaverald/);
});

test('the trial reports a state format other than the recorded one', async t => {
  const assets = release(t, '0.10.0-rc.1');
  const record = await runTrial(options(assets, machine({ format: { ...FORMAT, schema: 51 } })));
  assert.match(record.steps.find(step => step.name === 'versions').error, /state format/);
});

test('the upgrade allows a state format change only when the formats differ', async t => {
  const previous = release(t, '0.10.0-rc.1', { ...FORMAT, schema: 49 }), assets = release(t, '0.10.0-rc.2'), fake = machine();
  const record = await runTrial(options(assets, fake, { previousAssets: previous }));
  assert.equal(record.result, 'passed', JSON.stringify(record.steps));
  assert.equal(record.steps.find(step => step.name === 'upgrade').detail.state_format_change, true);
  const installs = fake.calls.filter(call => call[3] === 'install');
  assert.ok(!installs[0].includes('--allow-state-format-change'));
  assert.deepEqual(installs[1].slice(3), ['install', '--allow-state-format-change', '--output', 'json']);
});

test('on macOS the trial restarts through launchd and checks the macOS paths', async t => {
  const assets = release(t, '0.10.0-rc.1'), fake = machine({ os: 'macos' });
  const record = await runTrial(options(assets, fake, { target: 'macos-arm64', host: 'macos-arm64' }));
  assert.equal(record.result, 'passed', JSON.stringify(record.steps));
  assert.equal(record.steps.find(step => step.name === 'restart').detail.command, '/bin/launchctl kickstart -k system/com.canaveral.core');
  assert.ok(fake.calls.some(call => call[0] === 'sudo' && call.slice(2).join(' ') === '/bin/launchctl kickstart -k system/com.canaveral.core'));
  assert.ok(!fake.calls.some(call => call.includes('/usr/bin/systemctl')));
  // The purge check probes every macOS path and no Linux path.
  const probed = fake.calls.filter(call => call[2] === 'test').map(call => call[4]);
  assert.deepEqual(probed, INSTALLED_PATHS.macos);
  assert.equal(record.steps.at(-1).detail.removed, INSTALLED_PATHS.macos.length);

  const stuck = machine({ os: 'macos', fail: { leaveFiles: true } });
  const left = await runTrial(options(release(t, '0.10.0-rc.1'), stuck, { target: 'macos-arm64', host: 'macos-arm64' }));
  assert.match(left.steps.at(-1).error, /Uninstalling left \/Library\/Application Support\/Canaveral Core\/canaverald/);
});

test('the host target is one of the release targets or none', () => {
  assert.equal(hostTarget('linux', 'x64'), 'linux-x86_64');
  assert.equal(hostTarget('linux', 'arm64'), 'linux-arm64');
  assert.equal(hostTarget('darwin', 'arm64'), 'macos-arm64');
  assert.equal(hostTarget('darwin', 'x64'), null);
  assert.equal(hostTarget('win32', 'x64'), null);
});
