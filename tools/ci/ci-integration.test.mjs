import assert from 'node:assert/strict';
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import { createServer } from 'node:http';
import { closeSync, lstatSync, mkdirSync, mkdtempSync, openSync, readFileSync, readSync, readdirSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test, { after } from 'node:test';
import { fileURLToPath } from 'node:url';
import { parse } from 'yaml';
import { checkScopes } from './check-coverage.mjs';
import { discoverInputs, repositoryInputs, undeclaredInputs } from './ci-discovery.mjs';
import { smokeTargets, carryTitle, gateErrors, readyOmissions, readyScoped, requiredCoreJobs, requiredJobs } from './ci-gate.mjs';
import {
  activeEvent, classify, classifyCheckout, condition, config, coreJobsInput, declaredInputJobs, diffPaths, draftFeedback,
  gateName, matches, planEvent, planJobs, planReady, pullRequestPlan, rustAreas, scopedPath,
} from './ci-plan.mjs';

const selected = ({ validate }) => Object.keys(validate).filter(id => validate[id]).sort();
const selectedCore = ({ core }) => Object.keys(core).filter(id => core[id]).sort();
const root = fileURLToPath(new URL('../../', import.meta.url));
const workflow = file => parse(readFileSync(join(root, '.github/workflows', file + '.yaml'), 'utf8'));
const workflows = { validate: workflow('validate'), core: workflow('core') };

function repo(t) {
  const cwd = realpathSync(mkdtempSync(join(tmpdir(), 'canaveral-ci-git-')));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  const env = { ...process.env, GIT_AUTHOR_NAME: 'CI', GIT_AUTHOR_EMAIL: 'ci@example.test',
    GIT_COMMITTER_NAME: 'CI', GIT_COMMITTER_EMAIL: 'ci@example.test' };
  const git = (args, input) => execFileSync('git', args, { cwd, env, input, encoding: 'utf8', stdio: ['pipe', 'pipe', 'pipe'] }).trim();
  git(['init', '-q']);
  function commit(files, ...parents) {
    const tree = {};
    for (const [path, content] of Object.entries(files)) {
      const parts = path.split('/');
      const leaf = parts.pop();
      let dir = tree;
      for (const part of parts) dir = dir[part] ??= {};
      dir[leaf] = git(['hash-object', '-w', '--stdin'], content);
    }
    function writeTree(dir) {
      return git(['mktree'], Object.entries(dir).map(([name, value]) => typeof value === 'string'
        ? '100644 blob ' + value + '\t' + name
        : '040000 tree ' + writeTree(value) + '\t' + name).join('\n') + (Object.keys(dir).length ? '\n' : ''));
    }
    return git(['commit-tree', writeTree(tree), ...parents.flatMap(parent => ['-p', parent])], 'fixture\n');
  }
  return { cwd, git, commit };
}

test('Git comparisons use the merge base and retain both sides of a rename', t => {
  const { cwd, commit } = repo(t);
  const old = 'unexpected-input.bin';
  const after = 'tools/lab/copied.mjs';
  const start = commit({ [old]: 'same bytes' });
  const base = commit({ [old]: 'same bytes', 'tools/lab/only-on-base.mjs': 'changed here only' }, start);
  const head = commit({ [after]: 'same bytes' }, start);
  assert.deepEqual(diffPaths(cwd, base, head).sort(), [after, old].sort());
  assert.equal(classifyCheckout(cwd, base, head, cwd, workflows).reason, 'unknown input ' + old);
  assert.equal(classifyCheckout(cwd, 'e'.repeat(40), head, cwd, workflows).full, true);
});

test('Git planner follows document readers and changed coverage rows, and any workflow change runs everything', t => {
  const { cwd, commit } = repo(t);
  const files = {
    'docs/example.md': 'old',
    'src/core/cluster/store/Cargo.toml': '[package]',
    'src/core/cluster/store/src/lib.rs': '#![doc = include_str!("../README.md")]',
    'src/core/cluster/store/README.md': 'old',
    'tools/card.json': '"https://example.org/README.md"',
    'tools/lab/read.test.mjs': 'readFile("docs/example.md")',
    '.github/workflows/example.yaml': 'steps:\n  - uses: actions/checkout@' + 'a'.repeat(40),
    'tools/ci/coverage.yaml': 'coverage:\n  - capabilities: [feature:a]\n    checks: [{job: core/foundation, tests: [a]}]',
  };
  const start = commit(files);
  const compare = changes => classifyCheckout(cwd, start, commit({ ...files, ...changes }, start), cwd,
    { ...workflows, newGraph: { directory: cwd, metadata: metadata(cwd) } });
  const docs = compare({ 'README.md': 'new', '.github/CONTRIBUTING.md': 'new' });
  assert.equal(docs.full, false);
  assert.deepEqual(selected(planJobs(docs, workflows.validate, workflows.core)), ['validate', 'workflow-lint']);
  assert.equal(compare({ 'src/core/cluster/store/README.md': 'new' }).areas.foundation, true);
  assert.equal(compare({ 'docs/example.md': 'new' }).areas.lab, true);
  assert.deepEqual(compare({ 'tools/ci/coverage.yaml': files['tools/ci/coverage.yaml'].replace('tests: [a]', 'tests: [b]') }).jobs, ['core/foundation']);
  for (const change of [files['.github/workflows/example.yaml'].replace(/a{40}/, 'b'.repeat(40)), 'steps: []']) {
    const scope = compare({ '.github/workflows/example.yaml': change });
    assert.equal(scope.full, true);
    assert.equal(scope.reason, 'global input .github/workflows/example.yaml');
  }
  assert.equal(compare({ 'tools/ci/ci-areas.json': '{}' }).reason, 'global input tools/ci/ci-areas.json');
  const contract = classify(['src/core/api/openapi.yaml'], new Map());
  assert.equal(contract.full, false);
  assert.equal(contract.areas.foundation, true);
});

const roots = [...new Set(Object.values(config.cargo).flatMap(row => row.packages))];
function metadata(cwd, names = roots, retiredDep = false) {
  const packages = [...names, ...(retiredDep ? ['retired-dependency'] : [])].map(name => ({
    id: name, name, targets: [{ kind: ['lib'] }], version: '1', source: null, manifest_path: join(cwd, ({
      'canaveral-store': 'src/core/cluster/store',
      'canaveral-volume': 'src/core/storage/volumes',
      'canaveral-mobile-native': 'src/core/compute/backends/mobile/native',
    })[name] ?? 'crates/' + name, 'Cargo.toml'),
  }));
  return {
    packages, workspace_members: names,
    resolve: { nodes: packages.map(({ id }) => ({
      id, dependencies: retiredDep && id === 'canaveral-mobile-native' ? ['retired-dependency'] : [],
    })) },
  };
}

test('Git planner reads both lock and member graphs and widens on graph errors', t => {
  const { cwd, commit } = repo(t);
  const entry = name => '[[package]]\nname = "' + name + '"\nversion = "1"\n';
  const file = (extra = '') => '[workspace]\nmembers = ["src/core/storage/volumes"' + extra + ']\n';
  const start = commit({ 'Cargo.lock': entry('kept') + entry('retired-dependency'), 'Cargo.toml': file(', "crates/retired-member"') });
  const lock = commit({ 'Cargo.lock': entry('kept'), 'Cargo.toml': file(', "crates/retired-member"') }, start);
  const member = commit({ 'Cargo.lock': entry('kept') + entry('retired-dependency'), 'Cargo.toml': file() }, start);
  const oldGraph = { directory: cwd, metadata: metadata(cwd, [...roots, 'retired-member'], true) };
  const newGraph = { directory: cwd, metadata: metadata(cwd) };
  const compare = (head, graph) => classifyCheckout(cwd, start, head, cwd, { ...workflows, oldGraph, newGraph: graph });
  assert.equal(compare(lock, newGraph).areas['mobile-native'], true);
  assert.equal(compare(lock, newGraph).areas['apple-native'], false);
  // cargo deny reads the whole lock, so any lock change selects its job.
  assert.equal(compare(lock, newGraph).areas.foundation, true);
  const removed = compare(member, newGraph);
  assert.equal(removed.areas.foundation, true);
  assert.equal(removed.areas['mobile-native'], false);
  const unreadable = compare(lock, { directory: cwd, metadata: {} });
  for (const area of Object.keys(config.cargo)) assert.equal(unreadable.areas[area], true, area);
  assert.throws(() => rustAreas(metadata(cwd, roots.filter(root => root !== 'canaveral-mobile-native')), cwd), /Missing Cargo root/);
});

test('Git planner runs locked all-feature Cargo metadata', t => {
  const { cwd, commit } = repo(t);
  const start = commit({ 'crates/canaveral-mobile-test/Cargo.toml': '[package]', 'crates/canaveral-mobile-test/src/lib.rs': 'old' });
  const head = commit({ 'crates/canaveral-mobile-test/Cargo.toml': '[package]', 'crates/canaveral-mobile-test/src/lib.rs': 'new' }, start);
  const cargo = join(cwd, 'cargo');
  writeFileSync(cargo, '#!/bin/sh\nprintf "%s\\n" "$@" > "' + join(cwd, 'args') + '"\ncat "' + join(cwd, 'graph') + '"\n', { mode: 0o700 });
  writeFileSync(join(cwd, 'graph'), JSON.stringify(metadata(cwd, [...roots, 'canaveral-mobile-test'])));
  const original = process.env.PATH;
  process.env.PATH = cwd + ':' + original;
  t.after(() => { process.env.PATH = original; });
  assert.equal(classifyCheckout(cwd, start, head, cwd, workflows).areas['mobile-native'], true);
  assert.equal(readFileSync(join(cwd, 'args'), 'utf8'), 'metadata\n--locked\n--all-features\n--format-version\n1\n');
});

test('merge trees with symlinks widen PR checks', t => {
  const { cwd, commit, git } = repo(t);
  const files = { 'data.txt': 'value', '.github/workflows/validate.yaml': 'jobs: {}' };
  const common = commit(files);
  const base = commit({ ...files, 'base.txt': 'same base' }, common);
  const before = commit({ ...files, 'pr.txt': 'previous' }, common);
  const branch = commit({ ...files, 'pr.txt': 'next' }, before);
  const merge = commit(files, base, branch);
  git(['update-ref', 'HEAD', merge]);
  const link = git(['hash-object', '-w', '--stdin'], 'some/other/path');
  const workflowsTree = git(['rev-parse', 'HEAD:.github']);
  const linked = git(['mktree'], '040000 tree ' + workflowsTree + '\t.github\n120000 blob ' + link + '\tlink\n');
  const sha = git(['commit-tree', linked, '-p', base, '-p', branch], 'linked merge\n');
  git(['update-ref', 'HEAD', sha]);
  const linkedPlan = planReady(cwd, readyEvent(base, branch), workflows.validate, workflows.core, { sha });
  assert.equal(linkedPlan.full, true);
  assert.match(linkedPlan.reason, /links without an input proof/);
});

test('input discovery requires explicit sharing for Rust, script, workflow and fixture reads', () => {
  const actual = repositoryInputs(root);
  assert.ok(actual.get('src/core/compute/backends/vm/providers/apple/mod.rs').size);
  assert.ok(actual.get('src/core/api/openapi.yaml').size);
  assert.ok(actual.get('src/apps/daemon/tests/fixtures/lab-loss-timing.json').has('tools/lab/loss-apply.test.mjs'));
  assert.ok(actual.get('src/core/cluster/store/src/recovery/guest_return_wire.json')
    .has('src/apps/daemon/src/node_enrolment/control/lab_return.rs'));
  assert.deepEqual(undeclaredInputs(actual, config.sharedInputs, scopedPath), []);
  const edges = discoverInputs(new Map([
    ['crates/a/src/main.rs', ['#[path = "../../../fixtures/module.rs"]',
      'include!("../../../fixtures/included.rs")', 'include_str!("../../../fixtures/text.txt")',
      'include_bytes!("../../../fixtures/blob.bin")'].join('\n')],
    ['crates/a/build.rs', 'println!("cargo:rerun-if-changed=../../fixtures/build.txt");'],
    ['script/verify.mjs', 'readFileSync("fixtures/shared.json")'],
    ['.github/workflows/test.yaml', 'run: node script/verify.mjs'],
    ...['module.rs', 'included.rs', 'text.txt', 'blob.bin', 'build.txt', 'shared.json'].map(path => ['fixtures/' + path, '']),
  ]));
  assert.deepEqual([...edges.keys()].sort(), [
    'fixtures/blob.bin', 'fixtures/build.txt', 'fixtures/included.rs', 'fixtures/module.rs', 'fixtures/shared.json', 'fixtures/text.txt', 'script/verify.mjs',
  ]);
  assert.equal(undeclaredInputs(edges, []).length, 7);
  const nested = discoverInputs(new Map([
    ['src/core/api/Cargo.toml', ''],
    ['src/core/api/tests/contract-probe/Cargo.toml', ''],
    ['src/core/api/tests/contract-probe/build.rs', 'println!("cargo:rerun-if-changed=../../root.yaml");'],
    ['src/core/api/root.yaml', ''],
  ]));
  assert.deepEqual([...nested.get('src/core/api/root.yaml')], ['src/core/api/tests/contract-probe/build.rs']);
  // An input or reader that the area map does not place selects the full set by
  // itself. A workflow selects its readers, so it must declare what it shares.
  const shared = new Map([['tools/build/shared.json', new Set(['src/core/compute/backends/vm/providers/apple/helper/reader.swift', '.github/workflows/test.yaml', 'unplaced/reader.mjs'])],
    ['unplaced/data.json', new Set(['tools/reader.mjs'])], ['src/core/compute/backends/vm/data.json', new Set(['src/core/compute/backends/vm/boot/src/lib.rs'])]]);
  assert.deepEqual(undeclaredInputs(shared, [], scopedPath), [
    '.github/workflows/test.yaml reads undeclared input tools/build/shared.json',
    'src/core/compute/backends/vm/boot/src/lib.rs reads undeclared input src/core/compute/backends/vm/data.json',
    'src/core/compute/backends/vm/providers/apple/helper/reader.swift reads undeclared input tools/build/shared.json',
  ]);
  for (const path of ['unplaced/reader.mjs', 'unplaced/data.json']) assert.equal(classify([path], new Map()).full, true, path);
});

test('checked-in validation separates draft feedback and cannot skip the required gate', () => {
  const { validate, core } = workflows;
  const gate = validate.jobs['ci-required'];
  assert.deepEqual(checkScopes(validate, core), []);
  assert.deepEqual(validate.on.merge_group.types, ['checks_requested']);
  assert.equal(validate.on.pull_request.types.includes('unlabeled'), false);
  assert.equal(validate.concurrency['cancel-in-progress'], "$" + "{{ github.event_name == 'pull_request' }}");
  assert.deepEqual(gate.needs.toSorted(), ['detect', 'smoke', ...requiredJobs].sort());
  assert.equal(gate.if, '$' + '{{ always() }}');
  assert.equal(gate.name, gateName);
  assert.equal(core.on.workflow_call.inputs.jobs.default, '');
  assert.equal(validate.jobs.core.with.jobs, coreJobsInput);
  const detector = validate.jobs.detect;
  assert.equal(detector.steps.find(step => step.id === 'scope').if, planEvent);
  assert.equal(detector.outputs.stage, '${{ steps.scope.outputs.stage }}');
  assert.equal(gate.steps.find(step => step.if === 'cancelled()').run, 'exit 1');
  for (const id of requiredJobs.filter(id => !['validate', 'workflow-lint'].includes(id))) {
    assert.equal(validate.jobs[id].needs, 'detect');
    assert.equal(validate.jobs[id].if, condition(id));
  }
  for (const [id, job] of Object.entries(core.jobs)) assert.equal(job.if, condition('core/' + id));

  for (const change of [
    (v) => { v.jobs['ci-required'].if = false; },
    (v) => { delete v.jobs.core.needs; },
    (v, c) => { delete c.jobs['mobile-native']; },
    (v, c) => { c.jobs['storage-disk'] = c.jobs['storage-local']; delete c.jobs['storage-local']; },
    (v) => { v.jobs.core.with.jobs = ''; },
    (v) => { v.jobs['ci-required'].steps.at(-1).run = 'exit 0'; },
    (v, c, scopes) => { scopes.jobs.unknown = ['vm']; },
  ]) {
    const v = structuredClone(validate), c = structuredClone(core), scopes = structuredClone(config);
    change(v, c, scopes);
    assert.notEqual(checkScopes(v, c, scopes).length, 0);
  }
});

test('the actual full gate ignores an undersized planner output and rejects skips', () => {
  const results = Object.fromEntries(['detect', ...requiredJobs].map(id => [id, { result: 'success', outputs: {} }]));
  results.detect.outputs.plan = '{"validate":{"core":false}}';
  results.core.outputs.results = JSON.stringify(Object.fromEntries(requiredCoreJobs.map(id => [id, { result: 'success' }])));
  results.validate.outputs['core-coverage'] = 'true';
  const gate = overrides => spawnSync(process.execPath, ['tools/ci/ci-gate.mjs'], {
    cwd: root, env: { ...process.env, RESULTS: JSON.stringify({ ...results, ...overrides }), DRAFT_FEEDBACK: 'false' },
  }).status;
  assert.equal(gate(), 0);
  for (const result of ['skipped', 'failure', 'cancelled']) {
    assert.equal(gate({ core: { result } }), 1);
    assert.equal(gate({ detect: { result } }), 1);
  }
  assert.equal(gate({ detect: undefined }), 1);
  assert.equal(gate({ core: { result: 'success', outputs: { results: '{}' } } }), 1);
});

test('a shared include selects both consuming areas', t => {
  const { cwd, commit, git } = repo(t);
  const files = {
    '.github/workflows/validate.yaml': 'jobs: {}',
    'src/core/api/openapi.yaml': 'old',
    'src/core/compute/backends/mobile/native/Cargo.toml': '[package]',
    'src/core/compute/backends/mobile/native/src/lib.rs': 'include_str!("../../../../../api/openapi.yaml");',
  };
  const base = commit(files);
  const changed = { ...files, 'src/core/api/openapi.yaml': 'new' };
  const head = commit(changed, base);
  const graph = { directory: cwd, metadata: metadata(cwd) };
  const impact = (files, head) => {
    const sha = commit(files, base, head);
    git(['update-ref', 'HEAD', sha]);
    return planReady(cwd, readyEvent(base, head), workflows.validate, workflows.core, { sha, newGraph: graph });
  };
  const current = impact(changed, head);
  assert.equal(current.full, false);
  assert.equal(current.core['mobile-native'], true);
  assert.equal(current.core.foundation, true);
  assert.equal(current.core['storage-local'], false);
  const withoutReader = { ...files, 'src/core/compute/backends/mobile/native/src/lib.rs': '' };
  const removed = impact(withoutReader, commit(withoutReader, head));
  assert.equal(removed.core['mobile-native'], true);
});

test('ready and merge-group events read no draft proof', () => {
  // A ready pull request is planned by planReady, which takes no prior run.
  assert.equal(workflows.validate.jobs.detect.steps.find(step => step.id === 'scope').if, planEvent);
  assert.equal(planReady.length, 4);
});

const fullResults = () => {
  const results = Object.fromEntries(['detect', ...requiredJobs].map(id => [id, { result: 'success', outputs: {} }]));
  results.core.outputs.results = JSON.stringify(Object.fromEntries(requiredCoreJobs.map(id => [id, { result: 'success' }])));
  results.validate.outputs['core-coverage'] = 'true';
  return results;
};
// The gate writes its proof file to its working directory.
const gateDirectory = realpathSync(mkdtempSync(join(tmpdir(), 'canaveral-ci-gate-')));
after(() => rmSync(gateDirectory, { recursive: true, force: true }));
function runGate(env) {
  rmSync(join(gateDirectory, 'ci-required-proof.json'), { force: true });
  return new Promise((done, fail) => {
    const child = spawn(process.execPath, [join(root, 'tools/ci/ci-gate.mjs')], { cwd: gateDirectory, env: { ...process.env, ...env }, stdio: ['ignore', 'pipe', 'pipe'] });
    let output = '';
    child.stdout.on('data', data => { output += data; });
    child.stderr.on('data', data => { output += data; });
    child.on('error', fail);
    child.on('close', status => done({ status, output }));
  });
}

test('the actual gate re-reads the pull request base on ready pull requests', async t => {
  const tested = { merge: '3'.repeat(40), base: '1'.repeat(40), head: '2'.repeat(40) };
  const live = { base: tested.base, head: tested.head, ref: 'main', status: 200 };
  const server = createServer((request, response) => {
    const path = request.url.split('?')[0].replace('/repos/owner/repo/', '');
    const body = path === `commits/${tested.merge}` ? { parents: [{ sha: tested.base }, { sha: tested.head }] }
      : path === 'pulls/7' ? { base: { ref: live.ref }, head: { sha: live.head } }
        : path === `git/ref/heads/${live.ref}` ? { object: { sha: live.base } }
          : path === `compare/${tested.base}...${live.base}` ? { status: 'ahead', merge_base_commit: { sha: tested.base } }
            : path === 'rules/branches/main' ? live.rules ?? [] : undefined;
    response.writeHead(body ? live.status : 404, { 'content-type': 'application/json' });
    response.end(JSON.stringify(body ?? {}));
  });
  await new Promise(ready => server.listen(0, '127.0.0.1', ready));
  t.after(() => server.close());
  const env = {
    RESULTS: JSON.stringify(fullResults()), DRAFT_FEEDBACK: 'false', BASE_CHECK: 'true', PR_NUMBER: '7', GATE_TOKEN: 'fixture',
    GITHUB_API_URL: `http://127.0.0.1:${server.address().port}`, GITHUB_REPOSITORY: 'owner/repo', GITHUB_SHA: tested.merge, GITHUB_BASE_REF: 'main',
  };
  assert.equal((await runGate({ ...env, GITHUB_RUN_ID: '41', GITHUB_RUN_ATTEMPT: '2' })).status, 0);
  // The ready gate records whose run this is for later carried runs.
  assert.deepEqual(JSON.parse(readFileSync(join(gateDirectory, 'ci-required-proof.json'), 'utf8')), {
    version: 1, repository: 'owner/repo', pr: 7, run: 41, attempt: 2, head: tested.head, baseRef: 'main', baseSha: tested.base, passed: true });
  const staged = { ...env, CI_STAGE: 'ready', GITHUB_EVENT_NAME: 'pull_request',
    RESULTS: stagedResults(pullRequestPlan(planJobs(classify(null, new Map()), workflows.validate, workflows.core), tested.merge, false)) };
  assert.match((await runGate(staged)).output, /Merge queue unavailable/);
  live.rules = [{ type: 'merge_queue' }];
  const accepted = await runGate(staged);
  assert.equal(accepted.status, 0, accepted.output);
  const failed = JSON.parse(staged.RESULTS);
  failed.smoke.result = 'failure';
  assert.equal((await runGate({ ...staged, RESULTS: JSON.stringify(failed) })).status, 1);
  live.rules = [];
  // A ready run may omit a ready-scoped job only with a plan for this merge
  // commit. Push and merge group runs (no BASE_CHECK) omit nothing.
  const omitting = tree => {
    const results = fullResults();
    const reported = JSON.parse(results.core.outputs.results);
    reported['swift-package'] = { result: 'skipped' };
    results.core.outputs.results = JSON.stringify(reported);
    results.detect.outputs.plan = JSON.stringify({
      validate: Object.fromEntries(requiredJobs.map(id => [id, true])),
      core: Object.fromEntries(requiredCoreJobs.map(id => [id, id !== 'swift-package'])), omitted: ['core/swift-package'], ready: { tree },
    });
    return JSON.stringify(results);
  };
  assert.equal((await runGate({ ...env, RESULTS: omitting(tested.merge) })).status, 0);
  assert.equal((await runGate({ ...env, RESULTS: omitting('4'.repeat(40)) })).status, 1);
  assert.equal((await runGate({ ...env, RESULTS: omitting(tested.merge), BASE_CHECK: 'false' })).status, 1);
  live.base = '9'.repeat(40);
  const moved = await runGate(env);
  assert.equal(moved.status, 1);
  assert.equal(JSON.parse(readFileSync(join(gateDirectory, 'ci-required-proof.json'), 'utf8')).passed, false);
  assert.match(moved.output, /Base branch main moved/);
  assert.doesNotMatch(moved.output, /fixture|127\.0\.0\.1/);
  live.rules = [{ type: 'merge_queue' }];
  const queued = await runGate(env);
  assert.equal(queued.status, 0);
  assert.match(queued.output, /merge queue revalidates against the current base/);
  assert.equal((await runGate({ ...env, BASE_CHECK: 'false' })).status, 0);
  live.base = tested.base;
  live.status = 500;
  const unavailable = await runGate(env);
  assert.equal(unavailable.status, 1);
  assert.match(unavailable.output, /Could not re-read/);
});

// A small evaluator for the GitHub expression forms the workflow uses, so the
// event routing can be checked against the checked-in expressions.
function evaluate(source, context) {
  const tokens = source.match(/'(?:[^']|'')*'|[A-Za-z_][\w-]*(?:\.[A-Za-z_][\w-]*)*|\d+|==|!=|&&|\|\||[!(),.[\]]|\S/g);
  let index = 0;
  const truthy = value => !(value === false || value === null || value === undefined || value === '' || value === 0);
  const equal = (a, b) => typeof a === 'string' && typeof b === 'string' ? a.toLowerCase() === b.toLowerCase() : (a ?? null) === (b ?? null);
  const expect = token => assert.equal(tokens[index++], token);
  function primary() {
    let value = atom();
    while (['.', '['].includes(tokens[index])) {
      const bracket = tokens[index++] === '[';
      const key = bracket ? or() : (name => () => name)(tokens[index++]);
      if (bracket) expect(']');
      const object = value;
      value = () => object()?.[key()] ?? null;
    }
    return value;
  }
  function atom() {
    const token = tokens[index++];
    if (token === '!') { const operand = primary(); return () => !truthy(operand()); }
    if (token === '(') { const inner = or(); expect(')'); return inner; }
    if (token.startsWith("'")) return () => token.slice(1, -1).replace(/''/g, "'");
    if (['true', 'false', 'null'].includes(token) || /^\d+$/.test(token)) return () => JSON.parse(token);
    if (tokens[index] === '(') {
      assert.ok(['format', 'fromJSON', 'toJSON'].includes(token));
      index++;
      const args = [];
      while (tokens[index] !== ')') { args.push(or()); if (tokens[index] === ',') index++; }
      index++;
      if (token === 'fromJSON') return () => JSON.parse(args[0]());
      if (token === 'toJSON') return () => JSON.stringify(args[0]());
      return () => { const values = args.map(arg => arg()); return values[0].replace(/\{(\d+)\}/g, (_, n) => String(values[Number(n) + 1])); };
    }
    assert.match(token, /^[A-Za-z_]/);
    return () => token.split('.').reduce((value, key) => value?.[key] ?? null, context);
  }
  function compare() {
    let left = primary();
    while (['==', '!='].includes(tokens[index])) {
      const op = tokens[index++], a = left, b = primary();
      left = () => equal(a(), b()) === (op === '==');
    }
    return left;
  }
  function chain(operator, next, pick) {
    return () => {
      let left = next();
      while (tokens[index] === operator) { index++; const a = left, b = next(); left = () => pick(a, b); }
      return left;
    };
  }
  const and = chain('&&', compare, (a, b) => { const value = a(); return truthy(value) ? b() : value; });
  const or = chain('||', and, (a, b) => { const value = a(); return truthy(value) ? value : b(); });
  const result = or();
  assert.equal(index, tokens.length);
  return result();
}
const render = (text, context) => {
  const whole = /^\$\{\{([\s\S]*)\}\}$/.exec(text.trim());
  return whole ? evaluate(whole[1], context) : text.replace(/\$\{\{([\s\S]*?)\}\}/g, (_, inner) => String(evaluate(inner, context)));
};

