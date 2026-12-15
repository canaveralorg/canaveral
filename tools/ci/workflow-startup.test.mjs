import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';
import { isAlias, parse, parseDocument, visit } from 'yaml';
import { validationTests } from './check-coverage.mjs';

const directory = new URL('../../.github/workflows/', import.meta.url);
const cargoCache = './.github/actions/cargo-cache';
const cacheCommit = '0057852bfaa89a56745cba8c7296529d2fc39830';
const expression = source => '${{ ' + source + ' }}';
// https://docs.github.com/en/actions/reference/workflows-and-actions/reusing-workflow-configurations
const callKeys = new Set(['name', 'uses', 'with', 'secrets', 'strategy', 'needs', 'if', 'concurrency', 'permissions', 'cache-mode']);

function startupErrors(workflows) {
  const issues = [];
  for (const [file, workflow] of Object.entries(workflows)) {
    for (const [id, job] of Object.entries(workflow.jobs ?? {})) {
      const label = file + ' job ' + id;
      for (const { uses } of job.steps ?? []) {
        // The repository requires a full commit pin for repository actions.
        // A new local action needs its execution policy checked here.
        if (uses?.startsWith('./') && uses !== cargoCache) {
          issues.push(label + ' uses an unchecked local action ' + uses);
        }
        // Local actions and Docker images use different reference formats.
        if (uses && !uses.startsWith('./') && !uses.startsWith('docker://') && !/@[\da-f]{40}$/i.test(uses)) {
          issues.push(label + ' must pin ' + uses + ' to a full commit SHA');
        }
      }
      if (!job.uses) continue;
      for (const key of Object.keys(job).filter(key => !callKeys.has(key))) {
        issues.push(label + ' cannot use ' + key + ' when calling a workflow');
      }
      const target = /^\.\/\.github\/workflows\/([\w.-]+\.ya?ml)$/.exec(job.uses)?.[1];
      if (!target) continue;
      const events = workflows[target]?.on ?? {};
      if (!Object.hasOwn(events, 'workflow_call')) {
        issues.push(label + ' must call an existing workflow_call target');
        continue;
      }
      const inputs = events.workflow_call?.inputs ?? {};
      const values = job.with ?? {};
      for (const [name, value] of Object.entries(values)) {
        if (!Object.hasOwn(inputs, name)) issues.push(label + ' passes unknown input ' + name);
        else if (!(typeof value === 'string' && value.includes('$' + '{{')) && typeof value !== inputs[name].type) {
          issues.push(label + ' passes the wrong type for ' + name);
        }
      }
      for (const [name, definition] of Object.entries(inputs)) {
        if (definition.required && !Object.hasOwn(values, name)) issues.push(label + ' omits required input ' + name);
      }
    }
  }
  return issues;
}

test('repository workflows use full action pins and valid reusable calls', () => {
  const files = readdirSync(directory).filter(file => /\.ya?ml$/.test(file));
  const workflows = Object.fromEntries(files.map(file => [file, parse(readFileSync(new URL(file, directory), 'utf8'))]));
  assert.deepEqual(startupErrors(workflows), []);
});

// The one reference that follows a branch on purpose: the organisation's
// reusable pull request message workflow, which its policy keeps on @main.
const branchReference = 'seventwo-studio/.github/.github/workflows/pr-message.yml@main';

