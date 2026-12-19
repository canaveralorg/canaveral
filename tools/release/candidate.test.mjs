import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { TARGETS } from './assets.mjs';
import {
  BUILDERS, CANDIDATE_WORKFLOW, OPTIONAL_TRIALS, REQUIRED_TRIALS, TRIAL_RUNNERS, candidateRecord, checkCandidate, checkCandidateRecord, checkFrozenGoldens, checkPlan,
  outputLines, planCandidate, readMainVerification, resolvePreTag, resolveRelease, tagCommand, tagTrailers, writeCandidateRecord,
} from './candidate.mjs';
import { ROOT, packageRelease, verifyRelease } from './package.mjs';
import { writePlaceholderBuild } from './test-data.mjs';
import { workspaceVersion } from './version.mjs';

const WORKFLOW = readFileSync(join(ROOT, '.github/workflows/release-candidate.yaml'), 'utf8');
const RELEASE_WORKFLOW = readFileSync(join(ROOT, '.github/workflows/release.yaml'), 'utf8');
const COMMIT = 'c'.repeat(40), REPOSITORY = 'example/canaveral', RUN = '4242';
const FORMAT = { schema: 50, raft: 47, snapshot: 'CNVSNP42' };
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');

function workspace(t, version) {
  const root = mkdtempSync(join(tmpdir(), 'canaveral-candidate-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  writeFileSync(join(root, 'Cargo.toml'), `[workspace]\nmembers = []\n\n[workspace.package]\nversion = "${version}"\n`);
  return root;
}

test('a candidate plan needs an rc version that the workspace carries', t => {
  const root = workspace(t, '0.10.0-rc.2');
  const plan = planCandidate({ version: '0.10.0-rc.2', root });
  assert.equal(plan.tag, 'v0.10.0-rc.2');
  assert.deepEqual(plan.build.include.map(item => item.target), Object.keys(TARGETS));
  for (const item of plan.build.include) assert.equal(item.triple, TARGETS[item.target].triple);
  // Every target is trialled on a disposable hosted runner.
  assert.deepEqual(plan.trial.include, [{ target: 'linux-x86_64', runner: 'ubuntu-24.04' }, { target: 'linux-arm64', runner: 'ubuntu-24.04-arm' }, { target: 'macos-arm64', runner: 'macos-15' }]);
  assert.throws(() => planCandidate({ version: '0.10.0', root: workspace(t, '0.10.0') }), /A final release needs Developer ID signing of the macOS binaries; candidates \(-rc\.N\) may be ad-hoc signed\./);
  assert.throws(() => planCandidate({ version: '0.10.0-rc.1', root }), /does not match the workspace version 0\.10\.0-rc\.2/);
  assert.throws(() => planCandidate({ version: '0.10.0-rc.2+1', root }), /build metadata/);
  assert.equal(outputLines(plan).split('\n')[0], 'version=0.10.0-rc.2');
  assert.deepEqual(JSON.parse(/^build=(.*)$/m.exec(outputLines(plan))[1]), plan.build);
});

test('the candidate command checks this checkout before it reads GitHub', t => {
  const version = workspaceVersion(ROOT), output = join(workspace(t, version), 'output');
  const run = (...args) => execFileSync(process.execPath, [join(ROOT, 'tools/release/candidate.mjs'), ...args], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });
  assert.throws(() => run('plan', '--version', version), /Missing --ref/);
  assert.throws(() => run('publish'), /Usage/);
  // Without a signing flag, a final version fails planning even before the branch check.
  const refused = () => run('plan', '--version', version, '--ref', 'refs/heads/feature', '--commit', COMMIT, '--repository', REPOSITORY, '--github-output', output);
  assert.throws(refused, version.includes('-rc.') ? /built from refs\/heads\/main, not refs\/heads\/feature/ : /needs Developer ID signing/);
});

/** A fake GitHub API: `routes` maps a path to `[status, body]`; every request is recorded. */
function github(routes) {
  const requests = [];
  const fetch = async (url, { headers }) => {
    const path = url.replace('https://api.github.com', '');
    requests.push({ path, headers });
    const [status, body] = routes[path] ?? [404, { message: 'Not Found' }];
    return new Response(JSON.stringify(body), { status });
  };
  return { fetch, requests };
}

const RUNS_PATH = `/repos/${REPOSITORY}/actions/workflows/main.yaml/runs?branch=main&event=push&head_sha=${COMMIT}&per_page=100`;
const mainRun = (id, extra = {}) => ({ id, name: 'Verify main validation', head_sha: COMMIT, head_branch: 'main', event: 'push', status: 'completed', conclusion: 'success', run_attempt: 1, html_url: `https://github.com/${REPOSITORY}/actions/runs/${id}`, ...extra });

test('a candidate needs the latest main validation of its commit to have passed', async () => {
  const read = runs => readMainVerification({ repository: REPOSITORY, commit: COMMIT, token: 'token', fetch: github({ [RUNS_PATH]: [200, { workflow_runs: runs }] }).fetch });
  assert.deepEqual(await read([mainRun(7), mainRun(9, { run_attempt: 2 })]), { id: 9, attempt: 2, url: `https://github.com/${REPOSITORY}/actions/runs/9` });
  await assert.rejects(read([]), /No 'Verify main validation' run exists/);
  // A run of another workflow, branch or event does not count.
  await assert.rejects(read([mainRun(5, { name: 'Other' }), mainRun(6, { head_branch: 'feature' }), mainRun(8, { event: 'workflow_dispatch' })]), /No 'Verify main validation' run/);
  // The newest run decides, even when an older one passed.
  await assert.rejects(read([mainRun(7), mainRun(9, { conclusion: 'failure', run_attempt: 3 })]), /attempt 3, is completed with conclusion failure, not a success/);
  await assert.rejects(read([mainRun(9, { status: 'in_progress', conclusion: null })]), /is in_progress, not a success/);
  const fake = github({});
  await assert.rejects(readMainVerification({ repository: REPOSITORY, commit: COMMIT, token: 'secret', fetch: fake.fetch }), /answered 404/);
  assert.equal(fake.requests[0].headers.authorization, 'Bearer secret');
});

test('the plan refuses another branch, an existing or lower tag and a failed main', async t => {
  const root = workspace(t, '0.10.0-rc.2');
  const passed = async () => ({ url: 'https://example.invalid/run/1' });
  const plan = (overrides = {}) => checkPlan({ version: '0.10.0-rc.2', ref: 'refs/heads/main', commit: COMMIT, root, goldens: () => {}, listTags: async () => ['v0.9.0', 'v0.10.0-rc.1', 'nightly', 'vnext'], readVerification: passed, ...overrides });
  const planned = await plan();
  assert.equal(planned.commit, COMMIT);
  assert.equal(planned.validation_run, 'https://example.invalid/run/1');
  assert.deepEqual(outputLines(planned, ['version', 'commit', 'validation_run']).split('\n').slice(0, 3), ['version=0.10.0-rc.2', `commit=${COMMIT}`, 'validation_run=https://example.invalid/run/1']);
  let read = 0;
  const counted = async () => { read++; return ['v0.9.0']; };
  await assert.rejects(plan({ ref: 'refs/heads/feature', listTags: counted }), /built from refs\/heads\/main, not refs\/heads\/feature/);
  await assert.rejects(plan({ ref: 'refs/tags/v0.10.0-rc.2', listTags: counted }), /not refs\/tags/);
  await assert.rejects(plan({ commit: 'abc', listTags: counted }), /not a full SHA/);
  assert.equal(read, 0, 'the local checks run before any tag is read');
  await assert.rejects(plan({ listTags: async () => ['v0.10.0-rc.2'] }), /Tag v0\.10\.0-rc\.2 exists already/);
  await assert.rejects(plan({ listTags: async () => ['v0.10.0-rc.3'] }), /not above the existing tag v0\.10\.0-rc\.3/);
  await assert.rejects(plan({ listTags: async () => ['v0.10.0'] }), /not above the existing tag v0\.10\.0\.$/);
  await assert.rejects(plan({ readVerification: async () => { throw new Error('main failed'); } }), /main failed/);
  await assert.rejects(plan({ version: '0.10.0-rc.1' }), /does not match the workspace version/);
});

test('a final version is planned only once Developer ID signing is enabled', async t => {
  const root = workspace(t, '0.10.0');
  const plan = (macosSigning, overrides = {}) => checkPlan({ version: '0.10.0', ref: 'refs/heads/main', commit: COMMIT, root, macosSigning, goldens: () => {}, listTags: async () => ['v0.10.0-rc.2'], readVerification: async () => ({ url: 'https://example.invalid/run/1' }), ...overrides });
  for (const value of [undefined, '', 'disabled', 'Enabled']) {
    await assert.rejects(plan(value), { message: 'Version 0.10.0 is final. A final release needs Developer ID signing of the macOS binaries; candidates (-rc.N) may be ad-hoc signed.' });
  }
  const planned = await plan('enabled');
  assert.equal(planned.tag, 'v0.10.0');
  await assert.rejects(plan('enabled', { listTags: async () => ['v0.10.0'] }), /exists already/);
  // Candidates keep their ad-hoc signature whatever the variable says.
  const candidate = workspace(t, '0.10.1-rc.1');
  for (const value of [undefined, 'enabled']) assert.equal((await plan(value, { version: '0.10.1-rc.1', root: candidate })).tag, 'v0.10.1-rc.1');
  // The workflow passes the repository variable through the environment, never inline.
  assert.ok(WORKFLOW.includes('MACOS_SIGNING: ${{ vars.CANAVERAL_MACOS_SIGNING }}'));
  assert.ok(WORKFLOW.includes('--macos-signing "$MACOS_SIGNING"'));
  assert.doesNotMatch(WORKFLOW, /--macos-signing "?\$\{\{/);
});

function temporary(t) {
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-candidate-record-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  return directory;
}

/** A packaged test-data release made by candidate run `RUN`. */
function release(t, version = '0.10.0-rc.1') {
  const root = temporary(t), builds = join(root, 'builds');
  for (const target of Object.keys(TARGETS)) writePlaceholderBuild({ builds, target, version, commit: COMMIT, stateFormat: FORMAT });
  packageRelease({
    builds, output: join(root, 'assets'), version, commit: COMMIT, candidateRun: `${RUN}-1`, allowTestData: true, root: ROOT,
    closureOf: () => ({ roots: {}, packages: new Map() }), stdNotices: () => ({ version: '1.99.1', bytes: Buffer.from('notices\n') }),
  });
  const assets = join(root, 'assets');
  return { assets, release: verifyRelease({ directory: assets, allowTestData: true }), root };
}

/** Trial evidence as trial.mjs writes it. */
function evidence(packaged, target, extra = {}) {
  const archive = packaged.release.targets.find(item => `${item.os}-${item.arch}` === target).archive.sha256;
  const record = { schema_version: 1, target, version: packaged.release.version, commit: COMMIT, archive_sha256: archive, previous_version: null, steps: [], result: 'passed', ...extra };
  return { target, bytes: Buffer.from(JSON.stringify(record, null, 2) + '\n') };
}

test('the candidate record needs a passed trial of every required archive', t => {
  const packaged = release(t);
  const record = (trials, extra = {}) => candidateRecord({ assets: packaged.assets, trials, candidateRun: RUN, validationRun: 'https://example.invalid/run/1', allowTestData: true, ...extra });
  assert.deepEqual(REQUIRED_TRIALS, ['linux-x86_64', 'macos-arm64']);
  assert.deepEqual(OPTIONAL_TRIALS, ['linux-arm64']);
  const required = REQUIRED_TRIALS.map(target => evidence(packaged, target));
  const written = record(required);
  assert.equal(written.schema_version, 1);
  assert.equal(written.candidate_run, RUN);
  assert.equal(written.sums_sha256, sha256(readFileSync(join(packaged.assets, 'SHA256SUMS'))));
  assert.deepEqual(Object.keys(written.trials), Object.keys(TARGETS));
  // Linux arm64 without a trial is recorded as such.
  assert.deepEqual(written.trials['linux-arm64'], { status: 'not-trialled' });
  for (const { target, bytes } of required) {
    assert.deepEqual(written.trials[target], { archive_sha256: JSON.parse(bytes).archive_sha256, ok: true, runner: TRIAL_RUNNERS[target], evidence_sha256: sha256(bytes) });
  }
  assert.equal(record([...required, evidence(packaged, 'linux-arm64')]).trials['linux-arm64'].ok, true);

  assert.throws(() => record([evidence(packaged, 'linux-x86_64')]), /required macos-arm64 trial is missing/);
  assert.throws(() => record([evidence(packaged, 'linux-x86_64'), evidence(packaged, 'macos-arm64', { result: 'failed' })]), /macos-arm64 trial failed/);
  assert.throws(() => record([...required, evidence(packaged, 'linux-arm64', { result: 'failed' })]), /linux-arm64 trial failed/);
  // A trial of other bytes, or of no recorded bytes, does not count.
  assert.throws(() => record([evidence(packaged, 'linux-x86_64', { archive_sha256: 'f'.repeat(64) }), required[1]]), /linux-x86_64 trial ran on archive f{64}/);
  assert.throws(() => record([evidence(packaged, 'linux-x86_64', { archive_sha256: undefined }), required[1]]), /ran on archive null/);
  assert.throws(() => record([...required, evidence(packaged, 'linux-arm64', { archive_sha256: 'e'.repeat(64) })]), /linux-arm64 trial ran on archive/);
  assert.throws(() => record([evidence(packaged, 'linux-x86_64', { version: '0.9.0' }), required[1]]), /linux-x86_64 trial failed/);
  assert.throws(() => record([...required, required[0]]), /Two trials of linux-x86_64/);
  assert.throws(() => record([{ target: 'linux-x86_64', bytes: evidence(packaged, 'macos-arm64').bytes }]), /names target macos-arm64/);
  assert.throws(() => record(required, { candidateRun: '4243' }), /packaged by run 4242-1, not run 4243/);
  assert.throws(() => record(required, { validationRun: '' }), /main validation run/);
});

test('a candidate record is written once and checked against SHA256SUMS', t => {
  const packaged = release(t), output = join(packaged.root, 'candidate.json');
  const trials = REQUIRED_TRIALS.map(target => evidence(packaged, target));
  const written = writeCandidateRecord({ assets: packaged.assets, trials, candidateRun: RUN, validationRun: 'https://example.invalid/run/1', allowTestData: true, output });
  assert.deepEqual(JSON.parse(readFileSync(output, 'utf8')), written);
  assert.throws(() => writeCandidateRecord({ assets: packaged.assets, trials, candidateRun: RUN, validationRun: 'x', allowTestData: true, output }), /EEXIST/);
  const sums = readFileSync(join(packaged.assets, 'SHA256SUMS'));
  assert.equal(checkCandidateRecord(written, packaged.release, sums), written);
  assert.equal(checkCandidate({ assets: packaged.assets, record: output, digest: written.sums_sha256, version: '0.10.0-rc.1', commit: COMMIT, allowTestData: true }).sums_sha256, written.sums_sha256);
  // A tampered SHA256SUMS no longer matches the record.
  assert.throws(() => checkCandidateRecord(written, packaged.release, Buffer.concat([sums, Buffer.from('\n')])), /SHA256SUMS does not match the digest/);
  assert.throws(() => checkCandidate({ assets: packaged.assets, record: output, digest: 'a'.repeat(64), allowTestData: true }), /Expected SHA256SUMS digest a{64}/);
  const broken = (change, pattern) => assert.throws(() => checkCandidateRecord({ ...written, ...change }, packaged.release, sums), pattern);
  broken({ schema_version: 2 }, /schema 2/);
  broken({ commit: 'd'.repeat(40) }, /names 0\.10\.0-rc\.1 of d{40}/);
  broken({ candidate_run: '42' }, /names run 42/);
  broken({ validation_run: undefined }, /no main validation run/);
  broken({ trials: { ...written.trials, 'macos-arm64': { ...written.trials['macos-arm64'], ok: false } } }, /macos-arm64 trial failed/);
  broken({ trials: { ...written.trials, 'linux-arm64': undefined } }, /must record linux-arm64 as trialled or not-trialled/);
  broken({ trials: { ...written.trials, 'windows-x86_64': { status: 'not-trialled' } } }, /unknown target windows-x86_64/);
  broken({ trials: { ...written.trials, 'linux-x86_64': { ...written.trials['linux-x86_64'], evidence_sha256: 'short' } } }, /no runner or evidence digest/);
});

test('the tag command carries the trailers that resolve reads back', () => {
  const record = { version: '0.10.0-rc.1', commit: COMMIT, candidate_run: RUN, sums_sha256: 'a'.repeat(64) };
  const command = tagCommand(record);
  assert.match(command, new RegExp(`^git tag -a v0\\.10\\.0-rc\\.1 ${COMMIT} --cleanup=verbatim -F - <<'EOF'$`, 'm'));
  assert.match(command, /^git push origin v0\.10\.0-rc\.1$/m);
  const message = command.split('\n').slice(1, -2).join('\n');
  assert.deepEqual(tagTrailers(message), { candidateRun: RUN, digest: 'a'.repeat(64) });
  assert.throws(() => tagTrailers('Canaveral 0.10.0-rc.1\n'), /exactly one Candidate-Run/);
  assert.throws(() => tagTrailers(`Candidate-Run: ${RUN}\nCandidate-Run: 1\nCandidate-Digest: sha256:${'a'.repeat(64)}\n`), /exactly one Candidate-Run/);
  assert.throws(() => tagTrailers(`Candidate-Run: ${RUN}\nCandidate-Digest: ${'a'.repeat(64)}\n`), /Candidate-Digest: sha256:/);
});

const MAIN_DISPATCH = { head_repository: { full_name: REPOSITORY }, head_branch: 'main', event: 'workflow_dispatch' };

/** The GitHub answers for an annotated tag of `COMMIT` that names run `RUN`. */
function tagged({ version = '0.10.0-rc.1', refType = 'tag', message, run = {}, artifacts, attestations = [{ bundle: {} }] } = {}) {
  const tag = `v${version}`;
  const digest = 'a'.repeat(64);
  return {
    digest,
    routes: {
      [`/repos/${REPOSITORY}/git/ref/tags/${tag}`]: [200, { ref: `refs/tags/${tag}`, object: { type: refType, sha: 'e'.repeat(40) } }],
      [`/repos/${REPOSITORY}/git/tags/${'e'.repeat(40)}`]: [200, { message: message ?? `Canaveral ${version}\n\nCandidate-Run: ${RUN}\nCandidate-Digest: sha256:${digest}\n`, object: { type: 'commit', sha: COMMIT } }],
      [`/repos/${REPOSITORY}/actions/runs/${RUN}`]: [200, { id: Number(RUN), path: CANDIDATE_WORKFLOW, head_sha: COMMIT, ...MAIN_DISPATCH, status: 'completed', conclusion: 'success', ...run }],
      [`/repos/${REPOSITORY}/actions/runs/${RUN}/artifacts?per_page=100`]: [200, { artifacts: artifacts ?? [{ name: `canaveral-${version}-candidate`, expired: false }, { name: 'candidate-record', expired: false }] }],
      [`/repos/${REPOSITORY}/attestations/sha256:${digest}`]: [200, { attestations }],
    },
  };
}

test('resolve finds the attested candidate run an annotated tag names', async t => {
  const root = workspace(t, '0.10.0-rc.1');
  const resolveWith = (answers, extra = {}) => resolveRelease({ tag: 'v0.10.0-rc.1', repository: REPOSITORY, root, checkedOut: COMMIT, token: 'token', fetch: github(answers.routes).fetch, ...extra });
  const good = tagged();
  assert.deepEqual(await resolveWith(good, { candidateRun: RUN }), { version: '0.10.0-rc.1', tag: 'v0.10.0-rc.1', commit: COMMIT, candidate_run: RUN, digest: good.digest, assets: 'canaveral-0.10.0-rc.1-candidate' });
  assert.match(outputLines(await resolveWith(good)), /^candidate_run=4242$/m);

  await assert.rejects(resolveWith(good, { candidateRun: '1' }), /names candidate run 4242, not 1/);
  await assert.rejects(resolveWith(good, { checkedOut: 'f'.repeat(40) }), /not the tagged commit/);
  await assert.rejects(resolveWith(good, { tag: 'v0.10.0-rc.2' }), /does not match the workspace version/);
  await assert.rejects(resolveWith({ routes: {} }), /Tag v0\.10\.0-rc\.1 does not exist/);
  await assert.rejects(resolveWith(tagged({ refType: 'commit' })), /not an annotated tag/);
  await assert.rejects(resolveWith(tagged({ message: 'Canaveral 0.10.0-rc.1\n' })), /Candidate-Run/);
  await assert.rejects(resolveWith(tagged({ run: { path: '.github/workflows/nightly.yaml' } })), /is of \.github\/workflows\/nightly\.yaml/);
  await assert.rejects(resolveWith(tagged({ run: { head_sha: 'f'.repeat(40) } })), /built f{40}, not the tagged commit/);
  await assert.rejects(resolveWith(tagged({ run: { conclusion: 'failure' } })), /conclusion failure, not a success/);
  await assert.rejects(resolveWith(tagged({ artifacts: [{ name: 'canaveral-0.10.0-rc.1-candidate', expired: false }, { name: 'candidate-record', expired: true }] })), /no unexpired artifact candidate-record/);
  await assert.rejects(resolveWith(tagged({ attestations: [] })), /has no attestation/);
});

function preTag(answers = {}, inputs = {}) {
  const { routes, digest } = tagged(answers);
  const { fetch, requests } = github(Object.fromEntries(Object.entries(routes).filter(([path]) => !path.includes('/git/'))));
  const result = resolvePreTag({ candidateRun: RUN, candidateDigest: `sha256:${digest}`, repository: REPOSITORY, fetch, ...inputs });
  return { result, requests, digest };
}

test('pre-tag resolve pins a successful main candidate and its digest without reading a tag', async () => {
  const good = preTag();
  assert.deepEqual(await good.result, { version: '0.10.0-rc.1', commit: COMMIT, candidate_run: RUN, digest: good.digest, assets: 'canaveral-0.10.0-rc.1-candidate' });
  assert.deepEqual(good.requests.map(({ path }) => path), [
    `/repos/${REPOSITORY}/actions/runs/${RUN}`,
    `/repos/${REPOSITORY}/actions/runs/${RUN}/artifacts?per_page=100`,
    `/repos/${REPOSITORY}/attestations/sha256:${good.digest}`,
  ]);
  for (const [inputs, error] of [
    [{ candidateRun: '' }, /--candidate-run/],
    [{ candidateRun: '4242/other' }, /--candidate-run/],
    [{ candidateDigest: '' }, /--candidate-digest/],
    [{ candidateDigest: good.digest }, /--candidate-digest/],
    [{ candidateDigest: `sha256:${good.digest}\ncommit=other` }, /--candidate-digest/],
  ]) {
    const invalid = preTag({}, inputs);
    await assert.rejects(invalid.result, error);
    assert.equal(invalid.requests.length, 0);
  }
  for (const [invalidRun, error] of [
    [{ path: '.github/workflows/other.yaml' }, /not .github\/workflows\/release-candidate.yaml/],
    [{ head_branch: 'feature' }, /must be a dispatch on main/],
    [{ head_repository: { full_name: 'fork/canaveral' } }, /must be a dispatch on main/],
    [{ event: 'push' }, /must be a dispatch on main/],
    [{ id: 1 }, /must be a dispatch on main/],
    [{ head_sha: 'abc' }, /did not report a full commit SHA/],
    [{ status: 'in_progress' }, /not a success/],
    [{ conclusion: 'failure' }, /not a success/],
  ]) await assert.rejects(preTag({ run: invalidRun }).result, error);

  const record = { name: 'candidate-record', expired: false };
  const assets = { name: 'canaveral-0.10.0-rc.1-candidate', expired: false };
  await assert.rejects(preTag({ artifacts: [record, { ...assets, expired: true }] }).result, /exactly one unexpired/);
  await assert.rejects(preTag({ artifacts: [record, assets, { ...assets, name: 'canaveral-0.10.0-rc.2-candidate' }] }).result, /exactly one unexpired/);
  await assert.rejects(preTag({ artifacts: [assets, { ...record, expired: true }] }).result, /no unexpired artifact candidate-record/);
  await assert.rejects(preTag({ attestations: [] }).result, /has no attestation/);
});

test('final pre-tag and annotated-tag resolution require the same main build and evidence', async t => {
  const version = '0.10.0', tag = 'v0.10.0', root = workspace(t, version);
  const assets = { name: 'canaveral-0.10.0-candidate', expired: false };
  const rc = { name: 'canaveral-0.10.0-rc.1-candidate', expired: false };
  const record = { name: 'candidate-record', expired: false };
  const approved = (answers = {}, inputs = {}) => {
    const { routes } = tagged({ version, ...answers });
    return resolveRelease({ tag, repository: REPOSITORY, root, checkedOut: COMMIT, fetch: github(routes).fetch, ...inputs });
  };
  const rehearsal = (answers = {}, inputs = {}) => preTag({ version, ...answers }, inputs).result;
  const expected = { version, commit: COMMIT, candidate_run: RUN, digest: 'a'.repeat(64), assets: assets.name };
  assert.deepEqual(await rehearsal(), expected);
  assert.deepEqual(await approved(), { ...expected, tag });

  for (const resolve of [rehearsal, approved]) {
    for (const run of [{ id: 1 }, { head_repository: { full_name: 'fork/canaveral' } }, { head_branch: 'feature' }, { event: 'push' }]) {
      await assert.rejects(resolve({ run }), /must be a dispatch on main/);
    }
    await assert.rejects(resolve({ run: { path: '.github/workflows/release.yaml' } }), /not \.github\/workflows\/release-candidate\.yaml/);
    await assert.rejects(resolve({ run: { head_sha: 'abc' } }), /did not report a full commit SHA/);
    await assert.rejects(resolve({ run: { conclusion: 'failure' } }), /not a success/);
    await assert.rejects(resolve({ artifacts: [record, assets, rc] }), /exactly one unexpired/);
    await assert.rejects(resolve({ artifacts: [record, { ...assets, expired: true }] }), /exactly one unexpired/);
    await assert.rejects(resolve({ artifacts: [assets, { ...record, expired: true }] }), /no unexpired artifact candidate-record/);
    await assert.rejects(resolve({ artifacts: [assets, record, record] }), /multiple unexpired candidate-record/);
  }
  const other = 'sha256:' + 'b'.repeat(64);
  await assert.rejects(rehearsal({}, { candidateDigest: other }), /SHA256SUMS with digest b{64} has no attestation/);
  await assert.rejects(approved({ message: 'Candidate-Run: ' + RUN + '\nCandidate-Digest: ' + other }), /SHA256SUMS with digest b{64} has no attestation/);
  await assert.rejects(approved({ refType: 'commit' }), /not an annotated tag/);
  await assert.rejects(approved({ message: 'Candidate-Run: ' + RUN }), /exactly one Candidate-Digest/);
  await assert.rejects(approved({ run: { head_sha: 'f'.repeat(40) } }), /not the tagged commit/);
  await assert.rejects(approved({ artifacts: [record, rc] }), /no unexpired artifact canaveral-0\.10\.0-candidate/);
  await assert.rejects(approved({}, { checkedOut: 'f'.repeat(40) }), /not the tagged commit/);
  await assert.rejects(approved({}, { root: workspace(t, '0.10.0-rc.1') }), /does not match the workspace version/);
});

test('Linux builds run in Debian 12 and macOS builds keep an ad-hoc signature', () => {
  for (const [target, builder] of Object.entries(BUILDERS)) {
    if (TARGETS[target].os === 'linux') {
      assert.equal(TARGETS[target].glibc, '2.36');
      assert.equal(builder.container, 'debian:12');
    } else {
      assert.equal(builder.container, '');
      assert.equal(builder.signature, 'adhoc');
    }
  }
});

test('the candidate workflow is dispatched, pinned and publishes nothing', () => {
  assert.match(WORKFLOW, /^on:\n {2}workflow_dispatch:\n {4}inputs:\n {6}version:\n/m);
  assert.doesNotMatch(WORKFLOW, /^ {2}(push|pull_request|schedule|workflow_call|release):/m);
  assert.match(WORKFLOW, /^permissions: \{\}$/m);
  assert.match(WORKFLOW, /^concurrency:\n {2}group: release-candidate-\$\{\{ inputs\.version \}\}\n {2}cancel-in-progress: false$/m);
  const uses = [...WORKFLOW.matchAll(/^\s*(?:- )?uses: (.*)$/gm)].map(match => match[1]);
  assert.ok(uses.length > 0);
  for (const value of uses) assert.match(value, /^[\w.-]+\/[\w./-]+@[0-9a-f]{40} # v\d+\.\d+\.\d+$/, value);
  // No step may write to the repository, its releases or a registry. Only
  // sign-macos reads secrets, through its environment.
  const signMacos = /^ {2}sign-macos:\n([\s\S]*?)(?=^ {2}\S)/m.exec(WORKFLOW)[1];
  assert.doesNotMatch(WORKFLOW, /contents: write|packages: write|gh release/);
  assert.doesNotMatch(WORKFLOW.replace(signMacos, ''), /secrets\./);
  assert.match(WORKFLOW, /cargo build --release --locked -p canaverald -p canaveral-cli/);
  for (const command of ['cli.mjs version "\$VERSION" --matches-workspace', 'candidate.mjs plan', '--ref "$GITHUB_REF"', 'cli.mjs describe', 'cli.mjs package', 'cli.mjs verify', 'trial.mjs', 'attest-build-provenance', 'candidate.mjs record', '--summary "$GITHUB_STEP_SUMMARY"']) {
    assert.ok(WORKFLOW.includes(command), command);
  }
  // Attestation is the only job that may mint a token, and it runs after the trial.
  assert.equal(WORKFLOW.match(/id-token: write/g).length, 1);
  assert.match(WORKFLOW, /^ {2}attest:\n {4}needs: \[package, trial\]$/m);
  // The record is written once every trial passed and the candidate is attested.
  assert.match(WORKFLOW, /^ {2}record:\n {4}needs: \[plan, attest\]$/m);
  assert.match(WORKFLOW, /name: candidate-record\n/);
  // The skipped optional signing job must not suppress the required stages.
  for (const [stage, first, second] of [
    ['trial', 'plan', 'package'],
    ['attest', 'package', 'trial'],
    ['record', 'plan', 'attest'],
  ]) {
    const body = WORKFLOW.split(`\n  ${stage}:\n`)[1].split(/\n  \S/)[0];
    assert.ok(body.includes(`    needs: [${first}, ${second}]\n`), stage);
    assert.ok(body.includes(`    if: \${{ !cancelled() && needs.${first}.result == 'success' && needs.${second}.result == 'success' }}\n`), stage);
  }
});

test('Developer ID signing runs only once the repository variable enables it', () => {
  const job = name => new RegExp(`^ {2}${name}:\\n([\\s\\S]*?)(?=^ {2}\\S|(?![\\s\\S]))`, 'm').exec(WORKFLOW)[1];
  const sign = job('sign-macos'), build = job('build'), pack = job('package');
  assert.match(sign, /^ {4}needs: build\n {4}if: vars\.CANAVERAL_MACOS_SIGNING == 'enabled'\n {4}runs-on: macos-15\n {4}environment: release-signing\n/);
  assert.match(sign, /^ {4}permissions:\n {6}contents: read\n {4}\S/m);
  // Secrets reach the script through env only, never inline in a command.
  const secrets = [...sign.matchAll(/^ {10}(\w+): \$\{\{ secrets\.(\w+) \}\}$/gm)].map(match => [match[1], match[2]]);
  assert.deepEqual(secrets.map(([variable]) => variable), ['MACOS_DEVELOPER_ID_P12', 'MACOS_DEVELOPER_ID_PASSWORD', 'NOTARY_KEY_P8', 'NOTARY_KEY_ID', 'NOTARY_ISSUER']);
  for (const [variable, secret] of secrets) assert.equal(variable, secret);
  assert.equal(sign.match(/secrets\./g).length, secrets.length);
  assert.ok(sign.indexOf('name: unsigned-macos-arm64') < sign.indexOf('tools/release/sign-macos.sh'));
  assert.ok(sign.indexOf('tools/release/sign-macos.sh') < sign.indexOf('cli.mjs describe --build target/builds/macos-arm64 --target macos-arm64'));
  assert.ok(sign.includes('name: build-macos-arm64'));
  // With signing enabled the macOS build hands over undescribed binaries; otherwise it describes them itself, as before.
  const enabled = "vars.CANAVERAL_MACOS_SIGNING == 'enabled' && matrix.target == 'macos-arm64'";
  assert.equal(build.split('if: ${{ !(' + enabled + ') }}').length - 1, 2);
  assert.ok(build.includes('if: ${{ ' + enabled + ' }}\n        with:\n          name: unsigned-${{ matrix.target }}'));
  assert.match(pack, /^ {4}needs: \[build, sign-macos\]\n(?: {4}#.*\n)? {4}if: \$\{\{ !cancelled\(\) && needs\.build\.result == 'success' && needs\.sign-macos\.result != 'failure' \}\}\n/);
});

// Run the checked-in shell with only the inputs the step receives.
function releaseStep(name) {
  const step = RELEASE_WORKFLOW.split('      - name: ' + name + '\n')[1].split('\n      - ')[0];
  return step.split('        run: |\n')[1].match(/^(?:          .*\n?)*/)[0].replace(/^          /gm, '');
}

test('manual rehearsals run only on main and cannot sign as a tag', () => {
  const guard = releaseStep('Refuse anything but a dry run');
  const run = (ref, extra = {}) => execFileSync('bash', ['-ec', guard], {
    env: { GITHUB_REF: ref, DRY_RUN: 'true', PRE_TAG: 'false', TAG: 'v0.10.0', ...extra }, stdio: 'pipe',
  });
  run('refs/heads/main');
  assert.throws(() => run('refs/tags/v0.10.0'), /rehearsals on main/);
  assert.throws(() => run('refs/heads/feature'), /rehearsals on main/);
  assert.throws(() => run('refs/heads/main', { DRY_RUN: 'false' }), /dry_run true/);
  assert.throws(() => run('refs/heads/main', { CANDIDATE_DIGEST: 'extra' }), /Omit candidate_digest/);
  const preTag = { PRE_TAG: 'true', TAG: '', CANDIDATE_RUN: RUN, CANDIDATE_DIGEST: 'sha256:' + 'a'.repeat(64) };
  run('refs/heads/main', preTag);
  assert.throws(() => run('refs/heads/main', { ...preTag, CANDIDATE_RUN: '' }), /candidate_run and candidate_digest/);
  assert.throws(() => run('refs/tags/v0.10.0', preTag), /rehearsals on main/);
});

test('the compatibility gate skips unpublished tags and requires a published manifest', t => {
  const cwd = temporary(t);
  const git = (...args) => execFileSync('git', ['-c', 'user.name=Test', '-c', 'user.email=test@example.invalid',
    '-c', 'commit.gpgsign=false', '-c', 'tag.gpgsign=false', ...args], { cwd, stdio: 'pipe' });
  git('init', '-q');
  for (const tag of ['v0.10.0-rc.1', 'v0.10.0-rc.2', 'v0.10.0-rc.3']) {
    git('commit', '--allow-empty', '-m', tag);
    git('tag', tag);
  }
  git('commit', '--allow-empty', '-m', 'final');
  const step = releaseStep('Write the release notes and gate them on the previous release');
  const run = (failure = '') => execFileSync('bash', ['-ec', `
    gh() {
      if [ "$2" = download ]; then
        if [ "$FAIL" = missing ]; then echo "no manifest" >&2; return 1; fi
        echo "download $3"
      elif [ "$FAIL" = api ]; then echo "API unavailable" >&2; return 1
      elif [ "$3" = v0.10.0-rc.3 ]; then echo "release not found" >&2; return 1
      elif [ "$3" = v0.10.0-rc.2 ]; then echo true
      else echo false; fi
    }
    node() { echo "$*"; }
    ${step}`], { cwd, encoding: 'utf8', env: { PATH: process.env.PATH, COMMIT: 'HEAD', FAIL: failure }, stdio: 'pipe', timeout: 5000 });
  const output = run();
  assert.match(output, /notes --from v0\.10\.0-rc\.1 --to HEAD/);
  assert.match(output, /download v0\.10\.0-rc\.1/);
  assert.match(output, /gate .*--previous-tag v0\.10\.0-rc\.1/);
  assert.throws(() => run('api'), /API unavailable/);
  assert.throws(() => run('missing'), /no manifest/);
});

test('the release workflow publishes a resolved candidate on its tag and dispatches only a pinned dry run', () => {
  const workflow = RELEASE_WORKFLOW;
  // Pushing an administrator's v* tag publishes; a dispatch is a dry run.
  assert.match(workflow, /^on:\n {2}push:\n {4}tags: \['v\*'\]\n {2}workflow_dispatch:\n {4}inputs:\n {6}tag:\n/m);
  assert.match(workflow, /^ {6}candidate_run:\n/m);
  assert.match(workflow, /^ {6}candidate_digest:\n/m);
  assert.match(workflow, /^ {6}dry_run:\n(?: {8}.*\n)*? {8}type: boolean\n {8}default: true\n/m);
  assert.doesNotMatch(workflow, /^ {2}(pull_request|schedule|workflow_call|release):/m);
  assert.ok(workflow.includes('TAG: ${{ inputs.tag || github.ref_name }}'));
  assert.ok(workflow.includes("PRE_TAG: ${{ github.event_name == 'workflow_dispatch' && inputs.tag == '' }}"));
  assert.ok(workflow.includes("ref: ${{ env.PRE_TAG == 'true' && github.sha || format('refs/tags/{0}', env.TAG) }}"));
  assert.match(workflow, /^permissions: \{\}$/m);
  assert.ok(workflow.includes('  group: release-${{ github.event_name }}\n  cancel-in-progress: false'));
  const uses = [...workflow.matchAll(/^\s*(?:- )?uses: (.*)$/gm)].map(match => match[1]);
  assert.ok(uses.length > 0);
  for (const value of uses) assert.match(value, /^[\w.-]+\/[\w./-]+@[0-9a-f]{40} # v\d+\.\d+\.\d+$/, value);
  // A dispatch stays a dry run: it signs as a branch, which install.sh rejects.
  assert.match(workflow, /- name: Refuse anything but a dry run\n {8}if: github\.event_name == 'workflow_dispatch'\n[\s\S]*?if \[ "\$DRY_RUN" != "true" \]; then[\s\S]*?exit 1/);
  assert.doesNotMatch(workflow, /packages: write|secrets\./);
  for (const job of ['resolve', 'verify', 'sign', 'publish-dry-run', 'publish', 'postcheck']) assert.match(workflow, new RegExp(`^ {2}${job}:\n`, 'm'));
  const job = name => new RegExp(`^ {2}${name}:\\n([\\s\\S]*?)(?=^ {2}\\S|(?![\\s\\S]))`, 'm').exec(workflow)[1];
  // Only the publish job writes, only on the tag push, and only to GitHub releases.
  assert.equal(workflow.match(/contents: write/g).length, 1);
  assert.equal(workflow.match(/--destination github/g).length, 1);
  const publish = job('publish');
  assert.match(job('resolve'), /elif \[ -n "\$CANDIDATE_DIGEST" \]; then[\s\S]*?exit 1/);
  for (const name of ['sign', 'publish-dry-run', 'publish', 'postcheck']) {
    assert.doesNotMatch(job(name), /PRE_TAG/);
  }
  assert.match(publish, /^ {4}if: github\.event_name == 'push'\n {4}needs: \[resolve, verify, sign\]\n/);
  assert.match(publish, /^ {4}permissions:\n {6}contents: write\n {4}env:/m);
  assert.doesNotMatch(publish, /environment:/);
  for (const command of ['candidate.mjs check-record --assets inputs/candidate', '--digest "$DIGEST"', 'cli.mjs publish --assets inputs/candidate --destination github']) assert.ok(publish.includes(command), command);
  const postcheck = job('postcheck');
  for (const command of ['/usr/local/bin/canaveral --version', '/usr/local/bin/cvl --version',
    '/usr/local/bin/cvl --help', 'cmp "$name/canaveral" /usr/local/bin/cvl',
    'sh install.sh --uninstall-cli']) assert.ok(postcheck.includes(command), command);
  assert.match(postcheck, /^ {4}needs: \[resolve, publish\]$/m);
  assert.match(postcheck, /^ {4}permissions: \{\}$/m);
  for (const runner of ['ubuntu-24.04', 'ubuntu-24.04-arm', 'macos-15']) assert.match(postcheck, new RegExp(`runner: ${runner}\n`));
  for (const command of ['sigstore/cosign-installer@756fe2d284c7292c4e9b62c8a28f1e5629c59532 # v4.1.3', 'sh install.sh --version "$VERSION"', 'uninstall --purge-all-state-without-confirmation']) assert.ok(postcheck.includes(command), command);
  // Both runs write the notes; the gate runs when the previous release has a release.json.
  for (const command of ['cli.mjs notes --from "$previous" --to "$COMMIT"', '--version "$VERSION" --candidate record/candidate.json --output notes.md', 'cli.mjs gate --previous previous/release.json --next candidate/release.json --notes notes.md --previous-tag "$previous"']) assert.ok(job('verify').includes(command), command);
  assert.match(workflow, /^ {2}verify:\n {4}needs: resolve$/m);
  // Only the sign job mints a token, for the keyless signature over SHA256SUMS of the verified candidate.
  assert.equal(workflow.match(/id-token: write/g).length, 1);
  const sign = /^ {2}sign:\n([\s\S]*?)(?=^ {2}\S)/m.exec(workflow)[1];
  assert.match(sign, /^ {4}needs: \[resolve, verify\]$/m);
  assert.match(sign, /^ {4}permissions:\n {6}actions: read\n {6}id-token: write\n/m);
  assert.ok(sign.includes('sigstore/cosign-installer@756fe2d284c7292c4e9b62c8a28f1e5629c59532 # v4.1.3'));
  for (const command of ['cosign sign-blob --yes --bundle SHA256SUMS.sigstore.json SHA256SUMS', 'cosign verify-blob --bundle SHA256SUMS.sigstore.json SHA256SUMS', '--certificate-identity "$IDENTITY"', '--certificate-oidc-issuer https://token.actions.githubusercontent.com']) assert.ok(sign.includes(command), command);
  assert.ok(sign.includes('IDENTITY: https://github.com/${{ github.repository }}/.github/workflows/release.yaml@${{ github.ref }}'));
  assert.match(workflow, /^ {2}publish-dry-run:\n {4}if: github\.event_name == 'workflow_dispatch'\n {4}needs: \[resolve, verify, sign\]$/m);
  for (const name of ['sign', 'publish-dry-run', 'publish']) {
    assert.match(job(name), /name: release-inputs\n +path: inputs/);
    assert.doesNotMatch(job(name), /run-id:/);
  }
  assert.ok(sign.includes('working-directory: inputs/candidate'));
  assert.match(sign, /"\$DIGEST" \| sha256sum --check -\n +cosign sign-blob/);
  for (const name of ['publish-dry-run', 'publish']) {
    assert.ok(job(name).includes('cp signature/SHA256SUMS.sigstore.json inputs/candidate/'));
    assert.ok(job(name).includes('check-record --assets inputs/candidate --record inputs/record/candidate.json'));
  }
  // A final release is refused before anything is signed or published while a mandatory proof lacks a trial record.
  assert.ok(workflow.indexOf('check-evidence.mjs --release "$VERSION"') < workflow.indexOf('  sign:\n'));
  for (const command of ['candidate.mjs "${args[@]}"', 'cli.mjs verify', 'candidate.mjs check-record', 'gh attestation verify', '--signer-workflow "$GITHUB_REPOSITORY/.github/workflows/release-candidate.yaml"', 'cli.mjs publish --assets inputs/candidate --destination dir --root "$RUNNER_TEMP/release"']) {
    assert.ok(workflow.includes(command), command);
  }
  assert.match(workflow, /args=\(resolve --tag "\$TAG"/);
  assert.ok(workflow.includes('args=(resolve-pre-tag --candidate-run "$CANDIDATE_RUN" --candidate-digest "$CANDIDATE_DIGEST")'));
  assert.ok(workflow.includes('test "$(git rev-parse HEAD)" = "$COMMIT"'));
  assert.ok(workflow.includes('version "$VERSION" --matches-workspace'));
  assert.ok(workflow.includes('jq -er .candidate_run record/candidate.json'));
  assert.doesNotMatch(job('verify'), /PRE_TAG/);
  assert.ok(job('verify').includes('--source-digest "$COMMIT" --source-ref refs/heads/main'));
  assert.ok(job('verify').includes('!= "$RESOLVED_RUN"'));
  assert.ok(job('verify').includes('check-evidence.mjs --release "$VERSION"'));
});

test('from 0.10.0-rc.1 a candidate needs the state goldens frozen and unchanged', async t => {
  const root = workspace(t, '0.10.0-rc.1');
  const manifest = frozen => {
    mkdirSync(join(root, 'tools/release'), { recursive: true });
    writeFileSync(join(root, 'state.json'), '{"schema":50}\n');
    writeFileSync(join(root, 'tools/release/goldens.json'), JSON.stringify({ frozen_at: frozen, goldens: [{ name: 'state', path: 'state.json', sha256: sha256('{"schema":50}\n') }] }, null, 2) + '\n');
  };
  manifest(null);
  // Before 0.10.0-rc.1 nothing is promised, so the goldens are not read.
  checkFrozenGoldens('0.9.9', join(root, 'nowhere'));
  checkFrozenGoldens('0.9.0-rc.3', join(root, 'nowhere'));
  assert.throws(() => checkFrozenGoldens('0.10.0-rc.1', root), /needs the state goldens frozen[\s\S]*goldens\.mjs freeze v0\.10\.0-rc\.1/);
  assert.throws(() => checkFrozenGoldens('0.11.0', root), /needs the state goldens frozen/);
  manifest('v0.10.0-rc.1');
  checkFrozenGoldens('0.10.0-rc.1', root);
  writeFileSync(join(root, 'state.json'), '{"schema":51}\n');
  assert.throws(() => checkFrozenGoldens('0.10.0-rc.2', root), /do not match tools\/release\/goldens\.json:\nGolden state \(state\.json\) changed, but the goldens are frozen/);
  // The plan applies the rule before it reads any tag.
  let read = 0;
  const plan = () => checkPlan({ version: '0.10.0-rc.1', ref: 'refs/heads/main', commit: COMMIT, root, listTags: async () => { read++; return []; }, readVerification: async () => ({ url: 'u' }) });
  await assert.rejects(plan(), /do not match/);
  assert.equal(read, 0);
  writeFileSync(join(root, 'state.json'), '{"schema":50}\n');
  assert.equal((await plan()).tag, 'v0.10.0-rc.1');
});

test('a candidate compares the frozen goldens with their bytes at the frozen tag', t => {
  const root = workspace(t, '0.10.0-rc.2');
  const git = (...args) => execFileSync('git', ['-C', root, '-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', '-c', 'commit.gpgsign=false', '-c', 'tag.gpgsign=false', ...args], { stdio: ['ignore', 'pipe', 'pipe'] });
  const manifest = state => {
    mkdirSync(join(root, 'tools/release'), { recursive: true });
    writeFileSync(join(root, 'state.json'), state);
    writeFileSync(join(root, 'tools/release/goldens.json'), JSON.stringify({ frozen_at: 'v0.10.0-rc.1', goldens: [{ name: 'state', path: 'state.json', sha256: sha256(state) }] }, null, 2) + '\n');
  };
  manifest('{"schema":50}\n');
  git('init', '-q');
  git('add', '-A');
  git('commit', '-q', '-m', 'freeze');
  // The frozen version itself is planned before its tag exists; a later one needs the tag.
  checkFrozenGoldens('0.10.0-rc.1', root);
  assert.throws(() => checkFrozenGoldens('0.10.0-rc.2', root), /above v0\.10\.0-rc\.1, but that tag is not in the checkout[\s\S]*Fetch the tags/);
  git('tag', 'v0.10.0-rc.1');
  checkFrozenGoldens('0.10.0-rc.2', root);
  // A golden edited together with its hash matches the manifest but not the tag.
  manifest('{"schema":51}\n');
  assert.throws(() => checkFrozenGoldens('0.10.0-rc.2', root), /do not match tools\/release\/goldens\.json:\nGolden state differs from its bytes at v0\.10\.0-rc\.1\. A frozen golden is never edited\./);
});