test('unchanged-input events neither cancel the full run nor leave the head without ci-required', async t => {
  const { validate } = workflows;
  // Use a full plan here. Scoped omissions are checked below.
  const plan = JSON.stringify({ validate: Object.fromEntries(requiredJobs.map(id => [id, true])) });
  const pr = (draft, action, extra = {}) => ({ github: { event_name: 'pull_request', run_id: '99',
    event: { action, pull_request: { number: 7, draft }, ...extra } }, needs: { detect: { outputs: { plan } } } });
  for (const [label, context, active, gate] of [
    ['push', { github: { event_name: 'push', run_id: '99', event: {} } }, true, 'ci-required'],
    ['merge group', { github: { event_name: 'merge_group', run_id: '99', event: { action: 'checks_requested' } } }, true, 'ci-required'],
    ['ready push', pr(false, 'synchronize'), true, 'ci-required'],
    ['ready for review', pr(false, 'ready_for_review'), true, 'ci-required'],
    ['ready base change', pr(false, 'edited', { changes: { base: { ref: { from: 'old' } } } }), true, 'ci-required'],
    ['ready title edit', pr(false, 'edited', { changes: { title: { from: 'old' } } }), false, 'ci-required'],
    ['ready body edit', pr(false, 'edited', { changes: { body: { from: 'old' } } }), false, 'ci-required'],
    ['ready label', pr(false, 'labeled', { label: { name: 'documentation' } }), false, 'ci-required'],
    ['ready full label', pr(false, 'labeled', { label: { name: 'ci:full' } }), true, 'ci-required'],
    ['draft push', pr(true, 'synchronize'), true, 'ci-draft'],
    ['draft reopen', pr(true, 'reopened'), true, 'ci-draft'],
    ['converted to draft', pr(true, 'converted_to_draft'), true, 'ci-draft'],
    ['draft label', pr(true, 'labeled', { label: { name: 'documentation' } }), false, 'ci-unchanged'],
    ['draft full label', pr(true, 'labeled', { label: { name: 'ci:full' } }), true, 'ci-draft'],
    ['draft title edit', pr(true, 'edited', { changes: { title: { from: 'old' } } }), false, 'ci-unchanged'],
    ['draft body edit', pr(true, 'edited', { changes: { body: { from: 'old' } } }), false, 'ci-unchanged'],
    ['draft retarget', pr(true, 'edited', { changes: { base: { ref: { from: 'old' } } } }), true, 'ci-draft'],
  ]) {
    assert.equal(!!evaluate(activeEvent, context), active, label);
    assert.equal(render(validate.jobs['ci-required'].name, context), gate, label);
    assert.equal(render(validate.jobs['ci-required'].steps[1].env.UNCHANGED_INPUT, context), !active, label);
    assert.equal(render(validate['run-name'], context), active ? '' : carryTitle, label);
    assert.equal(render(String(validate.jobs['ci-required']['timeout-minutes']), context), active ? 5 : 120, label);
    const group = render(validate.concurrency.group, context);
    assert.equal(group, context.github.event_name === 'pull_request' ? `validate-7-${active ? 'run' : 'unchanged'}` : 'validate-99', label);
    if (context.github.event.pull_request?.draft) {
      assert.equal(!!evaluate(planEvent, context), active, label);
      assert.equal(!!evaluate(validate.jobs.validate.if, context), active, label);
      assert.equal(!!evaluate(validate.jobs['workflow-lint'].if, context), active, label);
      continue;
    }
    for (const [id, job] of Object.entries(validate.jobs)) {
      if (['detect', 'smoke', 'ci-required'].includes(id)) continue;
      assert.equal(!!evaluate(job.if, context), active, `${label}: ${id}`);
    }
  }
  const unchanged = await runGate({ UNCHANGED_INPUT: 'true', DRAFT_FEEDBACK: 'true',
    GITHUB_EVENT_NAME: 'pull_request', GATE_TOKEN: '' });
  assert.equal(unchanged.status, 0, unchanged.output);
  assert.match(unchanged.output, /No validation ran/);
  assert.throws(() => readFileSync(join(gateDirectory, 'ci-required-proof.json')), { code: 'ENOENT' });
  // The carried run's gate reports the newest full run's ci-required for the
  // same head. The fixture repeats PR #217: a synchronize run (10) and a body
  // edit's run (11) one second apart, the edit's run carrying forward.
  const head = '2'.repeat(40);
  const live = { head, runs: [], jobs: {}, proofs: {} };
  const server = createServer((request, response) => {
    const url = new URL(request.url, 'http://fixture');
    const path = url.pathname.replace('/repos/owner/repo/', '');
    const job = /^actions\/runs\/(\d+)\/jobs$/.exec(path);
    const artifacts = /^actions\/runs\/(\d+)\/artifacts$/.exec(path);
    const download = /^actions\/artifacts\/(\d+)\/zip$/.exec(path);
    if (download && live.proofs[download[1]]) {
      const directory = mkdtempSync(join(tmpdir(), 'canaveral-proof-fixture-'));
      writeFileSync(join(directory, 'ci-required-proof.json'), JSON.stringify(live.proofs[download[1]]));
      execFileSync('zip', ['-q', 'proof.zip', 'ci-required-proof.json'], { cwd: directory });
      response.writeHead(200, { 'content-type': 'application/zip' });
      response.end(readFileSync(join(directory, 'proof.zip')));
      rmSync(directory, { recursive: true, force: true });
      return;
    }
    const body = path === 'actions/runs/11' ? { id: 11, head_sha: head, workflow_id: 5, head_repository: { id: 100 }, head_branch: 'feat/x' }
      : path === 'pulls/7' ? { head: { sha: live.head }, base: { ref: 'main' } }
        : path === 'actions/workflows/5/runs' && url.searchParams.get('head_sha') === head
          && url.searchParams.get('event') === 'pull_request' ? { workflow_runs: live.runs }
          : job && live.jobs[job[1]] ? { total_count: live.jobs[job[1]].length, jobs: live.jobs[job[1]] }
            : artifacts ? { artifacts: live.proofs[artifacts[1]] ? [{ id: Number(artifacts[1]), name: 'ci-required-proof-1', expired: false, size_in_bytes: 200 }] : [] }
              : undefined;
    response.writeHead(body ? 200 : 404, { 'content-type': 'application/json' });
    response.end(JSON.stringify(body ?? {}));
  });
  await new Promise(ready => server.listen(0, '127.0.0.1', ready));
  t.after(() => server.close());
  const results = Object.fromEntries(['detect', ...requiredJobs].map(id => [id, { result: 'skipped' }]));
  results.detect = { result: 'success', outputs: {} };
  const env = { RESULTS: JSON.stringify(results), DRAFT_FEEDBACK: 'false', UNCHANGED_INPUT: 'true', BASE_CHECK: 'true',
    PR_NUMBER: '7', GATE_TOKEN: 'fixture', GITHUB_API_URL: `http://127.0.0.1:${server.address().port}`,
    GITHUB_REPOSITORY: 'owner/repo', GITHUB_RUN_ID: '11' };
  // GitHub lists every open pull request with this head on each run, so a
  // stacked pull request's run lists #7 as well; only the proof tells them apart.
  const run = (id, title, conclusion) => ({ id, run_attempt: 1, head_sha: head, event: 'pull_request', display_title: title, status: 'completed', conclusion,
    head_repository: { id: 100 }, head_branch: 'feat/x', pull_requests: [{ number: 7, base: { ref: 'main' } }, { number: 8, base: { ref: 'release' } }] });
  const proof = (id, pr, baseRef, passed) => ({ version: 1, repository: 'owner/repo', pr, run: id, attempt: 1, head, baseRef, baseSha: '1'.repeat(40), passed });
  live.runs = [run(11, carryTitle, null), run(10, 'feat: example', 'success')];
  live.jobs[10] = ['detect', 'validate', 'ci-required'].map(name => ({ name, status: 'completed', conclusion: 'success' }));
  live.proofs[10] = proof(10, 7, 'main', true);
  const carried = await runGate(env);
  assert.equal(carried.status, 0, carried.output);
  assert.match(carried.output, /Full run 10 for this head and base passed ci-required/);
  live.jobs[10][2].conclusion = 'failure';
  live.proofs[10] = proof(10, 7, 'main', false);
  // A newer draft metadata run cannot hide a failed check for this head.
  live.runs.push(run(12, carryTitle, 'success'));
  live.jobs[12] = [{ name: 'validate', status: 'completed', conclusion: 'skipped' },
    { name: 'ci-unchanged', status: 'completed', conclusion: 'success' }];
  assert.match((await runGate(env)).output, /concluded failure/);
  assert.equal((await runGate(env)).status, 1);
  // A stacked pull request's passing run for the same commit is not carried.
  live.runs = [run(11, carryTitle, null), run(12, 'feat: example', 'success'), run(10, 'feat: example', 'failure')];
  live.jobs[12] = ['detect', 'validate', 'ci-required'].map(name => ({ name, status: 'completed', conclusion: 'success' }));
  live.proofs[12] = proof(12, 8, 'release', true);
  const stacked = await runGate(env);
  assert.match(stacked.output, /full run 10 for this head concluded failure/);
  assert.doesNotMatch(stacked.output, /fixture|127\.0\.0\.1/);
  // Polling while no full run is listed is covered in ci-gate.test.mjs.
  live.runs = [run(11, carryTitle, null), run(10, 'feat: example', 'success')];
  live.head = '3'.repeat(40);
  assert.match((await runGate(env)).output, /head is now 3{40}/);
  assert.equal((await runGate({ ...env, GATE_TOKEN: '' })).status, 1);
  assert.equal((await runGate({ ...env, UNCHANGED_INPUT: 'false' })).status, 1);
});

