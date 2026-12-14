import assert from 'node:assert/strict';
import { mkdir, stat, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { join } from 'node:path';
import test from 'node:test';
import { inScratch, probeController, probeDashboard, smokeImage, smokeLibrary } from './ci-smoke.mjs';

async function withServer(handler, check) {
  const server = createServer(handler);
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  try { await check('http://127.0.0.1:' + server.address().port); }
  finally { await new Promise(resolve => server.close(resolve)); }
}

test('controller smoke requires a protected and usable catalogue', async () => {
  let open = false;
  await withServer((request, response) => {
    response.setHeader('content-type', 'application/json');
    if (request.url === '/healthz') response.end('{"ok":true}');
    else if (request.url === '/v1/templates' && (open || request.headers.authorization === 'Bearer fixture')) {
      response.end('{"templates":[]}');
    } else {
      response.writeHead(401);
      response.end('{}');
    }
  }, async origin => {
    await probeController(origin, 'fixture');
    open = true;
    await assert.rejects(probeController(origin, 'fixture'), /must require authentication/);
  });
});

test('dashboard smoke checks the actual JavaScript response', async () => {
  let type = 'text/javascript';
  await withServer((request, response) => {
    if (request.url === '/healthz') response.end('{"ok":true}');
    else if (request.url === '/') {
      response.setHeader('content-type', 'text/html');
      response.end('<div id="root"></div><script src="/app.js"></script>');
    } else {
      response.setHeader('content-type', type);
      response.end('console.log("fixture");');
    }
  }, async origin => {
    await probeDashboard(origin);
    type = 'text/html';
    await assert.rejects(probeDashboard(origin), /javascript/);
  });
});

test('the SDK must work after npm pack and offline install into a fresh consumer', async () => {
  let consumer;
  await inScratch(async source => {
    await mkdir(join(source, 'dist'));
    await writeFile(join(source, 'package.json'), JSON.stringify({
      name: '@canaveral/sdk', version: '0.1.0', type: 'module', exports: './dist/index.js', files: ['dist'],
    }));
    const entry = join(source, 'dist', 'index.js');
    await writeFile(entry, 'export const retryDelay = () => 250;');
    await inScratch(async directory => {
      consumer = directory;
      await smokeLibrary(directory, source);
    });
    await assert.rejects(stat(consumer), { code: 'ENOENT' });

    await writeFile(entry, "export { retryDelay } from './missing.js';");
    await assert.rejects(inScratch(directory => smokeLibrary(directory, source)), /ERR_MODULE_NOT_FOUND/);
  });
});

const image = 'canaveral-ci:test';
const id = 'sha256:' + 'a'.repeat(64);
const command = ['serve', '--bind', '0.0.0.0'];
const entrypoint = ['node', '/app/coordination/dist/src/cli.js'];
const healthy = [200, { ok: true }];

for (const status of [200, 500]) {
  test('image smoke removes its isolated container after a ' + status + ' catalogue response', async () => {
    const calls = [];
    let name;
    const docker = async args => {
      calls.push(args[0]);
      switch (args[0]) {
        case 'image': return JSON.stringify([{ Id: id, Config: { Entrypoint: entrypoint, Cmd: command } }]);
        case 'create':
          name = args[args.indexOf('--name') + 1];
          assert.match(name, /^canaveral-ci-smoke-/);
          assert.deepEqual(args.slice(1, 5), ['--pull', 'never', '--network', 'none']);
          assert.ok(args.includes(id));
          assert.ok(!args.includes('--publish'));
          assert.deepEqual(args.slice(-entrypoint.length - command.length), [...entrypoint, ...command]);
          return '';
        case 'start':
          assert.equal(args[1], name);
          return '';
        case 'exec':
          assert.equal(args[1], name);
          return JSON.stringify(args.at(-1) === 'ready' ? [healthy] : [healthy, [401, {}], [status, { templates: [] }]]);
        case 'rm':
          assert.deepEqual(args, ['rm', '--force', name]);
          return '';
        default: assert.fail('Unexpected Docker command');
      }
    };
    const check = () => inScratch(directory => smokeImage(directory, image, { docker, tls: async () => {} }));
    if (status === 200) await check();
    else await assert.rejects(check, { code: 'ERR_ASSERTION' });
    assert.deepEqual(calls, ['image', 'create', 'start', 'exec', 'exec', 'rm']);
  });
}
