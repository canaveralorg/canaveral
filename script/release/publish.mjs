/**
 * Publish a verified release directory to a destination without rebuilding
 * it. A run creates a draft, uploads what is missing and publishes only once
 * every asset matches SHA256SUMS, so a run that stopped part way converges
 * when it is repeated. See docs/core/releasing.md.
 *
 * A destination has five methods:
 * - `find(tag)` resolves to `{ state: 'absent' }` or `{ state: 'draft' |
 *   'published', id, commit, assets: [{ name, size, sha256 }] }`, where
 *   `commit` is what the release targets when it has no tag yet;
 * - `createDraft(tag, { name, body, prerelease, commit })` resolves to a
 *   draft as `find` describes it, targeting `commit`;
 * - `tagCommit(tag)` resolves to the commit the tag points at, or null when
 *   the destination has no such tag;
 * - `upload(release, { name, bytes })` adds one asset and is idempotent: the
 *   same bytes under the same name do nothing, other bytes are refused;
 * - `publish(release, expected)` makes the draft public, only when its assets
 *   are exactly `expected`, a map of name to SHA-256.
 */
import { createHash, randomUUID } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, readdirSync, renameSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { DETACHED_ASSETS, SUMS } from './assets.mjs';
import { verifyRelease } from './package.mjs';

const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');
const NAME = /^[A-Za-z0-9][A-Za-z0-9._-]*$/;
const TAG = /^v[0-9A-Za-z.-]+$/;

/** Refuse a destination whose assets differ from `expected` in any name or digest. */
export function checkAssets(assets, expected) {
  const found = new Map(assets.map(asset => [asset.name, asset.sha256]));
  const missing = [...expected.keys()].filter(name => !found.has(name));
  const extra = [...found.keys()].filter(name => !expected.has(name));
  const changed = [...expected].filter(([name, digest]) => found.has(name) && found.get(name) !== digest).map(([name]) => name);
  const problems = [
    missing.length && `missing ${missing.join(', ')}`,
    extra.length && `not in the release: ${extra.join(', ')}`,
    changed.length && `different bytes: ${changed.join(', ')}`,
  ].filter(Boolean);
  if (problems.length) throw new Error(`The release assets do not match ${SUMS}: ${problems.join('; ')}.`);
}

function sameOrRefuse(existing, name, bytes) {
  if (!existing) return false;
  if (existing.sha256 !== sha256(bytes) || existing.size !== bytes.length) throw new Error(`The release already has a different ${name}. Delete the draft asset by hand if it is damaged.`);
  return true;
}

/** A local directory of releases, `<root>/<tag>/assets/<name>`, for tests and dry runs. */
export class DirectoryDestination {
  constructor(root) { this.root = root; }

  #meta(tag) { return join(this.root, tag, 'release.state.json'); }