test('the workflow check rejects step skips, allowed failures and other reusable workflows', () => {
  const { validate, core } = workflows;
  const step = (job, run) => job.steps.find(item => item.run?.startsWith(run));
  for (const [label, change, pattern] of [
    ['step condition', (v, c) => { step(c.jobs.container, 'cargo test').if = false; }, /Unsanctioned step condition in Job core\/container/],
    ['step expression', (v, c) => { step(c.jobs.container, 'cargo test').if = "${{ github.event_name == 'push' }}"; }, /Unsanctioned step condition/],
    ['step allowed to fail', (v, c) => { step(c.jobs.container, 'cargo test')['continue-on-error'] = true; }, /Job core\/container step .* is allowed to fail/],
    ['failure condition outside an upload', (v, c) => { step(c.jobs.container, 'cargo test').if = 'failure()'; }, /Unsanctioned step condition/],
    ['nested core step', (v, c) => { step(c.jobs.foundation, 'cargo test').if = 'false'; }, /Job core\/foundation/],
    ['nested core step failure', (v, c) => { step(c.jobs.foundation, 'cargo test')['continue-on-error'] = '${{ true }}'; }, /allowed to fail/],
    ['job allowed to fail', v => { v.jobs.core['continue-on-error'] = false; }, /Job core is allowed to fail/],
    ['workspace formatting in a scoped job', (v, c) => { c.jobs.container.steps.push({ run: 'cargo fmt --all --check' }); }, /Job core\/container runs workspace-wide `cargo fmt`/],
    ['workspace graph check outside its area', (v, c) => { c.jobs['mesh-control'].steps.push({ run: 'cargo deny --locked check' }); }, /Job core\/mesh-control runs cargo deny/],
    ['another reusable workflow', v => { v.jobs.extra = { uses: './.github/workflows/core-soak.yaml' }; }, /Job extra must not call a reusable workflow/],
    ['nested reusable workflow', (v, c) => { c.jobs.container = { if: condition('core/container'), uses: './.github/workflows/core-soak.yaml' }; }, /Job core\/container must not call a reusable workflow/],
    ['detect step condition', v => { v.jobs.detect.steps[0].if = 'false'; }, /Unsanctioned step condition in Job detect/],
    ['gate step allowed to fail', v => { v.jobs['ci-required'].steps[1]['continue-on-error'] = true; }, /ci-required must run the shared gate/],
    ['gate base check removed', v => { delete v.jobs['ci-required'].steps[1].env.BASE_CHECK; }, /ci-required must run the shared gate/],
    ['gate cannot read the pull request', v => { delete v.jobs['ci-required'].permissions; }, /ci-required must run the shared gate/],
    ['gate cannot read earlier runs', v => { delete v.jobs['ci-required'].permissions.actions; }, /ci-required must run the shared gate/],
    ['carried runs untitled', v => { delete v['run-name']; }, /ci-required must run the shared gate/],
    ['full runs record no proof', v => { v.jobs['ci-required'].steps = v.jobs['ci-required'].steps.filter(step => step.with?.path !== 'ci-required-proof.json'); }, /ci-required must run the shared gate/],
    ['proof upload skipped on failure', v => { v.jobs['ci-required'].steps.find(step => step.with?.path === 'ci-required-proof.json').if = 'success()'; }, /ci-required must run the shared gate|Unsanctioned step condition/],
    ['carried run cannot wait for the full run', v => { v.jobs['ci-required']['timeout-minutes'] = 5; }, /ci-required must run the shared gate/],
    ['unchanged events report another check', v => { v.jobs['ci-required'].name = v.jobs['ci-required'].name.replace("|| 'ci-required'", "|| 'ci-unchanged'"); }, /ci-required must run the shared gate/],
    ['gate unchanged mode widened', v => { v.jobs['ci-required'].steps[1].env.UNCHANGED_INPUT = 'true'; }, /ci-required must run the shared gate/],
    ['edits cancel full runs', v => { v.concurrency.group = "validate-${{ github.event.pull_request.number || github.run_id }}"; }, /cancel only superseded runs/],
    ['always-on job skipped', v => { delete v.jobs.validate.if; }, /Unsanctioned condition for job validate/],
  ]) {
    const v = structuredClone(validate), c = structuredClone(core);
    change(v, c);
    const issues = checkScopes(v, c);
    assert.ok(issues.some(issue => pattern.test(issue)), `${label}: ${issues.join('; ')}`);
  }
});

