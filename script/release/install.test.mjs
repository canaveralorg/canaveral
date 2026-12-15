import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { promisify } from 'node:util';
import { pack } from './archive.mjs';
import { EXTRA_ASSETS, archiveName, archiveRoot } from './assets.mjs';
import { ROOT } from './package.mjs';

const SCRIPT = join(ROOT, EXTRA_ASSETS['install.sh']);
const run = promisify(execFile);
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');

/**
 * A releases server with one release per version. Each archive's canaverald is
 * a script that records how the installer called it.
 */
async function fixture(t, { versions = ['0.10.0-rc.1', '0.10.0'], latest = '0.10.0', target = 'linux-x86_64', tamper, unlisted } = {}) {
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-install-test-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const marker = join(directory, 'installed'), files = new Map();
  for (const version of versions) {
    const daemon = Buffer.from(`#!/bin/sh\nprintf '%s %s\\n' "${version}" "$*" > '${marker}'\n`);
    const archive = pack([{ name: `${archiveRoot(version, target)}/canaverald`, mode: 0o755, bytes: daemon }]);
    const name = archiveName(version, target);
    const sums = unlisted ? '' : `${sha256(tamper ? Buffer.from('other') : archive)}  ${name}\n`;
    files.set(`/download/v${version}/${name}`, archive);
    files.set(`/download/v${version}/SHA256SUMS`, Buffer.from(`${'0'.repeat(64)}  release.json\n${sums}`));
  }
  const requests = [];
  const server = createServer((request, response) => {
    requests.push(`${request.method} ${request.url}`);
    if (request.url === '/latest') {
      response.writeHead(302, { location: `/tag/v${latest}` }).end();
    } else if (request.url.startsWith('/tag/')) {
      response.writeHead(200).end();
    } else if (files.has(request.url)) {
      response.writeHead(200).end(files.get(request.url));
    } else {
      response.writeHead(404).end();
    }
  });
  await new Promise(done => server.listen(0, '127.0.0.1', done));
  t.after(() => server.close());
  // uname reports the system the test chooses.
  const bin = join(directory, 'bin');
  mkdirSync(bin);
  const [system, machine] = { 'linux-x86_64': ['Linux', 'x86_64'], 'linux-arm64': ['Linux', 'aarch64'], 'macos-arm64': ['Darwin', 'arm64'] }[target];
  const uname = (s, m) => {
    writeFileSync(join(bin, 'uname'), `#!/bin/sh\ncase "$1" in -s) echo ${s} ;; -m) echo ${m} ;; *) exit 2 ;; esac\n`);
    chmodSync(join(bin, 'uname'), 0o755);
  };
  uname(system, machine);
  const install = (...args) => run('sh', [SCRIPT, ...args], {
    env: { ...process.env, PATH: `${bin}:${process.env.PATH}`, CANAVERAL_RELEASES_URL: `http://127.0.0.1:${server.address().port}`, CANAVERAL_SUDO: '' },
  });
  const installed = () => existsSync(marker) ? readFileSync(marker, 'utf8') : null;
  return { install, installed, requests, uname };
}

test('the install script installs the version asked for after checking it', async t => {
  const { install, installed, requests } = await fixture(t);
  const { stdout } = await install('--version', '0.10.0-rc.1');
  assert.equal(installed(), '0.10.0-rc.1 install\n');
  assert.match(stdout, /Downloading Canaveral 0\.10\.0-rc\.1 for linux-x86_64/);
  assert.deepEqual(requests, ['GET /download/v0.10.0-rc.1/SHA256SUMS', `GET /download/v0.10.0-rc.1/${archiveName('0.10.0-rc.1', 'linux-x86_64')}`]);
});

test('the install script resolves the latest release without --version', async t => {
  const { install, installed, requests } = await fixture(t, { target: 'linux-arm64' });
  await install();
  assert.equal(installed(), '0.10.0 install\n');
  assert.equal(requests[0], 'HEAD /latest');
  assert.ok(requests.includes(`GET /download/v0.10.0/${archiveName('0.10.0', 'linux-arm64')}`));
});

test('the install script maps macOS on Apple silicon to its archive', async t => {
  const { install, installed } = await fixture(t, { target: 'macos-arm64' });
  await install('--version=0.10.0');
  assert.equal(installed(), '0.10.0 install\n');
});

test('the install script refuses an archive that does not match SHA256SUMS', async t => {
  const tampered = await fixture(t, { tamper: true });
  await assert.rejects(tampered.install('--version', '0.10.0'), /does not match SHA256SUMS/);
  assert.equal(tampered.installed(), null);
  const unlisted = await fixture(t, { unlisted: true });
  await assert.rejects(unlisted.install('--version', '0.10.0'), /lists canaveral-0\.10\.0-linux-x86_64\.tar\.gz 0 times/);
  assert.equal(unlisted.installed(), null);
});

test('the install script refuses other systems, processors and versions', async t => {
  const { install, installed, uname } = await fixture(t);
  for (const [system, machine, message] of [['Darwin', 'x86_64', /no release for Darwin on x86_64/], ['FreeBSD', 'amd64', /no release for FreeBSD/], ['Linux', 'riscv64', /no release for riscv64 processors/]]) {
    uname(system, machine);
    await assert.rejects(install('--version', '0.10.0'), message);
  }
  uname('Linux', 'x86_64');
  for (const version of ['0.10', '0.10.0+1', '0.10.0-beta.1', 'v0.10.0', '0.10.0\n0.9.0']) {
    await assert.rejects(install('--version', version), /is not X\.Y\.Z or X\.Y\.Z-rc\.N/);
  }
  await assert.rejects(install('--version', '0.11.0'), /Could not download SHA256SUMS/);
  await assert.rejects(install('--channel', 'beta'), /Unknown argument --channel/);
  assert.equal(installed(), null);
});

test('the install script embeds no version and keeps to POSIX sh', () => {
  const text = readFileSync(SCRIPT, 'utf8');
  assert.ok(text.startsWith('#!/bin/sh\n'));
  assert.doesNotMatch(text, /\d+\.\d+\.\d+-rc\.\d|0\.10\.0/);
  // POSIX sh: no bash arrays, [[ tests or local.
  assert.doesNotMatch(text, /\[\[|\blocal\b|\bdeclare\b|=\(/);
});