  async find(tag) {
    if (!TAG.test(tag)) throw new Error(`Invalid tag ${tag}.`);
    if (!existsSync(this.#meta(tag))) return { state: 'absent' };
    const meta = JSON.parse(readFileSync(this.#meta(tag), 'utf8'));
    const directory = join(this.root, tag, 'assets');
    const assets = readdirSync(directory).filter(name => NAME.test(name)).sort().map(name => {
      const bytes = readFileSync(join(directory, name));
      return { name, size: bytes.length, sha256: sha256(bytes) };
    });
    return { state: meta.state, id: tag, tag, name: meta.name, prerelease: meta.prerelease, commit: meta.commit, assets };
  }

  /** A directory has no tags of its own; the release records its commit instead. */
  async tagCommit(tag) {
    if (!TAG.test(tag)) throw new Error(`Invalid tag ${tag}.`);
    return null;
  }

  async createDraft(tag, { name, body = '', prerelease, commit }) {
    if ((await this.find(tag)).state !== 'absent') throw new Error(`Release ${tag} exists already.`);
    mkdirSync(join(this.root, tag, 'assets'), { recursive: true });
    writeFileSync(join(this.root, tag, 'notes.md'), body);
    this.#write(tag, { state: 'draft', name, prerelease, ...(commit ? { commit } : {}) });
    return this.find(tag);
  }

  #write(tag, meta) {
    const temporary = `${this.#meta(tag)}.${randomUUID()}`;
    writeFileSync(temporary, JSON.stringify(meta, null, 2) + '\n');
    renameSync(temporary, this.#meta(tag));
  }

  async upload(release, { name, bytes }) {
    if (release.state !== 'draft') throw new Error(`Release ${release.tag} is ${release.state}; only a draft takes assets.`);
    if (!NAME.test(name)) throw new Error(`Invalid asset name ${name}.`);
    const current = await this.find(release.tag);
    if (sameOrRefuse(current.assets.find(asset => asset.name === name), name, bytes)) return { uploaded: false };
    // Write then rename, so a stopped upload leaves no partial asset.
    const path = join(this.root, release.tag, 'assets', name), temporary = join(this.root, release.tag, `.${name}.${randomUUID()}`);
    writeFileSync(temporary, bytes, { flag: 'wx' });
    renameSync(temporary, path);
    return { uploaded: true };
  }

  async publish(release, expected) {
    const current = await this.find(release.tag);
    if (current.state === 'published') return checkAssets(current.assets, expected);
    checkAssets(current.assets, expected);
    const meta = JSON.parse(readFileSync(this.#meta(release.tag), 'utf8'));
    this.#write(release.tag, { ...meta, state: 'published' });
  }
}

/**
 * GitHub releases through the REST API. `fetch` is the WHATWG fetch; the
 * token needs contents: write on the repository.
 */
export class GitHubDestination {
  constructor({ repository, token, fetch = globalThis.fetch, api = 'https://api.github.com', uploads = 'https://uploads.github.com' }) {
    if (!/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(repository ?? '')) throw new Error(`Repository ${repository} is not owner/name.`);
    if (!token) throw new Error('A GitHub token is required.');
    Object.assign(this, { repository, token, fetch, api, uploads });
  }

  async #request(method, url, { body, headers = {}, expect = [200] } = {}) {
    const response = await this.fetch(url, {
      method,
      headers: { accept: 'application/vnd.github+json', authorization: `Bearer ${this.token}`, 'x-github-api-version': '2022-11-28', 'user-agent': 'canaveral-release', ...headers },
      body,
    });
    if (!expect.includes(response.status)) throw new Error(`GitHub answered ${method} ${url.split('?')[0]} with ${response.status}: ${(await response.text()).slice(0, 500)}`);
    return response;
  }

  async #json(method, path, options = {}) {
    const response = await this.#request(method, `${this.api}/repos/${this.repository}${path}`, { ...options, ...(options.json ? { body: JSON.stringify(options.json), headers: { 'content-type': 'application/json' } } : {}) });
    return response.status === 204 || response.status === 404 ? null : response.json();
  }

  async #pages(path) {
    const items = [];
    for (let page = 1; ; page++) {
      const batch = await this.#json('GET', `${path}${path.includes('?') ? '&' : '?'}per_page=100&page=${page}`);
      items.push(...batch);
      if (batch.length < 100) return items;
    }
  }

  /** An asset as `find` lists it. GitHub reports `sha256:` digests; older assets are downloaded and hashed. */
  async #asset(asset) {
    let digest = /^sha256:([0-9a-f]{64})$/.exec(asset.digest ?? '')?.[1];
    if (!digest) {
      const response = await this.#request('GET', asset.url, { headers: { accept: 'application/octet-stream' } });
      digest = sha256(Buffer.from(await response.arrayBuffer()));
    }
    return { id: asset.id, name: asset.name, size: asset.size, sha256: digest };
  }

  async #describe(release) {
    const all = await this.#pages(`/releases/${release.id}/assets`);
    // An upload that stopped part way leaves an asset that is not `uploaded`.
    const broken = all.filter(asset => asset.state !== 'uploaded');
    const assets = [];
    for (const asset of all.filter(asset => asset.state === 'uploaded')) assets.push(await this.#asset(asset));
    return { state: release.draft ? 'draft' : 'published', id: release.id, tag: release.tag_name, name: release.name, prerelease: release.prerelease, commit: release.target_commitish, assets: assets.sort((a, b) => a.name < b.name ? -1 : 1), broken: broken.map(asset => ({ id: asset.id, name: asset.name })) };
  }

  async find(tag) {
    if (!TAG.test(tag)) throw new Error(`Invalid tag ${tag}.`);
    // The tag lookup sees published releases only; drafts are found in the list.
    const published = await this.#json('GET', `/releases/tags/${encodeURIComponent(tag)}`, { expect: [200, 404] });
    const release = published ?? (await this.#pages('/releases')).find(item => item.tag_name === tag);
    return release ? this.#describe(release) : { state: 'absent' };
  }

  /** The commit `tag` points at, following an annotated tag to its commit; null when there is no such tag. */
  async tagCommit(tag) {
    if (!TAG.test(tag)) throw new Error(`Invalid tag ${tag}.`);
    let object = (await this.#json('GET', `/git/ref/tags/${encodeURIComponent(tag)}`, { expect: [200, 404] }))?.object;
    for (let depth = 0; object?.type === 'tag' && depth < 8; depth++) object = (await this.#json('GET', `/git/tags/${object.sha}`)).object;
    if (!object) return null;
    if (object.type !== 'commit') throw new Error(`Tag ${tag} points at a ${object.type}, not a commit.`);
    return object.sha;
  }

  /** The draft targets `commit`, so publishing it before the tag exists creates the tag there and not at the default branch. */
  async createDraft(tag, { name, body = '', prerelease, commit }) {
    const release = await this.#json('POST', '/releases', { expect: [201], json: { tag_name: tag, ...(commit ? { target_commitish: commit } : {}), name, body, draft: true, prerelease } });
    return this.#describe(release);
  }

  async upload(release, { name, bytes }) {
    if (release.state !== 'draft') throw new Error(`Release ${release.tag} is ${release.state}; only a draft takes assets.`);
    const current = await this.#describe(await this.#json('GET', `/releases/${release.id}`));
    for (const asset of current.broken.filter(asset => asset.name === name)) await this.#json('DELETE', `/releases/assets/${asset.id}`, { expect: [204] });
    if (sameOrRefuse(current.assets.find(asset => asset.name === name), name, bytes)) return { uploaded: false };
    const url = `${this.uploads}/repos/${this.repository}/releases/${release.id}/assets?name=${encodeURIComponent(name)}`;
    const response = await this.#request('POST', url, { body: bytes, headers: { 'content-type': 'application/octet-stream', 'content-length': String(bytes.length) }, expect: [201] });
    const asset = await this.#asset(await response.json());
    if (asset.sha256 !== sha256(bytes)) throw new Error(`GitHub stored ${name} with a different digest.`);
    return { uploaded: true };
  }

  async publish(release, expected) {
    const current = await this.#describe(await this.#json('GET', `/releases/${release.id}`));
    checkAssets(current.assets, expected);
    if (current.broken.length) throw new Error(`The release has unfinished uploads: ${current.broken.map(asset => asset.name).join(', ')}.`);
    if (current.state === 'published') return;
    await this.#json('PATCH', `/releases/${release.id}`, { json: { draft: false } });
  }
}

/**
 * Publish the verified release in `assets` to `destination` under its tag.
 * Resolves to `{ tag, state, uploaded }`, where `state` is what the run found
 * and `uploaded` the names it added.
 */
export async function publishRelease({ assets, destination, notes = '', allowTestData = false }) {
  const release = verifyRelease({ directory: assets, allowTestData });
  // Every release is signed: nothing starts without the signature beside SHA256SUMS.
  const unsigned = DETACHED_ASSETS.filter(name => !existsSync(join(assets, name)));
  if (unsigned.length) throw new Error(`The release directory has no ${unsigned.join(', ')}. Sign ${SUMS} before publishing.`);
  const tag = `v${release.version}`;
  const sums = readFileSync(join(assets, SUMS));
  const expected = new Map(sums.toString('latin1').trimEnd().split('\n').map(line => line.split('  ')).map(([digest, name]) => [name, digest]));
  expected.set(SUMS, sha256(sums));
  for (const name of DETACHED_ASSETS) expected.set(name, sha256(readFileSync(join(assets, name))));

  // The tag must name the commit the verified assets were built from.
  const checkTag = async () => {
    const tagged = await destination.tagCommit(tag);
    if (tagged !== null && tagged !== release.commit) throw new Error(`Tag ${tag} points at commit ${tagged}, but this release is of commit ${release.commit}.`);
  };
  await checkTag();
  let found = await destination.find(tag);
  const state = found.state;
  if (state === 'published') {
    // A published release is never changed; a repeated run only confirms it.
    checkAssets(found.assets, expected);
    return { tag, state, uploaded: [] };
  }
  if (state === 'absent') found = await destination.createDraft(tag, { name: `Canaveral ${release.version}`, body: notes, prerelease: release.version.includes('-rc.'), commit: release.commit });
  // A draft that targets another commit would publish its tag there.
  else if (found.commit !== undefined && found.commit !== release.commit) throw new Error(`The draft for ${tag} targets ${found.commit}, but this release is of commit ${release.commit}.`);
  const uploaded = [];
  // SHA256SUMS and then its signature go last, so a draft that lists either has every file they cover.
  const covered = [...expected.keys()].filter(name => name !== SUMS && !DETACHED_ASSETS.includes(name)).sort();
  for (const name of [...covered, SUMS, ...DETACHED_ASSETS]) {
    if ((await destination.upload(found, { name, bytes: readFileSync(join(assets, name)) })).uploaded) uploaded.push(name);
  }
  // The tag may have been pushed while the files were uploading.
  await checkTag();
  await destination.publish(found, expected);
  return { tag, state, uploaded };
}
