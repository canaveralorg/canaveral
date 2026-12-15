import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { SIGNATURE, SUMS, TARGETS } from './assets.mjs';
import { ROOT, packageRelease } from './package.mjs';
import { DirectoryDestination, GitHubDestination, checkAssets, publishRelease } from './publish.mjs';
import { writePlaceholderBuild } from './test_data.mjs';

const VERSION = '0.10.0-rc.1', TAG = 'v0.10.0-rc.1', COMMIT = 'c'.repeat(40), MAIN = 'd'.repeat(40);
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');

function temporary(t) {
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-publish-test-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  return directory;
}

/** A packaged test-data release directory, with a stand-in for the Sigstore bundle the sign job writes. */
function release(t, { signed = true } = {}) {
  const root = temporary(t), builds = join(root, 'builds');
  for (const target of Object.keys(TARGETS)) writePlaceholderBuild({ builds, target, version: VERSION, commit: COMMIT, stateFormat: { schema: 50, raft: 47, snapshot: 'CNVSNP42' } });
  packageRelease({
    builds, output: join(root, 'assets'), version: VERSION, commit: COMMIT, candidateRun: 'publish-1', allowTestData: true, root: ROOT,
    closureOf: () => ({ roots: {}, packages: new Map() }), stdNotices: () => ({ version: '1.99.1', bytes: Buffer.from('notices\n') }),
  });
  if (signed) writeFileSync(join(root, 'assets', SIGNATURE), '{"mediaType":"application/vnd.dev.sigstore.bundle.v0.3+json"}\n');
  return join(root, 'assets');
}

const files = assets => readdirSync(assets).sort();

/**
 * GitHub's releases API in memory: drafts are missing from the tag lookup,
 * assets carry `sha256:` digests unless `digests` is false, and `failUpload`
 * makes the named upload stop part way, leaving an unfinished asset.
 */