test('input discovery reads every tracked source kind', () => {
  const edges = discoverInputs(new Map([
    ['src/core/compute/backends/vm/providers/apple/helper/Tests/Reader.swift', 'let url = root.appendingPathComponent("fixtures/shared.json")'],
    ['tools/example/package.json', '{"scripts": {"test": "node ../../script/shared.mjs"}}'],
    ['src/core/compute/backends/vm/tests/reader.mjs', 'readFileSync("fixtures/other.json")'],
    ['tools/reader.ts', 'import "../fixtures/third.json"'],
    ['tools/ci/policy.mjs', 'read("fixtures/generated.json")'],
    ...['shared.json', 'other.json', 'third.json', 'generated.json'].map(path => ['fixtures/' + path, '']),
    ['script/shared.mjs', ''],
  ]));
  assert.deepEqual(Object.fromEntries([...edges].map(([target, sources]) => [target, [...sources].sort()])), {
    'fixtures/shared.json': ['src/core/compute/backends/vm/providers/apple/helper/Tests/Reader.swift'],
    'script/shared.mjs': ['tools/example/package.json'],
    'fixtures/other.json': ['src/core/compute/backends/vm/tests/reader.mjs'],
    'fixtures/third.json': ['tools/reader.ts'],
  });
});

test('a gate without an explicit draft flag applies the full rule', async () => {
  const plan = { validate: Object.fromEntries(requiredJobs.map(id => [id, ['validate', 'workflow-lint'].includes(id)])),
    core: { foundation: false }, checkpoint: { pr: 1 }, fingerprints: {}, unaffected: [] };
  plan.validate.core = false;
  const results = fullResults();
  results.detect.outputs.plan = JSON.stringify(plan);
  results.core = { result: 'skipped' };
  assert.equal((await runGate({ RESULTS: JSON.stringify(results), DRAFT_FEEDBACK: '' })).status, 1);
  assert.equal((await runGate({ RESULTS: JSON.stringify(fullResults()), DRAFT_FEEDBACK: '' })).status, 0);
});

