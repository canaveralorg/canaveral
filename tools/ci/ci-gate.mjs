import { execFileSync } from 'node:child_process';
import { appendFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

// The same target set drives the Actions matrix and the gate. Keep the matrix
// values literal: they are never derived from user-supplied filenames.
export const smokeTargets = ['rust'];

// CLI dependencies are included in the Foundation impact through Cargo's
// reverse dependency graph. Full runs already execute client_binary inside
// Foundation on both Linux and macOS. Only a ready PR needs a separate build.
export function matrices({ core, full }, stage) {
  const rust = full || core?.foundation !== false;
  return { smoke: stage === 'ready' ? smokeTargets.filter(id => ({ rust })[id]) : [] };
}

export function stageErrors(results, { stage, sha, draft, pullRequest }) {
  const errors = [];
  if (stage !== 'full' && (!pullRequest || stage !== (draft ? 'draft' : 'ready'))) return ['Invalid CI stage for this event.'];
  const { detect, validate, smoke } = results;
  if (detect?.result !== 'success') return ['Change detection did not succeed.'];
  const coverage = stage === 'full' ? 'full' : 'sources';
  if (validate?.outputs?.inventory !== coverage) errors.push('Wrong coverage inventory for this stage.');
  let expected = { smoke: [] };
  if (stage !== 'full') {
    let plan;
    try { plan = JSON.parse(detect.outputs.plan); } catch { return ['Missing PR plan.']; }
    if (!/^[a-f0-9]{40}$/.test(sha ?? '') || plan?.ready?.tree !== sha || plan.stage !== stage) {
      return ['PR plan does not match the tested revision.'];
    }
    if (!plan.impact?.areas || !plan.impact.validate || !plan.impact.core) return ['Missing PR impact.'];
    expected = matrices(plan.impact, stage);
    if (JSON.stringify(plan.smoke) !== JSON.stringify(expected.smoke)) errors.push('Invalid smoke selection.');
  }
  const output = expected.smoke.length ? JSON.stringify(expected.smoke) : '';
  if ((detect.outputs?.smoke ?? '') !== output) errors.push('Incorrect smoke matrix output.');
  if (smoke?.result !== (expected.smoke.length ? 'success' : 'skipped')) errors.push('Missing or unsuccessful smoke matrix.');
  return errors;
}

// The only step conditions a required job may use. Each runs a step on one
// platform of a matrix; none can skip a test the job otherwise runs. Adding a
// form here is a policy change that needs review.
export const stepConditions = Object.freeze([
  "runner.os == 'Linux'",
  "runner.os == 'macOS'",
]);
// Diagnostics may upload after a failure; they cannot turn it into success.
export const failureUpload = 'failure()';
// The top-level jobs a full run must succeed in. The core caller has no
// independent inputs. Its children
// decide whether it must run. Validation, coverage and workflow lint are
// unconditional.
export const requiredJobs = Object.freeze(['core', 'validate', 'workflow-lint']);
// Each row of the area map declares the inputs of a core job that may be
// omitted on a verified merge tree. A full run requires every row, so a job
// that is missing or renamed in core.yaml fails the gate.
const areas = JSON.parse(readFileSync(new URL('./ci-areas.json', import.meta.url), 'utf8'));
export const readyScoped = Object.freeze(Object.keys(areas.jobs));
export const requiredCoreJobs = Object.freeze(readyScoped
  .filter(id => id.startsWith('core/')).map(id => id.slice('core/'.length)));
const object = value => value !== null && typeof value === 'object' && !Array.isArray(value);
const decode = value => { try { return JSON.parse(value); } catch { return undefined; } };

// The ready-scoped jobs a ready pull request's run may skip: those its plan
// omits, for the merge commit this run tested. A plan for another commit, a
// draft plan and a plan without an omission list excuse nothing.
export function readyOmissions(plan, sha) {
  if (!object(plan) || !/^[\da-f]{40}$/i.test(sha ?? '') || plan.ready?.tree !== sha || plan.checkpoint
      || !Array.isArray(plan.omitted) || !object(plan.validate) || !object(plan.core)) return [];
  return plan.omitted.filter(id => readyScoped.includes(id)
    && (id.startsWith('core/') ? plan.core[id.slice(5)] : plan.validate[id]) === false);
}

export function gateErrors(results, cancelled = false, { full = false, ready } = {}) {
  if (cancelled) return ['The validation run was cancelled.'];
  if (results?.detect?.result !== 'success') return ['Change detection did not succeed.'];
  const reportedCore = decode(results.core?.outputs?.results);
  const plan = full ? {
    validate: Object.fromEntries(requiredJobs.map(id => [id, true])),
    core: Object.fromEntries([...new Set([...requiredCoreJobs, ...Object.keys(reportedCore ?? {})])].map(id => [id, true])),
  } : decode(results.detect.outputs?.plan);
  if (full && ready) {
    for (const id of readyOmissions(decode(results.detect.outputs?.plan), ready.sha)) {
      if (id.startsWith('core/')) plan.core[id.slice(5)] = false;
      else plan.validate[id] = false;
    }
    plan.validate.core = Object.values(plan.core).some(Boolean);
  }
  if (!object(plan?.validate) || !object(plan?.core)
      || !requiredJobs.every(id => Object.hasOwn(plan.validate, id))
      || plan.validate.validate !== true || plan.validate['workflow-lint'] !== true
      || !Object.keys(plan.core).length || plan.validate.core !== Object.values(plan.core).some(value => value === true)) {
    return ['Missing or invalid job plan.'];
  }
  const errors = [];
  function check(expected, actual, prefix = '') {
    if (!object(actual)) { errors.push(`Missing ${prefix || 'validation '}job results.`); return; }
    for (const id of new Set([...Object.keys(expected), ...Object.keys(actual)])) {
      if (!Object.hasOwn(expected, id) || typeof expected[id] !== 'boolean') {
        errors.push(`Invalid or missing selection for ${prefix}${id}.`);
        continue;
      }
      const job = actual[id];
      if (job?.result === 'skipped' && expected[id] === false) continue;
      if (job?.result !== 'success') { errors.push(`${prefix}${id} did not succeed (${job?.result ?? 'missing'}).`); continue; }
      if (!prefix && id === 'validate' && job.outputs?.['core-coverage'] !== 'true') errors.push('The core coverage check did not complete successfully.');
    }
  }
  const { detect, ...top } = results;
  check(plan.validate, top);
  if (top.core?.result === 'success') check(plan.core, reportedCore, 'core/');
  return errors;
}

// A ready pull request's run tests GitHub's merge commit of its head into the
// base tip at the time of the event. Re-read the pull request and its base at
// gate time. Reject an older head or another target branch. Reject an older
// base unless its merge queue is confirmed to revalidate against the current
// base.
export function freshnessErrors(tested, current) {
  if (!tested || !current) return ['Could not re-read the pull request and its base branch. Re-run this job.'];
  if (tested.parents !== 2 || ![tested.base, tested.head, current.base, current.head].every(sha => /^[\da-f]{40}$/i.test(sha ?? ''))
      || typeof tested.ref !== 'string' || !tested.ref) {
    return ['The tested commit is not a pull request merge commit with a known base.'];
  }
  const errors = [];
  if (current.ref !== tested.ref) errors.push(`The pull request now targets ${current.ref}; this run tested ${tested.ref}.`);
  if (current.head !== tested.head) errors.push(`The pull request head is now ${current.head}; this run tested ${tested.head}.`);
  if (current.ref === tested.ref && current.base !== tested.base && current.mergeQueue !== true) {
    errors.push(`Base branch ${tested.ref} moved from ${tested.base} to ${current.base} after this run's merge commit was made. `
      + 'Push, update the branch, or close and reopen the pull request to validate against the current base.');
  }
  return errors;
}

// Reads JSON, or the raw bytes of a download, from the repository's REST
// API, retrying after each delay. The error names no URL: network errors may
// include internal addresses.
function repositoryReader({ api, token, repository, request, delays, deadline, timeout = 15_000 }) {
  const endpoint = new URL(`repos/${repository}/`, api.endsWith('/') ? api : api + '/');
  return async function get(path, binary = false) {
    for (let attempt = 0; ; attempt++) {
      try {
        deadline?.throwIfAborted();
        const timer = AbortSignal.timeout(timeout);
        const response = await request(new URL(path, endpoint), {
          headers: { Authorization: `Bearer ${token}`, Accept: 'application/vnd.github+json' },
          signal: deadline ? AbortSignal.any([deadline, timer]) : timer,
        });
        if (response.ok) {
          const data = binary ? Buffer.from(await response.arrayBuffer()) : await response.json();
          deadline?.throwIfAborted();
          return data;
        }
      } catch {
        // Network errors may include internal URLs. Do not copy them to logs.
      }
      if (deadline?.aborted || attempt >= delays.length) throw Error('GitHub API unavailable');
      await new Promise(done => setTimeout(done, delays[attempt]));
    }
  };
}

const branchTip = async (get, name) =>
  (await get('git/ref/heads/' + name.split('/').map(encodeURIComponent).join('/')))?.object?.sha;

// Actions uses the stack's target as GITHUB_BASE_REF. The REST pull names
// the preceding layer instead. Walk the tested merge's first-parent chain
// back to the target, checking each layer against its live branch.
async function stackBase(get, pull, pr, ref, base) {
  const meta = pull.stack;
  if (!Number.isSafeInteger(meta?.number) || !Number.isSafeInteger(meta.id) || meta.base?.ref !== ref
      || !Number.isSafeInteger(meta.position) || meta.position < 2) return;
  const stack = await get(`stacks/${meta.number}`);
  if (stack?.id !== meta.id || stack.number !== meta.number || stack.open !== true || stack.base?.ref !== ref
      || !Array.isArray(stack.pull_requests)) return;
  // GitHub counts merged PRs in both size and position. Locate this PR
  // before selecting the open layers that still contribute merge parents.
  const top = stack.pull_requests[meta.position - 1];
  if (stack.pull_requests.length !== meta.size || top?.state !== 'open' || top.number !== Number(pr)
      || top.head?.sha !== pull.head?.sha || top.base?.ref !== pull.base?.ref || top.base?.sha !== pull.base?.sha) return;
  const prefix = stack.pull_requests.slice(0, meta.position);
  if (prefix.some(layer => !['open', 'closed'].includes(layer?.state))) return;
  const layers = prefix.filter(layer => layer.state === 'open');
  if (layers.length < 2) return;
  // GitHub can merge directly over the live predecessor when the stack
  // is linear. In that case each lower head must be a single commit on
  // its advertised base, all the way back to the target.
  const linear = base === pull.base.sha;
  if (linear && (!top.head.ref || top.head.ref !== pull.head.ref
      || await branchTip(get, top.head.ref) !== top.head.sha)) return;
  for (let i = layers.length - 1; i > 0; i--) {
    const lower = layers[i - 1];
    const { head } = lower;
    const expected = layers[i].base;
    if (!head?.ref || head.ref !== expected?.ref || head.sha !== expected.sha
        || !/^[\da-f]{40}$/i.test(base) || !/^[\da-f]{40}$/i.test(head.sha)
        || await branchTip(get, head.ref) !== head.sha) return;
    const commit = await get(`commits/${base}`);
    const parents = commit?.parents;
    if (!Array.isArray(parents)) return;
    if (linear) {
      if (base !== head.sha || commit.sha !== base || parents.length !== 1
          || parents[0]?.sha !== lower.base?.sha || !/^[\da-f]{40}$/i.test(parents[0]?.sha)) return;
    } else if (parents.length !== 2 || parents[1]?.sha !== head.sha) return;
    base = parents[0]?.sha;
  }
  if (layers[0].base?.ref === ref && layers[0].base.sha === base && meta.base.sha === base) return base;
}

export async function readFreshness({ api, token, repository, sha, pr, ref, requireQueue = false, request = fetch, delays = [500, 1500] }) {
  if (!api || !token || !/^[\w.-]+\/[\w.-]+$/.test(repository ?? '') || !/^[\da-f]{40}$/i.test(sha ?? '')
      || !/^[1-9]\d*$/.test(String(pr ?? ''))) return {};
  const get = repositoryReader({ api, token, repository, request, delays });
  try {
    const commit = await get(`commits/${sha}`);
    const pull = await get(`pulls/${pr}`);
    const branch = String(pull?.base?.ref ?? '');
    const parents = Array.isArray(commit?.parents) ? commit.parents.map(parent => parent?.sha) : [];
    const tested = { parents: parents.length, base: parents[0], head: parents[1], ref };
    const current = { ref: branch, head: pull?.head?.sha };
    if (branch && branch !== ref && pull.stack) {
      const root = await stackBase(get, pull, pr, ref, tested.base);
      if (!root) return {};
      tested.base = root;
      tested.layer = { id: pull.stack.id, position: pull.stack.position, target: ref, ref: branch, sha: pull.base.sha };
      current.base = await branchTip(get, ref);
      if (current.base !== root) return {};
      current.ref = ref;
    } else {
      current.base = branch && await branchTip(get, branch);
    }
    if (current.ref && current.ref === ref && (requireQueue || current.base !== tested.base)) {
      try {
        const path = 'rules/branches/' + encodeURIComponent(current.ref);
        for (let page = 1; ; page++) {
          const rules = await get(`${path}?per_page=100&page=${page}`);
          if (!Array.isArray(rules)) break;
          if (rules.some(rule => rule?.type === 'merge_queue')) {
            current.mergeQueue = true;
            break;
          }
          if (rules.length < 100) break;
        }
      } catch {
        // Keep the base-moved error when the queue cannot be confirmed.
      }
    }
    // A previous upper-layer run also names the trunk, even if the PR has
    // since moved directly onto it. Only a genuine ancestor can be an
    // older trunk tip. A synthetic merge of lower layers is not one.
    if (current.mergeQueue && tested.base !== current.base) {
      if (![tested.base, current.base].every(value => /^[\da-f]{40}$/i.test(value))) return {};
      const comparison = await get(`compare/${tested.base}...${current.base}?per_page=1`);
      if (comparison?.status !== 'ahead' || comparison.merge_base_commit?.sha !== tested.base) return {};
    }
    return { tested, current };
  } catch {
    return {};
  }
}

// On a ready pull request, a label other than `ci:full` or a title or body
// edit changes no validation input, but it still starts a run of this
// workflow for the head commit. GitHub then reads `ci-required` from that
// newest run's check suite and ignores the one in the full run's older suite,
// so a run without its own `ci-required` leaves the pull request unmergeable.
// That run skips every job, and its gate reports the `ci-required`
// conclusion of the newest full run of the same pull request for the same
// head commit and base branch, waiting while that run is still in progress.
// carryTitle only labels the run for people; carryVerdict reads it in one
// case only, where selecting on it can only fail closed.
export const carryTitle = 'Unchanged validation inputs';

// Every full ready pull request run's gate records whose run it is, success
// or failure, in an artifact named for the run attempt. GitHub's own record of
// a run's pull requests is computed live from open pull requests that share
// its head, so it cannot tell a stacked pull request's run or a run against
// an earlier base from this pull request's run; the proof is fixed when the
// run's gate decides.
export const proofName = 'ci-required-proof';
export const proofFile = 'ci-required-proof.json';
export function gateProof({ repository, pr, run, attempt, tested, ref, passed }) {
  return { version: 1, repository, pr: Number(pr), run: Number(run), attempt: Number(attempt),
    head: tested?.head ?? null, baseRef: tested?.layer?.ref ?? ref ?? null, baseSha: tested?.layer?.sha ?? tested?.base ?? null,
    ...(tested?.layer ? { stack: { id: tested.layer.id, position: tested.layer.position, target: tested.layer.target } } : {}),
    passed: passed === true };
}

// Runs that may hold the full result for this head: pull request runs of this
// workflow for the same head commit, head repository and head branch, other
// than this one, newest first. Which pull request and base a run belongs to is
// read from its proof (see proofVerdict), not from the run's live list.
export function carryCandidates(runs, { self, head, repo, branch }) {
  if (!Number.isSafeInteger(repo) || typeof branch !== 'string' || !branch) return [];
  return (Array.isArray(runs) ? runs : [])
    .filter(run => object(run) && Number.isSafeInteger(run.id) && run.id !== self && run.head_sha === head
      && run.event === 'pull_request' && run.head_repository?.id === repo && run.head_branch === branch)
    .sort((a, b) => b.id - a.id);
}

// What one candidate run's jobs say. Any run still in progress is waited for,
// a full run and another carried run alike: a newer carried run cancels an
// older one, which then finishes and is judged here. A finished run is judged
// by its jobs, not by its author-controlled title: every full run, draft or
// ready, runs `validate`. A carried run or unchanged draft skips it.
// A finished run with no jobs was cancelled
// before it started; it is passed over only if it is titled as a carried run
// (a newer edit replaced it while it was pending), and fails closed otherwise.
// A full run needs its proof; a draft run reports `ci-draft` and fails.
export function carryVerdict(run, jobs) {
  if (run?.status !== 'completed') return { state: 'wait', message: `Waiting for run ${run?.id} to finish.` };
  if (!Array.isArray(jobs)) return { state: 'fail', message: `Could not read the jobs of run ${run.id}.` };
  if (!jobs.length) {
    return [carryTitle, 'Carry forward ci-required (unchanged input)'].includes(run.display_title) ? { state: 'skip' }
      : { state: 'fail', message: `Run ${run.id} for this head was cancelled before any job started. Push a commit or add the ci:full label.` };
  }
  const validate = jobs.filter(job => job?.name === 'validate');
  if (jobs.some(job => job?.name === 'ci-unchanged') || validate.length === 1 && validate[0].conclusion === 'skipped') return { state: 'skip' };
  if (validate.length !== 1) return { state: 'fail', message: `Run ${run.id} for this head did not run validate.` };
  const gates = jobs.filter(job => job?.name === 'ci-required');
  if (gates.length !== 1) return { state: 'fail', message: `Full run ${run.id} for this head reported no ci-required job.` };
  return { state: 'proof', passed: gates[0].status === 'completed' && gates[0].conclusion === 'success',
    conclusion: gates[0].conclusion ?? gates[0].status };
}

// What a full run's proof says about it. A proof for another pull request (a
// stacked pull request from the same branch) or for an earlier base of this
// one (before a retarget) passes the run over. A missing or inconsistent proof
// fails closed. The run passes only if its gate job and its proof both passed.
export function proofVerdict(run, gate, proof, { repository, pr, head, base, pull }) {
  if (!object(proof)) {
    return { state: 'fail', message: `Full run ${run.id} for this head has no readable ${proofName} artifact. Push a commit or add the ci:full label.` };
  }
  if (proof.version !== 1 || proof.repository !== repository || proof.run !== run.id || proof.attempt !== run.run_attempt
      || !Number.isSafeInteger(proof.pr) || typeof proof.baseRef !== 'string' || typeof proof.passed !== 'boolean') {
    return { state: 'fail', message: `The ${proofName} artifact of run ${run.id} does not describe that run.` };
  }
  if (proof.pr !== pr || proof.baseRef !== base) return { state: 'skip' };
  // Match readFreshness: a PR can target the trunk directly while still
  // occupying position two or higher after its predecessors have merged.
  // Carry-forward does not repeat the queue and ancestry checks. Require
  // the exact base commit for every stack position, including the trunk.
  if (pull?.stack && (!/^[\da-f]{40}$/i.test(proof.baseSha) || proof.baseSha !== pull.base?.sha)) return { state: 'skip' };
  const upperLayer = pull?.stack && pull.stack.base?.ref !== base;
  if (proof.stack || upperLayer) {
    if (!proof.stack || !upperLayer || proof.stack.id !== pull.stack.id || proof.stack.position !== pull.stack.position
        || proof.stack.target !== pull.stack.base?.ref) return { state: 'skip' };
  }
  if (!proof.passed || !gate.passed || proof.head !== head) {
    return { state: 'fail', message: `ci-required in full run ${run.id} for this head concluded ${gate.passed && !proof.passed ? 'failure' : gate.conclusion}. `
      + 'After a re-run of that run passes, re-run this job.' };
  }
  return { state: 'pass', message: `Full run ${run.id} for this head and base passed ci-required.` };
}

function unzip(bytes, file) {
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-ci-proof-'));
  try {
    writeFileSync(join(directory, 'proof.zip'), bytes);
    return JSON.parse(execFileSync('unzip', ['-p', join(directory, 'proof.zip'), file], { encoding: 'utf8', maxBuffer: 64_000, timeout: 5000 }));
  } finally { rmSync(directory, { recursive: true, force: true }); }
}

// Reports the ci-required conclusion of the newest full run of this pull
// request for this run's head commit and the current base. Returns the errors
// that fail the gate; none means it passed. Fails closed on a moved head, an
// unreadable API or proof, a full run that is still running after the given
// number of polls, and no full run after `grace` polls (GitHub can list a
// just-created run late).
export async function carryForward({ api, token, repository, run, pr, request = fetch, delays = [1000, 5000, 15000],
  interval = 60_000, polls = Infinity, grace = 3, wait = ms => new Promise(done => setTimeout(done, ms)), log = console.log }) {
  if (!api || !token || !/^[\w.-]+\/[\w.-]+$/.test(repository ?? '') || !/^[1-9]\d*$/.test(String(run ?? ''))
      || !/^[1-9]\d*$/.test(String(pr ?? ''))) return ['Missing the run context needed to carry ci-required forward.'];
  const get = repositoryReader({ api, token, repository, request, delays });
  const self = Number(run);
  try {
    const own = await get(`actions/runs/${self}`);
    const head = own?.head_sha;
    if (!/^[\da-f]{40}$/i.test(head ?? '') || !Number.isSafeInteger(own?.workflow_id)
        || !Number.isSafeInteger(own?.head_repository?.id) || typeof own?.head_branch !== 'string' || !own.head_branch) {
      return ['Could not read this run\'s head commit, branch and workflow.'];
    }
    async function jobs(id) {
      const all = [];
      for (let page = 1; page <= 10; page++) {
        const list = await get(`actions/runs/${id}/jobs?filter=latest&per_page=100&page=${page}`);
        if (!Array.isArray(list?.jobs)) return undefined;
        all.push(...list.jobs);
        if (list.jobs.length < 100 || all.length >= list.total_count) return all;
      }
      return undefined;
    }
    async function proof(candidate) {
      if (!Number.isSafeInteger(candidate.run_attempt) || candidate.run_attempt < 1) return undefined;
      const name = `${proofName}-${candidate.run_attempt}`;
      const list = await get(`actions/runs/${candidate.id}/artifacts?${new URLSearchParams({ name, per_page: '10' })}`);
      const found = (Array.isArray(list?.artifacts) ? list.artifacts : [])
        .filter(item => item?.name === name && !item.expired && Number.isSafeInteger(item.id) && item.size_in_bytes <= 64_000);
      if (found.length !== 1) return undefined;
      try { return unzip(await get(`actions/artifacts/${found[0].id}/zip`, true), proofFile); } catch { return undefined; }
    }
    let reported;
    let missing = 0;
    for (let poll = 1; ; poll++) {
      const pull = await get(`pulls/${pr}`);
      if (pull?.head?.sha !== head) return [`The pull request head is now ${pull?.head?.sha}; this run is for ${head}.`];
      const base = pull?.base?.ref;
      if (typeof base !== 'string' || !base) return ['Could not read the pull request\'s base branch.'];
      const query = new URLSearchParams({ head_sha: head, event: 'pull_request', per_page: '100' });
      const list = await get(`actions/workflows/${own.workflow_id}/runs?${query}`);
      if (!Array.isArray(list?.workflow_runs)) return ['Could not list the runs for this head.'];
      let verdict = { state: 'skip' };
      for (const candidate of carryCandidates(list.workflow_runs, { self, head, repo: own.head_repository.id, branch: own.head_branch })) {
        // A run still in progress is not read job by job; its jobs can still change.
        verdict = carryVerdict(candidate, candidate.status === 'completed' ? await jobs(candidate.id) : undefined);
        if (verdict.state === 'proof') {
          verdict = proofVerdict(candidate, verdict, await proof(candidate), { repository, pr: Number(pr), head, base, pull });
        }
        if (verdict.state !== 'skip') break;
      }
      if (verdict.state === 'skip') {
        if (++missing >= grace) {
          return [`No full validation run of this pull request against ${base} exists for head ${head}. Push a commit or add the ci:full label.`];
        }
        verdict = { state: 'wait', message: 'No full run of this pull request is listed for this head yet.' };
      } else {
        missing = 0;
      }
      if (verdict.state === 'pass') { log(verdict.message); return []; }
      if (verdict.state === 'fail') return [verdict.message];
      if (poll >= polls) return [`Gave up waiting for the full run for head ${head}. Re-run this job after it finishes.`];
      if (verdict.message !== reported) log(reported = verdict.message);
      await wait(interval);
    }
  } catch {
    return ['Could not read this pull request\'s runs from GitHub. Re-run this job.'];
  }
}

const validationPath = '.github/workflows/validate.yaml';
const validSha = value => typeof value === 'string' && /^[a-f0-9]{40}$/.test(value);
const positiveInt = value => Number.isSafeInteger(value) && value > 0;
const repoName = value => typeof value === 'string' && /^[\w.-]+\/[\w.-]+$/.test(value);
const sameRepo = (a, b) => repoName(a) && a.toLowerCase() === b.toLowerCase();
const mainFallback = (reason, queueRunUrl = '') => ({ verified: false, reason, queueRunUrl });

export function queueCandidates(runs, { repository, sha, workflowId, self }) {
  return runs.filter(run => run.id !== self && run.head_sha === sha && run.event === 'merge_group'
    && run.workflow_id === workflowId && run.path === validationPath
    && /^gh-readonly-queue\/main\/.+/.test(run.head_branch)
    && sameRepo(run.repository?.full_name, repository) && sameRepo(run.head_repository?.full_name, repository))
    .sort((a, b) => b.id - a.id);
}

// The aggregate at the landed SHA already checks requiredJobs and
// requiredCoreJobs, including the outputs of the reusable workflows. REST
// job names are display names and may include caller and matrix labels.
export function queueAttemptReason(run, jobs) {
  if (!positiveInt(run.run_attempt)) return 'Malformed queue run attempt.';
  if (['queued', 'in_progress', 'pending', 'requested', 'waiting'].includes(run.status)) {
    return run.run_attempt > 1 ? 'A newer queue attempt is still pending.' : 'The queue run is still pending.';
  }
  if (run.status !== 'completed' || typeof run.conclusion !== 'string' || !run.conclusion) return 'Malformed queue run result.';
  if (run.conclusion !== 'success') {
    return run.run_attempt > 1 ? 'The latest queue attempt was unsuccessful.' : 'The queue run was unsuccessful.';
  }
  if (jobs === undefined) return '';
  if (!jobs.every(job => object(job) && positiveInt(job.id) && job.run_id === run.id
      && job.head_sha === run.head_sha && positiveInt(job.run_attempt) && typeof job.name === 'string'
      && job.status === 'completed' && typeof job.conclusion === 'string' && job.conclusion)) {
    return 'Malformed or incomplete queue job results.';
  }
  const gates = jobs.filter(job => job.name === 'ci-required');
  if (gates.length !== 1 || gates[0].conclusion !== 'success') return 'Expected one successful queue job named ci-required.';
  const gate = gates[0];
  // GitHub labels carried jobs with the latest attempt number too, but keeps
  // their original start time. The aggregate itself must have executed again.
  if (gate.run_attempt !== run.run_attempt || !(Date.parse(gate.started_at) >= Date.parse(run.run_started_at))) {
    return 'ci-required did not run in the latest queue attempt.';
  }
  const validation = jobs.filter(job => job.name === 'validate');
  if (validation.length !== 1 || validation[0].conclusion !== 'success') return 'Expected one successful queue job named validate.';
  if (jobs.some(job => !['success', 'skipped'].includes(job.conclusion))) return 'The queue job set contains an unsuccessful job.';
  return '';
}

export async function readMainValidation({ api = 'https://api.github.com', token, repository, sha, run,
  request = fetch, delays = [300, 900] }) {
  if (!api || !token || !repoName(repository) || !validSha(sha)
      || (run !== undefined && !positiveInt(Number(run)))) {
    return mainFallback('Missing or invalid main validation context.');
  }
  const context = { repository, sha, self: Number(run) };
  try {
    const get = repositoryReader({ api, token, repository, request, delays,
      deadline: AbortSignal.timeout(60_000), timeout: 10_000 });
    async function pages(path, key, perPage = 100) {
      const entries = [];
      const ids = new Set();
      let total;
      for (let page = 1; page <= Math.ceil(1_000 / perPage); page++) {
        const data = await get(`${path}&per_page=${perPage}&page=${page}`);
        const items = data?.[key];
        total ??= data?.total_count;
        if (!Array.isArray(items) || !Number.isSafeInteger(total) || total < 0 || data.total_count !== total
            || items.length !== Math.min(perPage, total - entries.length)) break;
        for (const item of items) {
          if (!positiveInt(item?.id) || ids.has(item.id)) throw Error('Invalid GitHub list entry');
          ids.add(item.id);
        }
        entries.push(...items);
        if (entries.length === total) return entries;
      }
      throw Error('Incomplete GitHub list');
    }

    const workflow = await get('actions/workflows/validate.yaml');
    if (workflow?.path !== validationPath || !positiveInt(workflow.id)) {
      return mainFallback('Could not identify the validation workflow.');
    }
    context.workflowId = workflow.id;
    const runs = await pages(`actions/workflows/${workflow.id}/runs?event=merge_group&head_sha=${sha}`, 'workflow_runs');
    if (runs.some(candidate => !validSha(candidate.head_sha) || !positiveInt(candidate.workflow_id)
        || ![candidate.path, candidate.event, candidate.head_branch].every(value => typeof value === 'string' && value)
        || ![candidate.repository?.full_name, candidate.head_repository?.full_name].every(repoName))) {
      return mainFallback('Malformed queue run metadata.');
    }
    const candidates = queueCandidates(runs, context);
    if (!candidates.length) return mainFallback('No exact-SHA main queue run.');
    const queueRunUrl = `https://github.com/${repository}/actions/runs/${candidates[0].id}`;
    const outcomes = [];
    for (const candidate of candidates) {
      let reason = queueAttemptReason(candidate);
      if (!reason) {
        const path = `actions/runs/${candidate.id}`;
        // The Actions API can return 502 for larger job pages on reruns.
        const jobs = await pages(`${path}/jobs?filter=latest`, 'jobs', 30);
        const latest = await get(path);
        // A re-run may start while reading the latest job pages.
        reason = latest?.id !== candidate.id || !queueCandidates([latest], context).length
          || latest.run_attempt !== candidate.run_attempt || latest.status !== candidate.status || latest.conclusion !== candidate.conclusion
          ? 'The queue attempt changed during verification.' : queueAttemptReason(latest, jobs);
      }
      outcomes.push(reason);
    }
    if (outcomes.some(reason => reason !== outcomes[0])) return mainFallback('Queue results for this SHA disagree.', queueRunUrl);
    if (outcomes[0]) return mainFallback(outcomes[0], queueRunUrl);

    return { verified: true, reason: 'Exact-SHA queue validation passed.', queueRunUrl };
  } catch {
    return mainFallback('Queue validation data was inaccessible or incomplete.');
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  if (process.argv[2] === '--verify-main') {
    const env = process.env;
    const mode = env.MAIN_VALIDATION_MODE === 'enforce' ? 'enforce' : 'shadow';
    const result = await readMainValidation({
      api: env.GITHUB_API_URL, token: env.GATE_TOKEN, repository: env.GITHUB_REPOSITORY,
      sha: env.GITHUB_SHA, run: env.GITHUB_RUN_ID,
    });
    const { verified, reason, queueRunUrl } = result;
    const outcome = verified ? `Verified \`${env.GITHUB_SHA}\` in the [successful queue run](${queueRunUrl}).` : `Full validation: ${reason}`;
    const summary = mode === 'shadow' ? `Shadow mode runs full validation. Enforce mode verdict: ${outcome}` : outcome;
    if (env.GITHUB_STEP_SUMMARY) appendFileSync(env.GITHUB_STEP_SUMMARY, summary + '\n');
    if (env.GITHUB_OUTPUT) appendFileSync(env.GITHUB_OUTPUT,
      `verified=${verified}\nreason=${reason}\nqueue-run-url=${queueRunUrl}\nmode=${mode}\n`);
    console.log(JSON.stringify(result));
    process.exit(0);
  }
  if (process.env.UNCHANGED_INPUT === 'true') {
    if (process.env.GITHUB_EVENT_NAME === 'pull_request' && process.env.DRAFT_FEEDBACK === 'true') {
      // This job is named ci-unchanged. It cannot provide a ready PR proof.
      console.log('Draft metadata changed. No validation ran.');
      process.exit(0);
    }
    // Label and title or body events on a ready pull request validate nothing
    // themselves. This run's suite is now the newest for the head, so it must
    // report the full run's ci-required conclusion. See carryTitle.
    console.log('No validation input changed. Carrying forward ci-required from the newest full run for this head.');
    const errors = await carryForward({
      api: process.env.GITHUB_API_URL, token: process.env.GATE_TOKEN, repository: process.env.GITHUB_REPOSITORY,
      run: process.env.GITHUB_RUN_ID, pr: process.env.PR_NUMBER,
    });
    for (const error of errors) console.error(error);
    process.exit(errors.length ? 1 : 0);
  }
  const results = decode(process.env.RESULTS);
  const draft = process.env.DRAFT_FEEDBACK === 'true';
  const stage = process.env.CI_STAGE;

  const scoped = stage === 'ready' || stage === 'draft';
  const ready = scoped || (!stage && !draft && process.env.BASE_CHECK === 'true') ? { sha: process.env.GITHUB_SHA } : undefined;
  const errors = stage ? stageErrors(results, {
    stage, draft, sha: process.env.GITHUB_SHA, pullRequest: process.env.GITHUB_EVENT_NAME === 'pull_request',
  }) : [];
  if (stage) {
    delete results.smoke;
  }
  errors.push(...gateErrors(results, process.env.RUN_CANCELLED === 'true', {
    full: true, ready,
  }));
  if (ready && process.env.GITHUB_STEP_SUMMARY) {
    const omitted = readyOmissions(decode(results?.detect?.outputs?.plan), ready.sha);
    appendFileSync(process.env.GITHUB_STEP_SUMMARY, [
      '## ' + (draft ? 'Draft' : 'Ready') + ' validation',
      '- Deferred to full validation: ' + (omitted.join(', ') || 'none'),
      '- Every other required job must succeed.',
      '',
    ].join('\n'));
  }
  if (process.env.BASE_CHECK === 'true') {
    const { tested, current } = await readFreshness({
      api: process.env.GITHUB_API_URL, token: process.env.GATE_TOKEN, repository: process.env.GITHUB_REPOSITORY,
      sha: process.env.GITHUB_SHA, pr: process.env.PR_NUMBER, ref: process.env.GITHUB_BASE_REF, requireQueue: scoped,
    });
    errors.push(...freshnessErrors(tested, current));
    if (scoped && !current?.mergeQueue) errors.push('Merge queue unavailable. Add ci:full to validate this candidate before merging.');
    if (current?.mergeQueue === true) {
      console.log('The merge queue revalidates against the current base.');
    }
    // Record whose run this is for later carried runs; see proofName.
    writeFileSync(proofFile, JSON.stringify(gateProof({
      repository: process.env.GITHUB_REPOSITORY, pr: process.env.PR_NUMBER, run: process.env.GITHUB_RUN_ID,
      attempt: process.env.GITHUB_RUN_ATTEMPT, tested, ref: process.env.GITHUB_BASE_REF, passed: !errors.length,
    })));
  }
  for (const error of errors) console.error(error);
  if (errors.length) process.exitCode = 1;
}