function github({ digests = true } = {}) {
  const releases = [], requests = [], drafts = [];
  // Git tags by name: `{ type: 'commit' | 'tag', sha }`, and annotated tag objects by SHA.
  const tags = new Map(), annotated = new Map();
  let next = 1;
  const state = { failUpload: null, uploads: 0 };
  const json = (status, value) => new Response(value === undefined ? null : JSON.stringify(value), { status, headers: { 'content-type': 'application/json' } });
  const view = release => ({ id: release.id, tag_name: release.tag, name: release.name, body: release.body, draft: release.draft, prerelease: release.prerelease, target_commitish: release.target });
  const assetView = asset => ({ id: asset.id, name: asset.name, size: asset.bytes.length, state: asset.state, url: `https://api.github.com/repos/o/r/releases/assets/${asset.id}`, ...(digests ? { digest: `sha256:${sha256(asset.bytes)}` } : {}) });
  const fetch = async (url, { method = 'GET', headers, body } = {}) => {
    requests.push(`${method} ${url.replace(/[?&]per_page=100&page=\d+/, '')}`);
    assert.equal(headers.authorization, 'Bearer secret');
    const { pathname, searchParams } = new URL(url);
    const byId = id => releases.find(item => item.id === Number(id));
    let match;
    if (url.startsWith('https://uploads.github.com/') && (match = /^\/repos\/o\/r\/releases\/(\d+)\/assets$/.exec(pathname)) && method === 'POST') {
      const release = byId(match[1]), name = searchParams.get('name');
      if (release.assets.some(asset => asset.name === name)) return json(422, { message: 'already_exists' });
      const asset = { id: next++, name, bytes: Buffer.from(body), state: 'uploaded' };
      release.assets.push(asset);
      state.uploads++;
      if (state.failUpload === name) {
        state.failUpload = null;
        Object.assign(asset, { state: 'starter', bytes: Buffer.from(body).subarray(0, 3) });
        return json(502, { message: 'Bad gateway' });
      }
      return json(201, assetView(asset));
    }
    if ((match = /^\/repos\/o\/r\/releases\/tags\/(.+)$/.exec(pathname))) {
      const release = releases.find(item => item.tag === decodeURIComponent(match[1]) && !item.draft);
      return release ? json(200, view(release)) : json(404, { message: 'Not Found' });
    }
    if (pathname === '/repos/o/r/releases' && method === 'GET') {
      const page = Number(searchParams.get('page'));
      return json(200, releases.slice((page - 1) * 100, page * 100).map(view));
    }
    if (pathname === '/repos/o/r/releases' && method === 'POST') {
      const request = JSON.parse(body);
      drafts.push(request);
      // GitHub targets the default branch when the request names no commit.
      const release = { id: next++, tag: request.tag_name, name: request.name, body: request.body, draft: request.draft, prerelease: request.prerelease, target: request.target_commitish ?? 'main', assets: [] };
      releases.push(release);
      return json(201, view(release));
    }
    if ((match = /^\/repos\/o\/r\/releases\/(\d+)\/assets$/.exec(pathname))) return json(200, byId(match[1]).assets.slice((Number(searchParams.get('page')) - 1) * 100).slice(0, 100).map(assetView));
    if ((match = /^\/repos\/o\/r\/releases\/assets\/(\d+)$/.exec(pathname))) {
      const release = releases.find(item => item.assets.some(asset => asset.id === Number(match[1])));
      const asset = release.assets.find(item => item.id === Number(match[1]));
      if (method === 'DELETE') {
        release.assets.splice(release.assets.indexOf(asset), 1);
        return new Response(null, { status: 204 });
      }
      assert.equal(headers.accept, 'application/octet-stream');
      return new Response(asset.bytes, { status: 200 });
    }
    if ((match = /^\/repos\/o\/r\/releases\/(\d+)$/.exec(pathname))) {
      const release = byId(match[1]);
      if (method === 'PATCH') {
        Object.assign(release, JSON.parse(body));
        // Publishing a release whose tag is absent creates the tag at its target; `main` stands for the default branch head.
        if (!release.draft && !tags.has(release.tag)) tags.set(release.tag, { type: 'commit', sha: release.target === 'main' ? MAIN : release.target });
      }
      return json(200, view(release));
    }
    if ((match = /^\/repos\/o\/r\/git\/ref\/tags\/(.+)$/.exec(pathname))) {
      const object = tags.get(decodeURIComponent(match[1]));
      return object ? json(200, { ref: `refs/tags/${decodeURIComponent(match[1])}`, object }) : json(404, { message: 'Not Found' });
    }
    if ((match = /^\/repos\/o\/r\/git\/tags\/([0-9a-f]{40})$/.exec(pathname)) && annotated.has(match[1])) return json(200, { sha: match[1], object: annotated.get(match[1]) });
    return json(404, { message: 'Not Found' });
  };
  return { fetch, releases, requests, drafts, tags, annotated, state, destination: new GitHubDestination({ repository: 'o/r', token: 'secret', fetch }) };
}

test('the directory destination publishes once and a repeat changes nothing', async t => {
  const assets = release(t), root = temporary(t), destination = new DirectoryDestination(root);
  const first = await publishRelease({ assets, destination, notes: 'Notes\n', allowTestData: true });
  assert.equal(first.tag, TAG);
  assert.equal(first.state, 'absent');
  assert.deepEqual([...first.uploaded].sort(), files(assets));
  // SHA256SUMS and then its signature go last.
  assert.deepEqual(first.uploaded.slice(-2), [SUMS, SIGNATURE]);
  const found = await destination.find(TAG);
  assert.equal(found.state, 'published');
  assert.equal(found.prerelease, true);
  for (const name of files(assets)) assert.ok(readFileSync(join(root, TAG, 'assets', name)).equals(readFileSync(join(assets, name))), name);
  assert.deepEqual(await publishRelease({ assets, destination, allowTestData: true }), { tag: TAG, state: 'published', uploaded: [] });
  // A published release is never changed.
  await assert.rejects(destination.upload(found, { name: 'extra.txt', bytes: Buffer.from('x') }), /only a draft takes assets/);
  writeFileSync(join(root, TAG, 'assets', 'install.sh'), '#!/bin/sh\n');
  await assert.rejects(publishRelease({ assets, destination, allowTestData: true }), /different bytes: install\.sh/);
});