test('every job in the checked-in workflows has inputs in the area map', () => {
  const { validate, core } = workflows;
  const fixed = ['detect', 'smoke', 'ci-required', 'core', 'validate', 'workflow-lint'];
  for (const id of Object.keys(validate.jobs).filter(id => !fixed.includes(id))) assert.ok(Object.hasOwn(config.jobs, id), id);
  for (const id of Object.keys(core.jobs)) assert.ok(Object.hasOwn(config.jobs, 'core/' + id), 'core/' + id);
  for (const id of ['core/linux-mesh-wire', 'core/apple-helper', 'core/lease-proofs', 'core/mobile-native']) {
    const scopes = structuredClone(config);
    delete scopes.jobs[id];
    assert.ok(checkScopes(validate, core, scopes).includes(`Job ${id} has no inputs in tools/ci/ci-areas.json`), id);
  }
});

test('every path the area map names is in the tracked tree', () => {
  // An extraction that moves files must move their entries too; a stale entry
  // silently stops selecting the job it fed.
  const tracked = execFileSync('git', ['ls-files', '-z'], { cwd: root, encoding: 'utf8' }).split('\0').filter(Boolean);
  const exists = entry => tracked.some(path => matches(path, entry));
  const named = [
    ...Object.entries(config.paths).flatMap(([area, entries]) => entries.map(entry => [`paths.${area}`, entry])),
    ...config.sharedInputs.map(entry => ['sharedInputs', entry]),
    ...Object.keys(config.opaqueScripts ?? {}).map(entry => ['opaqueScripts', entry]),
  ];
  assert.deepEqual(named.filter(([, entry]) => !exists(entry)).map(([key, entry]) => `${key}: ${entry}`), []);
});

// The jobs the planner selects for one changed path in this checkout, from its
// readers, the Cargo graph and the area map.
let checkoutPlanner;
function plannedJobs(path) {
  checkoutPlanner ??= declaredInputJobs(workflows.validate, workflows.core, rustAreas(JSON.parse(execFileSync('cargo',
    ['metadata', '--locked', '--all-features', '--format-version', '1'], { cwd: root, encoding: 'utf8', maxBuffer: 256 * 1024 * 1024 })), root),
  repositoryInputs(root));
  return checkoutPlanner(path);
}

// A generated file names its generator in its header: `generated by <path>`.
// A JSON output cannot hold a comment, so the area map lists it instead.
const generatorMarker = /\bgenerated by ((?:apps|crates|sdk|script|tools)\/[\w./-]*[\w-])/i;
function generatedOutputs(tracked) {
  const outputs = new Map(Object.entries(config.generatedOutputs));
  for (const path of tracked) {
    const file = join(root, path);
    if (outputs.has(path) || !lstatSync(file).isFile()) continue;
    const header = Buffer.alloc(1024);
    const descriptor = openSync(file, 'r');
    const length = readSync(descriptor, header, 0, header.length, 0);
    closeSync(descriptor);
    const match = generatorMarker.exec(header.toString('utf8', 0, length).split('\n').slice(0, 5).join('\n'));
    if (match) outputs.set(path, match[1]);
  }
  return outputs;
}

