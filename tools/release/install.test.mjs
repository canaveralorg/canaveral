import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmodSync, existsSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, readlinkSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { delimiter, join } from 'node:path';
import test from 'node:test';
import { promisify } from 'node:util';
import { pack } from './archive.mjs';
import { EXTRA_ASSETS, archiveName, archiveRoot } from './assets.mjs';
import { ROOT } from './package.mjs';

const SCRIPT = join(ROOT, EXTRA_ASSETS['install.sh']);
const run = promisify(execFile);
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');

const IDENTITY = version => `https://github.com/seventwo-studio/canaveral/.github/workflows/release.yaml@refs/tags/v${version}`;
const ISSUER = 'https://token.actions.githubusercontent.com';

/**
 * A stand-in for cosign verify-blob. The fixture's bundle holds the identity
 * that signed it, or "bad" for a signature that does not verify; the stub
 * checks the arguments the way cosign does and logs every call.
 */
const COSIGN = log => `#!/bin/sh
printf '%s\\n' "$*" >> '${log}'
[ "$1" = verify-blob ] || exit 2
shift
bundle= identity= issuer= blob=
while [ $# -gt 0 ]; do
  case $1 in
    --bundle) bundle=$2; shift 2 ;;
    --certificate-identity) identity=$2; shift 2 ;;
    --certificate-oidc-issuer) issuer=$2; shift 2 ;;
    -*) echo "unexpected flag $1" >&2; exit 2 ;;
    *) blob=$1; shift ;;
  esac
done
[ -f "$blob" ] && [ -f "$bundle" ] || { echo 'missing blob or bundle' >&2; exit 2; }
case $blob in */SHA256SUMS) ;; *) echo "signed blob is $blob" >&2; exit 2 ;; esac
signer=$(cat "$bundle")
[ "$signer" != bad ] || { echo 'Error: invalid signature when validating ASN.1 encoded signature' >&2; exit 1; }
[ "$issuer" = ${ISSUER} ] && [ "$signer" = "$identity" ] || { echo 'Error: none of the expected identities matched' >&2; exit 1; }
echo 'Verified OK' >&2
`;

/** PATH without any directory that holds a real cosign, so the stub is the only one. */
const pathWithout = name => (process.env.PATH ?? '').split(delimiter).filter(directory => directory && !existsSync(join(directory, name))).join(delimiter);

/**
 * A releases server with one release per version. Each archive's canaverald is
 * a script that records how the installer called it, and its canaveral a
 * script that prints its version, the name it was run as and its arguments.
 * The CLI goes to a fresh prefix inside the test directory. Each release is signed by
 * `signer(version)`, the release workflow at its tag unless a test says
 * otherwise; `cosign: false` leaves cosign off PATH.
 */
