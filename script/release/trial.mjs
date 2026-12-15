#!/usr/bin/env node
/**
 * The scripted install trial of a release candidate. It installs the
 * candidate on this machine with the archive's own installer, signs in once
 * through the API and removes it again, recording each step. It needs root
 * through `sudo -n` and changes the machine; run it on a disposable runner.
 * See docs/releasing.md.
 */
import { execFile } from 'node:child_process';
import { randomBytes, randomUUID } from 'node:crypto';
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { unpack } from './archive.mjs';
import { TARGETS, archiveName, archiveRoot } from './assets.mjs';
import { parseStateFormat, verifyRelease } from './package.mjs';
import { compareVersions } from './version.mjs';

export const EVIDENCE_SCHEMA = 1;
/** The address `canaverald install` serves the API on. Mirrors `canaveral_install::layout::BIND`. */
export const API = 'http://127.0.0.1:8080/api/v1';
/** The installed executable and the owner of the daemon's private state. Mirrors `canaveral_install::layout::Layout`. */
const SERVICE = {
  linux: { account: 'canaveral-core', binary: '/usr/lib/canaveral-core/canaverald' },
  macos: { account: '_canaveral_core', binary: '/Library/Application Support/Canaveral Core/canaverald' },
};
/**
 * What the installer creates, per operating system. Mirrors
 * `canaveral_install::layout`; uninstalling with all state purged must leave
 * none of it.
 */
export const INSTALLED_PATHS = {
  linux: [
    SERVICE.linux.binary,
    '/etc/systemd/system/canaveral-core.service',
    '/etc/systemd/system/multi-user.target.wants/canaveral-core.service',
    '/var/lib/canaveral-core',
    '/run/canaveral-core',
    '/etc/canaveral-core/config.json',
    '/var/lib/.canaveral-core-install.json',
    '/var/lib/.canaveral-core-install-assets',
  ],
  macos: [
    SERVICE.macos.binary,
    '/Library/LaunchDaemons/com.canaveral.core.plist',
    '/Library/Application Support/Canaveral Core/state',
    '/Library/Application Support/Canaveral Core/runtime',
    '/Library/Application Support/Canaveral Core/logs',
    '/Library/Application Support/Canaveral Core/config.json',
    '/Library/Application Support/.canaveral-core-install.json',
    '/Library/Application Support/.canaveral-core-install-assets',
  ],
};
/**
 * How the trial restarts the installed service, per operating system. Mirrors
 * `canaveral_install::layout::UNIT` and `LAUNCH_TARGET`; `kickstart -k`
 * kills a running daemon before it starts it again.
 */
export const RESTART = {
  linux: ['/usr/bin/systemctl', ['restart', 'canaveral-core.service']],
  macos: ['/bin/launchctl', ['kickstart', '-k', 'system/com.canaveral.core']],
};
export const STEPS = ['verify', 'unpack', 'install', 'versions', 'sign-in', 'restart', 'upgrade', 'uninstall'];

/** The release target of this machine, or null when there is none. */
export function hostTarget(platform = process.platform, arch = process.arch) {
  const os = { linux: 'linux', darwin: 'macos' }[platform], cpu = { x64: 'x86_64', arm64: 'arm64' }[arch];
  const target = `${os}-${cpu}`;
  return Object.hasOwn(TARGETS, target) ? target : null;
}

/** Run a program and collect its output. A non-zero exit is a result, not an exception. */
export function execProgram(file, args, { timeout = 300_000 } = {}) {
  return new Promise(resolvePromise => {
    execFile(file, args, { encoding: 'utf8', timeout, maxBuffer: 16 * 1024 ** 2 }, (error, stdout, stderr) => {
      const status = error ? (typeof error.code === 'number' ? error.code : 1) : 0;
      resolvePromise({ status, stdout, stderr: stderr || (error && typeof error.code !== 'number' ? error.message : '') });
    });
  });
}

const sleepFor = milliseconds => new Promise(done => setTimeout(done, milliseconds));

/**
 * Run the trial. `exec(file, args)` resolves to `{ status, stdout, stderr }`
 * and `fetch` is the WHATWG fetch. `previousAssets` names an earlier release
 * to install first and upgrade from. `evidence` is the file the record is
 * written to. The trial resolves to the record; it never throws for a failed
 * step, and every later step that needs it is skipped.
 */
