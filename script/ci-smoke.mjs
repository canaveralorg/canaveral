#!/usr/bin/env node
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { chmod, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { promisify } from 'node:util';

const root = fileURLToPath(new URL('../', import.meta.url));
const built = join(root, 'coordination', 'dist', 'src');
const cli = join(built, 'cli.js');
const loopback = '127.0.0.1';
const usage = 'Usage: node script/ci-smoke.mjs cli|service|web|library|foundation, or image <locally loaded orchestrator image>';
const exec = promisify(execFile);

// Child processes use explicit fixture configuration and a small environment.
const env = Object.fromEntries(['PATH', 'SystemRoot', 'TEMP', 'TMP', 'TMPDIR', 'USERPROFILE', 'HOME']
  .filter(key => process.env[key] !== undefined).map(key => [key, process.env[key]]));
env.NODE_ENV = 'production';

async function run(command, args, { timeout = 30_000, ...options } = {}) {
  const { stdout } = await exec(command, args, { env, timeout, killSignal: 'SIGKILL', ...options });
  return stdout.trim();
}

export async function inScratch(work) {
  const directory = await mkdtemp(join(tmpdir(), 'canaveral-ci-smoke-'));
  try { return await work(directory); }
  finally { await rm(directory, { recursive: true, force: true }); }
}

async function smokeCli(directory) {
  const fixture = join(directory, 'template.json');
  const template = { id: 'ci-server', revision: '1', os: 'linux', arch: 'amd64', mode: 'headless',
    minimum: { cpu: 1, memoryMiB: 1024, diskGiB: 4 } };
  await writeFile(fixture, JSON.stringify(template));
  const result = JSON.parse(await run(process.execPath, [cli, 'template', 'validate', fixture], { cwd: directory }));
  assert.deepEqual(result, { ...template, defaults: template.minimum, memoryStepMiB: 1 });
}

async function get(origin, path, headers) {
  const response = await fetch(origin + path, { headers, redirect: 'error', signal: AbortSignal.timeout(5_000) });
  assert.equal(response.status, 200, 'GET ' + path + ' must return 200');
  return response;
}

export async function probeController(origin, token) {
  assert.deepEqual(await (await get(origin, '/healthz')).json(), { ok: true });
  const denied = await fetch(origin + '/v1/templates', { redirect: 'error', signal: AbortSignal.timeout(5_000) });
  await denied.body?.cancel();
  assert.equal(denied.status, 401, 'The template catalogue must require authentication');
  const catalogue = await get(origin, '/v1/templates', { Authorization: 'Bearer ' + token });
  assert.deepEqual(await catalogue.json(), { templates: [] });
}

async function withController(directory, check) {
  const adminTokenFile = join(directory, 'admin.token');
  await run(process.execPath, [cli, 'init', directory], { cwd: directory });
  const { startController } = await import(pathToFileURL(join(built, 'main.js')));
  const controller = await startController({
    listen: { host: loopback, port: 0 },
    statePath: join(directory, 'controller.sqlite3'),
    adminTokenFile,
    enrollmentTokenFile: join(directory, 'enrollment.token'),
    controllerId: randomUUID(),
  });
  try {
    await check('http://' + loopback + ':' + controller.address.port, (await readFile(adminTokenFile, 'utf8')).trim());
  } finally { await controller.close(); }
}

const smokeService = directory => withController(directory, probeController);

export async function probeDashboard(origin) {
  assert.deepEqual(await (await get(origin, '/healthz')).json(), { ok: true });
  const index = await get(origin, '/');
  assert.match(index.headers.get('content-type') ?? '', /^text\/html\b/);
  const html = await index.text();
  assert.match(html, /id="root"/);
  assert.match(html, /src="\/app\.js"/);
  const bundle = await get(origin, '/app.js');
  assert.match(bundle.headers.get('content-type') ?? '', /javascript/);
  assert.ok((await bundle.text()).trim(), 'The dashboard bundle must contain JavaScript');
}

async function smokeFoundation() {
  const directory = join(root, 'dashboard', 'foundation');
  const { preview } = await import(pathToFileURL(join(directory, 'node_modules/vite/dist/node/index.js')));
  const server = await preview({ root: directory, configFile: false, preview: { host: loopback, port: 0 } });
  try {
    const origin = 'http://' + loopback + ':' + server.httpServer.address().port;
    const html = await (await get(origin, '/')).text();
    const scripts = [...html.matchAll(/<script [^>]*src="(\/assets\/[^"]+\.js)"/g)];
    assert.ok(scripts.length, 'No built Foundation entry point');
    for (const [, path] of scripts) {
      const response = await get(origin, path);
      assert.match(response.headers.get('content-type') ?? '', /javascript/);
      assert.ok((await response.text()).trim());
    }
  } finally { await server.close(); }
}

async function smokeWeb(directory) {
  await withController(directory, async (orchestratorUrl, token) => {
    const { startDashboard } = await import(pathToFileURL(join(built, 'dashboard.js')));
    const dashboard = await startDashboard({ listen: { host: loopback, port: 0 }, orchestratorUrl, allowHttp: true });
    try {
      const origin = 'http://' + loopback + ':' + dashboard.address.port;
      await probeDashboard(origin);
      const catalogue = await get(origin, '/api/v1/templates', { Authorization: 'Bearer ' + token });
      assert.deepEqual(await catalogue.json(), { templates: [] });
    } finally { await dashboard.close(); }
  });
}

export async function smokeLibrary(directory, source = join(root, 'sdk', 'typescript')) {
  const cache = join(directory, 'npm-cache');
  const npm = (args, cwd) => run('npm', [
    ...args, '--ignore-scripts', '--offline', '--no-audit', '--no-fund',
    '--cache', cache, '--userconfig', join(directory, 'empty.npmrc'), '--globalconfig', join(directory, 'empty-global.npmrc'),
  ], { cwd });
  const [packed] = JSON.parse(await npm(['pack', '--json', '--pack-destination', directory], source));
  assert.equal(packed.name, '@canaveral/sdk');
  assert.match(packed.filename, /^canaveral-sdk-[^/\\]+\.tgz$/);
  await writeFile(join(directory, 'package.json'), '{"name":"ci-sdk-consumer","private":true,"type":"module"}\n');
  await npm(['install', '--no-package-lock', './' + packed.filename], directory);
  await run(process.execPath, ['--input-type=module', '--eval', `
    import assert from 'node:assert/strict';
    import { retryDelay } from '@canaveral/sdk';
    const wait = retryDelay(0);
    assert.ok(Number.isInteger(wait) && wait >= 188 && wait <= 313, 'Unexpected initial retry delay');
  `], { cwd: directory });
}

const imageProbe = `
  const { readFileSync } = require('node:fs');
  const { get } = require('node:https');
  function probe(path, token) {
    return new Promise((resolve, reject) => {
      const request = get('https://127.0.0.1:8765' + path, {
        ca: readFileSync('/run/tls/server.crt'),
        headers: token ? { Authorization: 'Bearer ' + token } : {},
        signal: AbortSignal.timeout(3000),
      }, async response => {
        try {
          const chunks = [];
          for await (const chunk of response) chunks.push(chunk);
          resolve([response.statusCode, JSON.parse(Buffer.concat(chunks).toString())]);
        } catch (error) { reject(error); }
      });
      request.once('error', reject);
    });
  }
  (async () => {
    try {
      const token = readFileSync('/run/credentials/admin.token', 'utf8').trim();
      console.log(JSON.stringify([
        await probe('/healthz'),
        ...(process.argv[1] === 'ready' ? [] : [
          await probe('/v1/templates'),
          await probe('/v1/templates', token),
        ]),
      ]));
    } catch (error) {
      if (['ECONNREFUSED', 'ENOENT'].includes(error.code)) console.log('null');
      else throw error;
    }
  })().catch(() => { console.error('Container HTTPS probe failed.'); process.exitCode = 1; });
`;

async function createTlsFixture(directory) {
  const key = join(directory, 'server.key');
  const cert = join(directory, 'server.crt');
  await run('openssl', ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
    '-subj', '/CN=canaveral-ci', '-addext', 'subjectAltName=IP:127.0.0.1', '-keyout', key, '-out', cert]);
  // The host scratch parent stays private. The isolated container runs as UID 10001.
  await Promise.all([chmod(directory, 0o755), chmod(key, 0o644), chmod(cert, 0o644)]);
}