test('a generated output selects every check its generator selects', () => {
  const tracked = execFileSync('git', ['ls-files', '-z'], { cwd: root, encoding: 'utf8' }).split('\0').filter(Boolean);
  const outputs = generatedOutputs(tracked);
  for (const path of ['src/core/api/openapi.yaml', 'src/core/api/openapi.json', 'src/core/api/src/generated/types.rs',
    'src/sdk/rust/src/generated/types.rs', 'docs/api-reference.md']) assert.ok(outputs.has(path), path);
  for (const [output, generator] of outputs) {
    assert.ok(tracked.includes(output), output + ' is not tracked');
    assert.ok(tracked.some(path => path.startsWith(generator + '/')), output + ' names ' + generator + ', which holds no tracked file');
    const selected = new Set(plannedJobs(output));
    assert.deepEqual(plannedJobs(generator + '/').filter(id => !selected.has(id)), [], output);
  }
});

test('a contract change selects the contract, Rust, SDK and documentation checks', () => {
  const runner = command => 'core/' + Object.entries(workflows.core.jobs)
    .find(([, job]) => job.steps?.some(step => !step.if && step.run?.startsWith(command)))?.[0];
  const contractJob = runner('cargo test -p canaveral-api-gen');
  const codegenJob = runner('cargo test -p canaveral-sdk-codegen');
  const selects = (path, ...ids) => {
    const jobs = plannedJobs(path);
    for (const id of ids) assert.ok(jobs.includes(id), path + ' selects ' + id);
  };
  selects('docs/api-reference.md', 'core/sdk', codegenJob);
  selects('src/core/api/openapi.yaml', contractJob, 'core/sdk', 'core/foundation', 'core/foundation-store', 'core/capability-agent');
  selects('src/core/api/openapi.json', contractJob, 'core/sdk');
  const fragments = execFileSync('git', ['ls-files', '-z'], { cwd: root, encoding: 'utf8' }).split('\0').filter(path => /^src\/core\/.+\/api\/[^/]+\.yaml$/.test(path));
  assert.ok(fragments.includes('src/core/storage/domain/api/storage.yaml'));
  for (const path of ['src/core/api/root.yaml', ...fragments]) selects(path, contractJob, 'core/foundation', 'core/sdk');
  for (const name of readdirSync(join(root, 'src/sdk/rust/src/generated'))) selects('src/sdk/rust/src/generated/' + name, 'core/sdk', codegenJob);
  for (const name of readdirSync(join(root, 'src/core/api/src/generated'))) {
    selects('src/core/api/src/generated/' + name, contractJob);
  }
});

test('Foundation builds the agent and client before running daemon tests', () => {
  const job = workflows.core.jobs.foundation;
  const tests = job.steps.findIndex(step => !step.if && step.run === 'cargo test -p canaverald -p canaveral-domain-access -p canaveral-cli --locked');
  for (const command of ['--bin canaveral-agent-unverified-test', 'cargo build -p canaveral-cli --locked']) {
    const build = job.steps.findIndex(step => !step.if && step.run?.includes(command));
    assert.ok(build >= 0 && build < tests, command);
  }
});

test('core jobs from main run only when their own inputs change', () => {
  const { validate, core } = workflows;
  const cargo = new Map([
    ['src/core/compute/backends/vm/', new Set(['vm'])],
    ['src/core/cluster/mesh/', new Set(['mesh'])],
    ['src/core/compute/supervisor/', new Set(['supervisor'])],
    ['src/core/access/capabilities/', new Set(['capability'])],
  ]);
  const jobsFor = paths => {
    const plan = planJobs(classify(paths, cargo), validate, core);
    assert.equal(plan.full, false, paths.join());
    return selectedCore(plan);
  };
  assert.deepEqual(jobsFor(['src/core/compute/backends/vm/src/lib.rs']), ['apple-helper', 'vm-driver', 'vm-firecracker', 'vm-linux']);
  assert.deepEqual(jobsFor(['tools/ci/build-firecracker-fixture.sh']), ['vm-firecracker']);
  assert.deepEqual(jobsFor(['src/core/access/capabilities/src/lib.rs']), ['capability-agent', 'capability-windows', 'foundation', 'foundation-store', 'installer', 'installer-no-default', 'linux-agent', 'mcp']);
  assert.deepEqual(jobsFor(['src/core/cluster/mesh/src/relay.rs']), ['linux-mesh-wire', 'macos-mesh-wire', 'mesh-control']);
  assert.deepEqual(jobsFor(['tools/lab/mesh/test-linux.sh']), ['linux-mesh-wire']);
  assert.deepEqual(jobsFor(['tools/ci/linux-mesh-fixture.test.mjs']), ['linux-mesh-wire']);
  assert.deepEqual(jobsFor(['src/core/compute/supervisor/src/lib.rs']), ['host-supervisor']);
  assert.deepEqual(jobsFor(['src/core/compute/backends/vm/providers/apple/helper/Sources/CanaveralVMHelper/Wire.swift']), ['apple-helper', 'swift-package', 'tools', 'vm-driver', 'vm-firecracker', 'vm-linux']);
  assert.deepEqual(jobsFor(['src/core/cluster/models/lease/RaftLease.tla']), ['lease-joint-composition', 'lease-joint-signing', 'lease-loss-composition', 'lease-mutations', 'lease-projection', 'lease-proofs', 'lease-witnesses']);
  assert.deepEqual(jobsFor(['tools/lab/lab']), ['lab-linux', 'lab-macos']);
  for (const path of ['tools/release/install.sh', 'tools/release/install.test.mjs']) {
    assert.deepEqual(jobsFor([path]), ['lab-macos', 'tools']);
  }
  assert.deepEqual(jobsFor(['tools/release/package.mjs']), ['tools']);
  assert.deepEqual(jobsFor(['tools/lab/image-trial/guest.sh']), ['linux-agent', 'tools']);
  // The Console is another workspace: nothing in the core reads it. It builds
  // against the SDK, so an SDK change selects it too.
  assert.deepEqual(jobsFor(['src/apps/console/src/main.rs', 'src/apps/console/Cargo.lock', 'src/apps/console/Cargo.toml']), ['console']);
  assert.ok(jobsFor(['src/sdk/rust/src/lib.rs']).includes('console'));
  // Quarantine entries are read by every inventory, including the platform jobs.
  const quarantine = jobsFor(['tools/ci/quarantine.yaml']);
  for (const id of ['foundation', 'vm-driver', 'vm-linux', 'mesh-control', 'linux-mesh-wire', 'apple-helper']) assert.ok(quarantine.includes(id), id);
  assert.deepEqual(jobsFor(['tools/lab/mesh/test-macos.sh']), ['macos-mesh-wire']);
});

// A ready pull request runs every required job except the ready-scoped ones
// its merge tree leaves unchanged against the tested base.
const readyEvent = (base, head, extra = {}) => ({ action: 'synchronize', pull_request: {
  number: 7, draft: false, labels: [], base: { sha: base, ref: 'main', repo: { full_name: 'owner/repo' } },
  head: { sha: head, repo: { full_name: 'owner/repo' } }, ...extra,
} });
const omittedFlags = plan => [...Object.keys(plan.validate).filter(id => id !== 'core' && !plan.validate[id]),
  ...Object.keys(plan.core).filter(id => !plan.core[id]).map(id => 'core/' + id)].sort();

function readyResults(plan) {
  const results = fullResults();
  for (const id of Object.keys(plan.validate)) if (results[id] && !plan.validate[id]) results[id] = { result: 'skipped', outputs: {} };
  if (plan.validate.core) results.core.outputs.results = JSON.stringify(Object.fromEntries(requiredCoreJobs.map(id => [id, { result: plan.core[id] === false ? 'skipped' : 'success' }])));
  results.detect.outputs.plan = JSON.stringify(plan);
  return results;
}