test('a stopped run converges and a different asset is refused', async t => {
  const assets = release(t), root = temporary(t), destination = new DirectoryDestination(root);
  // A first run made the draft and uploaded two files before it stopped.
  const draft = await destination.createDraft(TAG, { name: `Canaveral ${VERSION}`, prerelease: true });
  for (const name of files(assets).slice(0, 2)) await destination.upload(draft, { name, bytes: readFileSync(join(assets, name)) });
  const result = await publishRelease({ assets, destination, allowTestData: true });
  assert.equal(result.state, 'draft');
  assert.deepEqual([...result.uploaded].sort(), files(assets).slice(2));
  assert.equal((await destination.find(TAG)).state, 'published');

  const other = new DirectoryDestination(temporary(t));
  const second = await other.createDraft(TAG, { name: 'x', prerelease: true });
  await other.upload(second, { name: 'install.sh', bytes: Buffer.from('#!/bin/sh\nexit 1\n') });
  await assert.rejects(publishRelease({ assets, destination: other, allowTestData: true }), /already has a different install\.sh/);
  assert.equal((await other.find(TAG)).state, 'draft');
  // A draft with a file the release does not list is not published.
  const third = new DirectoryDestination(temporary(t));
  const extra = await third.createDraft(TAG, { name: 'x', prerelease: true });
  await third.upload(extra, { name: 'notes.txt', bytes: Buffer.from('stray\n') });
  await assert.rejects(publishRelease({ assets, destination: third, allowTestData: true }), /not in the release: notes\.txt/);
  assert.equal((await third.find(TAG)).state, 'draft');
});

test('the publisher refuses test data and an unverified directory', async t => {
  const assets = release(t), destination = new DirectoryDestination(temporary(t));
  await assert.rejects(publishRelease({ assets, destination }), /test data/);
  writeFileSync(join(assets, 'install.sh'), '#!/bin/sh\n');
  await assert.rejects(publishRelease({ assets, destination, allowTestData: true }), /install\.sh does not match SHA256SUMS/);
  assert.equal((await destination.find(TAG)).state, 'absent');
});

test('the GitHub destination drafts, uploads and publishes through the REST API', async t => {
  const assets = release(t), fake = github();
  const result = await publishRelease({ assets, destination: fake.destination, notes: 'Notes\n', allowTestData: true });
  assert.equal(result.state, 'absent');
  assert.equal(fake.releases.length, 1);
  const [stored] = fake.releases;
  assert.deepEqual({ tag: stored.tag, draft: stored.draft, prerelease: stored.prerelease, name: stored.name, body: stored.body }, { tag: TAG, draft: false, prerelease: true, name: `Canaveral ${VERSION}`, body: 'Notes\n' });
  assert.deepEqual(stored.assets.map(asset => asset.name).sort(), files(assets));
  for (const asset of stored.assets) assert.ok(asset.bytes.equals(readFileSync(join(assets, asset.name))), asset.name);
  assert.ok(fake.requests.includes(`POST https://api.github.com/repos/o/r/releases`));
  assert.ok(fake.requests.some(request => request.startsWith(`POST https://uploads.github.com/repos/o/r/releases/${stored.id}/assets?name=`)));
  assert.equal(fake.requests.at(-1), `PATCH https://api.github.com/repos/o/r/releases/${stored.id}`);
  // The draft targets the verified commit, so the tag GitHub creates on publishing is that commit and not the default branch head.
  assert.equal(fake.drafts.length, 1);
  assert.equal(fake.drafts[0].target_commitish, COMMIT);
  assert.deepEqual(fake.tags.get(TAG), { type: 'commit', sha: COMMIT });
  // A repeat finds the published release and only reads.
  const before = fake.requests.length;
  assert.deepEqual(await publishRelease({ assets, destination: fake.destination, allowTestData: true }), { tag: TAG, state: 'published', uploaded: [] });
  assert.ok(fake.requests.slice(before).every(request => request.startsWith('GET ')));
});