export async function smokeImage(directory, image, {
  docker = args => run('docker', ['--host', 'unix:///var/run/docker.sock', ...args], { timeout: 15_000 }),
  tls = createTlsFixture,
  signal,
} = {}) {
  assert.match(image, /^[a-zA-Z0-9][a-zA-Z0-9._:/@-]*$/, 'Supply a locally loaded image reference');
  const [candidate] = JSON.parse(await docker(['image', 'inspect', image]));
  const { Id: id, Config: { Entrypoint: entrypoint, Cmd: command } } = candidate;
  assert.match(id, /^sha256:[a-f0-9]{64}$/);
  assert.ok(entrypoint?.length && command?.[0] === 'serve', 'Expected the orchestrator image');
  const certificates = join(directory, 'tls');
  await mkdir(certificates);
  await tls(certificates);
  signal?.throwIfAborted();
  const name = 'canaveral-ci-smoke-' + randomUUID();
  try {
    await docker(['create', '--pull', 'never', '--network', 'none', '--name', name,
      '--cap-drop', 'ALL', '--security-opt', 'no-new-privileges:true',
      '--tmpfs', '/data:uid=10001,gid=10001,mode=0700',
      '--tmpfs', '/run/credentials:uid=10001,gid=10001,mode=0700',
      '--mount', 'type=bind,source=' + certificates + ',target=/run/tls,readonly',
      '--entrypoint', '/bin/sh', id, '-ec',
      'node /app/coordination/dist/src/cli.js init /run/credentials && exec "$@"', '--', ...entrypoint, ...command]);
    signal?.throwIfAborted();
    await docker(['start', name]);
    const deadline = performance.now() + 30_000;
    const probe = async phase => JSON.parse(await docker(['exec', name, 'node', '-e', imageProbe, phase]));
    for (;;) {
      signal?.throwIfAborted();
      const health = await probe('ready');
      if (health !== null) {
        assert.deepEqual(health, [[200, { ok: true }]]);
        break;
      }
      assert.ok(performance.now() < deadline, 'Orchestrator never became ready');
      await delay(250, undefined, { signal });
    }
    const [health, denied, catalogue] = await probe('check') ?? [];
    assert.deepEqual(health, [200, { ok: true }]);
    assert.equal(denied?.[0], 401);
    assert.deepEqual(catalogue, [200, { templates: [] }]);
  } finally {
    try { await docker(['rm', '--force', name]); }
    catch (error) {
      if (!error.stderr?.includes('No such container: ' + name)) throw error;
    }
  }
}

async function main(args, signal) {
  const [check, image, ...extra] = args;
  const checks = { cli: smokeCli, service: smokeService, web: smokeWeb, foundation: smokeFoundation, library: smokeLibrary };
  if (check === '--help' && args.length === 1) { console.log(usage); return; }
  if (check === 'image' && image && !extra.length) await inScratch(directory => smokeImage(directory, image, { signal }));
  else if (Object.hasOwn(checks, check) && args.length === 1) await inScratch(checks[check]);
  else throw new Error(usage);
  signal.throwIfAborted();
  console.log('Canaveral CI smoke passed (' + check + ').');
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  process.env.NODE_ENV = 'production';
  for (const key of Object.keys(process.env)) if (key.startsWith('CANAVERAL_')) delete process.env[key];
  const abort = new AbortController();
  const interrupted = signal => abort.abort(new Error('Canaveral CI smoke interrupted by ' + signal + '.'));
  // Give in-flight checks a chance to release temporary resources when CI cancels.
  process.once('SIGINT', interrupted);
  process.once('SIGTERM', interrupted);
  try { await main(process.argv.slice(2), abort.signal); }
  catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