export async function runTrial({
  assets, target, previousAssets, exec = execProgram, fetch = globalThis.fetch, evidence,
  host = hostTarget(), sudo = process.getuid?.() !== 0, allowTestData = false, attempts = 60, sleep = sleepFor, now = () => Date.now(), workdir,
}) {
  const record = { schema_version: EVIDENCE_SCHEMA, target, version: null, commit: null, archive_sha256: null, previous_version: null, steps: [], result: 'failed' };
  const root = sudo ? ['sudo', '-n'] : [];
  const asRoot = (file, args) => root.length ? exec(root[0], [...root.slice(1), file, ...args]) : exec(file, args);
  const scratch = workdir ?? mkdtempSync(join(tmpdir(), 'canaveral-trial-'));
  const state = {};
  let failed = false;

  async function step(name, run, { always = false } = {}) {
    const started = now();
    if (failed && !always) {
      record.steps.push({ name, result: 'skipped', duration_ms: 0 });
      return;
    }
    try {
      const detail = await run();
      record.steps.push({ name, result: detail === false ? 'skipped' : 'passed', duration_ms: now() - started, ...(detail && typeof detail === 'object' ? { detail } : {}) });
    } catch (error) {
      failed = true;
      record.steps.push({ name, result: 'failed', duration_ms: now() - started, error: error.message });
    }
  }
  async function program(file, args, { sudo = false } = {}) {
    const result = await (sudo ? asRoot(file, args) : exec(file, args));
    if (result.status !== 0) throw new Error(`${[file, ...args].join(' ')} exited with ${result.status}: ${String(result.stderr).trim()}`);
    return result.stdout;
  }
  async function api(method, path, { body, token } = {}) {
    const headers = { accept: 'application/json' };
    if (body !== undefined) Object.assign(headers, { 'content-type': 'application/json', 'operation-id': randomUUID() });
    if (token) headers.authorization = `Bearer ${token}`;
    const response = await fetch(`${API}${path}`, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
    const text = await response.text();
    let value;
    try { value = text ? JSON.parse(text) : undefined; } catch { value = text; }
    return { status: response.status, value };
  }
  async function expect(method, path, status, options) {
    const response = await api(method, path, options);
    if (response.status !== status) throw new Error(`${method} ${path} answered ${response.status}, not ${status}: ${JSON.stringify(response.value)}`);
    return response.value;
  }
  function serviceArgs(...args) {
    const { account, binary } = SERVICE[TARGETS[target].os];
    // Both local probes check the caller's effective UID. The installed binary
    // is accessible to the service account even when the trial scratch is private.
    return ['-n', '-u', account, '--', binary, ...args];
  }
  // The daemon reports status and answers the API once it is up.
  async function waitForDaemon() {
    const args = serviceArgs('status', '--local', '--system', '--output', 'json');
    let last = 'no attempt';
    for (let attempt = 0; attempt < attempts; attempt++) {
      if (attempt) await sleep(1000);
      const status = await exec('sudo', args);
      if (status.status !== 0) { last = `status exited with ${status.status}: ${String(status.stderr).trim()}`; continue; }
      try {
        const response = await api('GET', '/me');
        if (response.status === 401) return { attempts: attempt + 1 };
        last = `GET /me answered ${response.status}`;
      } catch (error) { last = `the API did not answer: ${error.message}`; }
    }
    throw new Error(`The daemon did not come up after ${attempts} attempts: ${last}.`);
  }
  async function install(directory, options = []) {
    const output = await program(join(directory, 'canaverald'), ['install', ...options, '--output', 'json'], { sudo: true });
    return JSON.parse(output);
  }
  async function signIn(account) {
    const session = await expect('PUT', `/auth/sessions/${randomUUID()}`, 201, { body: { accountId: account.id, password: account.password, delivery: 'bearer' } });
    if (session?.delivery !== 'bearer' || typeof session.token !== 'string') throw new Error('Sign-in returned no bearer token.');
    const me = await expect('GET', '/me', 200, { token: session.token });
    if (me?.account?.id !== account.id) throw new Error(`GET /me returned account ${me?.account?.id}, not ${account.id}.`);
    return me;
  }

  try {
    await step('verify', () => {
      if (!Object.hasOwn(TARGETS, target ?? '')) throw new Error(`Unknown release target ${target}.`);
      if (target !== host) throw new Error(`This machine is ${host ?? 'not a release target'}, not ${target}.`);
      const release = verifyRelease({ directory: assets, allowTestData });
      // The candidate record matches the trial to the archive by this digest.
      const archive = release.targets.find(item => `${item.os}-${item.arch}` === target).archive.sha256;
      Object.assign(record, { version: release.version, commit: release.commit, archive_sha256: archive });
      state.release = release;
      if (previousAssets) {
        const previous = verifyRelease({ directory: previousAssets, allowTestData });
        if (compareVersions(previous.version, release.version) >= 0) throw new Error(`The previous release ${previous.version} does not precede ${release.version}.`);
        record.previous_version = previous.version;
        state.previous = previous;
      }
      return { version: release.version, commit: release.commit, ...(state.previous ? { previous_version: state.previous.version } : {}) };
    });
    await step('unpack', () => {
      const unpackRelease = (directory, release, into) => {
        const files = unpack(readFileSync(join(directory, archiveName(release.version, target))));
        for (const { name, mode, bytes } of files) {
          const path = join(into, name);
          mkdirSync(dirname(path), { recursive: true });
          writeFileSync(path, bytes);
          chmodSync(path, mode);
        }
        return join(into, archiveRoot(release.version, target));
      };
      state.candidate = unpackRelease(assets, state.release, join(scratch, 'candidate'));
      if (state.previous) state.earlier = unpackRelease(previousAssets, state.previous, join(scratch, 'previous'));
      return { files: unpack(readFileSync(join(assets, archiveName(state.release.version, target)))).length };
    });
    await step('install', async () => {
      // With an earlier release, that one is installed first and upgraded later.
      const report = await install(state.earlier ?? state.candidate);
      state.installed = true;
      if (report.change !== 'installed') throw new Error(`The installer reported ${report.change}, not installed. Run the trial on a machine without Canaveral.`);
      return { change: report.change, release: state.previous?.version ?? state.release.version };
    });
    await step('versions', async () => {
      const version = state.release.version, directory = state.candidate;
      for (const name of ['canaverald', 'canaveral']) {
        const line = await program(join(directory, name), ['--version']);
        if (line !== `${name} ${version}\n`) throw new Error(`${name} --version printed ${JSON.stringify(line)}, not ${name} ${version}.`);
      }
      const format = parseStateFormat(await program(join(directory, 'canaverald'), ['--state-format-version']));
      const recorded = state.release.targets.find(item => `${item.os}-${item.arch}` === target).state_format;
      if (JSON.stringify(format) !== JSON.stringify(recorded)) throw new Error(`canaverald reports state format ${JSON.stringify(format)}, not the recorded ${JSON.stringify(recorded)}.`);
      return { version, state_format: format };
    });
    await step('sign-in', async () => {
      const ready = await waitForDaemon();
      const { setupCredential } = JSON.parse(await program('sudo', serviceArgs('setup-credential', '--system', '--output', 'json')));
      if (typeof setupCredential !== 'string') throw new Error('The installer left no setup credential.');
      const password = randomBytes(24).toString('base64url');
      const created = await expect('PUT', '/auth/setup', 201, { body: { token: setupCredential, displayName: 'Release trial', password } });
      state.account = { id: created?.id, password };
      await signIn(state.account);
      return { attempts: ready.attempts, operator: created?.operator === true };
    });
    await step('restart', async () => {
      // State written before a restart must survive it, on either service manager.
      const [file, args] = RESTART[TARGETS[target].os];
      await program(file, args, { sudo: true });
      const ready = await waitForDaemon();
      await signIn(state.account);
      return { command: [file, ...args].join(' '), attempts: ready.attempts };
    });
    await step('upgrade', async () => {
      if (!state.previous) return false;
      const from = state.previous.targets.find(item => `${item.os}-${item.arch}` === target).state_format;
      const to = state.release.targets.find(item => `${item.os}-${item.arch}` === target).state_format;
      const formatChange = JSON.stringify(from) !== JSON.stringify(to);
      const report = await install(state.candidate, formatChange ? ['--allow-state-format-change'] : []);
      if (report.change !== 'upgraded') throw new Error(`The installer reported ${report.change}, not upgraded.`);
      await waitForDaemon();
      // The account created before the upgrade still signs in.
      await signIn(state.account);
      return { from: state.previous.version, to: state.release.version, state_format_change: formatChange };
    });
  } finally {
    await step('uninstall', async () => {
      if (!state.installed) return false;
      const directory = state.candidate ?? state.earlier;
      await program(join(directory, 'canaverald'), ['uninstall', '--purge-all-state-without-confirmation'], { sudo: true });
      const left = [];
      for (const path of INSTALLED_PATHS[TARGETS[target].os]) {
        if ((await asRoot('test', ['-e', path])).status === 0) left.push(path);
      }
      if (left.length) throw new Error(`Uninstalling left ${left.join(', ')}.`);
      let answered = false;
      try { await api('GET', '/me'); answered = true; } catch { /* Nothing listens any more. */ }
      if (answered) throw new Error('The API still answers after uninstalling.');
      return { removed: INSTALLED_PATHS[TARGETS[target].os].length };
    }, { always: true });
    if (!workdir) rmSync(scratch, { recursive: true, force: true });
  }
  record.result = failed ? 'failed' : 'passed';
  if (evidence) writeFileSync(evidence, JSON.stringify(record, null, 2) + '\n');
  return record;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { values } = parseArgs({ options: { assets: { type: 'string' }, target: { type: 'string' }, 'previous-assets': { type: 'string' }, evidence: { type: 'string' } } });
  if (!values.assets || !values.target || !values.evidence) {
    console.error('Usage: node script/release/trial.mjs --assets <directory> --target <os-arch> [--previous-assets <directory>] --evidence <file>');
    process.exitCode = 2;
  } else {
    const record = await runTrial({ assets: resolve(values.assets), target: values.target, previousAssets: values['previous-assets'] && resolve(values['previous-assets']), evidence: resolve(values.evidence) });
    for (const { name, result, duration_ms: duration, error } of record.steps) console.log(`${result.padEnd(7)} ${name} (${duration} ms)${error ? `: ${error}` : ''}`);
    console.log(`Install trial of ${record.version ?? 'an unverified release'} on ${values.target}: ${record.result}.`);
    if (record.result !== 'passed') process.exitCode = 1;
  }
}