test('a GitHub upload that stopped part way is replaced on the next run', async t => {
  const assets = release(t), fake = github({ digests: false });
  // The publisher uploads SHA256SUMS and then its signature last.
  const order = files(assets).filter(name => name !== SUMS && name !== SIGNATURE).concat(SUMS, SIGNATURE), failing = order[3];
  fake.state.failUpload = failing;
  await assert.rejects(publishRelease({ assets, destination: fake.destination, allowTestData: true }), /502/);
  assert.equal(fake.releases[0].draft, true);
  assert.equal(fake.releases[0].assets.find(asset => asset.name === failing).state, 'starter');
  // The draft is found through the release list, the unfinished asset deleted and uploaded again.
  const result = await publishRelease({ assets, destination: fake.destination, allowTestData: true });
  assert.equal(result.state, 'draft');
  assert.deepEqual(result.uploaded, order.slice(3));
  assert.equal(fake.releases.length, 1);
  assert.equal(fake.releases[0].draft, false);
  assert.ok(fake.releases[0].assets.every(asset => asset.state === 'uploaded' && asset.bytes.equals(readFileSync(join(assets, asset.name)))));
  assert.ok(fake.requests.some(request => request.startsWith('DELETE https://api.github.com/repos/o/r/releases/assets/')));
  // Without digests, existing assets were downloaded to compare them.
  assert.ok(fake.requests.some(request => /^GET https:\/\/api\.github\.com\/repos\/o\/r\/releases\/assets\/\d+$/.test(request)));
});

test('the GitHub destination refuses a draft asset with other bytes', async t => {
  const assets = release(t), fake = github();
  const draft = await fake.destination.createDraft(TAG, { name: 'x', prerelease: true, commit: COMMIT });
  await fake.destination.upload(draft, { name: SUMS, bytes: Buffer.from('not the sums\n') });
  await assert.rejects(publishRelease({ assets, destination: fake.destination, allowTestData: true }), /already has a different SHA256SUMS/);
  assert.equal(fake.releases[0].draft, true);
  assert.throws(() => new GitHubDestination({ repository: 'o/r', fetch: fake.fetch }), /token is required/);
  assert.throws(() => new GitHubDestination({ repository: 'nope', token: 't' }), /not owner\/name/);
});

test('asset sets are compared by name and digest', () => {
  const expected = new Map([['a', '1'], ['b', '2']]);
  checkAssets([{ name: 'a', sha256: '1' }, { name: 'b', sha256: '2' }], expected);
  assert.throws(() => checkAssets([{ name: 'a', sha256: '1' }], expected), /missing b/);
  assert.throws(() => checkAssets([{ name: 'a', sha256: '1' }, { name: 'b', sha256: '3' }], expected), /different bytes: b/);
  assert.throws(() => checkAssets([{ name: 'a', sha256: '1' }, { name: 'b', sha256: '2' }, { name: 'c', sha256: '4' }], expected), /not in the release: c/);
});

test('the publish command writes to a directory and refuses test data for GitHub', t => {
  const assets = release(t), root = temporary(t);
  const cli = args => execFileSync(process.execPath, [join(ROOT, 'script/release/cli.mjs'), 'publish', ...args], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], env: { ...process.env, GITHUB_TOKEN: '' } });
  assert.match(cli(['--assets', assets, '--destination', 'dir', '--root', root, '--allow-test-data']), new RegExp(`Published release ${TAG} after uploading ${files(assets).length} assets`));
  assert.match(cli(['--assets', assets, '--destination', 'dir', '--root', root, '--allow-test-data']), /was published already/);
  assert.throws(() => cli(['--assets', assets, '--destination', 'github', '--repository', 'o/r', '--allow-test-data']), /works with --destination dir only/);
  assert.throws(() => cli(['--assets', assets, '--destination', 'ftp']), /Unknown destination ftp/);
});

