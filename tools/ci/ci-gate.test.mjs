import assert from 'node:assert/strict';
import { execFile, execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';
import { carryCandidates, carryForward, carryTitle, carryVerdict, freshnessErrors, gateProof, proofVerdict, gateErrors, readFreshness, readMainValidation, requiredCoreJobs, requiredJobs } from './ci-gate.mjs';

const success = outputs => ({ result: 'success', outputs });
function fixture(scope = true) {
  const plan = { validate: { validate: true, 'workflow-lint': true, core: scope }, core: { foundation: scope } };
  const results = {
    detect: success(),
    validate: success({ 'core-coverage': 'true' }),
    'workflow-lint': success(),
    core: scope ? success({ results: JSON.stringify({ foundation: success() }) }) : { result: 'skipped' },
  };
  return { plan, results };
}

for (const [label, change, expected] of [
  ['all selected proofs exist', () => {}, false],
  ['selected job skips', ({ results }) => { results.core.result = 'skipped'; }, true],
  ['selected job fails', ({ results }) => { results.core.result = 'failure'; }, true],
  ['selected job cancelled', ({ results }) => { results.core.result = 'cancelled'; }, true],
  ['unselected job failure', ({ results }) => { results.core.outputs.results = '{"foundation":{"result":"success"},"followup":{"result":"failure"}}'; }, true],
  ['missing coverage proof', ({ results }) => { delete results.validate.outputs['core-coverage']; }, true],
  ['missing job', ({ results }) => { delete results['workflow-lint']; }, true],
  ['unknown job', ({ results }) => { results.extra = { result: 'skipped' }; }, true],
  ['bad plan flag', ({ plan }) => { plan.core.foundation = 'false'; }, true],
  ['missing selection', ({ plan }) => { delete plan.core.foundation; plan.core.followup = true; }, true],
  ['detector fails', ({ results }) => { results.detect.result = 'failure'; }, true],
  ['detector cancelled', ({ results }) => { results.detect.result = 'cancelled'; }, true],
  ['unexpected nested skip', ({ results }) => { results.core.outputs.results = '{"foundation":{"result":"skipped"}}'; }, true],
  ['missing nested result', ({ results }) => { results.core.outputs.results = '{}'; }, true],
]) test(label, () => {
  const input = fixture();
  change(input);
  input.results.detect.outputs = { plan: JSON.stringify(input.plan) };
  assert.equal(gateErrors(input.results).length > 0, expected);
});

test('unselected skips require a successful detector and cancellation cannot pass', () => {
  const { plan, results } = fixture(false);
  results.detect.outputs = { plan: JSON.stringify(plan) };
  assert.deepEqual(gateErrors(results), []);
  assert.notDeepEqual(gateErrors(results, true), []);
  results.detect.result = 'skipped';
  assert.notDeepEqual(gateErrors(results), []);
});

test('a core job can skip while another core job succeeds', () => {
  const { plan, results } = fixture();
  plan.core.followup = false;
  results.core.outputs.results = '{"foundation":{"result":"success"},"followup":{"result":"skipped"}}';
  results.detect.outputs = { plan: JSON.stringify(plan) };
  assert.deepEqual(gateErrors(results), []);
});

const sha = digit => digit.repeat(40);

function mainFixture() {
  const context = { repository: 'owner/repo', sha: sha('2'), run: '7', token: 'fixture', delays: [] };
  const workflow = { id: 8, path: '.github/workflows/validate.yaml' };
  const repository = { full_name: context.repository };
  const run = { id: 9, path: workflow.path, workflow_id: workflow.id, event: 'merge_group', head_sha: context.sha,
    head_branch: 'gh-readonly-queue/main/pr-1-abc', repository, head_repository: repository,
    run_attempt: 1, run_started_at: '2026-12-10T16:02:22Z', status: 'completed', conclusion: 'success' };
  const job = (name, id, conclusion = 'success') => ({ id, name, conclusion, run_id: run.id, run_attempt: 1,
    head_sha: context.sha, status: 'completed', started_at: '2026-12-10T16:02:27Z' });
  const jobs = [job('validate', 11), job('ci-required', 12), job('Core / Example (Linux)', 13), job('optional', 14, 'skipped')];
  const fixture = { context, workflow, run, latest: run, runs: [run], jobs, job,
    jobCount: entries => entries.length };
  function page(entries, url) {
    const key = url.pathname.endsWith('/jobs') ? 'jobs' : 'workflow_runs';
    const perPage = Number(url.searchParams.get('per_page'));
    assert.equal(perPage, key === 'jobs' ? 30 : 100);
    const offset = (Number(url.searchParams.get('page')) - 1) * perPage;
    const total = entries && (key === 'jobs' ? fixture.jobCount(entries, offset) : entries.length);
    return entries && { total_count: total, [key]: entries.slice(offset, offset + perPage) };
  }
  fixture.response = url => {
    const path = url.pathname.replace('/repos/owner/repo/', '');
    const additional = fixture.runs?.slice(1).find(candidate => path.startsWith(`actions/runs/${candidate.id}`));
    const value = ({
      'actions/workflows/validate.yaml': fixture.workflow,
      'actions/workflows/8/runs': () => {
        assert.equal(url.searchParams.get('event'), 'merge_group');
        assert.equal(url.searchParams.get('head_sha'), context.sha);
        return page(fixture.runs, url);
      },
      'actions/runs/9/jobs': () => {
        assert.equal(url.searchParams.get('filter'), 'latest');
        return page(fixture.jobs, url);
      },
      'actions/runs/9': fixture.latest,
    })[path] ?? (additional && (path.endsWith('/jobs')
      ? () => page(fixture.jobs.map(entry => ({ ...entry, run_id: additional.id })), url) : additional));
    return typeof value === 'function' ? value() : value;
  };
  fixture.read = () => readMainValidation({ ...context, request: async url => {
    const value = fixture.response(url);
    return value === undefined ? { ok: false } : { ok: true, json: async () => value };
  } });
  return fixture;
}

test('main validation verifies the exact SHA and reads every latest-job page', async () => {
  const input = mainFixture();
  input.jobs.unshift(...Array.from({ length: 73 }, (_, i) => input.job(`matrix (${i})`, i + 20)));
  const offsets = [];
  input.jobCount = (jobs, offset) => {
    offsets.push(offset);
    return jobs.length;
  };
  assert.deepEqual(await input.read(), { verified: true, reason: 'Exact-SHA queue validation passed.',
    queueRunUrl: 'https://github.com/owner/repo/actions/runs/9' });
  assert.deepEqual(offsets, [0, 30, 60]);
  input.jobs.at(-1).conclusion = 'timed_out';
  assert.match((await input.read()).reason, /unsuccessful job/);
  input.jobs.at(-1).conclusion = 'success';
  input.jobCount = (jobs, offset) => jobs.length + Number(offset > 0);
  assert.deepEqual(await input.read(), { verified: false, reason: 'Queue validation data was inaccessible or incomplete.', queueRunUrl: '' });
});

test('main validation rejects a job ID repeated on a later page', async () => {
  const input = mainFixture();
  input.jobs.push(...Array.from({ length: 30 - input.jobs.length }, (_, i) => input.job(`matrix (${i})`, i + 20)));
  input.jobs.push(input.jobs.at(-1));
  assert.deepEqual(await input.read(), {
    verified: false, reason: 'Queue validation data was inaccessible or incomplete.', queueRunUrl: '',
  });
});

function partialRerun(input, gateStartedAt) {
  input.run.run_attempt = 2;
  input.run.run_started_at = '2026-12-10T16:16:51Z';
  for (const job of input.jobs) {
    job.run_attempt = 2;
    job.id += 100;
  }
  input.jobs[1].started_at = gateStartedAt;
}

test('main validation accepts carried successes when the queue gate ran again', async () => {
  const input = mainFixture();
  partialRerun(input, '2026-12-10T16:22:45Z');
  assert.equal((await input.read()).verified, true);
});

test('main validation accepts multiple queue runs only when each provides successful evidence', async () => {
  const input = mainFixture();
  input.runs.push({ ...input.run, id: 10 });
  const result = await input.read();
  assert.equal(result.verified, true);
  assert.match(result.queueRunUrl, /\/10$/);
});

for (const [label, change, reason] of [
  ['direct push or queue bypass', input => { input.runs = []; }, /No exact-SHA/],
  ['changed batch, squash, or rebase SHA', ({ run }) => { run.head_sha = sha('3'); }, /No exact-SHA/],
  ['another workflow path', ({ run }) => { run.path = '.github/workflows/other.yaml'; }, /No exact-SHA/],
  ['another workflow ID', ({ run }) => { run.workflow_id = 10; }, /No exact-SHA/],
  ['another queue branch', ({ run }) => { run.head_branch = 'gh-readonly-queue/main-other/pr-1-abc'; }, /No exact-SHA/],
  ['ordinary PR', ({ run }) => { run.event = 'pull_request'; }, /No exact-SHA/],
  ['ordinary push', ({ run }) => { run.event = 'push'; }, /No exact-SHA/],
  ['current push run even with queue metadata', ({ run }) => { run.id = 7; }, /No exact-SHA/],
  ['fork head', ({ run }) => { run.head_repository = { full_name: 'fork/repo' }; }, /No exact-SHA/],
  ['fork run repository', ({ run }) => { run.repository = { full_name: 'fork/repo' }; }, /No exact-SHA/],
  ['pending run', ({ run }) => { run.status = 'in_progress'; run.conclusion = null; }, /still pending/],
  ...['failure', 'cancelled', 'timed_out', 'action_required', 'neutral', 'stale', 'skipped', 'startup_failure']
    .map(conclusion => [`run concluded ${conclusion}`, ({ run }) => { run.conclusion = conclusion; }, /run was unsuccessful/]),
  ['failed rerun after earlier success', ({ run }) => { run.run_attempt = 2; run.conclusion = 'failure'; }, /latest queue attempt was unsuccessful/],
  ['pending rerun after earlier success', ({ run }) => { run.run_attempt = 2; run.status = 'queued'; }, /newer queue attempt is still pending/],
  ['successful rerun with a carried gate', input => { partialRerun(input, '2026-12-10T16:13:28Z'); }, /ci-required did not run in the latest/],
  ['unknown gate start time', ({ jobs }) => { jobs[1].started_at = null; }, /ci-required did not run in the latest/],
  ['rerun starts while listing jobs', input => { input.latest = { ...input.run, run_attempt: 2, status: 'queued' }; }, /attempt changed/],
  ['conflicting runs', ({ run, runs }) => { runs.push({ ...run, id: 10, conclusion: 'failure' }); }, /disagree/],
  ['missing gate', ({ jobs }) => { jobs.splice(1, 1); }, /one successful queue job named ci-required/],
  ['duplicate gate', ({ jobs, job }) => { jobs.push(job('ci-required', 15)); }, /one successful queue job named ci-required/],
  ['skipped gate', ({ jobs }) => { jobs[1].conclusion = 'skipped'; }, /one successful queue job named ci-required/],
  ['failed gate', ({ jobs }) => { jobs[1].conclusion = 'failure'; }, /one successful queue job named ci-required/],
  ['missing validate job', ({ jobs }) => { jobs.shift(); }, /one successful queue job named validate/],
  ['cancelled worker', ({ jobs }) => { jobs[2].conclusion = 'cancelled'; }, /unsuccessful job/],
  ['failed worker', ({ jobs }) => { jobs[2].conclusion = 'failure'; }, /unsuccessful job/],
  ['malformed run', ({ run }) => { delete run.repository; }, /Malformed queue run/],
  ['malformed jobs', ({ jobs }) => { delete jobs[2].name; }, /Malformed or incomplete queue job/],
  ['unavailable runs API', input => { input.runs = undefined; }, /inaccessible or incomplete/],
  ['malformed workflow API response', input => { input.workflow = {}; }, /Could not identify/],
  ['missing token', ({ context }) => { delete context.token; }, /Missing or invalid main validation context/],
]) test('main validation falls back for ' + label, async () => {
  const input = mainFixture();
  change(input);
  const result = await input.read();
  assert.equal(result.verified, false);
  assert.match(result.reason, reason);
});

test('main validation stops the current request and retries at the overall deadline', async t => {
  const deadline = new AbortController();
  const perRequest = AbortSignal.timeout;
  t.mock.method(AbortSignal, 'timeout', milliseconds =>
    milliseconds === 60_000 ? deadline.signal : perRequest(milliseconds));
  const input = mainFixture();
  const requests = [];
  let abortedInFlight = false;
  const result = await readMainValidation({ ...input.context, delays: [0, 0],
    request: async (url, { signal }) => {
      requests.push(url.pathname);
      if (requests.length === 2) {
        deadline.abort();
        abortedInFlight = signal.aborted;
        signal.throwIfAborted();
      }
      return { ok: true, json: async () => input.response(url) };
    } });
  assert.deepEqual(requests, ['/repos/owner/repo/actions/workflows/validate.yaml', '/repos/owner/repo/actions/workflows/8/runs']);
  assert.equal(abortedInFlight, true);
  assert.deepEqual(result, { verified: false, reason: 'Queue validation data was inaccessible or incomplete.', queueRunUrl: '' });
});

test('main validation CLI writes the decision and effective mode to Actions', async t => {
  const cli = fileURLToPath(new URL('./ci-gate.mjs', import.meta.url));
  const verifiedReason = 'Exact-SHA queue validation passed.';
  const queueUrl = 'https://github.com/owner/repo/actions/runs/9';
  const verifiedSummary = `Verified \`${sha('2')}\` in the [successful queue run](${queueUrl}).`;
  for (const scenario of [
    { name: 'verified in enforce', mode: 'enforce', effective: 'enforce', summary: verifiedSummary },
    { name: 'fallback in enforce', mode: 'enforce', effective: 'enforce', noRuns: true,
      reason: 'No exact-SHA main queue run.', summary: 'Full validation: No exact-SHA main queue run.' },
    { name: 'verified in shadow', mode: 'shadow', effective: 'shadow',
      summary: 'Shadow mode runs full validation. Enforce mode verdict: ' + verifiedSummary },
    { name: 'verified with an unknown mode', mode: 'other', effective: 'shadow',
      summary: 'Shadow mode runs full validation. Enforce mode verdict: ' + verifiedSummary },
    { name: 'missing context', mode: 'enforce', effective: 'enforce', missingToken: true,
      reason: 'Missing or invalid main validation context.', summary: 'Full validation: Missing or invalid main validation context.' },
  ]) await t.test(scenario.name, async test => {
    const input = mainFixture();
    if (scenario.noRuns) input.runs = [];
    let requests = 0;
    const server = createServer((request, response) => {
      requests++;
      const value = input.response(new URL(request.url, 'http://localhost'));
      response.writeHead(value === undefined ? 404 : 200, { 'Content-Type': 'application/json' });
      response.end(JSON.stringify(value));
    });
    await new Promise(ready => server.listen(0, '127.0.0.1', ready));
    test.after(() => new Promise(done => server.close(done)));
    const dir = mkdtempSync(join(tmpdir(), 'canaveral-main-cli-'));
    test.after(() => rmSync(dir, { recursive: true, force: true }));
    const output = join(dir, 'output'), summary = join(dir, 'summary');
    await promisify(execFile)(process.execPath, [cli, '--verify-main'], { timeout: 5000, env: {
      GITHUB_API_URL: `http://127.0.0.1:${server.address().port}`, GATE_TOKEN: scenario.missingToken ? '' : input.context.token,
      GITHUB_REPOSITORY: input.context.repository, GITHUB_SHA: input.context.sha, GITHUB_RUN_ID: input.context.run,
      MAIN_VALIDATION_MODE: scenario.mode,
      GITHUB_OUTPUT: output, GITHUB_STEP_SUMMARY: summary,
    } });
    assert.equal(readFileSync(output, 'utf8'), [
      `verified=${!scenario.reason}`, `reason=${scenario.reason ?? verifiedReason}`,
      `queue-run-url=${scenario.reason ? '' : queueUrl}`, `mode=${scenario.effective}`, '',
    ].join('\n'));
    assert.equal(readFileSync(summary, 'utf8'), scenario.summary + '\n');
    assert.equal(requests, scenario.missingToken ? 0 : scenario.noRuns ? 2 : 4);
  });
});

test('main validation retries a bounded number of API requests and hides error details', async () => {
  let requests = 0;
  const result = await readMainValidation({ ...mainFixture().context, delays: [0, 0],
    request: async (_url, { signal }) => {
      assert.ok(signal instanceof AbortSignal);
      requests++;
      throw Error('private address from network exception');
    } });
  assert.equal(requests, 3);
  assert.deepEqual(result, { verified: false, reason: 'Queue validation data was inaccessible or incomplete.', queueRunUrl: '' });
});
for (const [label, change, expected] of [
  ['fresh merge commit', () => {}, []],
  ['base moved', ({ current }) => { current.base = sha('9'); }, [/moved from 1{40} to 9{40}/]],
  ['head moved', ({ current }) => { current.head = sha('9'); }, [/head is now 9{40}/]],
  ['base retargeted', ({ current }) => { current.ref = 'other'; current.base = sha('9'); }, [/now targets other/]],
  ['tested commit is not a merge', ({ tested }) => { tested.parents = 1; }, [/not a pull request merge commit/]],
  ['malformed live base', ({ current }) => { current.base = undefined; }, [/not a pull request merge commit/]],
]) test('gate freshness: ' + label, () => {
  const input = { tested: { parents: 2, base: sha('1'), head: sha('2'), ref: 'main' }, current: { ref: 'main', base: sha('1'), head: sha('2') } };
  change(input);
  const errors = freshnessErrors(input.tested, input.current);
  assert.equal(errors.length, expected.length);
  expected.forEach((pattern, index) => assert.match(errors[index], pattern));
});

function stackFixture() {
  const branch = (ref, digit) => ({ ref, sha: sha(digit) });
  const merge = (a, b) => ({ parents: [{ sha: sha(a) }, { sha: sha(b) }] });
  const root = branch('main', '1');
  const first = branch('layers/first', '2');
  const second = branch('second', '3');
  const third = branch('third', '4');
  const layer = (number, base, head) => ({ number, state: 'open', base: { ...base }, head: { ...head } });
  const layers = [layer(5, root, first), layer(6, first, second), layer(7, second, third)];
  const pull = { ...layer(7, second, third), stack: { number: 8, id: 80, position: 3, size: 3, base: root } };
  const stack = { number: 8, id: 80, open: true, base: { ref: 'main' }, pull_requests: layers };
  const answers = {
    'pulls/7': pull, 'stacks/8': stack,
    [`commits/${sha('7')}`]: merge('6', '4'),
    [`commits/${sha('6')}`]: merge('5', '3'),
    [`commits/${sha('5')}`]: merge('1', '2'),
    'git/ref/heads/main': { object: { sha: root.sha } },
    'git/ref/heads/layers/first': { object: { sha: first.sha } },
    'git/ref/heads/second': { object: { sha: second.sha } },
    'rules/branches/main': [{ type: 'merge_queue' }],
  };
  const request = async url => {
    const value = answers[url.pathname.replace('/repos/owner/repo/', '')];
    return { ok: !!value, json: async () => value };
  };
  const read = (ref = 'main') => readFreshness({ api: 'https://example.test', token: 'fixture', repository: 'owner/repo',
    sha: sha('7'), pr: '7', ref, requireQueue: true, request, delays: [] });
  return { answers, pull, stack, layers, read };
}

function linearStackFixture() {
  const input = stackFixture();
  const { answers, pull, layers } = input;
  const [first, lower] = layers;
  layers.shift();
  lower.base = { ...first.base };
  Object.assign(pull.stack, { position: 2, size: 2 });
  answers[`commits/${sha('7')}`].parents[0].sha = lower.head.sha;
  answers[`commits/${lower.head.sha}`] = { sha: lower.head.sha, parents: [{ sha: lower.base.sha }] };
  answers['git/ref/heads/third'] = { object: { sha: pull.head.sha } };
  delete answers[`commits/${sha('6')}`];
  delete answers[`commits/${sha('5')}`];
  delete answers['git/ref/heads/layers/first'];
  return input;
}

test('a linear stack proves the live lower head directly against the target', async () => {
  const { answers, read } = linearStackFixture();
  const { tested, current } = await read();
  assert.deepEqual(freshnessErrors(tested, current), []);
  assert.deepEqual(current, { ref: 'main', base: sha('1'), head: sha('4'), mergeQueue: true });
  assert.equal(tested.base, sha('1'));
  const proof = gateProof({ repository: 'owner/repo', pr: 7, run: 17, attempt: 1, tested, ref: 'main', passed: true });
  assert.deepEqual(proof, { version: 1, repository: 'owner/repo', pr: 7, run: 17, attempt: 1,
    head: sha('4'), baseRef: 'second', baseSha: sha('3'), stack: { id: 80, position: 2, target: 'main' }, passed: true });
  assert.deepEqual(await read('release'), {});

  for (const rules of [[], undefined]) {
    answers['rules/branches/main'] = rules;
    // The scoped CLI still requires this flag even when the proof is fresh.
    assert.notEqual((await read()).current?.mergeQueue, true);
  }
});

for (const [label, change] of [
  ['missing stack metadata from the API', ({ answers }) => { delete answers['stacks/8']; }],
  ['inconsistent immediate base', ({ layers }) => { layers[1].base.sha = sha('9'); }],
  ['moved lower head', ({ answers }) => { answers['git/ref/heads/second'].object.sha = sha('9'); }],
  ['moved upper head', ({ answers }) => { answers['git/ref/heads/third'].object.sha = sha('9'); }],
  ['wrong tested upper head', ({ answers }) => { answers[`commits/${sha('7')}`].parents[1].sha = sha('9'); }],
  ['non-merge tested revision', ({ answers }) => { answers[`commits/${sha('7')}`].parents.pop(); }],
  ['wrong lower commit', ({ answers }) => { answers[`commits/${sha('3')}`].sha = sha('9'); }],
  ['missing lower commit', ({ answers }) => { delete answers[`commits/${sha('3')}`]; }],
  ['wrong lower parent', ({ answers }) => { answers[`commits/${sha('3')}`].parents[0].sha = sha('9'); }],
  ['merge in the direct lower history', ({ answers }) => { answers[`commits/${sha('3')}`].parents.push({ sha: sha('9') }); }],
  ['wrong target in the pull metadata', ({ pull }) => { pull.stack.base.sha = sha('9'); }],
  ['moved target branch', ({ answers }) => { answers['git/ref/heads/main'].object.sha = sha('9'); }],
]) test('linear stack freshness refuses ' + label, async () => {
  const input = linearStackFixture();
  change(input);
  const { tested, current } = await input.read();
  assert.ok(freshnessErrors(tested, current).length);
});

test('the ready gate verifies the synthetic merge of each lower layer against the live stack', async () => {
  const { answers, read } = stackFixture();
  const result = await read();
  assert.deepEqual(freshnessErrors(result.tested, result.current), []);
  assert.equal(result.tested.base, sha('1'));
  assert.equal(result.current.mergeQueue, true);
  delete answers['rules/branches/main'];
  assert.notEqual((await read()).current?.mergeQueue, true);
});

for (const [label, change] of [
  ['not a stack', ({ pull }) => { delete pull.stack; }],
  ['another stack', ({ stack }) => { stack.id++; }],
  ['closed stack', ({ stack }) => { stack.open = false; }],
  ['wrong position', ({ pull }) => { pull.stack.position--; }],
  ['other target', ({ stack }) => { stack.base.ref = 'other'; }],
  ['other PR', ({ layers }) => { layers[2].number++; }],
  ['closed lower layer', ({ layers }) => { layers[0].state = 'closed'; }],
  ['retargeted layer', ({ layers }) => { layers[1].base.ref = 'main'; }],
  ['changed PR head', ({ pull }) => { pull.head.sha = sha('9'); }],
  ['moved intermediate branch', ({ answers }) => { answers['git/ref/heads/layers/first'].object.sha = sha('9'); }],
  ['moved immediate base', ({ answers }) => { answers['git/ref/heads/second'].object.sha = sha('9'); }],
  ['stale stack metadata', ({ answers }) => { answers['git/ref/heads/main'].object.sha = sha('9'); }],
  ['wrong intermediate parent', ({ answers }) => { answers[`commits/${sha('6')}`].parents[1].sha = sha('9'); }],
  ['missing ancestor', ({ answers }) => { delete answers[`commits/${sha('5')}`]; }],
  ['wrong trunk parent', ({ answers }) => { answers[`commits/${sha('5')}`].parents[0].sha = sha('9'); }],
  ['extra parent', ({ answers }) => { answers[`commits/${sha('5')}`].parents.push({ sha: sha('9') }); }],
]) test('stack freshness refuses ' + label, async () => {
  const input = stackFixture();
  change(input);
  const { tested, current } = await input.read();
  assert.ok(freshnessErrors(tested, current).length);
});

test('a closed prefix keeps its stack positions but contributes no synthetic merge', async () => {
  const { answers, layers, read } = stackFixture();
  layers[0].state = 'closed';
  layers[1].base = { ...layers[0].base };
  answers[`commits/${sha('6')}`].parents[0].sha = sha('1');
  delete answers[`commits/${sha('5')}`];
  delete answers['git/ref/heads/layers/first'];
  const { tested, current } = await read();
  assert.deepEqual(freshnessErrors(tested, current), []);
  assert.equal(tested.layer.position, 3);
  assert.equal(tested.layer.ref, 'second');
  assert.equal(tested.base, sha('1'));
  answers['git/ref/heads/second'].object.sha = sha('9');
  assert.equal((await read()).tested, undefined);
});

test('a direct target proof survives a metadata edit after the preceding PR merges', async () => {
  const { answers, pull, layers, read } = stackFixture();
  layers[0].state = layers[1].state = 'closed';
  layers[2].base = pull.base = { ...pull.stack.base };
  answers[`commits/${sha('7')}`].parents[0].sha = pull.base.sha;
  const { tested, current } = await read();
  assert.deepEqual(freshnessErrors(tested, current), []);
  assert.equal(tested.layer, undefined);
  const run = { id: 17, run_attempt: 1 };
  const proof = gateProof({ repository: 'owner/repo', pr: 7, run: 17, attempt: 1, tested, ref: 'main', passed: true });
  const verdict = () => proofVerdict(run, { passed: true }, proof, {
    repository: 'owner/repo', pr: 7, head: pull.head.sha, base: pull.base.ref, pull,
  }).state;
  assert.equal(verdict(), 'pass');
  proof.passed = false;
  assert.equal(verdict(), 'fail');
  proof.passed = true;
  pull.base.sha = sha('9');
  assert.equal(verdict(), 'skip');
  delete pull.base.sha;
  assert.equal(verdict(), 'skip');
  pull.base.sha = proof.baseSha;
  pull.stack.base.ref = 'release';
  assert.equal(verdict(), 'skip');
});

test('retargeting a stack layer to the trunk cannot reuse its synthetic first parent', async () => {
  const { answers, pull, read } = stackFixture();
  delete pull.stack;
  pull.base = { ref: 'main', sha: sha('1') };
  answers[`compare/${sha('6')}...${sha('1')}`] = { status: 'behind', merge_base_commit: { sha: sha('1') } };
  const { tested, current } = await read();
  assert.ok(freshnessErrors(tested, current).length);
});

test('a metadata edit carries a stack proof only for the same immediate base and stack', async () => {
  const { read, pull } = stackFixture();
  const { tested } = await read();
  const run = { id: 17, run_attempt: 1 };
  const proof = gateProof({ repository: 'owner/repo', pr: 7, run: 17, attempt: 1, tested, ref: 'main', passed: true });
  const verdict = () => proofVerdict(run, { passed: true }, proof, {
    repository: 'owner/repo', pr: 7, head: pull.head.sha, base: pull.base.ref, pull,
  }).state;
  assert.equal(verdict(), 'pass');
  pull.base.sha = sha('9');
  assert.equal(verdict(), 'skip');
  pull.base.sha = sha('3');
  pull.stack.id++;
  assert.equal(verdict(), 'skip');
  delete pull.stack;
  pull.base.ref = 'main';
  assert.equal(verdict(), 'skip');
});

test('gate freshness fails closed when the pull request cannot be re-read', async () => {
  assert.equal(freshnessErrors(undefined, undefined).length, 1);
  const paths = [];
  const answers = {
    [`commits/${sha('3')}`]: { parents: [{ sha: sha('1') }, { sha: sha('2') }] },
    'pulls/7': { base: { ref: 'feat/a b' }, head: { sha: sha('2') } },
    'git/ref/heads/feat/a%20b': { object: { sha: sha('1') } },
  };
  const request = async url => {
    const path = url.pathname.replace('/api/repos/owner/repo/', '');
    paths.push(path);
    return answers[path] ? { ok: true, json: async () => answers[path] } : { ok: false };
  };
  const context = { api: 'https://example.test/api', token: 'unused', repository: 'owner/repo', sha: sha('3'), pr: '7', ref: 'feat/a b', request, delays: [] };
  const read = await readFreshness(context);
  assert.deepEqual(paths, Object.keys(answers));
  assert.deepEqual(freshnessErrors(read.tested, read.current), []);
  delete answers['pulls/7'];
  const failed = await readFreshness(context);
  assert.deepEqual(failed, {});
  assert.equal(freshnessErrors(failed.tested, failed.current).length, 1);
  assert.deepEqual(await readFreshness({ ...context, pr: '' }), {});
  let attempts = 0;
  await readFreshness({ ...context, delays: [0, 0], request: async () => { attempts++; throw Error('network'); } });
  assert.equal(attempts, 3);
});

for (const [label, rules, expectedRequests] of [
  ['queue present', [{ type: 'merge_queue' }], 1],
  ['queue absent', [{ type: 'required_status_checks' }], 1],
  ['queue lookup failed', undefined, 3],
]) test('gate freshness with a moved base: ' + label, async () => {
  const ref = 'release/v1';
  const answers = {
    [`commits/${sha('3')}`]: { parents: [{ sha: sha('1') }, { sha: sha('2') }] },
    'pulls/7': { base: { ref }, head: { sha: sha('2') } },
    'git/ref/heads/release/v1': { object: { sha: sha('9') } },
    [`compare/${sha('1')}...${sha('9')}`]: { status: 'ahead', merge_base_commit: { sha: sha('1') } },
  };
  const lookups = [];
  const request = async (url, options) => {
    const path = url.pathname.replace('/repos/owner/repo/', '');
    if (path.startsWith('rules/')) {
      lookups.push([path, options.headers.Authorization]);
      return rules ? { ok: true, json: async () => rules } : { ok: false };
    }
    return { ok: true, json: async () => answers[path] };
  };
  const { tested, current } = await readFreshness({
    api: 'https://example.test', token: 'fixture', repository: 'owner/repo',
    sha: sha('3'), pr: '7', ref, request, delays: [0, 0],
  });
  assert.deepEqual(lookups, Array.from({ length: expectedRequests }, () => ['rules/branches/release%2Fv1', 'Bearer fixture']));
  const errors = freshnessErrors(tested, current);
  if (label === 'queue present') {
    assert.deepEqual(errors, []);
    assert.match(freshnessErrors(tested, { ...current, head: sha('8') })[0], /head is now/);
    assert.match(freshnessErrors(tested, { ...current, ref: 'other' })[0], /now targets other/);
    assert.match(freshnessErrors({ ...tested, parents: 1 }, current)[0], /not a pull request merge commit/);
  } else {
    assert.equal(errors.length, 1);
    assert.match(errors[0], /Base branch release\/v1 moved/);
  }
});

function fullRun() {
  const results = Object.fromEntries(['detect', ...requiredJobs].map(id => [id, success({})]));
  results.core.outputs.results = JSON.stringify(Object.fromEntries(requiredCoreJobs.map(id => [id, success()])));
  results.validate.outputs['core-coverage'] = 'true';
  return results;
}

test('a full run requires every fixed job and core job', () => {
  const results = fullRun();
  assert.deepEqual(gateErrors(results, false, { full: true }), []);
  for (const id of requiredJobs) {
    for (const result of [undefined, 'skipped', 'failure', 'cancelled']) {
      const incomplete = fullRun();
      if (result) incomplete[id].result = result;
      else delete incomplete[id];
      assert.ok(gateErrors(incomplete, false, { full: true }).includes(`${id} did not succeed (${result ?? 'missing'}).`), id);
    }
  }
  for (const id of requiredCoreJobs) {
    const missing = fullRun();
    const reported = JSON.parse(missing.core.outputs.results);
    delete reported[id];
    missing.core.outputs.results = JSON.stringify(reported);
    assert.deepEqual(gateErrors(missing, false, { full: true }), [`core/${id} did not succeed (missing).`], id);
  }
});

test('the full gate requires every core job in the area map', () => {
  for (const id of ['foundation', 'vm-driver', 'linux-mesh-wire', 'apple-helper', 'lease-proofs', 'lease-loss-composition', 'lease-joint-composition', 'lease-joint-signing', 'container', 'project-network', 'storage-local', 'storage-image', 'boot-bundle', 'apple-native', 'mobile-native', 'swift-package', 'linux-agent', 'tools']) {
    assert.ok(requiredCoreJobs.includes(id), id);
  }
  for (const result of ['failure', 'cancelled', 'skipped']) {
    const results = fullRun();
    const reported = JSON.parse(results.core.outputs.results);
    reported['linux-mesh-wire'] = { result };
    results.core.outputs.results = JSON.stringify(reported);
    assert.deepEqual(gateErrors(results, false, { full: true }), [`core/linux-mesh-wire did not succeed (${result}).`], result);
  }
});

for (const [label, change] of [
  ['validate missing from plan and results', ({ plan, results }) => { delete plan.validate.validate; delete results.validate; }],
  ['core flag missing from plan and results', ({ plan, results }) => { delete plan.validate.core; plan.core.foundation = false; delete results.core; }],
  ['validate unselected and skipped', ({ plan, results }) => { plan.validate.validate = false; results.validate = { result: 'skipped' }; }],
  ['workflow lint unselected and skipped', ({ plan, results }) => { plan.validate['workflow-lint'] = false; results['workflow-lint'] = { result: 'skipped' }; }],
  ['empty core plan', ({ plan, results }) => { plan.core = {}; plan.validate.core = false; results.core = { result: 'skipped' }; }],
  ['selected core job behind an unselected caller', ({ plan, results }) => { plan.validate.core = false; results.core = { result: 'skipped' }; }],
]) test('the plan must keep the always-run jobs: ' + label, () => {
  const input = fixture();
  change(input);
  input.results.detect.outputs = { plan: JSON.stringify(input.plan) };
  assert.deepEqual(gateErrors(input.results), ['Missing or invalid job plan.']);
});

// A carried run reports the ci-required conclusion of the newest full run of
// its own pull request for its head and current base. Candidates come from the
// same head repository and branch; the run's own proof says whose run it is.
// GitHub computes a run's pull_requests list live from open pull requests with
// the same head, so the fixtures give stacked and retargeted runs the list
// GitHub would show now, which the gate must not trust.
const scope = { self: 11, head: sha('2'), repo: 100, branch: 'feat/x' };
const live = { repository: 'owner/repo', pr: 7, head: sha('2'), base: 'main' };
const candidate = (id, extra = {}) => ({ id, run_attempt: 1, head_sha: sha('2'), event: 'pull_request', display_title: 'feat: x', status: 'completed',
  head_repository: { id: 100 }, head_branch: 'feat/x',
  pull_requests: [{ number: 7, base: { ref: 'main' } }, { number: 8, base: { ref: 'release' } }], ...extra });
const job = (name, conclusion = 'success', status = 'completed') => ({ name, status, conclusion });
const full = (gate = job('ci-required')) => [job('detect'), job('validate'), gate];
const proofOf = (run, extra = {}) => ({ ...gateProof({ repository: 'owner/repo', pr: 7, run: run.id, attempt: run.run_attempt,
  tested: { head: sha('2'), base: sha('1') }, ref: 'main', passed: true }), ...extra });

test('a carried run reads only the newest full run for its head', () => {
  const runs = [candidate(8), candidate(12, { display_title: carryTitle }), candidate(11), candidate(10, { head_sha: sha('4') }),
    candidate(9, { event: 'merge_group' }), null];
  assert.deepEqual(carryCandidates(runs, scope).map(item => item.id), [12, 8]);
  assert.deepEqual(carryCandidates(runs, { ...scope, self: 12 }).map(item => item.id), [11, 8]);
  assert.deepEqual(carryCandidates(undefined, scope), []);
  for (const [label, run] of [
    ['fork with the same commit', candidate(10, { head_repository: { id: 200 }, pull_requests: [] })],
    ['fork run without a repository', candidate(10, { head_repository: undefined, pull_requests: [] })],
    ['another branch with the same commit', candidate(10, { head_branch: 'feat/y' })],
  ]) assert.deepEqual(carryCandidates([run], scope), [], label);
  assert.deepEqual(carryCandidates([candidate(10)], { ...scope, repo: undefined }), []);
  for (const [label, verdictRun, jobs, state] of [
    ['full run', candidate(1), full(), 'proof'],
    ['failed', candidate(1), full(job('ci-required', 'failure')), 'proof'],
    ['draft', candidate(1), full(job('ci-draft')), 'fail'],
    ['two gates', candidate(1), [...full(), job('ci-required')], 'fail'],
    ['no validate job', candidate(1, { conclusion: 'cancelled' }), [job('detect'), job('ci-required', 'cancelled')], 'fail'],
    ['jobs unreadable', candidate(1), undefined, 'fail'],
    ['in progress', candidate(1, { status: 'in_progress' }), undefined, 'wait'],
    ['queued for concurrency', candidate(1, { status: 'pending' }), undefined, 'wait'],
    ['another carried run in progress', candidate(1, { status: 'in_progress', display_title: carryTitle }), undefined, 'wait'],
    ['finished carried run', candidate(1, { display_title: carryTitle }), [job('detect'), job('validate', 'skipped'), job('ci-required')], 'skip'],
    ['older ci-unchanged run', candidate(1), [job('detect'), job('validate', 'skipped'), job('ci-unchanged')], 'skip'],
    ['full run cancelled before any job', candidate(1, { conclusion: 'cancelled' }), [], 'fail'],
    ['carried run replaced while pending', candidate(1, { conclusion: 'cancelled', display_title: carryTitle }), [], 'skip'],
    ['previous carry title', candidate(1, { conclusion: 'cancelled', display_title: 'Carry forward ci-required (unchanged input)' }), [], 'skip'],
  ]) assert.equal(carryVerdict(verdictRun, jobs).state, state, label);
  assert.equal(carryVerdict(candidate(1), full(job('ci-required', 'failure'))).passed, false);
});

test('a carried run never carries another pull request\'s or an earlier base\'s run for the same commit', () => {
  const run = candidate(10);
  const gate = carryVerdict(run, full());
  for (const [label, proof, state] of [
    ['this pull request and base', proofOf(run), 'pass'],
    // GitHub lists #7 on #8's run too; only the proof tells them apart.
    ['stacked pull request from the same branch', proofOf(run, { pr: 8, baseRef: 'release' }), 'skip'],
    // An old-base run now lists the current base; its proof keeps the old one.
    ['this pull request before a retarget', proofOf(run, { baseRef: 'old' }), 'skip'],
    ['failed gate', proofOf(run, { passed: false }), 'fail'],
    ['another head', proofOf(run, { head: sha('3') }), 'fail'],
    ['proof of another run', proofOf(run, { run: 9 }), 'fail'],
    ['proof of an earlier attempt', proofOf(run, { attempt: 2 }), 'fail'],
    ['proof of another repository', proofOf(run, { repository: 'other/repo' }), 'fail'],
    ['unknown proof version', proofOf(run, { version: 2 }), 'fail'],
    // A merged or closed same-branch pull request leaves the live list empty; a missing proof fails closed.
    ['no proof', undefined, 'fail'],
  ]) assert.equal(proofVerdict(run, gate, proof, live).state, state, label);
  assert.equal(proofVerdict(run, carryVerdict(run, full(job('ci-required', 'failure'))), proofOf(run), live).state, 'fail');
});

test('a finished run is judged by its jobs, not by an author-controlled title', () => {
  // A pull request titled like a carried run: its finished full run still counts, and a carried run never does.
  assert.equal(carryVerdict(candidate(1, { display_title: carryTitle }), full()).state, 'proof');
  assert.equal(carryVerdict(candidate(1), [job('detect'), job('validate', 'skipped'), job('ci-required')]).state, 'skip');
  // A spoofed title on a run cancelled before it started can only pass it over to an older run, which still needs its own proof.
  assert.equal(carryVerdict(candidate(1, { display_title: carryTitle, conclusion: 'cancelled' }), []).state, 'skip');
});

test('a carried run waits for the full run and fails closed', async t => {
  const directory = mkdtempSync(join(tmpdir(), 'canaveral-proof-test-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const zip = proof => {
    writeFileSync(join(directory, 'ci-required-proof.json'), JSON.stringify(proof));
    rmSync(join(directory, 'proof.zip'), { force: true });
    execFileSync('zip', ['-q', 'proof.zip', 'ci-required-proof.json'], { cwd: directory });
    return readFileSync(join(directory, 'proof.zip'));
  };
  const head = sha('2');
  const state = { head, base: 'main', runs: [], jobs: {}, proofs: {}, paths: [] };
  const request = async url => {
    const path = url.pathname.replace('/repos/owner/repo/', '');
    state.paths.push(path);
    const jobs = /^actions\/runs\/(\d+)\/jobs$/.exec(path);
    const artifacts = /^actions\/runs\/(\d+)\/artifacts$/.exec(path);
    const download = /^actions\/artifacts\/(\d+)\/zip$/.exec(path);
    if (download && state.proofs[download[1]]) return { ok: true, arrayBuffer: async () => zip(state.proofs[download[1]]) };
    const body = path === 'actions/runs/11' ? { id: 11, head_sha: head, workflow_id: 5, head_repository: { id: 100 }, head_branch: 'feat/x' }
      : path === 'pulls/7' ? { head: { sha: state.head }, base: { ref: state.base, sha: state.tip }, stack: state.stack }
        : path === 'actions/workflows/5/runs' ? { workflow_runs: state.runs }
          : jobs && state.jobs[jobs[1]] ? { total_count: state.jobs[jobs[1]].length, jobs: state.jobs[jobs[1]] }
            : artifacts ? { artifacts: state.proofs[artifacts[1]] && url.searchParams.get('name') === 'ci-required-proof-1'
              ? [{ id: Number(artifacts[1]), name: 'ci-required-proof-1', expired: false, size_in_bytes: 200 }] : [] } : undefined;
    return body ? { ok: true, json: async () => body } : { ok: false };
  };
  const logs = [];
  const context = { api: 'https://example.test', token: 'fixture', repository: 'owner/repo', run: '11', pr: '7', request,
    delays: [], interval: 0, polls: 3, wait: async () => {}, log: line => logs.push(line) };
  const running = candidate(10, { status: 'in_progress' });
  state.runs = [candidate(11, { display_title: carryTitle, status: 'in_progress' }), running];
  state.jobs[10] = full();
  state.proofs[10] = proofOf(running);
  // The full run finishes on the third poll, and its jobs and proof are read only then.
  let polls = 0;
  const waits = [];
  const wait = async ms => { waits.push(ms); if (++polls === 2) running.status = 'completed'; };
  assert.deepEqual(await carryForward({ ...context, wait }), []);
  assert.equal(waits.length, 2);
  assert.deepEqual(logs, ['Waiting for run 10 to finish.', 'Full run 10 for this head and base passed ci-required.']);
  assert.equal(state.paths.filter(path => path === 'actions/runs/10/jobs').length, 1);
  assert.equal(state.paths.filter(path => path === 'actions/artifacts/10/zip').length, 1);
  // A body edit on an upper layer reads the proof against the immediate
  // branch. Advancing that layer makes the same artifact unusable.
  state.base = 'layer';
  state.tip = sha('1');
  state.stack = { id: 8, position: 2, base: { ref: 'main' } };
  state.proofs[10] = gateProof({ repository: 'owner/repo', pr: 7, run: 10, attempt: 1, ref: 'main', passed: true,
    tested: { head, layer: { id: 8, position: 2, target: 'main', ref: state.base, sha: state.tip } } });
  assert.deepEqual(await carryForward(context), []);
  state.tip = sha('4');
  assert.match((await carryForward(context))[0], /No full validation run of this pull request against layer/);
  state.base = 'main';
  // The merged predecessor still counts in the position. Its proof cannot
  // substitute for a fresh run against the target, even on the same head.
  assert.match((await carryForward(context))[0], /No full validation run/);
  state.proofs[10] = proofOf(running);
  assert.match((await carryForward(context))[0], /No full validation run/);
  state.proofs[10] = proofOf(running, { baseSha: state.tip });
  assert.deepEqual(await carryForward(context), []);
  delete state.stack;
  delete state.tip;
  running.status = 'in_progress';
  assert.match((await carryForward(context))[0], /Gave up waiting/);
  running.status = 'completed';
  // A stacked pull request's newer passing run for the same commit is passed over by its proof.
  state.runs = [candidate(14), running];
  state.jobs[14] = full();
  state.proofs[14] = proofOf(state.runs[0], { pr: 8, baseRef: 'release' });
  state.jobs[10] = full(job('ci-required', 'failure'));
  state.proofs[10] = proofOf(running, { passed: false });
  assert.match((await carryForward(context))[0], /full run 10 for this head concluded failure/);
  // After a retarget to release, the old-base run is passed over, so only a run against release counts.
  state.base = 'release';
  state.runs = [running];
  assert.match((await carryForward(context))[0], /No full validation run of this pull request against release/);
  state.base = 'main';
  // A full run without a proof (from before proofs, or expired) fails closed.
  delete state.proofs[10];
  state.jobs[10] = full();
  assert.match((await carryForward(context))[0], /no readable ci-required-proof artifact/);
  // A full run listed late is found within the grace polls; none at all fails closed after them.
  state.proofs[10] = proofOf(running);
  state.runs = [];
  let listed = 0;
  const late = async () => { if (++listed === 2) state.runs = [running]; };
  assert.deepEqual(await carryForward({ ...context, wait: late, polls: 5 }), []);
  state.runs = [];
  let graceWaits = 0;
  assert.match((await carryForward({ ...context, polls: 10, wait: async () => { graceWaits++; } }))[0], /No full validation run of this pull request/);
  assert.equal(graceWaits, 2);
  state.runs = undefined;
  assert.match((await carryForward(context))[0], /Could not list the runs/);
  state.runs = [];
  state.head = sha('3');
  assert.match((await carryForward(context))[0], /head is now 3{40}/);
  assert.match((await carryForward({ ...context, request: async () => { throw Error('https://internal.test'); } }))[0], /^Could not read this pull request's runs/);
  for (const missing of ['token', 'run', 'pr', 'repository']) {
    assert.match((await carryForward({ ...context, [missing]: '' }))[0], /Missing the run context/);
  }
});
