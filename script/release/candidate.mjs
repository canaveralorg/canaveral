#!/usr/bin/env node
/**
 * Plan, record and resolve release candidates. The release candidate workflow
 * calls `plan` first and `record` last; the release workflow resolves a tag
 * or a pre-tag dry run, then calls `check-record`. See docs/releasing.md.
 */
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { appendFileSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { SUMS, TARGETS } from './assets.mjs';
import { MANIFEST, checkFrozen, readManifest } from './goldens.mjs';
import { FORWARD_MIGRATION_FROM, readSupport } from './notes.mjs';
import { ROOT, verifyRelease } from './package.mjs';
import { checkWorkspaceVersion, compareVersions, parseVersion, versionFromTag } from './version.mjs';

/**
 * Where each target is built, on GitHub-hosted runners. Linux builds run in a
 * Debian 12 container, so the binaries link against glibc 2.36, the floor in
 * assets.mjs. macOS binaries keep the linker's ad-hoc signature: Developer ID
 * signing needs credentials the workflow does not have.
 */
export const BUILDERS = {
  'linux-x86_64': { runner: 'ubuntu-24.04', container: 'debian:12', signature: 'none' },
  'linux-arm64': { runner: 'ubuntu-24.04-arm', container: 'debian:12', signature: 'none' },
  'macos-arm64': { runner: 'macos-15', container: '', signature: 'adhoc' },
};
/**
 * The install trial needs root and a service manager it may change. Hosted
 * runners give passwordless sudo and are discarded after the job.
 */
export const TRIAL_RUNNERS = { 'linux-x86_64': 'ubuntu-24.04', 'linux-arm64': 'ubuntu-24.04-arm', 'macos-arm64': 'macos-15' };
/**
 * The targets a release supports, from support.json: a single-node install
 * that passed the trial. Linux arm64 is trialled when its runner is available
 * and is otherwise recorded as built but not trialled.
 */
export const REQUIRED_TRIALS = readSupport().supported;
/** The targets a candidate may record without a trial. */
export const OPTIONAL_TRIALS = Object.keys(TARGETS).filter(target => !REQUIRED_TRIALS.includes(target));
export const CANDIDATE_RECORD = 'candidate.json';
export const CANDIDATE_SCHEMA = 1;
/** The workflow whose success on main a candidate needs, by file and `name:`. */
export const MAIN_VALIDATION = { file: 'main.yaml', name: 'Verify main validation' };
export const CANDIDATE_WORKFLOW = '.github/workflows/release-candidate.yaml';
const GITHUB_API = 'https://api.github.com';
const SHA256 = /^[0-9a-f]{64}$/;
const RUN_ID = /^[1-9]\d*$/;

const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');

/**
 * Refuse a version at or above 0.10.0-rc.1 unless the state goldens in
 * `root` are frozen and unchanged, both against the manifest and against
 * their bytes at the `frozen_at` tag, so the formats later releases migrate
 * from are pinned. Only the frozen version itself may be planned before its
 * tag exists; a later one without the tag in `root` is refused rather than
 * left unchecked.
 */
export function checkFrozenGoldens(version, root = ROOT) {
  if (compareVersions(version, FORWARD_MIGRATION_FROM) < 0) return;
  const manifest = readManifest(root);
  if (!manifest.frozen_at) throw new Error(`Version ${version} needs the state goldens frozen: from ${FORWARD_MIGRATION_FROM} every release migrates existing state forward. Run node script/release/goldens.mjs freeze v${FORWARD_MIGRATION_FROM} in the change that prepares ${FORWARD_MIGRATION_FROM}.`);
  const { problems, untagged } = checkFrozen(root, manifest);
  if (problems.length) throw new Error(`The state goldens do not match ${MANIFEST}:\n${problems.join('\n')}`);
  if (untagged.length && compareVersions(version, versionFromTag(manifest.frozen_at)) > 0) throw new Error(`Version ${version} is above ${manifest.frozen_at}, but that tag is not in the checkout, so the frozen goldens cannot be compared with it. Fetch the tags.`);
}

/** The value of the repository variable CANAVERAL_MACOS_SIGNING once Developer ID signing is set up. */
export const MACOS_SIGNING_ENABLED = 'enabled';

/**
 * Check that `version` is the version the workspace carries, and return the
 * plan of the run. A final version, without -rc.N, needs `macosSigning`, the
 * value of CANAVERAL_MACOS_SIGNING, to be 'enabled': candidates may ship
 * ad-hoc signed macOS binaries, a final release may not.
 */
export function planCandidate({ version, root = ROOT, macosSigning }) {
  const parsed = parseVersion(version);
  if (parsed.rc === undefined && macosSigning !== MACOS_SIGNING_ENABLED) throw new Error(`Version ${version} is final. A final release needs Developer ID signing of the macOS binaries; candidates (-rc.N) may be ad-hoc signed.`);
  checkWorkspaceVersion(version, root);
  if (JSON.stringify(Object.keys(BUILDERS)) !== JSON.stringify(Object.keys(TARGETS))) throw new Error('Every release target needs one builder.');
  return {
    version,
    tag: `v${version}`,
    build: { include: Object.entries(BUILDERS).map(([target, builder]) => ({ target, triple: TARGETS[target].triple, ...builder })) },
    trial: { include: Object.entries(TRIAL_RUNNERS).map(([target, runner]) => ({ target, runner })) },
  };
}

/** A GitHub REST call. Resolves to `{ status, value }`; only a network failure throws. */
async function github(fetch, path, { token, api = GITHUB_API } = {}) {
  const headers = { accept: 'application/vnd.github+json', 'x-github-api-version': '2022-11-28' };
  if (token) headers.authorization = `Bearer ${token}`;
  const response = await fetch(`${api}${path}`, { headers });
  const text = await response.text();
  let value;
  try { value = text ? JSON.parse(text) : undefined; } catch { value = text; }
  return { status: response.status, value };
}

async function githubOk(fetch, path, options, what) {
  const { status, value } = await github(fetch, path, options);
  if (status !== 200) throw new Error(`Reading ${what} answered ${status}: ${JSON.stringify(value?.message ?? value)}.`);
  return value;
}

/**
 * The latest attempt of the main validation run for a push of `commit` to
 * main. Resolves to `{ id, attempt, url }` when it concluded `success` and
 * refuses everything else.
 */
export async function readMainVerification({ repository, commit, fetch = globalThis.fetch, token, api }) {
  const query = new URLSearchParams({ branch: 'main', event: 'push', head_sha: commit, per_page: '100' });
  const { workflow_runs: runs = [] } = await githubOk(fetch, `/repos/${repository}/actions/workflows/${MAIN_VALIDATION.file}/runs?${query}`, { token, api }, 'the main validation runs');
  const matching = runs.filter(run => run.name === MAIN_VALIDATION.name && run.head_sha === commit && run.head_branch === 'main' && run.event === 'push');
  if (!matching.length) throw new Error(`No '${MAIN_VALIDATION.name}' run exists for a push of ${commit} to main.`);
  // A listed run carries its latest attempt; a newer run of the same commit wins.
  const run = matching.reduce((latest, item) => item.id > latest.id ? item : latest);
  if (run.status !== 'completed' || run.conclusion !== 'success') {
    throw new Error(`The '${MAIN_VALIDATION.name}' run of ${commit}, attempt ${run.run_attempt}, is ${run.status}${run.conclusion ? ` with conclusion ${run.conclusion}` : ''}, not a success: ${run.html_url}`);
  }
  return { id: run.id, attempt: run.run_attempt, url: run.html_url };
}

/**
 * Everything that must hold before a candidate is built: a version the
 * workspace carries, final only with Developer ID signing enabled, with the
 * state goldens frozen from 0.10.0-rc.1 on, dispatched on main, not tagged yet and above every
 * release tag, on a commit whose main validation passed. `listTags` resolves
 * to the names of the remote tags and `readVerification(commit)` to the main
 * validation run; both are called only once the local checks pass.
 */
export async function checkPlan({ version, ref, commit, root = ROOT, macosSigning, goldens = checkFrozenGoldens, listTags, readVerification }) {
  const plan = planCandidate({ version, root, macosSigning });
  if (ref !== 'refs/heads/main') throw new Error(`Candidates are built from refs/heads/main, not ${ref}.`);
  if (!/^[0-9a-f]{40}$/.test(commit ?? '')) throw new Error(`Commit ${commit} is not a full SHA.`);
  goldens(version, root);
  const tags = await listTags();
  if (tags.includes(plan.tag)) throw new Error(`Tag ${plan.tag} exists already. Raise the rc number for a new candidate.`);
  for (const tag of tags.filter(name => name.startsWith('v'))) {
    let tagged;
    // Tags that are not release versions do not order releases.
    try { tagged = versionFromTag(tag); } catch { continue; }
    if (compareVersions(version, tagged) <= 0) throw new Error(`Version ${version} is not above the existing tag ${tag}.`);
  }
  const validation = await readVerification(commit);
  return { ...plan, commit, validation_run: validation.url };
}

/** Plan or resolve output as `name=value` lines for `$GITHUB_OUTPUT`. */
export function outputLines(values, names = Object.keys(values)) {
  return names.filter(name => values[name] !== undefined).map(name => `${name}=${typeof values[name] === 'string' ? values[name] : JSON.stringify(values[name])}\n`).join('');
}

const archiveDigest = (release, target) => release.targets.find(item => `${item.os}-${item.arch}` === target).archive.sha256;

/** Check the trials of a candidate record against the archives in `release`. */
function checkTrials(trials, release) {
  if (!trials || typeof trials !== 'object' || Array.isArray(trials)) throw new Error(`${CANDIDATE_RECORD} has no trials.`);
  for (const target of Object.keys(trials)) if (!Object.hasOwn(TARGETS, target)) throw new Error(`${CANDIDATE_RECORD} has a trial of unknown target ${target}.`);
  for (const target of Object.keys(TARGETS)) {
    const trial = trials[target], optional = OPTIONAL_TRIALS.includes(target);
    if (trial === undefined || trial?.status === 'not-trialled') {
      if (optional && trial !== undefined) continue;
      throw new Error(optional ? `${CANDIDATE_RECORD} must record ${target} as trialled or not-trialled.` : `The required ${target} trial is missing.`);
    }
    if (trial.archive_sha256 !== archiveDigest(release, target)) throw new Error(`The ${target} trial ran on archive ${trial.archive_sha256}, not the ${archiveDigest(release, target)} that release.json records.`);
    if (trial.ok !== true) throw new Error(`The ${target} trial failed.`);
    if (typeof trial.runner !== 'string' || !SHA256.test(trial.evidence_sha256 ?? '')) throw new Error(`The ${target} trial names no runner or evidence digest.`);
  }
}

/**
 * Build the candidate record from the verified release in `assets` and the
 * evidence of each trial, `[{ target, bytes }]`. Refuses a missing or failed
 * required trial, a failed optional trial and a trial of other bytes.
 */
export function candidateRecord({ assets, trials, candidateRun, validationRun, allowTestData = false }) {
  const release = verifyRelease({ directory: assets, allowTestData });
  if (!RUN_ID.test(String(candidateRun))) throw new Error(`Candidate run ${candidateRun} is not a workflow run id.`);
  if (!String(release.candidate_run).startsWith(`${candidateRun}-`)) throw new Error(`release.json was packaged by run ${release.candidate_run}, not run ${candidateRun}.`);
  if (typeof validationRun !== 'string' || !validationRun) throw new Error('The candidate record needs the main validation run.');
  const recorded = {};
  for (const { target, bytes } of trials) {
    if (!Object.hasOwn(TARGETS, target)) throw new Error(`Trial evidence of unknown target ${target}.`);
    if (Object.hasOwn(recorded, target)) throw new Error(`Two trials of ${target}.`);
    const evidence = JSON.parse(Buffer.from(bytes).toString('utf8'));
    if (evidence.target !== target) throw new Error(`The ${target} trial evidence names target ${evidence.target}.`);
    recorded[target] = {
      archive_sha256: evidence.archive_sha256 ?? null,
      ok: evidence.result === 'passed' && evidence.version === release.version && evidence.commit === release.commit,
      runner: TRIAL_RUNNERS[target],
      evidence_sha256: sha256(bytes),
    };
  }
  for (const target of OPTIONAL_TRIALS) recorded[target] ??= { status: 'not-trialled' };
  const ordered = Object.fromEntries(Object.keys(TARGETS).filter(target => Object.hasOwn(recorded, target)).map(target => [target, recorded[target]]));
  checkTrials(ordered, release);
  return {
    schema_version: CANDIDATE_SCHEMA,
    version: release.version,
    commit: release.commit,
    candidate_run: String(candidateRun),
    sums_sha256: sha256(readFileSync(join(assets, SUMS))),
    validation_run: validationRun,
    trials: ordered,
  };
}

/** Write the candidate record to the new file `output`. */
export function writeCandidateRecord({ output, ...options }) {
  const record = candidateRecord(options);
  writeFileSync(output, JSON.stringify(record, null, 2) + '\n', { flag: 'wx' });
  return record;
}

/**
 * Check a candidate record against the release it names and the bytes of its
 * `SHA256SUMS`, with the same trial rules as when it was written.
 */
export function checkCandidateRecord(record, release, sums) {
  if (record?.schema_version !== CANDIDATE_SCHEMA) throw new Error(`${CANDIDATE_RECORD} has schema ${record?.schema_version}, not ${CANDIDATE_SCHEMA}.`);
  if (record.version !== release.version || record.commit !== release.commit) throw new Error(`${CANDIDATE_RECORD} names ${record.version} of ${record.commit}, not ${release.version} of ${release.commit}.`);
  if (!RUN_ID.test(String(record.candidate_run)) || !String(release.candidate_run).startsWith(`${record.candidate_run}-`)) throw new Error(`${CANDIDATE_RECORD} names run ${record.candidate_run}, but release.json was packaged by ${release.candidate_run}.`);
  if (record.sums_sha256 !== sha256(sums)) throw new Error(`${SUMS} does not match the digest ${record.sums_sha256} in ${CANDIDATE_RECORD}.`);
  if (typeof record.validation_run !== 'string' || !record.validation_run) throw new Error(`${CANDIDATE_RECORD} names no main validation run.`);
  checkTrials(record.trials, release);
  return record;
}

/** The commands an administrator runs to tag a recorded candidate. */
export function tagCommand(record) {
  const tag = `v${record.version}`;
  return [
    `git tag -a ${tag} ${record.commit} --cleanup=verbatim -F - <<'EOF'`,
    `Canaveral ${record.version}`,
    '',
    `Candidate-Run: ${record.candidate_run}`,
    `Candidate-Digest: sha256:${record.sums_sha256}`,
    'EOF',
    `git push origin ${tag}`,
  ].join('\n');
}

/** The `Candidate-Run` and `Candidate-Digest` trailers of a tag message. */
export function tagTrailers(message) {
  const values = name => [...String(message).matchAll(new RegExp(`^${name}: *(\\S+) *$`, 'gm'))].map(match => match[1]);
  const runs = values('Candidate-Run'), digests = values('Candidate-Digest');
  if (runs.length !== 1 || !RUN_ID.test(runs[0])) throw new Error('The tag message needs exactly one Candidate-Run: <run id> trailer.');
  if (digests.length !== 1 || !/^sha256:[0-9a-f]{64}$/.test(digests[0])) throw new Error('The tag message needs exactly one Candidate-Digest: sha256:<SHA256SUMS digest> trailer.');
  return { candidateRun: runs[0], digest: digests[0].slice('sha256:'.length) };
}

async function readCandidateRun(fetch, options, repository, candidateRun, taggedCommit) {
  const run = await githubOk(fetch, `/repos/${repository}/actions/runs/${candidateRun}`, options, `candidate run ${candidateRun}`);
  if (String(run.path).replace(/@.*$/, '') !== CANDIDATE_WORKFLOW) throw new Error(`Run ${candidateRun} is of ${run.path}, not ${CANDIDATE_WORKFLOW}.`);
  if (taggedCommit !== undefined && run.head_sha !== taggedCommit) throw new Error(`Candidate run ${candidateRun} built ${run.head_sha}, not the tagged commit ${taggedCommit}.`);
  if (run.status !== 'completed' || run.conclusion !== 'success') throw new Error(`Candidate run ${candidateRun} is ${run.status}${run.conclusion ? ` with conclusion ${run.conclusion}` : ''}, not a success.`);
  return run;
}

async function resolveArtifacts(fetch, options, { repository, candidateRun, digest, version }) {
  const { artifacts = [] } = await githubOk(fetch, `/repos/${repository}/actions/runs/${candidateRun}/artifacts?per_page=100`, options, `the artifacts of run ${candidateRun}`);
  const unexpired = artifacts.filter(artifact => !artifact.expired);
  if (version === undefined) {
    const candidates = unexpired.map(artifact => /^canaveral-(.+)-candidate$/.exec(artifact.name)).filter(Boolean);
    if (candidates.length !== 1) throw new Error(`Candidate run ${candidateRun} must have exactly one unexpired canaveral-<version>-candidate artifact.`);
    const parsed = parseVersion(candidates[0][1]);
    if (parsed.rc === undefined) throw new Error(`Version ${parsed.version} is final. The release workflow promotes candidates only.`);
    version = parsed.version;
  }
  const assets = `canaveral-${version}-candidate`;
  for (const name of [assets, 'candidate-record']) {
    if (!unexpired.some(artifact => artifact.name === name)) throw new Error(`Candidate run ${candidateRun} has no unexpired artifact ${name}.`);
  }
  const attestation = await github(fetch, `/repos/${repository}/attestations/sha256:${digest}`, options);
  if (attestation.status !== 200 || !attestation.value?.attestations?.length) throw new Error(`${SUMS} with digest ${digest} has no attestation in ${repository}.`);
  return { version, candidate_run: candidateRun, digest, assets };
}

/**
 * Resolve a release tag to the candidate run it promotes. The tag must be an
 * annotated tag of a candidate version that the tagged workspace in `root`
 * carries, and `checkedOut`, the commit of `root`, must be the tagged one.
 * Its trailers name a successful candidate run of that commit that still
 * holds its artifacts, and a `SHA256SUMS` digest with an attestation.
 */
export async function resolveRelease({ tag, candidateRun, repository, root = ROOT, checkedOut, fetch = globalThis.fetch, token, api }) {
  const version = versionFromTag(tag);
  if (parseVersion(version).rc === undefined) throw new Error(`Tag ${tag} names a final release. A final release is refused until macOS binaries carry a Developer ID signature; the release workflow promotes candidates only.`);
  checkWorkspaceVersion(version, root);
  const options = { token, api };
  const ref = await github(fetch, `/repos/${repository}/git/ref/tags/${tag}`, options);
  if (ref.status === 404) throw new Error(`Tag ${tag} does not exist.`);
  if (ref.status !== 200) throw new Error(`Reading tag ${tag} answered ${ref.status}.`);
  if (ref.value?.object?.type !== 'tag') throw new Error(`Tag ${tag} is not an annotated tag. An administrator's annotated tag is the publish approval.`);
  const annotated = await githubOk(fetch, `/repos/${repository}/git/tags/${ref.value.object.sha}`, options, `tag ${tag}`);
  if (annotated.object?.type !== 'commit') throw new Error(`Tag ${tag} points at a ${annotated.object?.type}, not a commit.`);
  const commit = annotated.object.sha;
  if (checkedOut !== commit) throw new Error(`The checkout is ${checkedOut}, not the tagged commit ${commit}.`);
  const trailers = tagTrailers(annotated.message);
  if (candidateRun && String(candidateRun) !== trailers.candidateRun) throw new Error(`Tag ${tag} names candidate run ${trailers.candidateRun}, not ${candidateRun}.`);
  await readCandidateRun(fetch, options, repository, trailers.candidateRun, commit);
  const candidate = await resolveArtifacts(fetch, options, { repository, version, ...trailers });
  return { ...candidate, tag, commit };
}

/**
 * Resolve a pre-tag dry run to a successful candidate dispatch on this
 * repository's main. The verify job checks the workspace at the returned
 * commit and verifies the downloaded files against the record and provenance.
 */
export async function resolvePreTag({ candidateRun, candidateDigest, repository, fetch = globalThis.fetch, token, api }) {
  if (!RUN_ID.test(candidateRun ?? '')) throw new Error('Provide --candidate-run as a workflow run id.');
  if (!/^sha256:[0-9a-f]{64}$/.test(candidateDigest ?? '')) throw new Error('Provide --candidate-digest as sha256:<SHA256SUMS digest>.');
  const options = { token, api };
  const run = await readCandidateRun(fetch, options, repository, candidateRun);
  if (String(run.id) !== candidateRun || run.head_repository?.full_name !== repository
      || run.head_branch !== 'main' || run.event !== 'workflow_dispatch') {
    throw new Error(`Candidate run ${candidateRun} must be a dispatch on main in ${repository}.`);
  }
  const commit = run.head_sha;
  if (!/^[0-9a-f]{40}$/.test(commit ?? '')) throw new Error(`Candidate run ${candidateRun} did not report a full commit SHA.`);
  const digest = candidateDigest.slice('sha256:'.length);
  const candidate = await resolveArtifacts(fetch, options, { repository, candidateRun, digest });
  return { ...candidate, commit };
}

/** Verify a downloaded candidate against its record and, when given, the expected digest. */
export function checkCandidate({ assets, record, digest, version, commit, allowTestData = false }) {
  const release = verifyRelease({ directory: assets, version, commit, allowTestData });
  const parsed = checkCandidateRecord(JSON.parse(readFileSync(record, 'utf8')), release, readFileSync(join(assets, SUMS)));
  if (digest !== undefined && parsed.sums_sha256 !== digest) throw new Error(`Expected ${SUMS} digest ${digest}, but the candidate has ${parsed.sums_sha256}.`);
  return parsed;
}

/** Release tags on `origin`, read without credentials. */
function remoteTags(root) {
  return execFileSync('git', ['-C', root, 'ls-remote', '--tags', '--refs', 'origin', 'refs/tags/v*'], { encoding: 'utf8' })
    .split('\n').filter(Boolean).map(line => line.split('\t')[1].slice('refs/tags/'.length));
}

const USAGE = `Usage: node script/release/candidate.mjs <command>
  plan --version <X.Y.Z[-rc.N]> --ref <ref> --commit <sha> --repository <owner/name> [--macos-signing <value of CANAVERAL_MACOS_SIGNING>] [--github-output <file>]
  record --assets <directory> --trials <directory> --candidate-run <run id> --validation-run <url> --output <file> [--summary <file>] [--allow-test-data]
  resolve --tag <vX.Y.Z-rc.N> [--candidate-run <run id>] --repository <owner/name> [--github-output <file>]
  resolve-pre-tag --candidate-run <run id> --candidate-digest <sha256:digest> --repository <owner/name> [--github-output <file>]
  check-record --assets <directory> --record <file> [--digest <sha256>] [--version <version>] [--commit <sha>] [--allow-test-data]
GitHub calls use the token in GITHUB_TOKEN.`;

function required(values, names) {
  for (const name of names) if (!values[name]) throw new Error(`Missing --${name}.\n${USAGE}`);
}

/** Each command resolves to what it prints and, for plan and resolve, its step outputs. */
const commands = {
  async plan(values) {
    required(values, ['version', 'ref', 'commit', 'repository']);
    const plan = await checkPlan({
      version: values.version, ref: values.ref, commit: values.commit, macosSigning: values['macos-signing'],
      listTags: async () => remoteTags(ROOT),
      readVerification: commit => readMainVerification({ repository: values.repository, commit, token: process.env.GITHUB_TOKEN }),
    });
    const lines = outputLines(plan, ['version', 'tag', 'commit', 'validation_run', 'build', 'trial']);
    return { printed: lines, output: lines };
  },
  async record(values) {
    required(values, ['assets', 'trials', 'candidate-run', 'validation-run', 'output']);
    // download-artifact puts each trial-<target> artifact in a directory of that name.
    const trials = readdirSync(values.trials, { withFileTypes: true }).filter(entry => entry.isDirectory() && entry.name.startsWith('trial-')).map(entry => {
      const target = entry.name.slice('trial-'.length);
      return { target, bytes: readFileSync(join(values.trials, entry.name, `trial-${target}.json`)) };
    });
    const record = writeCandidateRecord({ assets: resolve(values.assets), trials, candidateRun: values['candidate-run'], validationRun: values['validation-run'], output: resolve(values.output), allowTestData: values['allow-test-data'] });
    const summary = `## Candidate ${record.version}\n\nEvery required trial passed. To approve publishing, an administrator tags the candidate:\n\n\`\`\`sh\n${tagCommand(record)}\n\`\`\`\n`;
    if (values.summary) appendFileSync(values.summary, summary);
    return { printed: summary };
  },
  async resolve(values) {
    required(values, ['tag', 'repository']);
    const checkedOut = execFileSync('git', ['-C', ROOT, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();
    const lines = outputLines(await resolveRelease({ tag: values.tag, candidateRun: values['candidate-run'], repository: values.repository, checkedOut, token: process.env.GITHUB_TOKEN }));
    return { printed: lines, output: lines };
  },
  async 'resolve-pre-tag'(values) {
    required(values, ['candidate-run', 'candidate-digest', 'repository']);
    const lines = outputLines(await resolvePreTag({ candidateRun: values['candidate-run'], candidateDigest: values['candidate-digest'], repository: values.repository, token: process.env.GITHUB_TOKEN }));
    return { printed: lines, output: lines };
  },
  async 'check-record'(values) {
    required(values, ['assets', 'record']);
    const record = checkCandidate({ assets: resolve(values.assets), record: resolve(values.record), digest: values.digest, version: values.version, commit: values.commit, allowTestData: values['allow-test-data'] });
    return { printed: `Candidate ${record.version} matches ${CANDIDATE_RECORD}: ${SUMS} ${record.sums_sha256}.\n` };
  },
};

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    const strings = ['version', 'ref', 'commit', 'repository', 'github-output', 'assets', 'trials', 'candidate-run', 'candidate-digest', 'validation-run', 'output', 'summary', 'tag', 'record', 'digest', 'macos-signing'];
    const { values, positionals } = parseArgs({ allowPositionals: true, options: { ...Object.fromEntries(strings.map(name => [name, { type: 'string' }])), 'allow-test-data': { type: 'boolean' } } });
    if (positionals.length !== 1 || !Object.hasOwn(commands, positionals[0])) throw new Error(USAGE);
    const { printed, output } = await commands[positionals[0]](values);
    if (values['github-output'] && output !== undefined) appendFileSync(values['github-output'], output);
    process.stdout.write(printed);
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