// Raw-text check: the YAML parser drops comments, so a pin's version comment
// is only visible here. Every pin is "owner/repo[/path]@<40 hex> # vX.Y.Z" and
// every pin of one action (all of its paths) uses one commit and one version.
export function pinCommentErrors(files) {
  const issues = [];
  const seen = new Map();
  for (const [file, text] of Object.entries(files)) {
    text.split('\n').forEach((line, index) => {
      const match = /^\s*(?:-\s+)?uses:\s*(\S+?)(?:\s+#\s*(.*?))?\s*$/.exec(line);
      if (!match || match[1].startsWith('./') || match[1].startsWith('docker://')) return;
      const [, reference, comment] = match;
      const label = file + ':' + (index + 1) + ' ' + reference;
      if (reference === branchReference) return;
      const pin = /^([\w.-]+\/[\w.-]+)(?:\/[\w./-]+)?@([\da-f]{40})$/i.exec(reference);
      if (!pin) return; // startupErrors reports a reference that is not a full SHA
      if (!/^v\d+\.\d+\.\d+$/.test(comment ?? '')) {
        issues.push(label + ' must end with a version comment such as # v1.2.3');
        return;
      }
      const [, action, commit] = pin;
      const known = seen.get(action);
      if (!known) seen.set(action, { commit, version: comment, label });
      else if (known.commit !== commit || known.version !== comment) {
        issues.push(label + ' disagrees with ' + known.label + ' on the commit or version of ' + action);
      }
    });
  }
  return issues;
}

function pinFiles() {
  const root = new URL('../../.github/', import.meta.url);
  const files = {};
  for (const file of readdirSync(new URL('workflows/', root)).filter(file => /\.ya?ml$/.test(file))) {
    files['workflows/' + file] = readFileSync(new URL('workflows/' + file, root), 'utf8');
  }
  for (const entry of readdirSync(new URL('actions/', root), { withFileTypes: true }).filter(entry => entry.isDirectory())) {
    for (const name of ['action.yaml', 'action.yml']) {
      const path = 'actions/' + entry.name + '/' + name;
      try { files[path] = readFileSync(new URL(path, root), 'utf8'); } catch { /* not this extension */ }
    }
  }
  return files;
}

test('every action pin carries one version comment, and one commit per action', () => {
  const files = pinFiles();
  assert.ok(Object.keys(files).length > 5);
  assert.deepEqual(pinCommentErrors(files), []);
  const cache = Object.values(files).join('\n').match(/actions\/cache\/(?:restore|save)@[\da-f]{40}/g);
  assert.ok(cache.length > 0 && cache.every(use => use.endsWith(cacheCommit)));
});

test('the only branch reference is the organisation pull request message workflow', () => {
  const sha = 'a'.repeat(40);
  assert.deepEqual(pinCommentErrors({ 'a.yaml': '    uses: ' + branchReference + '\n' }), []);
  assert.deepEqual(pinCommentErrors({ 'a.yaml': '      - uses: actions/checkout@' + sha + ' # v4.4.0\n' }), []);
  // Any other branch reference is rejected by startupErrors, not here.
  const startup = startupErrors({ 'a.yaml': { jobs: { j: { steps: [{ uses: 'other/repo@main' }] } } } });
  assert.equal(startup.length, 1);
});

test('a pin without a version comment, with a non-semver comment or with two versions fails', () => {
  const a = 'a'.repeat(40);
  const b = 'b'.repeat(40);
  assert.equal(pinCommentErrors({ 'a.yaml': '      - uses: actions/checkout@' + a + '\n' }).length, 1);
  assert.equal(pinCommentErrors({ 'a.yaml': '      - uses: actions/checkout@' + a + ' # main\n' }).length, 1);
  assert.equal(pinCommentErrors({ 'a.yaml': '      - uses: actions/checkout@' + a + ' # v4\n' }).length, 1);
  const two = pinCommentErrors({
    'a.yaml': '      - uses: actions/cache/save@' + a + ' # v4.3.0\n',
    'b.yaml': '      - uses: actions/cache/restore@' + b + ' # v4.2.0\n',
  });
  assert.equal(two.length, 1);
  assert.deepEqual(pinCommentErrors({
    'a.yaml': '      - uses: actions/cache/save@' + a + ' # v4.3.0\n',
    'b.yaml': '      - uses: actions/cache/restore@' + a + ' # v4.3.0\n',
  }), []);
});

function cargoCacheAction() {
  const file = new URL('../actions/cargo-cache/action.yaml', directory);
  const document = parseDocument(readFileSync(file, 'utf8'));
  assert.deepEqual(document.errors, []);
  visit(document, (_key, node) => {
    assert.ok(!isAlias(node) && !node.anchor, 'The runner cannot load anchors or aliases in action metadata');
  });
  return document.toJS();
}

function assertCargoCachePolicy(action) {
  const { steps, ...runtime } = action.runs;
  assert.deepEqual(runtime, { using: 'composite' });
  const caches = [
    {
      id: 'downloads',
      input: 'download-key',
      path: '~/.cargo/registry/cache\n~/.cargo/git/db\n',
      prefix: 'cargo-downloads-v2-' + expression('runner.os') + '-' + expression('runner.arch') + '-',
    },
    {
      id: 'build',
      input: 'build-key',
      path: ['target/debug/.fingerprint', 'target/debug/build',
        ...['rlib', 'rmeta', 'dylib', 'so', 'dll', 'd'].map(ext => 'target/debug/deps/*.' + ext), ''].join('\n'),
      prefix: ['cargo-build-v1', expression('inputs.platform'), expression('runner.arch'), expression('inputs.build'),
        'dev-test', expression("env.CARGO_PROFILE_DEV_DEBUG || 'default'"),
        expression("env.CARGO_PROFILE_TEST_DEBUG || 'default'"),
        expression("hashFiles('rust-toolchain.toml', 'Cargo.toml', 'src/core/**/Cargo.toml', 'src/apps/daemon/**/Cargo.toml', 'src/apps/cli/Cargo.toml', 'src/sdk/**/Cargo.toml', 'tools/build/**/Cargo.toml', '.cargo/config', '.cargo/config.toml')"), ''].join('-'),
    },
  ];
  assert.deepEqual(steps.map(({ name, ...step }) => step), [
    ...caches.map(({ id, path, prefix }) => ({
      id,
      if: "inputs.mode == 'restore'" + (id === 'build' ? " && inputs.build != ''" : ''),
      uses: 'actions/cache/restore@' + cacheCommit,
      env: { CACHE_PREFIX: prefix },
      with: {
        path,
        key: expression('env.CACHE_PREFIX') + expression("hashFiles('Cargo.lock')"),
        'restore-keys': expression('env.CACHE_PREFIX'),
      },
    })),
    ...caches.map(({ input, path }) => ({
      if: "inputs.mode == 'save' && github.ref == 'refs/heads/main' && inputs." + input + " != ''",
      uses: 'actions/cache/save@' + cacheCommit,
      with: { path, key: expression('inputs.' + input) },
    })),
  ], 'Only the four pinned cache steps with their approved paths, keys and main-only writes may run');
  assert.deepEqual(Object.keys(action.outputs).sort(), ['build-key', 'download-key']);
  for (const { id, input } of caches) {
    const { description, ...output } = action.outputs[input];
    assert.deepEqual(output, {
      value: expression("steps." + id + ".outputs.cache-hit != 'true' && steps." + id + ".outputs.cache-primary-key || ''"),
    });
  }
}

test('the local Cargo cache action follows the required workflow policy', () => {
  assertCargoCachePolicy(cargoCacheAction());
});

for (const [name, mutate] of [
  ['an unpinned action', action => action.runs.steps.push({ uses: 'someone/action@main' })],
  ['a shell step', action => action.runs.steps.push({ run: 'echo CACHE_PROBE=1 >> "$GITHUB_ENV"', shell: 'bash' })],
  ['broader build outputs', action => {
    for (const index of [1, 3]) action.runs.steps[index].with.path = 'target/debug/deps\n';
  }],
  ['a key without debuginfo', action => {
    action.runs.steps[1].env.CACHE_PREFIX = action.runs.steps[1].env.CACHE_PREFIX.replace(/-\$\{\{ env\.CARGO_PROFILE_(DEV|TEST)_DEBUG.*? \}\}/g, '');
  }],
  ['a non-main save', action => { action.runs.steps[2].if = "inputs.mode == 'save'"; }],
  ['an extra output', action => { action.outputs.extra = { value: 'extra' }; }],
]) {
  test('the Cargo cache policy rejects ' + name, () => {
    const action = cargoCacheAction();
    mutate(action);
    assert.throws(() => assertCargoCachePolicy(action));
  });
}

test('required workflows reject an unchecked local action', () => {
  const workflow = { jobs: { validate: { steps: [{ uses: './.github/actions/unchecked' }] } } };
  assert.deepEqual(startupErrors({ 'validate.yaml': workflow }), [
    'validate.yaml job validate uses an unchecked local action ./.github/actions/unchecked',
  ]);
});

test('one core job fetches the complete lockfile before saving a main download miss', () => {
  const { jobs } = parse(readFileSync(new URL('core.yaml', directory), 'utf8'));
  const writers = Object.keys(jobs).filter(id => jobs[id].steps.some(step => step.uses === cargoCache && step.with?.['download-key']));
  assert.deepEqual(writers, ['vm-driver']);
  const { steps } = jobs['vm-driver'];
  const writer = steps.findIndex(step => step.uses === cargoCache && step.with?.['download-key']);
  assert.ok(writer > 0);
  const { name, ...fetch } = steps[writer - 1];
  assert.deepEqual(fetch, {
    if: "github.ref == 'refs/heads/main' && steps.cargo-cache.outputs.download-key != ''",
    run: 'cargo fetch --locked',
  });
  assert.deepEqual(steps[writer].with, {
    mode: 'save',
    'download-key': expression('steps.cargo-cache.outputs.download-key'),
  });
});

test('action pins reject a truncated SHA before GitHub loads the workflow', () => {
  const fullPin = 'actions/setup-node@49933ea5288caeca8642d1e84afbd3f7d6820020';
  const shortPin = fullPin.replace('84afbd', '84bd');
  const step = { uses: shortPin };
  const workflow = { jobs: { detect: { steps: [step] } } };
  const check = () => startupErrors({ 'validate.yaml': workflow });
  assert.deepEqual(check(), ['validate.yaml job detect must pin ' + shortPin + ' to a full commit SHA']);
  step.uses = fullPin;
  assert.deepEqual(check(), []);
});

test('caller jobs reject step keys, missing inputs and wrong literal types', () => {
  const callee = { on: { workflow_call: { inputs: { jobs: { type: 'string', required: true } } } } };
  const caller = { jobs: { core: { uses: './.github/workflows/core.yaml', steps: [], with: { flag: true } } } };
  const check = () => startupErrors({ 'validate.yaml': caller, 'core.yaml': callee });
  assert.deepEqual(check(), [
    'validate.yaml job core cannot use steps when calling a workflow',
    'validate.yaml job core passes unknown input flag',
    'validate.yaml job core omits required input jobs',
  ]);
  delete caller.jobs.core.steps;
  caller.jobs.core.with = { jobs: false };
  assert.deepEqual(check(), ['validate.yaml job core passes the wrong type for jobs']);
});

test('main validation calls the full workflow unless enforce mode has a positive verification', t => {
  const load = file => parse(readFileSync(new URL(file, directory), 'utf8'));
  const main = load('main.yaml');
  const validate = load('validate.yaml');
  assert.deepEqual(main.on, { push: { branches: ['main'] }, workflow_dispatch: null });
  assert.deepEqual(main.concurrency, { group: 'main-${{ github.run_id }}', 'cancel-in-progress': false });
  assert.equal(Object.hasOwn(validate.on, 'push'), false);
  for (const event of ['workflow_call', 'workflow_dispatch', 'pull_request', 'merge_group']) {
    assert.ok(Object.hasOwn(validate.on, event), event);
  }
  assert.deepEqual(Object.keys(main.jobs), ['verify', 'full', 'refresh-caches', 'refresh-console-cache']);
  const { verify, full } = main.jobs;
  assert.equal(verify.if, "github.ref == 'refs/heads/main'");
  assert.equal(full.needs, 'verify');
  assert.equal(full.uses, './.github/workflows/validate.yaml');
  assert.equal(full.if, "${{ always() && github.ref == 'refs/heads/main' && (needs.verify.result != 'success' || needs.verify.outputs.mode != 'enforce' || needs.verify.outputs.verified != 'true') }}");
  const step = verify.steps.find(step => step.id === 'queue');
  assert.ok(['enforce', 'shadow'].includes(step.env.MAIN_VALIDATION_MODE));
  assert.equal(step.run, 'node tools/ci/ci-gate.mjs --verify-main');
  const dir = mkdtempSync(join(tmpdir(), 'canaveral-main-outputs-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const output = join(dir, 'output');
  execFileSync(process.execPath, step.run.split(' ').slice(1), {
    cwd: new URL('../../', import.meta.url), env: { GITHUB_OUTPUT: output, MAIN_VALIDATION_MODE: step.env.MAIN_VALIDATION_MODE },
  });
  const outputs = readFileSync(output, 'utf8').trimEnd().split('\n').map(line => line.split('=')[0]);
  assert.deepEqual([...outputs, 'refresh-caches', 'refresh-console-cache'].sort(), Object.keys(verify.outputs).sort());
  for (const name of outputs) {
    const source = `steps.${step.id}.outputs.${name}`;
    const expression = name === 'reason' ? source + " || 'The verification job did not report a decision.'" : source;
    assert.equal(verify.outputs[name], '${{ ' + expression + ' }}');
  }

  // Evaluate the tested expression with each verifier result and mode. It is
  // restricted to the literal shape above before being evaluated.
  const shouldRun = new Function('needs', 'github', 'always', 'return ' + full.if.slice(3, -2));
  for (const mode of ['enforce', 'shadow', '']) {
    for (const result of ['success', 'failure', 'cancelled', 'skipped']) {
      for (const verified of ['true', 'false', '']) {
        const needs = { verify: { result, outputs: { mode, verified } } };
        assert.equal(shouldRun(needs, { ref: 'refs/heads/main' }, () => true),
          mode !== 'enforce' || result !== 'success' || verified !== 'true', JSON.stringify({ mode, result, verified }));
        assert.equal(shouldRun(needs, { ref: 'refs/heads/topic' }, () => true), false, 'a dispatch on another branch runs nothing');
      }
    }
  }
});

// Only main can save a cache that every branch may restore, and a verified push
// builds nothing there. These tests keep each refresh equal to the jobs that save.
// The Console has a refresh of its own, because it has a lockfile of its own.
test('a verified main push refreshes the shared caches when one of their keys changed', t => {
  const load = file => parse(readFileSync(new URL(file, directory), 'utf8'));
  const { verify, ...callers } = load('main.yaml').jobs;
  const core = load('core.yaml');
  const refreshes = { 'refresh-caches': 'refresh', 'refresh-console-cache': 'refresh-console' };
  for (const [id, output] of Object.entries(refreshes)) {
    assert.equal(callers[id].needs, 'verify');
    assert.equal(callers[id].uses, './.github/workflows/core.yaml');
    assert.equal(callers[id].if, ['mode == \'enforce\'', 'verified == \'true\'', id + ' == \'true\'']
      .map(test => 'needs.verify.outputs.' + test).join(' && '));
    assert.equal(verify.outputs[id], expression(`steps.caches.outputs.${output}`));
  }
  const saves = job => job.steps.some(({ uses, with: inputs }) => uses === 'actions/cache/save@' + cacheCommit
    || uses === cargoCache && inputs?.mode === 'save');
  const writers = Object.keys(core.jobs).filter(id => saves(core.jobs[id]));
  assert.ok(writers.length > 1);
  const selected = id => JSON.parse(callers[id].with.jobs);
  assert.deepEqual(selected('refresh-console-cache'), { console: true });
  assert.deepEqual({ ...selected('refresh-caches'), console: true }, Object.fromEntries(writers.map(id => [id, true])));
  assert.equal(Object.hasOwn(selected('refresh-caches'), 'console'), false);

  const step = verify.steps.find(step => step.id === 'caches');
  assert.deepEqual(step.env, { BEFORE: expression('github.event.before') });
  assert.equal(verify.steps[0].with['fetch-depth'], 0, 'the comparison needs the previous main commit');
  const { console: consoleJob, ...others } = core.jobs;
  const hashed = (...texts) => [...new Set(texts.flatMap(text => [...text.matchAll(/hashFiles\(([^)]*)\)/g)].flatMap(match => [...match[1].matchAll(/'([^']+)'/g)].map(match => match[1]))))];
  const keyFiles = hashed(JSON.stringify(others), readFileSync(new URL('../actions/cargo-cache/action.yaml', directory), 'utf8'));
  const consoleFiles = hashed(JSON.stringify(consoleJob));
  assert.deepEqual(consoleFiles.sort(), ['Cargo.lock', 'Cargo.toml', 'rust-toolchain.toml'].map(file => 'src/apps/console/' + file));
  assert.ok(keyFiles.includes('Cargo.lock') && keyFiles.includes('src/core/cluster/models/lease/check.sh'));

  const cwd = mkdtempSync(join(tmpdir(), 'canaveral-cache-keys-'));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  const git = (...args) => execFileSync('git', ['-c', 'user.name=CI', '-c', 'user.email=ci@example.test', '-c', 'commit.gpgsign=false',
    '-c', 'core.hooksPath=/dev/null', ...args], { cwd, encoding: 'utf8' }).trim();
  const commit = path => {
    mkdirSync(join(cwd, path, '..'), { recursive: true });
    writeFileSync(join(cwd, path), String(Math.random()));
    git('add', '--all');
    git('commit', '--quiet', '--message', path);
    return git('rev-parse', 'HEAD');
  };
  const decision = (before, head) => {
    const output = join(cwd, '.git', 'output');
    writeFileSync(output, '');
    const { status, stderr } = spawnSync('bash', ['-e', '-o', 'pipefail', '-c', step.run],
      { cwd, env: { ...process.env, BEFORE: before, GITHUB_SHA: head, GITHUB_OUTPUT: output }, encoding: 'utf8' });
    assert.equal(status, 0, stderr);
    return readFileSync(output, 'utf8').trim();
  };
  git('init', '--quiet');
  let before = commit('README.md');
  const decided = (shared, app) => `refresh=${shared}\nrefresh-console=${app}`;
  for (const [path, shared, app] of [['docs/note.md', false, false], ['crates/example/src/lib.rs', false, false],
    ['src/apps/console/src/main.rs', false, false], ['.github/workflows/main.yaml', true, true],
    ...[...keyFiles, '.github/actions/cargo-cache/action.yaml'].map(path => [path.replace('**', 'example'), true, false]),
    ...consoleFiles.map(path => [path, false, true])]) {
    const head = commit(path);
    assert.equal(decision(before, head), decided(shared, app), path);
    before = head;
  }
  assert.equal(decision('', before), decided(true, true), 'a dispatch has no earlier revision');
  assert.equal(decision('0'.repeat(40), before), decided(true, true), 'an unknown revision counts as a change');
});

// A called workflow may request only permissions its caller grants; GitHub
// otherwise rejects the whole run at startup, before any job reports.
// https://docs.github.com/en/actions/sharing-automations/reusing-workflows#access-and-permissions
const levels = { none: 0, read: 1, write: 2 };
const scopes = ['actions', 'attestations', 'checks', 'contents', 'deployments', 'discussions', 'id-token', 'issues',
  'models', 'packages', 'pages', 'pull-requests', 'repository-projects', 'security-events', 'statuses'];

function permissionSet(value, label, issues) {
  if (value === undefined) return undefined;
  if (value === 'read-all' || value === 'write-all') {
    return Object.fromEntries(scopes.map(scope => [scope, value === 'read-all' ? 1 : 2]));
  }
  if (value === null || typeof value !== 'object' || Array.isArray(value)) {
    issues.push(label + ' has unsupported permissions ' + JSON.stringify(value));
    return {};
  }
  const set = {};
  for (const [scope, level] of Object.entries(value)) {
    if (!Object.hasOwn(levels, level)) issues.push(label + ' has unsupported level ' + level + ' for ' + scope);
    else set[scope] = levels[level];
  }
  return set;
}

export function permissionErrors(workflows) {
  const issues = [];
  const name = level => Object.keys(levels).find(key => levels[key] === level);
  function within(requested, granted, label) {
    for (const [scope, level] of Object.entries(requested ?? {})) {
      if (level > (granted[scope] ?? 0)) {
        issues.push(`${label} requests ${scope}: ${name(level)} but its caller grants ${name(granted[scope] ?? 0)}`);
      }
    }
  }
  // Checks one call edge and every call the callee makes in turn, with the
  // permissions it can actually hold.
  function visit(target, granted, path) {
    const callee = workflows[target];
    if (!callee || path.includes(target)) return;
    const label = [...path, target].join(' -> ');
    const top = permissionSet(callee.permissions, label, issues);
    within(top, granted, label);
    for (const [id, job] of Object.entries(callee.jobs ?? {})) {
      const own = permissionSet(job.permissions, `${label} job ${id}`, issues);
      within(own, granted, `${label} job ${id}`);
      const nested = /^\.\/\.github\/workflows\/([\w.-]+\.ya?ml)$/.exec(job.uses ?? '')?.[1];
      if (nested) visit(nested, own ?? top ?? granted, [...path, target]);
    }
  }
  for (const [file, workflow] of Object.entries(workflows)) {
    if (Object.hasOwn(workflow.on ?? {}, 'workflow_call') && Object.keys(workflow.on).length === 1) continue;
    const top = permissionSet(workflow.permissions, file, issues);
    for (const [id, job] of Object.entries(workflow.jobs ?? {})) {
      const target = /^\.\/\.github\/workflows\/([\w.-]+\.ya?ml)$/.exec(job.uses ?? '')?.[1];
      if (!target) continue;
      const granted = permissionSet(job.permissions, `${file} job ${id}`, issues) ?? top;
      // The default token permissions are a repository setting this check cannot read.
      if (!granted) { issues.push(`${file} job ${id} must declare the permissions it grants ${target}`); continue; }
      visit(target, granted, [`${file} job ${id}`]);
    }
  }
  return issues;
}

test('every caller grants each permission its called workflows request', () => {
  const files = readdirSync(directory).filter(file => /\.ya?ml$/.test(file));
  const workflows = Object.fromEntries(files.map(file => [file, parse(readFileSync(new URL(file, directory), 'utf8'))]));
  assert.deepEqual(permissionErrors(workflows), []);
  // The dispatched soak and the main fallback call the full validation workflow.
  const callers = Object.entries(workflows).flatMap(([file, workflow]) => Object.entries(workflow.jobs ?? {})
    .filter(([, job]) => job.uses === './.github/workflows/validate.yaml').map(([id]) => `${file}/${id}`));
  assert.deepEqual(callers.sort(), ['core-soak.yaml/validation', 'main.yaml/full']);
});

test('the permission check rejects a callee that exceeds any caller, at any depth', () => {
  const caller = { on: { workflow_dispatch: null }, permissions: { contents: 'write' },
    jobs: { call: { uses: './.github/workflows/middle.yaml', permissions: { contents: 'read', actions: 'read' } } } };
  const middle = { on: { workflow_call: {} }, permissions: { contents: 'read' },
    jobs: { detect: { permissions: { actions: 'read' } }, inner: { uses: './.github/workflows/leaf.yaml' } } };
  const leaf = { on: { workflow_call: {} }, jobs: { gate: { permissions: { contents: 'read', 'pull-requests': 'read' } } } };
  const check = () => permissionErrors({ 'caller.yaml': caller, 'middle.yaml': middle, 'leaf.yaml': leaf });
  assert.deepEqual(check(), [
    'caller.yaml job call -> middle.yaml -> leaf.yaml job gate requests pull-requests: read but its caller grants none',
  ]);
  leaf.jobs.gate.permissions['pull-requests'] = 'none';
  assert.deepEqual(check(), []);
  // The inner call inherits the middle workflow's own set, not the outer grant.
  leaf.jobs.gate.permissions.actions = 'read';
  assert.deepEqual(check(), ['caller.yaml job call -> middle.yaml -> leaf.yaml job gate requests actions: read but its caller grants none']);
  delete leaf.jobs.gate.permissions.actions;
  middle.permissions = 'write-all';
  assert.match(check().join('\n'), /middle\.yaml requests actions: write but its caller grants read/);
  middle.permissions = { contents: 'read' };
  delete caller.jobs.call.permissions;
  caller.permissions = undefined;
  assert.deepEqual(check(), ['caller.yaml job call must declare the permissions it grants middle.yaml']);
});

test('a change to a boundary input always runs boundary enforcement', () => {
  const validate = parse(readFileSync(new URL('validate.yaml', directory), 'utf8')).jobs.validate;
  assert.ok(validationTests.split(' ').includes('tools/ci/check-boundaries.test.mjs'));
  const checks = 'npm run check:boundaries && node tools/ci/dependency-graph.mjs --check';
  const expected = ['(' + checks + ') &', 'checks=$!', validationTests, 'wait "$checks"'].join('\n');
  const steps = validate.steps.filter(step => step.run === expected);
  assert.equal(steps.length, 1);
  const [step] = steps;
  assert.deepEqual(validate.steps[validate.steps.indexOf(step) - 1], { run: 'cargo --version' });
  assert.equal(step.shell, 'bash');
  assert.equal(step.if, undefined);
  assert.equal(step['continue-on-error'], undefined);
  // Exercise the hosted shell with each command failing in isolation.
  for (const failed of [null, ...checks.split(' && '), validationTests]) {
    let script = step.run;
    for (const command of [...checks.split(' && '), validationTests]) {
      script = script.replace(command, command === failed ? 'false' : 'true');
    }
    assert.equal(spawnSync('bash', ['-eo', 'pipefail', '-c', script]).status, failed ? 1 : 0, failed);
  }
  // The job follows the event alone: no plan output, no detector and no area
  // decide whether it runs.
  assert.doesNotMatch(validate.if ?? '', /needs\.|plan|fromJSON/);
  assert.equal(validate.needs, undefined);
  const areas = JSON.parse(readFileSync(new URL('./ci-areas.json', import.meta.url), 'utf8'));
  assert.equal(areas.jobs.validate, undefined);
  assert.ok(areas.paths.tooling.includes('tools/ci/boundaries.json'));
});

test('release workflows keep write access in the publish job', () => {
  const read = name => parse(readFileSync(new URL(name, directory), 'utf8'));
  const release = read('release.yaml'), candidate = read('release-candidate.yaml');
  const writes = [];
  const idTokens = [];
  for (const [file, workflow] of [['release.yaml', release], ['release-candidate.yaml', candidate]]) {
    assert.deepEqual(workflow.permissions, {}, `${file} grants top-level permissions`);
    for (const [name, job] of Object.entries(workflow.jobs)) {
      const permissions = job.permissions ?? {};
      if (typeof permissions !== 'object') assert.fail(`${file} job ${name} grants ${permissions}`);
      for (const [scope, level] of Object.entries(permissions)) {
        if (level !== 'write') continue;
        if (scope === 'id-token') idTokens.push(`${file}:${name}`);
        else if (!(file === 'release-candidate.yaml' && name === 'attest' && scope === 'attestations')) writes.push(`${file}:${name}:${scope}`);
      }
    }
  }
  assert.deepEqual(writes, ['release.yaml:publish:contents']);
  assert.deepEqual(idTokens.sort(), ['release-candidate.yaml:attest', 'release.yaml:sign']);
  const { publish, postcheck } = release.jobs;
  assert.deepEqual(publish.permissions, { contents: 'write' });
  assert.equal(publish.if, "github.event_name == 'push'");
  assert.equal(publish.environment, undefined);
  assert.deepEqual(release.on.push, { tags: ['v*'] });
  assert.deepEqual(postcheck.permissions, {});
  assert.equal(release.concurrency['cancel-in-progress'], false);
});