test('the publisher refuses a tag or a draft at another commit', async t => {
  const assets = release(t);
  // A lightweight tag at another commit: nothing is drafted or uploaded.
  const moved = github();
  moved.tags.set(TAG, { type: 'commit', sha: MAIN });
  await assert.rejects(publishRelease({ assets, destination: moved.destination, allowTestData: true }), /Tag v0\.10\.0-rc\.1 points at commit d{40}, but this release is of commit c{40}/);
  assert.equal(moved.releases.length, 0);
  // An annotated tag is followed to its commit.
  const annotated = github(), object = 'a'.repeat(40);
  annotated.tags.set(TAG, { type: 'tag', sha: object });
  annotated.annotated.set(object, { type: 'commit', sha: MAIN });
  await assert.rejects(publishRelease({ assets, destination: annotated.destination, allowTestData: true }), /points at commit d{40}/);
  annotated.annotated.set(object, { type: 'commit', sha: COMMIT });
  assert.equal((await publishRelease({ assets, destination: annotated.destination, allowTestData: true })).state, 'absent');
  assert.equal(annotated.releases[0].draft, false);
  // A tag pushed at another commit while the files upload stops the run before publishing.
  const late = github();
  const fetch = late.fetch;
  late.destination.fetch = async (url, options) => {
    if (options?.method === 'POST' && url.startsWith('https://uploads.github.com/')) late.tags.set(TAG, { type: 'commit', sha: MAIN });
    return fetch(url, options);
  };
  await assert.rejects(publishRelease({ assets, destination: late.destination, allowTestData: true }), /points at commit d{40}/);
  assert.equal(late.releases[0].draft, true);
  // A draft made by hand against the default branch is not published.
  const manual = github();
  await manual.destination.fetch('https://api.github.com/repos/o/r/releases', { method: 'POST', headers: { authorization: 'Bearer secret' }, body: JSON.stringify({ tag_name: TAG, name: 'x', body: '', draft: true, prerelease: true }) });
  await assert.rejects(publishRelease({ assets, destination: manual.destination, allowTestData: true }), /The draft for v0\.10\.0-rc\.1 targets main, but this release is of commit c{40}/);
  assert.equal(manual.releases[0].draft, true);
  // The directory destination records the commit and refuses a draft of another.
  const root = temporary(t), directory = new DirectoryDestination(root);
  await directory.createDraft(TAG, { name: 'x', prerelease: true, commit: MAIN });
  await assert.rejects(publishRelease({ assets, destination: directory, allowTestData: true }), /targets d{40}/);
  const recorded = new DirectoryDestination(temporary(t));
  await publishRelease({ assets, destination: recorded, allowTestData: true });
  assert.equal((await recorded.find(TAG)).commit, COMMIT);
});

test('the publisher refuses to start without the signature', async t => {
  const assets = release(t, { signed: false }), root = temporary(t), destination = new DirectoryDestination(root);
  await assert.rejects(publishRelease({ assets, destination, allowTestData: true }), /has no SHA256SUMS\.sigstore\.json\. Sign SHA256SUMS before publishing/);
  assert.equal((await destination.find(TAG)).state, 'absent');
  const fake = github();
  await assert.rejects(publishRelease({ assets, destination: fake.destination, allowTestData: true }), /has no SHA256SUMS\.sigstore\.json/);
  assert.deepEqual(fake.requests, []);
});

test('a run that stopped between SHA256SUMS and its signature converges', async t => {
  const assets = release(t), fake = github();
  fake.state.failUpload = SIGNATURE;
  await assert.rejects(publishRelease({ assets, destination: fake.destination, allowTestData: true }), /502/);
  const [draft] = fake.releases;
  assert.equal(draft.draft, true);
  assert.ok(draft.assets.some(asset => asset.name === SUMS && asset.state === 'uploaded'));
  // The draft has SHA256SUMS but no finished signature, so it stays a draft.
  assert.notEqual(draft.assets.find(asset => asset.name === SIGNATURE)?.state, 'uploaded');
  const result = await publishRelease({ assets, destination: fake.destination, allowTestData: true });
  assert.equal(result.state, 'draft');
  assert.deepEqual(result.uploaded, [SIGNATURE]);
  assert.equal(fake.releases[0].draft, false);
  assert.deepEqual(fake.releases[0].assets.map(asset => asset.name).sort(), files(assets));
});