async function fixture(t, { versions = ['0.10.0-rc.1', '0.10.0'], latest = '0.10.0', target = 'linux-x86_64', tamper, unlisted, signer = IDENTITY, cosign = true, cli = true } = {}) {
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-install-test-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const marker = join(directory, 'installed'), files = new Map();
  for (const version of versions) {
    const daemon = Buffer.from(`#!/bin/sh\nprintf '%s %s\\n' "${version}" "$*" > '${marker}'\n`);
    const client = Buffer.from(`#!/bin/sh\nprintf '%s %s %s\\n' "${version}" "$(basename "$0")" "$*"\n`);
    const archive = pack([
      { name: `${archiveRoot(version, target)}/canaverald`, mode: 0o755, bytes: daemon },
      ...cli ? [{ name: `${archiveRoot(version, target)}/canaveral`, mode: 0o755, bytes: client }] : [],
    ]);
    const name = archiveName(version, target);
    const sums = unlisted ? '' : `${sha256(tamper ? Buffer.from('other') : archive)}  ${name}\n`;
    files.set(`/download/v${version}/${name}`, archive);
    files.set(`/download/v${version}/SHA256SUMS`, Buffer.from(`${'0'.repeat(64)}  release.json\n${sums}`));
    files.set(`/download/v${version}/SHA256SUMS.sigstore.json`, Buffer.from(signer(version)));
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
  const cosignLog = join(directory, 'cosign.log');
  if (cosign) {
    writeFileSync(join(bin, 'cosign'), COSIGN(cosignLog));
    chmodSync(join(bin, 'cosign'), 0o755);
  }
  // sudo records that it ran and runs the command.
  writeFileSync(join(bin, 'sudo'), `#!/bin/sh\necho "sudo $1" >> '${join(directory, 'sudo.log')}'\nexec "$@"\n`);
  chmodSync(join(bin, 'sudo'), 0o755);
  const prefix = join(directory, 'prefix');
  const environment = { ...process.env, PATH: `${bin}${delimiter}${pathWithout('cosign')}`, CANAVERAL_RELEASES_URL: `http://127.0.0.1:${server.address().port}`, CANAVERAL_SUDO: '', CANAVERAL_PREFIX: prefix };
  const install = (...args) => run('sh', [SCRIPT, ...args], { env: environment });
  /** Run with sudo from PATH, as a user who is not root does. */
  const installWithSudo = (...args) => {
    const { CANAVERAL_SUDO, ...env } = environment;
    return run('sh', [SCRIPT, ...args], { env });
  };
  const installed = () => existsSync(marker) ? readFileSync(marker, 'utf8') : null;
  const read = name => existsSync(join(directory, name)) ? readFileSync(join(directory, name), 'utf8') : '';
  return { install, installWithSudo, installed, requests, uname, prefix, directory, cosignCalls: () => read('cosign.log').split('\n').filter(Boolean), sudoCalls: () => read('sudo.log').split('\n').filter(Boolean) };
}

test('the install script installs the version asked for after checking it', async t => {
  const { install, installed, requests } = await fixture(t);
  const { stdout } = await install('--version', '0.10.0-rc.1');
  assert.equal(installed(), '0.10.0-rc.1 install\n');
  assert.match(stdout, /Downloading Canaveral 0\.10\.0-rc\.1 for linux-x86_64/);
  assert.deepEqual(requests, ['GET /download/v0.10.0-rc.1/SHA256SUMS', 'GET /download/v0.10.0-rc.1/SHA256SUMS.sigstore.json', `GET /download/v0.10.0-rc.1/${archiveName('0.10.0-rc.1', 'linux-x86_64')}`]);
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
  // POSIX sh: no bash arrays, [[ tests, local or declare (the default prefix /usr/local is a path).
  assert.doesNotMatch(text, /\[\[|^\s*(local|declare)\b|[;&|]\s*(local|declare)\b|=\(/m);
});

test('the install script checks the signature as the release workflow at the tag before installing', async t => {
  const { installWithSudo, installed, cosignCalls, sudoCalls } = await fixture(t);
  const { stdout } = await installWithSudo('--version', '0.10.0');
  assert.equal(installed(), '0.10.0 install\n');
  assert.match(stdout, /signed by the release workflow at tag v0\.10\.0/);
  const [call, ...rest] = cosignCalls();
  assert.deepEqual(rest, []);
  assert.match(call, new RegExp(`^verify-blob --bundle \\S+/SHA256SUMS\\.sigstore\\.json --certificate-identity ${IDENTITY('0.10.0').replaceAll('.', '\\.')} --certificate-oidc-issuer ${ISSUER.replaceAll('.', '\\.')} \\S+/SHA256SUMS$`));
  // Every change runs through sudo: the daemon installer and each CLI step.
  const calls = sudoCalls();
  assert.equal(calls[0], 'sudo id');
  assert.match(calls[1], /^sudo \S+\/canaveral-0\.10\.0-linux-x86_64\/canaverald$/);
  assert.deepEqual(calls.slice(2), ['sudo mkdir', 'sudo chmod', 'sudo rm', 'sudo cp', 'sudo chmod', 'sudo mv', 'sudo ln', 'sudo ln']);
});

test('the install script refuses a bad signature and another signing identity', async t => {
  const bad = await fixture(t, { signer: () => 'bad' });
  await assert.rejects(bad.install('--version', '0.10.0'), /signature over SHA256SUMS of release 0\.10\.0 does not verify/);
  assert.equal(bad.installed(), null);
  // A bundle signed by the workflow on main, as a dispatch of release.yaml makes, or at another tag.
  for (const signer of [() => 'https://github.com/seventwo-studio/canaveral/.github/workflows/release.yaml@refs/heads/main', () => IDENTITY('0.10.0-rc.1'), () => 'https://github.com/someone/canaveral/.github/workflows/release.yaml@refs/tags/v0.10.0']) {
    const other = await fixture(t, { signer });
    await assert.rejects(other.install('--version', '0.10.0'), /none of the expected identities matched[\s\S]*does not verify as the release workflow of seventwo-studio\/canaveral at tag v0\.10\.0/);
    assert.equal(other.installed(), null);
    assert.equal(other.cosignCalls().length, 1);
  }
});

test('the install script needs cosign unless --checksum-only is given', async t => {
  const missing = await fixture(t, { cosign: false });
  await assert.rejects(missing.install('--version', '0.10.0'), /cosign is required to check the release signature[\s\S]*--checksum-only/);
  assert.equal(missing.installed(), null);
  assert.deepEqual(missing.requests, []);
  const { stderr } = await missing.install('--version', '0.10.0', '--checksum-only');
  assert.match(stderr, /warning: --checksum-only skips the signature\. The checksums prove the download is intact, not who made it\./);
  assert.equal(missing.installed(), '0.10.0 install\n');
  assert.ok(!missing.requests.some(request => request.includes('sigstore')));
  // The checksum still holds without the signature.
  const tampered = await fixture(t, { cosign: false, tamper: true });
  await assert.rejects(tampered.install('--checksum-only', '--version', '0.10.0'), /does not match SHA256SUMS/);
});

/** What the CLI prefix holds: each path with its kind, a link's target or a file's text. */
function cliFiles(prefix) {
  const found = {};
  const walk = path => {
    for (const name of readdirSync(path)) {
      const child = join(path, name), stat = lstatSync(child), key = child.slice(prefix.length + 1);
      if (stat.isSymbolicLink()) found[key] = `-> ${readlinkSync(child)}`;
      else if (stat.isDirectory()) { found[key] = `dir ${(stat.mode & 0o777).toString(8)}`; walk(child); }
      else found[key] = `file ${(stat.mode & 0o777).toString(8)} ${readFileSync(child, 'utf8')}`;
    }
  };
  if (existsSync(prefix)) walk(prefix);
  return found;
}

const installedCli = (prefix, version) => ({
  bin: 'dir 755',
  'bin/canaveral': `-> ${prefix}/lib/canaveral-cli/canaveral`,
  'bin/cvl': `-> ${prefix}/lib/canaveral-cli/canaveral`,
  lib: 'dir 755',
  'lib/canaveral-cli': 'dir 755',
  'lib/canaveral-cli/canaveral': `file 755 #!/bin/sh\nprintf '%s %s %s\\n' "${version}" "$(basename "$0")" "$*"\n`,
});

test('the install script installs the CLI with cvl as its short form', async t => {
  const { install, installed, prefix } = await fixture(t);
  const { stdout } = await install('--version', '0.10.0-rc.1');
  assert.equal(installed(), '0.10.0-rc.1 install\n');
  assert.deepEqual(cliFiles(prefix), installedCli(prefix, '0.10.0-rc.1'));
  assert.match(stdout, new RegExp(`Installed the Canaveral CLI as ${prefix}/bin/canaveral, with the short form ${prefix}/bin/cvl\\.`));
  // Both names run the one real binary, which sees the name it was run as.
  const cvl = await run(join(prefix, 'bin', 'cvl'), ['--help']);
  assert.equal(cvl.stdout, '0.10.0-rc.1 cvl --help\n');
  const canaveral = await run(join(prefix, 'bin', 'canaveral'), ['--version']);
  assert.equal(canaveral.stdout, '0.10.0-rc.1 canaveral --version\n');
});

test('the install script reinstalls and upgrades the CLI in place', async t => {
  const { install, installed, prefix } = await fixture(t);
  await install('--version', '0.10.0-rc.1');
  const link = lstatSync(join(prefix, 'bin', 'cvl'));
  // A rerun of the same release changes nothing.
  await install('--version', '0.10.0-rc.1');
  assert.deepEqual(cliFiles(prefix), installedCli(prefix, '0.10.0-rc.1'));
  // An upgrade replaces the binary and keeps the links.
  await install('--version', '0.10.0');
  assert.equal(installed(), '0.10.0 install\n');
  assert.deepEqual(cliFiles(prefix), installedCli(prefix, '0.10.0'));
  assert.equal(lstatSync(join(prefix, 'bin', 'cvl')).ino, link.ino);
  assert.equal((await run(join(prefix, 'bin', 'cvl'), [])).stdout, '0.10.0 cvl \n');
  // A staged copy that an interrupted run left behind is replaced.
  writeFileSync(join(prefix, 'lib', 'canaveral-cli', '.canaveral.new'), 'partial');
  await install('--version', '0.10.0');
  assert.deepEqual(cliFiles(prefix), installedCli(prefix, '0.10.0'));
});

test('the install script removes only the CLI it installed', async t => {
  const { install, installed, prefix } = await fixture(t);
  await install('--version', '0.10.0');
  writeFileSync(join(prefix, 'bin', 'other'), 'kept');
  const { stdout } = await install('--uninstall-cli');
  assert.match(stdout, /Removed the Canaveral CLI from .*canaverald uninstall removes it\./);
  assert.deepEqual(cliFiles(prefix), { bin: 'dir 755', 'bin/other': 'file 644 kept', lib: 'dir 755' });
  // The service stays, and a second removal changes nothing.
  assert.equal(installed(), '0.10.0 install\n');
  await install('--uninstall-cli');
  assert.deepEqual(cliFiles(prefix), { bin: 'dir 755', 'bin/other': 'file 644 kept', lib: 'dir 755' });
  // Removal leaves a cvl that is not ours and still removes the rest.
  await install('--version', '0.10.0');
  rmSync(join(prefix, 'bin', 'cvl'));
  writeFileSync(join(prefix, 'bin', 'cvl'), 'another cvl');
  const { stderr } = await install('--uninstall-cli', `--prefix=${prefix}/`);
  assert.match(stderr, /leaving .*\/bin\/cvl, which this script did not install/);
  assert.deepEqual(cliFiles(prefix), { bin: 'dir 755', 'bin/cvl': 'file 644 another cvl', 'bin/other': 'file 644 kept', lib: 'dir 755' });
});

test('the install script refuses a CLI path it did not install before any change', async t => {
  const cases = {
    'a cvl command': prefix => writeFileSync(join(prefix, 'bin', 'cvl'), 'another cvl'),
    'a canaveral binary': prefix => writeFileSync(join(prefix, 'bin', 'canaveral'), 'copied from the archive'),
    'a cvl link elsewhere': prefix => symlinkSync('/usr/bin/true', join(prefix, 'bin', 'cvl')),
    'a canaveral link to a relative path': prefix => symlinkSync('../lib/canaveral-cli/canaveral', join(prefix, 'bin', 'canaveral')),
    'another file in the CLI directory': prefix => { mkdirSync(join(prefix, 'lib', 'canaveral-cli'), { recursive: true }); writeFileSync(join(prefix, 'lib', 'canaveral-cli', 'notes'), ''); },
    'a writable CLI directory': prefix => { mkdirSync(join(prefix, 'lib', 'canaveral-cli'), { recursive: true }); chmodSync(join(prefix, 'lib', 'canaveral-cli'), 0o777); },
    'a CLI directory that is a link': prefix => { mkdirSync(join(prefix, 'lib'), { recursive: true }); symlinkSync(prefix, join(prefix, 'lib', 'canaveral-cli')); },
    'a directory as the binary': prefix => mkdirSync(join(prefix, 'lib', 'canaveral-cli', 'canaveral'), { recursive: true }),
  };
  for (const [what, arrange] of Object.entries(cases)) {
    const { install, installed, requests, prefix } = await fixture(t);
    mkdirSync(join(prefix, 'bin'), { recursive: true });
    arrange(prefix);
    const before = cliFiles(prefix);
    await assert.rejects(install('--version', '0.10.0'), /exists and was not installed by this script\. Remove it or choose another --prefix\. Nothing was changed\./, what);
    assert.equal(installed(), null, what);
    assert.deepEqual(requests, [], what);
    assert.deepEqual(cliFiles(prefix), before, what);
  }
  const { install, installed, prefix } = await fixture(t);
  mkdirSync(prefix);
  writeFileSync(join(prefix, 'bin'), '');
  await assert.rejects(install('--version', '0.10.0'), /bin is not a directory\. Nothing was changed\./);
  assert.equal(installed(), null);
});

test('the install script checks its CLI arguments and the archive', async t => {
  const { install, installed } = await fixture(t);
  for (const [args, message] of [
    [['--version', '0.10.0', '--prefix', 'relative/dir'], /The prefix relative\/dir is not an absolute directory/],
    [['--version', '0.10.0', '--prefix=/'], /The prefix must not be \//],
    [['--version', '0.10.0', '--prefix', '/tmp/a\nb'], /must not contain a newline/],
    [['--version', '0.10.0', '--prefix'], /--prefix needs a value/],
    [['--uninstall-cli', '--version', '0.10.0'], /--uninstall-cli takes no --version or --checksum-only/],
    [['--checksum-only', '--uninstall-cli'], /--uninstall-cli takes no --version or --checksum-only/],
  ]) {
    await assert.rejects(install(...args), message);
  }
  assert.equal(installed(), null);
  const missing = await fixture(t, { cli: false });
  await assert.rejects(missing.install('--version', '0.10.0'), /holds no canaveral\./);
  assert.equal(missing.installed(), null);
});
