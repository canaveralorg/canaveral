import test from 'node:test';
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { promisify } from 'node:util';

const root = fileURLToPath(new URL('../../', import.meta.url));
const built = join(root, 'coordination', 'dist', 'src');
const cli = join(built, 'cli.js');
const loopback = '127.0.0.1';
const exec = promisify(execFile);

// Child processes use explicit fixture configuration and a small environment.
const env = Object.fromEntries(['PATH', 'SystemRoot', 'TEMP', 'TMP', 'TMPDIR', 'USERPROFILE', 'HOME']
  .filter(key => process.env[key] !== undefined).map(key => [key, process.env[key]]));
env.NODE_ENV = 'production';

async function run(command, args, { timeout = 30_000, ...options } = {}) {
  const { stdout } = await exec(command, args, { env, timeout, killSignal: 'SIGKILL', ...options });
  return stdout.trim();
}

async function scratch(t) {
  const directory = await mkdtemp(join(tmpdir(), 'canaveral-ci-smoke-'));
  t.after(() => rm(directory, { recursive: true, force: true }));
  return directory;
}

test('service CLI validates a template', async t => {
  const directory = await scratch(t);
  const fixture = join(directory, 'template.json');
  const template = { id: 'ci-server', revision: '1', os: 'linux', arch: 'amd64', mode: 'headless',
    minimum: { cpu: 1, memoryMiB: 1024, diskGiB: 4 } };
  await writeFile(fixture, JSON.stringify(template));
  const result = JSON.parse(await run(process.execPath, [cli, 'template', 'validate', fixture], { cwd: directory }));
  assert.deepEqual(result, { ...template, defaults: template.minimum, memoryStepMiB: 1 });
});

async function get(origin, path, headers) {
  const response = await fetch(origin + path, { headers, redirect: 'error', signal: AbortSignal.timeout(5_000) });
  assert.equal(response.status, 200, 'GET ' + path + ' must return 200');
  return response;
}

async function probeController(origin, token) {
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

test('service serves the protected catalogue', async t => withController(await scratch(t), probeController));

async function probeDashboard(origin) {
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

test('foundation serves its entry scripts', async () => {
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
});

test('web serves the dashboard and proxies the catalogue', async t => {
  await withController(await scratch(t), async (orchestratorUrl, token) => {
    const { startDashboard } = await import(pathToFileURL(join(built, 'dashboard.js')));
    const dashboard = await startDashboard({ listen: { host: loopback, port: 0 }, orchestratorUrl, allowHttp: true });
    try {
      const origin = 'http://' + loopback + ':' + dashboard.address.port;
      await probeDashboard(origin);
      const catalogue = await get(origin, '/api/v1/templates', { Authorization: 'Bearer ' + token });
      assert.deepEqual(await catalogue.json(), { templates: [] });
    } finally { await dashboard.close(); }
  });
});

test('library installs in a clean consumer', async t => {
  const directory = await scratch(t);
  const source = join(root, 'sdk', 'typescript');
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
});

// Only the queue's disposable Compose project supplies this fixture.
test('deployment serves the catalogue through both release images', async () => {
  const { COMPOSE_PROJECT_NAME, COMPOSE_FILE, CANAVERAL_TLS_DIRECTORY } = process.env;
  assert.match(COMPOSE_PROJECT_NAME ?? '', /^canaveral-ci-\d+-\d+$/);
  const token = (await exec('docker', ['compose', 'exec', '-T', 'orchestrator', 'cat', '/run/credentials/admin.token'], {
    cwd: root, env: { ...env, COMPOSE_PROJECT_NAME, COMPOSE_FILE, CANAVERAL_TLS_DIRECTORY },
  })).stdout.trim();
  await probeController('https://127.0.0.1:8765', token);
  const dashboard = 'http://127.0.0.1:8766';
  await probeDashboard(dashboard);
  const response = await get(dashboard, '/api/v1/templates', { Authorization: 'Bearer ' + token });
  assert.deepEqual(await response.json(), { templates: [] });
});