test('a ready pull request omits only ready-scoped jobs that its merge tree leaves unchanged', t => {
  const { cwd, git, commit } = repo(t);
  const files = {
    '.github/workflows/validate.yaml': 'jobs: {}',
    'src/core/cluster/models/lease/Spec.tla': 'old',
    'tools/lab/feature.txt': 'old',
    'tools/build/linux-guest-builder/feature.txt': 'old',
  };
  const base = commit(files);
  const merged = (changes, parents = []) => {
    const head = commit({ ...files, ...changes }, base, ...parents);
    const tree = commit({ ...files, ...changes }, base, head);
    git(['update-ref', 'HEAD', tree]);
    return { head, tree };
  };
  const ready = (changes, { event = {}, payload = {}, options = {} } = {}) => {
    const { head, tree } = merged(changes);
    return { plan: planReady(cwd, { ...readyEvent(base, head, event), ...payload }, workflows.validate, workflows.core, { sha: tree, ...options }), head, tree };
  };

  // Unrelated input: every ready-scoped job whose areas are untouched is omitted.
  const unrelated = ready({ 'tools/lab/feature.txt': 'new' });
  assert.equal(unrelated.plan.full, false, unrelated.plan.reason);
  assert.deepEqual(selected(unrelated.plan), ['core', 'validate', 'workflow-lint']);
  assert.deepEqual(selectedCore(unrelated.plan), ['lab-linux', 'lab-macos']);
  assert.deepEqual(omittedFlags(unrelated.plan), unrelated.plan.omitted.toSorted());
  assert.deepEqual(unrelated.plan.ready, { base, head: unrelated.head, tree: unrelated.tree });
  for (const key of ['reused', 'carried', 'fingerprints', 'checkpoint', 'unaffected']) assert.equal(Object.hasOwn(unrelated.plan, key), false, key);
  assert.equal(unrelated.plan.core.foundation, false);
  assert.deepEqual(gateErrors(readyResults(unrelated.plan), false, { full: true, ready: { sha: unrelated.tree } }), []);

  const docs = ready({ 'docs/guide.md': 'new' });
  assert.deepEqual(selected(docs.plan), ['validate', 'workflow-lint']);
  assert.equal(docs.plan.validate.core, false);
  const gate = plan => gateErrors(readyResults(plan), false, { full: true, ready: { sha: docs.tree } });
  assert.deepEqual(gate(docs.plan), []);
  assert.deepEqual(gate({ ...docs.plan, omitted: docs.plan.omitted.filter(id => id !== 'core/vm-driver') }),
    ['core did not succeed (skipped).']);
  const mixed = ready({ 'docs/guide.md': 'new', 'src/core/cluster/models/lease/Spec.tla': 'new', 'tools/build/linux-guest-builder/feature.txt': 'new' });
  assert.equal(mixed.plan.core.tools, true);
  assert.equal(mixed.plan.core['lease-proofs'], true);
  assert.equal(mixed.plan.core['vm-driver'], false);
  assert.deepEqual(gateErrors(readyResults(mixed.plan), false, { full: true, ready: { sha: mixed.tree } }), []);

  const readme = ready({ 'tools/lab/README.md': 'A documented command' }).plan;
  assert.equal(readme.full, false, readme.reason);
  assert.equal(readme.core['lab-linux'], true);
  assert.ok(readme.omitted.includes('core/tools'));

  // Changed input: a lease model edit keeps the TLC suites, a guest
  // builder edit keeps the tool tests.
  const lease = ready({ 'src/core/cluster/models/lease/Spec.tla': 'new' }).plan;
  assert.deepEqual(lease.omitted.toSorted(), readyScoped.filter(id => !id.startsWith('core/lease-')).sort());
  for (const id of ['lease-proofs', 'lease-loss-composition', 'lease-joint-composition', 'lease-joint-signing', 'lease-projection', 'lease-mutations', 'lease-witnesses']) assert.equal(lease.core[id], true, id);
  assert.equal(ready({ 'tools/build/linux-guest-builder/feature.txt': 'new' }).plan.core.tools, true);

  // Fail closed: unknown inputs, workflow and CI policy changes, the full
  // label, forks, reruns and an unverified merge checkout run every job.
  const everything = plan => {
    assert.equal(plan.full, true, plan.reason);
    assert.deepEqual(plan.omitted, []);
    assert.deepEqual(omittedFlags(plan), []);
  };
  everything(ready({ 'unexpected.bin': 'new' }).plan);
  const retargeted = ready({ 'tools/lab/feature.txt': 'new' }, {
    payload: { action: 'edited', changes: { base: { ref: { from: 'old-base' } } } },
  }).plan;
  everything(retargeted);
  assert.equal(retargeted.reason, 'base retargeted');
  everything(ready({ '.github/workflows/validate.yaml': 'jobs: { changed: {} }' }).plan);
  everything(ready({ 'tools/ci/ci-areas.json': '{}' }).plan);
  everything(ready({ 'tools/ci/ci-gate.mjs': '' }).plan);
  everything(ready({ 'tools/lab/feature.txt': 'new' }, { event: { labels: [{ name: 'ci:full' }] } }).plan);
  everything(ready({ 'tools/lab/feature.txt': 'new' }, { event: { head: { sha: 'x', repo: { full_name: 'fork/repo' } } } }).plan);
  everything(ready({ 'tools/lab/feature.txt': 'new' }, { options: { attempt: 2 } }).plan);
  everything(ready({ 'tools/lab/feature.txt': 'new' }, { options: { sha: 'f'.repeat(40) } }).plan);
  const { head, tree } = merged({ 'tools/lab/feature.txt': 'new' });
  everything(planReady(cwd, readyEvent(base, 'e'.repeat(40)), workflows.validate, workflows.core, { sha: tree }));
  // The scope is the merge commit against its first parent, even when the
  // event reports an older base, as GitHub does after remaking the merge.
  const stale = planReady(cwd, readyEvent('e'.repeat(40), head), workflows.validate, workflows.core, { sha: tree });
  assert.equal(stale.full, false);
  assert.deepEqual(stale.ready, { base, head, tree });
  // A checkout that is not a two-parent merge commit runs everything.
  git(['update-ref', 'HEAD', head]);
  everything(planReady(cwd, readyEvent(base, head), workflows.validate, workflows.core, { sha: head }));
});

test('the ready gate accepts only planned ready-scoped omissions for the tested merge commit', () => {
  const sha = 'a'.repeat(40);
  const plan = {
    validate: Object.fromEntries(requiredJobs.map(id => [id, id !== 'validate'])),
    core: Object.fromEntries(requiredCoreJobs.map(id => [id, !['lease-proofs', 'swift-package'].includes(id)])),
    omitted: ['validate', 'core/swift-package', 'core/lease-proofs', 'core/foundation'],
    ready: { base: 'b'.repeat(40), head: 'c'.repeat(40), tree: sha },
  };
  // Only jobs on the ready-scoped list can be omitted, whatever the plan says.
  assert.deepEqual(readyOmissions(plan, sha), ['core/swift-package', 'core/lease-proofs']);
  assert.deepEqual(readyOmissions(plan, 'd'.repeat(40)), []);
  assert.deepEqual(readyOmissions({ ...plan, checkpoint: { pr: 7 } }, sha), []);
  assert.deepEqual(readyOmissions({ ...plan, omitted: undefined }, sha), []);
  assert.deepEqual(readyOmissions({ ...plan, core: { ...plan.core, 'swift-package': true } }, sha), ['core/lease-proofs']);

  const results = fullResults();
  results.detect.outputs.plan = JSON.stringify(plan);
  const core = jobs => { results.core.outputs.results = JSON.stringify(Object.fromEntries(requiredCoreJobs.map(id => [id, { result: jobs[id] ?? 'success' }]))); };
  core({ 'lease-proofs': 'skipped', 'swift-package': 'skipped' });
  assert.deepEqual(gateErrors(results, false, { full: true, ready: { sha } }), []);
  // Push, merge group and soak runs pass no ready commit: nothing may be omitted.
  assert.deepEqual(gateErrors(results, false, { full: true }),
    ['core/lease-proofs did not succeed (skipped).', 'core/swift-package did not succeed (skipped).']);
  assert.deepEqual(gateErrors(results, false, { full: true, ready: { sha: 'd'.repeat(40) } }),
    ['core/lease-proofs did not succeed (skipped).', 'core/swift-package did not succeed (skipped).']);
  // A selected job must run even when listed as omitted or covered by a draft proof.
  core({ 'lease-proofs': 'skipped', 'swift-package': 'skipped', foundation: 'skipped' });
  assert.deepEqual(gateErrors(results, false, { full: true, ready: { sha } }), ['core/foundation did not succeed (skipped).']);
  results.detect.outputs.plan = JSON.stringify({ ...plan, reused: { foundation: 'a'.repeat(64) }, unaffected: ['foundation'], fingerprints: { foundation: 'a'.repeat(64) } });
  assert.deepEqual(gateErrors(results, false, { full: true, ready: { sha } }), ['core/foundation did not succeed (skipped).']);
  // An omitted job that ran anyway must still succeed.
  core({ 'lease-proofs': 'skipped', 'swift-package': 'failure' });
  assert.deepEqual(gateErrors(results, false, { full: true, ready: { sha } }), ['core/swift-package did not succeed (failure).']);
});

test('ready-scoped jobs follow the plan on pull requests and always run on full events', () => {
  const { validate } = workflows;
  const plan = {
    validate: Object.fromEntries(requiredJobs.map(id => [id, true])),
    core: { foundation: true, 'lease-proofs': false },
  };
  const context = (event_name, draft, action = 'synchronize') => ({
    github: { event_name, event: { action, pull_request: event_name === 'pull_request' ? { number: 7, draft } : undefined } },
    needs: { detect: { outputs: { plan: event_name === 'pull_request' ? JSON.stringify(plan) : '' } } },
  });
  const runs = (id, ctx) => !!evaluate(validate.jobs[id].if, ctx);
  for (const draft of [false, true]) assert.equal(runs('core', context('pull_request', draft)), true);
  plan.validate.core = false;
  for (const draft of [false, true]) assert.equal(runs('core', context('pull_request', draft)), false);
  for (const event of ['push', 'merge_group', 'workflow_dispatch']) assert.equal(runs('core', context(event)), true);
  // The core caller passes the plan's flags on drafts and ready pull requests only.
  assert.equal(validate.jobs.core.with.jobs, coreJobsInput);
  assert.equal(render(coreJobsInput, context('push')), '');
  assert.equal(render(coreJobsInput, context('merge_group')), '');
  for (const draft of [false, true]) assert.deepEqual(JSON.parse(render(coreJobsInput, context('pull_request', draft))), plan.core);
  for (const id of readyScoped) {
    const { if: source } = workflows.core.jobs[id.slice(5)];
    assert.equal(source, condition(id), id);
    for (const flag of [true, false]) assert.equal(!!evaluate(source, { inputs: { jobs: JSON.stringify({ [id.slice(5)]: flag }) } }), flag, id);
    assert.equal(!!evaluate(source, { inputs: { jobs: '' } }), true, id);
  }
});

