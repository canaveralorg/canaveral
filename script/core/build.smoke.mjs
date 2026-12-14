// Smoke tests of built JavaScript products. validate.yaml builds each product
// first and selects one test by the product name that starts its title.
import test from 'node:test';
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { promisify } from 'node:util';

const root = fileURLToPath(new URL('../../', import.meta.url));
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

async function get(origin, path, headers) {
  const response = await fetch(origin + path, { headers, redirect: 'error', signal: AbortSignal.timeout(5_000) });
  assert.equal(response.status, 200, 'GET ' + path + ' must return 200');
  return response;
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