test('ready-scoped jobs read only inputs inside their areas', () => {
  const { validate, core } = workflows;
  const tracked = execFileSync('git', ['ls-files', '-z'], { cwd: root, encoding: 'utf8' }).split('\0').filter(Boolean);
  const files = new Set(tracked);
  for (const id of readyScoped) {
    assert.ok(id.startsWith('core/') && core.jobs[id.slice(5)], id);
  }
  // A changed file selects the job, or makes the whole plan full. A README or
  // a docs page selects the jobs of the files that name it, like any document.
  const selects = (id, path) => {
    if ((/(^|\/)README(?:\.[^/]+)?$/i.test(path) || /^docs\/.*\.md$/i.test(path))) return true;
    const plan = planJobs(classify([path], new Map()), validate, core);
    return plan.full || plan.core[id.slice(5)];
  };
  // A Cargo binary name is not a directory. npm ci reads the package
  // manifests in its prefix, both of which force full validation here.
  const named = text => text.replace(/--bin +\S+/g, '')
    .replace('npm --prefix tools/ci ci', 'tools/ci/package.json tools/ci/package-lock.json')
    .split(/[\s"'=;|&()]+/).flatMap(word => {
    const path = word.replace(/^\.\//, '').replace(/\/$/, '');
    if (files.has(path)) return [path];
    return path.length > 1 && path !== '.' && tracked.some(file => file.startsWith(path + '/')) ? tracked.filter(file => file.startsWith(path + '/')) : [];
  });
  for (const id of readyScoped) {
    const steps = core.jobs[id.slice(5)].steps.filter(step => typeof step.run === 'string');
    assert.ok(steps.length, id);
    for (const step of steps) for (const path of named(step.run)) assert.ok(selects(id, path), `${id} reads ${path}`);
  }
  // The lease suites run only check.sh, which works inside src/core/cluster/models/lease/ and
  // verifies the pinned upstream source archive before building TLC.
  const check = readFileSync(join(root, 'src/core/cluster/models/lease/check.sh'), 'utf8');
  assert.match(check, /^cd "\$\(dirname "\$0"\)"$/m);
  assert.doesNotMatch(check, /\.\.\//);
  assert.match(check, /^revision=[0-9a-f]{40}$/m);
  assert.match(check, /^source_sha=[0-9a-f]{64}$/m);
  for (const id of readyScoped.filter(id => id.startsWith('core/lease-'))) {
    const steps = core.jobs[id.slice(5)].steps;
    const runs = steps.filter(step => step.run);
    assert.equal(runs.length, 2, id);
    assert.equal(runs[0].id, 'tlc', id);
    assert.match(runs[0].run, /src\/core\/cluster\/models\/lease\/check\.sh tlc-revision/, id);
    assert.equal(runs[1].run, `src/core/cluster/models/lease/check.sh ${id.slice('core/lease-'.length)}`, id);
    const cache = steps.find(step => step.uses?.startsWith('actions/cache/restore@'));
    assert.match(cache?.with.key, /steps\.tlc\.outputs\.revision/, id);
    assert.match(cache?.with.key, /hashFiles\('src\/core\/cluster\/models\/lease\/check\.sh'\)/, id);
  }
});

function stagedResults(plan) {
  const results = plan ? readyResults(plan) : fullResults();
  results.validate.outputs.inventory = plan ? 'sources' : 'full';
  const products = plan?.smoke ?? [];
  results.smoke = { result: products.length ? 'success' : 'skipped' };
  if (products.length) results.detect.outputs.smoke = JSON.stringify(products);
  return JSON.stringify(results);
}

test('PR stages select affected builds and defer every expensive suite to the queue', () => {
  const plan = (paths, draft = false) => pullRequestPlan(
    planJobs(classify(paths, new Map()), workflows.validate, workflows.core), '3'.repeat(40), draft);
  const docs = plan(['docs/overview.md']);
  assert.deepEqual(docs.smoke, []);
  assert.deepEqual(selected(docs), ['validate', 'workflow-lint']);
  assert.deepEqual(plan(['tools/release/package.mjs', 'src/core/compute/backends/vm/providers/apple/helper/Package.swift']).smoke, []);
  assert.deepEqual(plan(['src/core/api/openapi.yaml']).smoke, ['rust']);
  assert.deepEqual(plan(null, true).smoke, []);
  assert.deepEqual(plan(['.github/workflows/validate.yaml']).smoke, smokeTargets);
  assert.equal(workflows.validate.jobs.detect.outputs.smoke, '${{ steps.scope.outputs.smoke }}');
  // The queue and ci:full build the CLI with the complete Foundation suite.
  const { foundation } = workflows.core.jobs;
  assert.deepEqual(foundation.strategy.matrix.os.toSorted(), ['macos-15', 'ubuntu-24.04']);
  assert.ok(foundation.steps.some(step => !step.if &&
    step.run === 'cargo test -p canaverald -p canaveral-domain-access -p canaveral-cli --locked'));
});

test('queue rejects incomplete results and cannot use a PR stage or a stale plan', async () => {
  const sha = '3'.repeat(40);
  const impact = planJobs(classify(null, new Map()), workflows.validate, workflows.core);
  const check = (stage, results, event, revision = sha) => runGate({
    CI_STAGE: stage, RESULTS: results, GITHUB_EVENT_NAME: event, BASE_CHECK: 'false',
    DRAFT_FEEDBACK: String(stage === 'draft'), GITHUB_SHA: revision,
  });
  const draft = stagedResults(pullRequestPlan(impact, sha, true));
  assert.equal((await check('draft', draft, 'pull_request')).status, 0);
  assert.equal((await check('draft', draft, 'pull_request', '4'.repeat(40))).status, 1);
  const ready = stagedResults(pullRequestPlan(impact, sha, false));
  assert.equal((await check('ready', ready, 'merge_group')).status, 1);
  assert.equal((await check('full', ready, 'merge_group')).status, 1);
  const full = stagedResults();
  assert.equal((await check('full', full, 'merge_group')).status, 0);
  for (const mutate of [
    r => { r.smoke.result = 'failure'; },
    r => {
      const jobs = JSON.parse(r.core.outputs.results);
      delete jobs.foundation;
      r.core.outputs.results = JSON.stringify(jobs);
    },
    r => { r.core.result = 'failure'; },
    r => { r.validate.outputs.inventory = 'sources'; },
    r => { r.detect.outputs.smoke = '["other"]'; },
  ]) {
    const results = JSON.parse(full);
    mutate(results);
    assert.equal((await check('full', JSON.stringify(results), 'merge_group')).status, 1);
  }
});

// Three changes against the real tracked tree: what each runs on a pull
// request, and what the area map selects for it in full validation.
test('documents, one crate and shared inputs select their own checks', () => {
  const cargo = new Map([['src/core/storage/volumes/', new Set(['storage'])]]);
  const impact = paths => planJobs(classify(paths, cargo), workflows.validate, workflows.core);
  const stage = (paths, draft) => pullRequestPlan(impact(paths), '3'.repeat(40), draft);
  for (const draft of [true, false]) {
    const docs = stage(['docs/architecture.md', '.github/CONTRIBUTING.md'], draft);
    assert.deepEqual([selected(docs), docs.smoke], [['validate', 'workflow-lint'], []]);
    assert.deepEqual(selectedCore(docs.impact), []);
    const crate = stage(['src/core/storage/volumes/src/lib.rs'], draft);
    assert.deepEqual([selected(crate), crate.smoke], [['validate', 'workflow-lint'], []]);
    assert.deepEqual(selectedCore(crate.impact), ['storage-local']);
    for (const path of ['rust-toolchain.toml', '.github/workflows/core.yaml', 'tools/ci/ci-areas.json']) {
      const shared = stage([path], draft);
      assert.equal(shared.impact.full, true, path);
      assert.deepEqual(shared.smoke, draft ? [] : smokeTargets, path);
      assert.deepEqual(selectedCore(shared.impact), requiredCoreJobs.toSorted(), path);
    }
  }
});

test('a lockfile change selects the crates that use the changed package and the workspace checks', t => {
  const { cwd, commit } = repo(t);
  const entry = (name, version) => '[[package]]\nname = "' + name + '"\nversion = "' + version + '"\n';
  const start = commit({ 'Cargo.lock': entry('retired-dependency', '1') });
  const head = commit({ 'Cargo.lock': entry('retired-dependency', '2') }, start);
  const graph = version => {
    const built = metadata(cwd, roots, true);
    built.packages.at(-1).version = version;
    return { directory: cwd, metadata: built };
  };
  const scope = classifyCheckout(cwd, start, head, cwd, { ...workflows, oldGraph: graph('1'), newGraph: graph('2') });
  assert.equal(scope.full, false, scope.reason);
  const plan = planJobs(scope, workflows.validate, workflows.core);
  assert.equal(plan.core['mobile-native'], true);
  assert.equal(plan.core['foundation-store'], true, 'cargo deny reads the whole lockfile');
  for (const id of ['apple-native', 'storage-local', 'container', 'swift-package']) assert.equal(plan.core[id], false, id);
  assert.equal(plan.core.foundation, true, 'workspace lockfile validation reaches Foundation');
  assert.deepEqual(pullRequestPlan(plan, '3'.repeat(40), false).smoke, smokeTargets);
});

// Cargo builds a new member in no job until a selector names it.
test('every workspace member belongs to an area that a job covers', () => {
  const read = path => readFileSync(join(root, path), 'utf8');
  const members = [.../^members\s*=\s*\[([^\]]*)\]/m.exec(read('Cargo.toml'))[1].matchAll(/"([^"]+)"/g)].map(match => match[1]);
  assert.ok(members.length > 10);
  const covered = new Set(Object.values(config.jobs).flat());
  for (const directory of members) {
    const name = /^\[package\]\s[^[]*?^name\s*=\s*"([^"]+)"/m.exec(read(directory + '/Cargo.toml'))?.[1];
    assert.ok(name, directory);
    const areas = Object.entries(config.cargo).filter(([, { packages, prefixes }]) => packages.includes(name)
      || prefixes?.some(prefix => name.startsWith(prefix))).map(([area]) => area);
    assert.ok(areas.some(area => covered.has(area)), directory + ' needs a row in tools/ci/ci-areas.json');
  }
});
