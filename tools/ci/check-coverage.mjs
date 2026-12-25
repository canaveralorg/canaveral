import { execFileSync, spawnSync } from 'node:child_process';
import { readFileSync, readdirSync } from 'node:fs';
import { resolve } from 'node:path';
import { run } from 'node:test';
import { fileURLToPath } from 'node:url';
import { parse } from 'yaml';
import { failureUpload, buildTargets, stepConditions } from './ci-gate.mjs';
import { activeEvent, commandScopeIssues, concurrencyGroup, condition, config, coreJobsInput, coreResultsOutput, draftFeedback, matrixJobs, gateEnv, gateName, gateTimeout, planEvent, proofUpload, runName } from './ci-plan.mjs';

const root = fileURLToPath(new URL('../../', import.meta.url));
const read = path => readFileSync(resolve(root, path), 'utf8');
const readYaml = path => parse(read(path));

const caller = 'core';
const foundation = 'core/foundation';
const foundationStore = 'core/foundation-store';
const leaseModes = ['proofs', 'loss-composition', 'joint-composition', 'joint-signing', 'projection', 'mutations', 'witnesses'];
const leaseJobs = leaseModes.map(mode => `core/lease-${mode}`);
const domain = 'src/core/domain/src';
const daemon = 'src/apps/daemon/src';
const packages = await Promise.all(readdirSync(new URL('.', import.meta.url))
  .filter(name => name.endsWith('.coverage.mjs'))
  .sort()
  .map(name => import(new URL(name, import.meta.url))));
const store = 'src/core/cluster/store/src';
const replication = `${store}/replication`;
export const rustRuns = [
  {
    job: foundationStore,
    command: 'cargo test -p canaveral-domain -p canaveral-domain-cluster -p canaveral-domain-compute -p canaveral-domain-container -p canaveral-domain-environment -p canaveral-domain-foundation -p canaveral-domain-identity -p canaveral-domain-network -p canaveral-domain-storage -p canaveral-store --all-features --locked',
    targets: ['canaveral_domain', 'canaveral_domain_cluster', 'canaveral_domain_compute', 'canaveral_domain_container', 'canaveral_domain_environment', 'canaveral_domain_foundation', 'canaveral_domain_identity', 'canaveral_domain_network', 'canaveral_domain_storage', 'canaveral_store', 'contract_lint', 'command_roundtrip'],
    localCheck: true,
  },
  {
    job: foundation,
    command: 'cargo test -p canaverald -p canaveral-domain-access -p canaveral-cli --locked',
    targets: ['canaverald', 'canaveral_domain_access', 'canaverald-bin', 'install_commands', 'installer', 'canaveral-bin', 'client_binary', 'profiles', 'http', 'durable', 'openapi', 'exchanges', 'generated_handler'],
    collectCli: true,
    localCheck: true,
  },
  ...packages.flatMap(pkg => pkg.rustRuns ?? []),
];
export const validationTests = [
  'node --test --test-concurrency=4',
  'tools/ci/check-no-python.test.mjs tools/ci/check-boundaries.test.mjs',
  'tools/ci/ci-plan.test.mjs tools/ci/ci-gate.test.mjs tools/ci/ci-integration.test.mjs tools/ci/check-stack.test.mjs',
  'tools/ci/check-coverage.test.mjs tools/ci/workflow-startup.test.mjs tools/ci/renovate.test.mjs tools/ci/check-links.test.mjs',
  'tools/ci/check-evidence.test.mjs tools/ci/dependency-graph.test.mjs tools/ci/pr-description.test.mjs',
].join(' ');
const nodeRuns = [
  {
    job: 'validate',
    command: validationTests,
    files: ['tools/ci/pr-description.test.mjs'],
    target: 'pr-description',
  },
  {
    job: 'validate',
    command: validationTests,
    files: ['tools/ci/check-no-python.test.mjs'],
    target: 'interpreter-scanner',
  },
  {
    job: 'validate',
    command: validationTests,
    files: ['tools/ci/check-coverage.test.mjs', 'tools/ci/workflow-startup.test.mjs', 'tools/ci/renovate.test.mjs', 'tools/ci/check-links.test.mjs', 'tools/ci/check-evidence.test.mjs'],
    target: 'coverage-checker',
  },
  {
    job: 'validate',
    command: validationTests,
    files: ['tools/ci/ci-plan.test.mjs', 'tools/ci/ci-gate.test.mjs', 'tools/ci/ci-integration.test.mjs', 'tools/ci/check-stack.test.mjs'],
    target: 'ci-scoping',
  },
  {
    job: 'validate',
    command: validationTests,
    files: ['tools/ci/check-boundaries.test.mjs'],
    target: 'boundaries',
  },
  ...packages.flatMap(pkg => pkg.nodeRuns ?? []),
];
const swiftRuns = packages.flatMap(pkg => pkg.swiftRuns ?? []);
export const registeredRunners = Object.assign({
  [foundation]: ['ubuntu-24.04', 'macos-15'],
  [foundationStore]: ['ubuntu-24.04', 'macos-15'],
}, ...packages.map(pkg => pkg.runners ?? {}));

export const localSuites = readYaml('tools/ci/local-suites.yaml');

export function checkRunners(core, runners, local) {
  const issues = [];
  for (const [job, expected] of Object.entries(runners)) {
    const spec = core.jobs?.[job.slice(`${caller}/`.length)];
    const platforms = local[job]?.platforms;
    if (!Array.isArray(platforms) || platforms.length !== expected.length || !expected.every(os => platforms.includes(os))) {
      issues.push(`Local suite ${job} must run on exactly ${expected.join(', ')}`);
    }
    if (!spec) continue; // Pure fixture suites have no hosted build.
    const matrix = spec.strategy?.matrix;
    const dimension = matrix && Object.keys(matrix).length === 1 ? Object.keys(matrix)[0] : undefined;
    const actual = !matrix ? [spec?.['runs-on']] : dimension === 'os' ? matrix.os
      : dimension === 'include' && Array.isArray(matrix.include) ? matrix.include.map(entry => entry.os) : undefined;
    const exact = Array.isArray(actual) && actual.length === expected.length
      && expected.every(runner => actual.includes(runner));
    if (!job.startsWith(`${caller}/`) || !exact
        || (matrix && spec['runs-on'] !== '${{ matrix.os }}')) {
      issues.push(`Hosted job ${job} must run on exactly ${expected.join(', ')}`);
    }
  }
  return issues;
}

export function rustMembers(path, declaration, memberPattern) {
  // These declarations use rustfmt's top-level layout. Match only member
  // lines, leaving multiline fields, attributes and method bodies alone.
  const source = read(path);
  const type = new RegExp(`^${declaration}[^\\n]*\\{\\n([\\s\\S]*?)^}`, 'm').exec(source);
  const members = [...(type?.[1] ?? '').matchAll(memberPattern)].map(match => match[1]);
  if (!members.length) throw new Error(`Cannot derive ${declaration} from ${path}`);
  return members;
}

export function configLimits() {
  return [
    ...rustMembers(`${daemon}/config.rs`, 'pub struct Settings', /^    pub ((?:max_|watch_|snapshot_|node_certificate_|node_renew_|mesh_)\w+|enrolment_advertise|api_advertise|registry_imports|ordinary_renewal|renewal_freshness_seconds):/gm),
    ...rustMembers(`${store}/lib.rs`, 'pub struct CompactionOptions', /^    pub (\w+):/gm)
      .map(name => `compaction.${name}`),
  ];
}

export function replicationCapabilities() {
  const methods = /^    (?:pub )?(?:async )?fn (\w+)\b/gm;
  const variants = /^    ([A-Z][A-Za-z0-9_]*)[ \t]*[({,=]/gm;
  return {
    trait: [
      ...['Clock', 'SendFrames', 'ReceiveFrames', 'Transport'].flatMap(name =>
        rustMembers(`${replication}/transport.rs`, `pub trait ${name}\\b`, methods)
          .map(method => `${name}.${method}`)),
      ...rustMembers(`${replication}/mod.rs`, 'pub trait ConsensusGate', methods)
        .map(method => `ConsensusGate.${method}`),
      ...['MembershipPolicy', 'MembershipDomainEffect'].flatMap(name =>
        rustMembers(`${replication}/control.rs`, `pub trait ${name}`, methods)
          .map(method => `${name}.${method}`)),
    ],
    'leader-command-op': rustMembers(`${replication}/leader_command.rs`, 'impl SqliteStore', /^    pub async fn (\w+)\b/gm),
    'leader-command-error': rustMembers(`${replication}/leader_command.rs`, 'pub enum LeaderCommandError', variants),
    'renewal-op': rustMembers(`${replication}/renewal.rs`, 'impl SqliteStore', /^    pub async fn (\w+)\b/gm),
    'loss-history-op': ['loss_history', 'loss_retention'].flatMap(file =>
      rustMembers(`${replication}/${file}.rs`, 'impl SqliteStore', /^    pub async fn (\w+)\b/gm)),
    'renewal-error': rustMembers(`${replication}/renewal.rs`, 'pub enum RenewalError', variants),
    'membership-op': ['membership', 'archive'].flatMap(file =>
      rustMembers(`${replication}/${file}.rs`, 'impl SqliteStore', /^    pub async fn (\w+)\b/gm)),
    'membership-error': rustMembers(`${replication}/membership.rs`, 'pub enum MembershipError', variants),
    'gate-change': rustMembers(`${replication}/persistence.rs`, 'pub enum DurableChange', variants),
    'replication-limit': [...read(`${replication}/mod.rs`).matchAll(/^(?:pub )?const (MAX_\w+):/gm)]
      .map(match => match[1]),
  };
}

export function workloadCapabilities() {
  const variants = /^    ([A-Z][A-Za-z0-9_]*)[ \t]*[({,=]/gm;
  const sources = [
    [`${daemon}/workload_host.rs`, ['DriverState', 'DriverStep', 'OperationStatus']],
    [`${daemon}/reconcile.rs`, ['ReconcileStep']],
    [`src/core/storage/domain/src/storage.rs`, ['VolumeCondition', 'VolumeEvent', 'VolumeEngineState', 'VolumeOperation', 'VolumeExposure', 'VolumeRefusal', 'VolumeRecoveryAction']],
    [`src/core/cluster/placement/src/permit.rs`, ['PermanentProtection', 'PermanentHold', 'PermanentResolution', 'PermanentRunUpdate', 'PermanentObservationState']],
    [`${domain}/permanent.rs`, ['PermanentConditionType']],
  ];
  return {
    limit: [
      ...[...read(`${daemon}/reconcile.rs`).matchAll(/^pub const (MAX_\w+):/gm)].map(match => match[1]),
      ...[...read('src/core/compute/backends/container/domain/src/lib.rs').matchAll(/^pub const (MAX_SERVICE_\w+|SERVICE_OBSERVATION_STALE_SECONDS):/gm)].map(match => match[1]),
    ],
    state: sources.flatMap(([file, declarations]) => declarations.flatMap(name =>
      rustMembers(file, `pub enum ${name}`, variants).map(member => `${name}.${member}`))),
    trait: rustMembers(`${daemon}/workload_host.rs`, 'pub trait WorkloadDriver\\b', /^    (?:async )?fn (\w+)\b/gm)
      .map(method => `WorkloadDriver.${method}`),
  };
}

const workloadEvidence = Object.fromEntries(Object.entries({
  'local-reconcile-atomic-hold-resolution': 'rejected_absence_cannot_clear_a_retiring_hold',
  'local-reconcile-observation-freshness': 'delayed_same_counter_sample_cannot_reverse_readiness',
  'local-reconcile-replacement-after-exit': 'absent_restart_survives_kills_before_and_after_each_effect',
  'local-reconcile-driver-evidence': 'driver_fixtures_refuse_unseen_permits_and_sealed_ids',
  'local-reconcile-error-isolation': 'bad_replica_does_not_hide_healthy_siblings',
  'local-reconcile-first-dispatch': 'kill_after_dispatch_marker_holds_the_original_create',
  'local-reconcile-held-exit': 'held_vm_exit_records_evidence_while_start_is_indeterminate',
  'local-reconcile-operator-clear-after-crash': 'durable_reconciliation_survives_sigkill_across_commit_dispatch_and_report',
  'local-reconcile-bounded-error-scan': 'all_error_scan_waits_for_ticks_and_recovers',
  'local-reconcile-committed-stop': 'committed_stop_without_drain_refuses_dispatch',
  'local-reconcile-terminal-retirement': 'stopped_permit_cannot_dispatch_after_drain_is_cleared',
  'local-reconcile-superseded-cleanup': 'superseded_permit_remains_in_cleanup_scan',
  'local-reconcile-positive-stop-proof': 'timeouts_indeterminate_and_forgotten_execution_never_prove_stop',
  'local-reconcile-protected-refusal': 'committed_protection_is_refused_before_any_host_call',
  'local-reconcile-fair-scan': 'healthy_replicas_do_not_delay_a_full_reconcile_scan',
  'local-reconcile-operator-issue': 'rejected_engine_counters_are_operator_readable',
  'local-reconcile-durable-hold': 'local_reconciliation_holds_each_uncertain_effect_until_cleared',
  'local-reconcile-crash-recovery': 'durable_reconciliation_survives_sigkill_across_commit_dispatch_and_report',
}).map(([feature, test]) => [`feature:${feature}`, { job: foundation, test: `http::reconcile_cases::${test}` }]));

// These surfaces are emitted by compiled binaries. Only the full audit
// can enumerate them. Never count them as verified by the PR source check.
const compiledKinds = new Set(['cli', 'daemon', 'installer-cli']);
export function deriveCapabilities(contract, cli, sourceOnly = false) {
  const sources = {};
  const add = (kind, names) => {
    if (sourceOnly && compiledKinds.has(kind)) return;
    if (!Array.isArray(names) || !names.length || names.some(name => typeof name !== 'string' || !name)) {
      throw new Error(`Empty or invalid ${kind} capability source`);
    }
    const ids = names.map(name => `${kind}:${name}`);
    if (new Set(ids).size !== ids.length) throw new Error(`Duplicate ${kind} capabilities`);
    sources[kind] = [...(sources[kind] ?? []), ...ids];
  };

  const operations = Object.values(contract.paths).flatMap(path =>
    Object.entries(path)
      .filter(([method]) => /^(get|put|post|patch|delete|options|head|trace)$/.test(method))
      .map(([, operation]) => operation.operationId),
  );
  add('api', operations);
  const schemas = contract.components.schemas;
  add('error', schemas.ErrorCode.enum);
  add('state', Object.entries(schemas)
    .filter(([name]) => name.endsWith('State') || name === 'OwnerSetup')
    .flatMap(([name, schema]) => schema.enum?.map(value => `${name}.${value}`) ?? []));
  const variant = /^    ([A-Z][A-Za-z0-9_]*)[ \t]*[({,=]/gm;
  const workload = workloadCapabilities();
  add('state', workload.state);
  add('limit', workload.limit);
  add('command', rustMembers(`${domain}/model.rs`, 'pub enum Mutation', variant));
  add('query', rustMembers(`${domain}/store.rs`, 'pub enum QueryKind', variant));
  add('watch-refusal', rustMembers(`${domain}/wire.rs`, 'pub enum WatchRefusal', variant));
  add('cli', [...cli.commands]);
  add('daemon', [...(cli.daemon ?? [])]);
  add('limit', rustMembers(`${daemon}/limits.rs`, 'pub struct Limits', /^    pub (\w+):/gm));
  add('config-limit', configLimits());
  const traits = [
    [`${domain}/store.rs`, 'Store'],
    [`${domain}/apply.rs`, 'Reader'],
    [`${domain}/apply.rs`, 'Transaction'],
  ];
  const replicationSurface = replicationCapabilities();
  add('trait', traits.flatMap(([path, name]) =>
    rustMembers(path, `pub trait ${name}\\b`, /^    (?:async )?fn (\w+)\b/gm)
      .map(method => `${name}.${method}`),
  ).concat(replicationSurface.trait, workload.trait));
  for (const [kind, names] of Object.entries(replicationSurface)) {
    if (kind !== 'trait') add(kind, names);
  }
  for (const pkg of packages) pkg.derive?.(add, rustMembers, read, cli);
  const ids = Object.values(sources).flat();
  if (new Set(ids).size !== ids.length) throw new Error('Duplicate derived capabilities');
  return sources;
}

function workflowCommands(job) {
  return (job?.steps ?? [])
    .map((step, index) => ({ step, index }))
    .filter(({ step }) => !step.if && !step.platform && !step['continue-on-error'])
    .flatMap(({ step, index }) => (step.run ?? '').split('\n').map(line => ({
      command: line.trim(),
      cwd: step['working-directory'] ?? job.defaults?.run?.['working-directory'] ?? '.',
      index,
    })));
}

// Indexes of the unconditional steps that run `command` in `cwd`.
const stepPositions = (job, command, cwd = '.') => workflowCommands(job)
  .filter(step => step.command === command && resolve(root, step.cwd) === resolve(root, cwd))
  .map(step => step.index);
const runsIn = (job, command, cwd = '.') => stepPositions(job, command, cwd).length > 0;

const workflowFile = uses => /^\.\/\.github\/workflows\/([\w.-]+\.ya?ml)$/.exec(uses ?? '')?.[1];
const expression = value => typeof value === 'string' ? value.trim().replace(/^\$\{\{\s*([\s\S]*?)\s*\}\}$/, '$1') : String(value);
// Change detection checks out and plans every active pull request event, only reports on other events.
const fullCondition = "github.event_name != 'pull_request' || contains(github.event.pull_request.labels.*.name, 'ci:full')";
const detectStepConditions = [planEvent, draftFeedback + " && github.event.action != 'ready_for_review'", "github.event_name != 'pull_request'"];
const gateStepConditions = ['always() && !cancelled() && ' + draftFeedback, proofUpload.if, 'cancelled()'];
const cargoCache = './.github/actions/cargo-cache';
const cacheSave = 'actions/cache/save@0057852bfaa89a56745cba8c7296529d2fc39830';

// Fetching the whole lockfile before a save fills the download cache on main.
// It reads no more than Cargo.lock, so it does not widen its job's inputs.
function isMainCargoPrefetch(step, job) {
  const cwd = step['working-directory'] ?? job.defaults?.run?.['working-directory'];
  return (!cwd || cwd === '.') && step.run === 'cargo fetch --locked'
    && expression(step.if) === "github.ref == 'refs/heads/main' && steps.cargo-cache.outputs.download-key != ''";
}

function isMainCacheSave(step, condition, previous) {
  if (step.uses !== cacheSave) return false;
  const restore = previous.find(candidate => candidate.uses === cacheSave.replace('/save@', '/restore@')
    && candidate.id && step.with?.key === '${{ steps.' + candidate.id + '.outputs.cache-primary-key }}');
  if (!restore || restore.with?.path !== step.with?.path) return false;
  return condition === "github.ref == 'refs/heads/main' && steps." + restore.id + ".outputs.cache-hit != 'true'";
}

// Every step of a required job either runs or carries a sanctioned condition,
// and none may fail without failing its job.
function stepIssues(label, job, allowed = stepConditions) {
  const issues = [];
  for (const [index, step] of (job?.steps ?? []).entries()) {
    const name = `${label} step ${step.id ?? step.name ?? index + 1}`;
    if (Object.hasOwn(step, 'continue-on-error')) issues.push(`${name} is allowed to fail`);
    if (step.if === undefined) continue;
    const test = expression(step.if);
    if (label === 'Job validate' && test === fullCondition && step.uses === cargoCache) continue;
    if (isMainCargoPrefetch(step, job)) continue;
    if (isMainCacheSave(step, test, job.steps.slice(0, index))) continue;
    if (test === failureUpload && /^actions\/upload-artifact@/.test(step.uses ?? '')) continue;
    if (!allowed.includes(test)) issues.push(`Unsanctioned step condition in ${name}`);
  }
  return issues;
}

// Events that run a base-branch workflow with repository secrets and a write
// token on a pull request's content. None may start a workflow here: CI for
// pull requests runs on pull_request, where the plan reads only changed paths
// on same-repository drafts and nothing else is scoped.
const untrustedTriggers = ['pull_request_target', 'workflow_run'];

export function repositoryWorkflows() {
  const directory = resolve(root, '.github/workflows');
  return Object.fromEntries(readdirSync(directory).filter(name => /\.ya?ml$/.test(name))
    .map(name => [name, readYaml('.github/workflows/' + name)]));
}

export function triggerIssues(workflows) {
  const issues = [];
  for (const [file, workflow] of Object.entries(workflows)) {
    const events = typeof workflow?.on === 'string' ? [workflow.on]
      : Array.isArray(workflow?.on) ? workflow.on : Object.keys(workflow?.on ?? {});
    for (const event of events.filter(event => untrustedTriggers.includes(event))) {
      issues.push(`Workflow ${file} must not run on ${event}`);
    }
    if (events.includes('schedule')) issues.push(`Workflow ${file} must not run on a schedule`);
    if (file === 'validate.yaml' && events.includes('push')) {
      issues.push('validate.yaml must receive main pushes through the verification workflow');
    }
  }
  return issues;
}

// Jobs that run on every active event and therefore need no row in the area
// map: change detection, the reusable core caller (each nested job has its own
// row), and the coverage and workflow checks.
const fixedJobs = new Set([...matrixJobs, 'detect', 'core', 'validate', 'workflow-lint']);

export function repositoryFiles() {
  return {
    tracked: execFileSync('git', ['ls-files', '-z'], { cwd: root, encoding: 'utf8' }).split('\0').filter(Boolean),
    scripts: JSON.parse(read('package.json')).scripts ?? {},
    read,
  };
}

// The commands each job runs. A step with a working directory starts with `cd`
// into it, so the scope check resolves the scripts and npm packages it runs
// from there.
export function jobCommands(validate, core) {
  const runs = job => (job.steps ?? []).flatMap(step => {
    if (typeof step.run !== 'string' || isMainCargoPrefetch(step, job)) return [];
    const directory = step['working-directory'] ?? job.defaults?.run?.['working-directory'];
    return [directory ? `cd ${directory}\n` + step.run : step.run];
  });
  const commands = Object.fromEntries([...Object.entries(validate.jobs).map(([id, job]) => [id, runs(job)]),
    ...Object.entries(core.jobs).map(([id, job]) => ['core/' + id, runs(job)])]);
  return commands;
}

export function suiteCommands(local) {
  const commands = jobCommands({ jobs: local }, { jobs: {} });
  // The final inventory runs these files directly with node:test. Give the
  // scope checker the same inputs it sees for a standalone node --test step.
  for (const { job, localCheck, files } of nodeRuns) {
    if (localCheck) commands[job]?.push(`node --test ${files.join(' ')}`);
  }
  return commands;
}

export function checkScopes(validate, core, scopes = config, local = localSuites) {
  const workflows = repositoryWorkflows(), files = repositoryFiles();
  const issues = triggerIssues(workflows);
  // Jobs that run on every event need no area.
  const always = [...fixedJobs, 'ci-required',
    ...Object.entries(core.jobs).filter(([, job]) => job.if === undefined).map(([id]) => 'core/' + id)];
  // Follow each script once across both sets. Opaque-script declarations must
  // still describe a real command even if it runs only during development.
  const commands = jobCommands(validate, core);
  for (const [id, steps] of Object.entries(suiteCommands(local))) (commands[id] ??= []).push(...steps);
  issues.push(...commandScopeIssues(commands, {
    scopes: { ...scopes, jobs: { ...scopes.localJobs, ...scopes.jobs } }, always, ...files,
  }));
  const top = validate.jobs;
  const gate = top['ci-required'];
  const needs = new Set([gate?.needs ?? []].flat());
  const jobs = { ...top, ...Object.fromEntries(Object.entries(core.jobs).map(([id, job]) => [`core/${id}`, job])) };
  for (const [id, areas] of Object.entries(scopes.jobs)) {
    if (!jobs[id]) issues.push(`Unknown area-scoped job ${id}`);
    if (!Array.isArray(areas) || !areas.length || areas.some(area => !Object.hasOwn(scopes.paths, area))) {
      issues.push(`Job ${id} must have a nonempty list of known areas`);
    }
  }
  for (const [id, job] of Object.entries(jobs)) {
    if (id === 'ci-required') continue;
    // A job the area map does not know would run on every draft push, and the
    // full gate would not know to require it. Fail here so it is registered.
    if (!fixedJobs.has(id) && !Object.hasOwn(scopes.jobs, id)) {
      issues.push(`Job ${id} has no inputs in tools/ci/ci-areas.json`);
    }
    if (Object.hasOwn(job, 'continue-on-error')) issues.push(`Job ${id} is allowed to fail`);
    const nested = id.startsWith('core/');
    if (!nested && !needs.has(id)) issues.push(`Job ${id} is missing from ci-required accounting`);
    const scoped = Object.hasOwn(scopes.jobs, id) || id === 'core';
    // A job without an area may skip only on an event that changes no input.
    const allowed = matrixJobs.includes(id) || scoped || ['validate', 'workflow-lint'].includes(id) ? [condition(id)]
      : nested || id === 'detect' ? [undefined] : [undefined, activeEvent];
    if (!allowed.includes(job.if)) {
      issues.push(`Unsanctioned condition for job ${id}`);
    }
    if (scoped && !nested && (job.needs !== 'detect' || !top.detect)) {
      issues.push(`Job ${id} must depend on change detection`);
    }
    const allowedSteps = id === 'builds' ? buildTargets.map(target => `matrix.product == '${target}'`) : id === 'detect' ? detectStepConditions : stepConditions;
    issues.push(...stepIssues(`Job ${id}`, job, allowedSteps));
  }
  if (top.validate) {
    const cliBuild = top.builds?.steps?.filter(step => step.if === "matrix.product == 'rust'");
    if (cliBuild?.length !== 1 || cliBuild[0].run !== 'cargo build --locked -p canaveral-cli') {
      issues.push('The selected Rust CLI build is missing');
    }
    for (const [id, key, field] of [['builds', 'product', 'builds']]) {
      const job = top[id];
      if (!needs.has(id) || job?.strategy?.matrix?.[key] !== '${{ fromJSON(needs.detect.outputs.' + field + ') }}' ||
          Object.keys(job.strategy.matrix).length !== 1 || job.strategy['fail-fast'] !== false ||
          ![job.needs].flat().includes('detect')) issues.push('Invalid required matrix ' + id);
    }
  }
  // The gate reads the results of every job in core.yaml. It could not see a
  // skipped job inside any other called workflow.
  for (const [id, job] of Object.entries(jobs)) {
    if (job.uses && (id !== 'core' || workflowFile(job.uses) !== 'core.yaml')) issues.push(`Job ${id} must not call a reusable workflow`);
  }
  if (validate.concurrency?.group !== concurrencyGroup
      || validate.concurrency?.['cancel-in-progress'] !== "${{ github.event_name == 'pull_request' }}") {
    issues.push('Validation must cancel only superseded runs with the same input');
  }
  if (top.core?.with?.jobs !== coreJobsInput
      || core.on?.workflow_call?.outputs?.results?.value !== coreResultsOutput) {
    issues.push('The core reusable workflow must receive the plan and return all job results');
  }
  if (gate?.if !== '${{ always() }}' || gate.name !== gateName || Object.hasOwn(gate, 'continue-on-error')
      || gate.permissions?.['pull-requests'] !== 'read' || gate.permissions?.actions !== 'read'
      || gate['timeout-minutes'] !== gateTimeout || validate['run-name'] !== runName
      || !gate.steps?.some(step => step.uses?.startsWith('actions/upload-artifact@') && step.if === proofUpload.if
        && Object.entries(proofUpload.with).every(([key, value]) => step.with?.[key] === value))
      || !gate.steps?.some(step => step.run === 'node tools/ci/ci-gate.mjs'
        && Object.entries(gateEnv).every(([key, value]) => step.env?.[key] === value)
        && !step.if && !Object.hasOwn(step, 'continue-on-error'))
      || !gate.steps?.some(step => step.if === 'cancelled()' && step.run === 'exit 1')
      || stepIssues('Job ci-required', gate, gateStepConditions).length) {
    issues.push('ci-required must run the shared gate and reject cancellation');
  }
  return issues;
}

export function checkRegistry({ map, sources, inventories, validate, core, local, selectedJob, sourceOnly = false, scopes = config, requiredEvidence = {}, runners = {} }) {
  const issues = [...checkRunners(core, runners, local), ...checkScopes(validate, core, scopes, local)];
  const allAreas = { ...scopes.jobs, ...scopes.localJobs };
  for (const [id, areas] of Object.entries(scopes.localJobs ?? {})) {
    if (Object.hasOwn(scopes.jobs, id) || !local[id]) issues.push(`Invalid local-only suite ${id}`);
    if (!Array.isArray(areas) || !areas.length || areas.some(area => !Object.hasOwn(scopes.paths, area))) {
      issues.push(`Suite ${id} must have a nonempty list of known areas`);
    }
  }
  for (const [id, suite] of Object.entries(local)) {
    if (id !== 'validate' && !Object.hasOwn(allAreas, id)) issues.push(`Unknown local suite ${id}`);
    if (!Array.isArray(suite.platforms) || !suite.platforms.length || !suite.steps?.length
        || suite.steps.some(step => !step.run?.trim() || step.if !== undefined || Object.hasOwn(step, 'continue-on-error'))) {
      issues.push(`Invalid steps or platforms for local suite ${id}`);
    }
  }
  const workflows = { ...validate.jobs };
  for (const [id, job] of Object.entries(core.jobs)) workflows[`${caller}/${id}`] = job;
  const needs = new Set([validate.jobs['ci-required']?.needs ?? []].flat());
  const mandatory = id => workflows[id] && !workflows[id]['continue-on-error']
    && (workflows[id].if === undefined || workflows[id].if === condition(id));
  const pullRequest = validate.on?.pull_request;
  const events = ['opened', 'synchronize', 'reopened', 'labeled', 'ready_for_review', 'converted_to_draft', 'edited'];
  if (!Array.isArray(pullRequest?.types) || !events.every(type => pullRequest.types.includes(type))
      || Object.keys(pullRequest).some(key => key !== 'types')
      || validate.jobs[caller]?.uses !== './.github/workflows/core.yaml'
      || !Object.hasOwn(core.on ?? {}, 'workflow_call')) {
    issues.push('The unfiltered pull_request workflow must call core.yaml');
  }
  for (const [job, suite] of Object.entries(inventories)) {
    const expected = suite.commands.map(command => typeof command === 'string' ? { command, cwd: '.' } : command);
    const check = `node tools/ci/check-coverage.mjs --job ${job}`;
    const inScope = (suite.deferred || suite.localCheck) && (!selectedJob || job === selectedJob);
    if (inScope) expected.push({ command: check, cwd: '.' });
    if (!expected.every(({ command, cwd }) => runsIn(local[job], command, cwd))) {
      issues.push(`A test command is absent or conditional in local suite ${job}`);
    }
    if (inScope && suite.localCheck
        && stepPositions(local[job], check).at(-1) !== (local[job]?.steps?.length ?? 0) - 1) {
      issues.push(`The inventory check must be the final step of ${job}`);
    }
  }
  const checkJob = job => {
    const parent = job.startsWith(`${caller}/`) ? caller : job;
    if (!Object.hasOwn(workflows, job)) issues.push(`Unknown hosted job ${job}`);
    else if (!needs.has(parent) || !mandatory(job) || !mandatory(parent)) {
      issues.push(`Hosted job ${job} is missing from the mandatory ci-required set`);
    }
  };

  for (const id of Object.keys(core.jobs)) checkJob(`${caller}/${id}`);

  if (selectedJob && !inventories[selectedJob]?.tests.size) issues.push(`No test inventory for ${selectedJob}`);
  const known = new Set(Object.values(sources).flat());
  const seen = new Set();
  // Inventory verifies declarations and compiled names. Local command results are recorded separately.
  const pending = new Set();
  const mappedLeaseTests = new Set();
  for (const group of map.coverage) {
    if (!group.capabilities?.length || !group.checks?.length) {
      issues.push('Coverage groups require at least one capability and check');
      continue;
    }
    for (const capability of group.capabilities) {
      if (seen.has(capability)) issues.push(`Duplicate capability ${capability}`);
      seen.add(capability);
      if (!selectedJob && !known.has(capability) && !capability.startsWith('feature:')
          && !(sourceOnly && compiledKinds.has(capability.split(':')[0]))) {
        issues.push(`Unknown derived capability ${capability}`);
      }
    }
    const credited = !sourceOnly && group.checks.some(({ job, tests, commands }) => commands?.length
      || (tests?.length && !(inventories[job]?.deferred && job !== selectedJob)));
    if (!credited) for (const capability of group.capabilities) pending.add(capability);
    for (const { job, tests, commands, localCommands } of group.checks) {
      if (!Object.hasOwn(scopes.localJobs ?? {}, job)) checkJob(job);
      if (!tests?.length && !commands?.length && !localCommands?.length) issues.push(`Coverage group ${job} has no tests for ${group.capabilities[0]}`);
      // A developer command can never replace a hosted build or policy check.
      for (const command of commands ?? []) {
        if (!runsIn(workflows[job], command)) {
          issues.push(`Proof command ${command} is absent or conditional for ${job}`);
        }
      }
      for (const command of localCommands ?? []) {
        if (!runsIn(local[job], command)) issues.push(`Missing developer command ${command} in ${job}`);
      }
      for (const test of tests ?? []) {
        const suite = inventories[job];
        const deferred = (sourceOnly && !leaseJobs.includes(job)) || (suite?.deferred && job !== selectedJob);
        if (!suite || (!deferred && !suite.tests.has(test))) {
          issues.push(`Unknown or ignored test ${test} in local suite ${job}`);
        }
        if (leaseJobs.includes(job)) mappedLeaseTests.add(test);
      }
    }
  }
  for (const entry of map.unhosted ?? []) {
    if (!entry.capability || !entry.reason || seen.has(entry.capability)) {
      issues.push(`Invalid or also-covered unhosted capability ${entry.capability}`);
    }
  }
  const uncovered = new Set();
  for (const { capability, package: owner, reason } of map.uncovered ?? []) {
    if (capability?.startsWith('feature:')) {
      if (typeof reason !== 'string' || !reason.trim()) {
        issues.push('Uncovered entries require a feature capability and a reason');
      }
    } else {
      if (!/^api:/.test(capability ?? '') || (!selectedJob && !known.has(capability))) {
        issues.push(`Unknown or non-API uncovered capability ${capability}`);
      }
      if (typeof owner !== 'string' || !owner.trim() || typeof reason !== 'string' || !reason.trim()) {
        issues.push(`Uncovered capability ${capability} needs a package and reason`);
      }
    }
    if (seen.has(capability) || uncovered.has(capability)) {
      issues.push(`Duplicate capability ${capability}`);
    }
    uncovered.add(capability);
  }
  for (const capability of known) {
    if (!seen.has(capability) && !uncovered.has(capability)) issues.push(`Missing capability ${capability}`);
  }
  // A selected job checks only its own suite; sibling suites are checked in their own runs.
  const leaseScope = selectedJob ? leaseJobs.filter(job => job === selectedJob) : leaseJobs;
  for (const test of leaseScope.flatMap(job => [...(inventories[job]?.tests ?? [])])) {
    if (!mappedLeaseTests.has(test)) issues.push(`Missing coverage mapping for ${test}`);
  }
  for (const [capability, { job, test }] of Object.entries(requiredEvidence)) {
    if (selectedJob && selectedJob !== job) continue;
    if (!map.coverage.some(group => group.capabilities?.includes(capability)
      && group.checks?.some(check => check.job === job && check.tests?.includes(test)))) {
      issues.push(`${capability} requires ${test} in ${job}`);
    }
  }
  if (issues.length) throw new Error([...new Set(issues)].join('\n'));
  return { pending };
}

export function parseLeaseInventory(output) {
  const names = output.trim().split('\n');
  const modes = new Set();
  for (const name of names) {
    const match = /^lease-model::([a-z-]+)\/\w+\/[\w-]+\/\w+(?:\/\w+)?$/.exec(name);
    if (!match || !leaseModes.includes(match[1])) throw new Error(`Invalid lease inventory entry ${name}`);
    modes.add(match[1]);
  }
  if (new Set(names).size !== names.length || modes.size !== leaseModes.length) {
    throw new Error('Duplicate or incomplete lease inventory');
  }
  return new Set(names);
}

export function leaseInventories(output) {
  const tests = output === undefined ? new Set() : parseLeaseInventory(output);
  return Object.fromEntries(leaseModes.map(mode => [
    `core/lease-${mode}`,
    {
      commands: [`src/core/cluster/models/lease/check.sh ${mode}`],
      tests: new Set([...tests].filter(name => name.startsWith(`lease-model::${mode}/`))),
    },
  ]));
}

function invoke(executable, args, env = {}, cwd = '.') {
  return execFileSync(executable, args, {
    cwd: resolve(root, cwd),
    encoding: 'utf8',
    env: { ...process.env, ...env },
    maxBuffer: 32 * 1024 * 1024,
    stdio: ['ignore', 'pipe', 'inherit'],
    timeout: 12 * 60 * 1000,
  });
}

function rustTests(binary, args, invokeTest) {
  return invokeTest(binary, ['--list', '--format', 'terse', ...args])
    .split(/\r?\n/)
    .filter(line => line.endsWith(': test'))
    .map(line => line.slice(0, -': test'.length));
}

export function selectRustTests(all, ignored, explicitIgnored) {
  const skipped = new Set(ignored);
  if (explicitIgnored) {
    for (const name of explicitIgnored) {
      if (!all.includes(name) || !skipped.has(name)) throw new Error(`Missing explicit ignored test ${name}`);
    }
    return { names: explicitIgnored, skipped: [] };
  }
  return { names: all.filter(name => !skipped.has(name)), skipped: ignored };
}

export function assertFixtureRequiresSetup(executable, variable, execute = spawnSync) {
  const env = { ...process.env };
  delete env[variable];
  const result = execute(executable, [], { env, encoding: 'utf8', timeout: 5000 });
  if (result.status !== 2 || !result.stderr?.includes(`requires ${variable}`)) {
    throw new Error(`Fixture ${executable} must refuse to run without ${variable}`);
  }
}

export function rustInventory({ targets, command, inventoryCommand = command, suffix = '', env, cwd, customTargets = [],
  explicitIgnored, requiredSetup = {}, collectCli }, cli, { invokeTest = invoke, execute = spawnSync } = {}) {
  const output = invokeTest('cargo', [
    ...inventoryCommand.split(' ').slice(1), '--no-run', '--message-format=json',
  ], env, cwd);
  const names = new Set();
  const skipped = new Set();
  const found = new Set();
  for (const line of output.trim().split('\n')) {
    const artifact = JSON.parse(line);
    if (artifact.reason !== 'compiler-artifact' || !artifact.executable || !artifact.profile.test) continue;
    const target = artifact.target.kind.includes('bin') ? `${artifact.target.name}-bin` : artifact.target.name;
    if (!targets.includes(target)) continue;
    found.add(target);
    for (const variable of requiredSetup[target] ?? []) assertFixtureRequiresSetup(artifact.executable, variable, execute);
    const listed = selectRustTests(rustTests(artifact.executable, [], invokeTest),
      customTargets.includes(target) ? [] : rustTests(artifact.executable, ['--ignored'], invokeTest), explicitIgnored);
    for (const name of listed.names) names.add(`${target}${suffix}::${name}`);
    for (const name of listed.skipped) skipped.add(`${target}${suffix}::${name}`);
    if (collectCli && (target === 'canaverald-bin' || target === 'canaveral-bin')) {
      const module = target === 'canaverald-bin' ? 'local_cli' : 'cli';
      const inventory = invokeTest(artifact.executable, ['--exact', `${module}::tests::subcommand_inventory`, '--nocapture']);
      const line = inventory.split('\n').find(line => line.startsWith('CORE_CLI_SUBCOMMANDS='));
      if (!line) throw new Error(`${target} did not report its CLI command tree`);
      const commands = JSON.parse(line.slice('CORE_CLI_SUBCOMMANDS='.length));
      const daemon = target === 'canaverald-bin';
      for (const name of commands) (daemon ? cli.daemon : cli.commands).add(name);
      if (!daemon) continue;
      const flags = inventory.split('\n').find(line => line.startsWith('CORE_INSTALLER_CLI_FLAGS='));
      if (!flags) throw new Error('Canaverald did not report its installer CLI flags');
      for (const name of JSON.parse(flags.slice('CORE_INSTALLER_CLI_FLAGS='.length))) cli.installerFlags.add(name);
    }
  }
  for (const target of targets) {
    if (!found.has(target)) throw new Error(`Cargo did not produce the ${target} test executable`);
  }
  return { names, skipped };
}

async function nodeInventory({ files, target, cwd = '.', timeout = 30_000, localCheck = false }) {
  const names = new Set();
  const skipped = new Set();
  const original = process.cwd();
  try {
    process.chdir(resolve(root, cwd));
    const stream = run({ files: files.map(file => resolve(root, file)), timeout });
    for await (const { type, data } of stream) {
      if (type !== 'test:pass' && type !== 'test:fail') continue;
      const name = `${target}::${data.name}`;
      if (data.skip || data.todo) skipped.add(name);
      else if (type === 'test:pass') names.add(name);
      else {
        if (localCheck) console.error(data.details?.error);
        throw new Error(`JavaScript inventory failed in ${data.name}`, { cause: data.details?.error });
      }
      if (localCheck) console.log(`${data.skip || data.todo ? 'Skipped' : 'Passed'} ${name} (${Math.round(data.details.duration_ms)} ms)`);
    }
  } finally {
    process.chdir(original);
  }
  return { names, skipped };
}

export function swiftTestNames(output, target, filter) {
  const selected = new RegExp(filter);
  return output.split('\n').flatMap(line => {
    const match = /^(\w+)\.(\w+)\/(\w+)$/.exec(line.trim());
    if (match?.[1] !== target || !selected.test(line.trim())) return [];
    return [`${target}::${match[2]}.${match[3]}`];
  });
}

function swiftInventory({ command, target, cwd, env }) {
  const args = command.split(' ');
  const packagePath = args[args.indexOf('--package-path') + 1];
  const filter = args[args.indexOf('--filter') + 1].replace(/^'|'$/g, '');
  const output = invoke('swift', ['test', '--package-path', packagePath, '--disable-sandbox', 'list', '--skip-build'], env, cwd);
  return { names: swiftTestNames(output, target, filter), skipped: [] };
}

export function checkSkippedTests({ quarantine, extended }, skipped, today) {
  const declared = new Set();
  const record = (test) => {
    if (declared.has(test) || !skipped.has(test)) throw new Error(`Duplicate or stale skipped test entry ${test}`);
    declared.add(test);
  };
  console.log(`Core quarantine (${quarantine.length} entries)`);
  for (const { test, owner, expires, issue } of quarantine) {
    console.log(`  ${test} | ${owner} | expires ${expires} | ${issue}`);
    if (!test || !owner || !issue || !/^\d{4}-\d{2}-\d{2}$/.test(expires) || expires <= today
        || !Number.isFinite(Date.parse(expires)) || new Date(expires).toISOString().slice(0, 10) !== expires) {
      throw new Error(`Invalid or expired quarantine for ${test}`);
    }
    record(test);
  }
  for (const { test, reason } of extended) {
    if (!reason) throw new Error(`No reason given for extended test ${test}`);
    record(test);
    console.log(`Extended test: ${test} | ${reason}`);
  }
  for (const test of skipped) {
    if (!declared.has(test)) throw new Error(`Undeclared skipped test ${test}`);
  }
}

async function main() {
  const sourceOnly = process.argv[2] === '--sources';
  const jobMode = process.argv[2] === '--job';
  const selectedJob = jobMode ? process.argv[3] : undefined;
  if (jobMode && !selectedJob) throw new Error('--job requires a local suite ID');
  const inventories = {};
  const skipped = new Set();
  const cli = { daemon: new Set(), commands: new Set(), installerFlags: new Set() };
  for (const [runs, inventoryFor] of [[rustRuns, rustInventory], [nodeRuns, nodeInventory], [swiftRuns, swiftInventory]]) {
    for (const spec of runs) {
      const { job, command, cwd = '.', platformJob = false, localCheck = false } = spec;
      const suite = inventories[job] ??= { commands: [], tests: new Set(), deferred: platformJob, localCheck };
      // A runner-local Node inventory executes the tests itself. checkRegistry
      // requires that exact --job command as the last unconditional step.
      if (inventoryFor !== nodeInventory || !localCheck || !platformJob) suite.commands.push({ command, cwd });
      if (sourceOnly) continue;
      if (selectedJob ? job !== selectedJob : platformJob) {
        suite.deferred = true;
        continue;
      }
      const result = await inventoryFor(spec, cli);
      for (const name of result.names) suite.tests.add(name);
      for (const name of result.skipped) skipped.add(name);
    }
  }
  Object.assign(inventories, leaseInventories(!selectedJob || leaseJobs.includes(selectedJob)
    ? invoke('src/core/cluster/models/lease/check.sh', ['inventory'])
    : undefined));
  const quarantine = readYaml('tools/ci/quarantine.yaml');
  const relevant = ({ job }) => selectedJob ? job === selectedJob || (!job && selectedJob === foundation)
    : !job || inventories[job]?.deferred === false;
  if (!sourceOnly) checkSkippedTests({
    quarantine: quarantine.quarantine.filter(relevant),
    extended: quarantine.extended.filter(relevant),
  }, skipped, new Date().toISOString().slice(0, 10));
  const sources = selectedJob ? {} : deriveCapabilities(readYaml('src/core/api/openapi.yaml'), cli, sourceOnly);
  const map = readYaml((selectedJob ? process.argv[4] : sourceOnly ? undefined : process.argv[2]) ?? 'tools/ci/coverage.yaml');
  if (selectedJob) {
    map.coverage = map.coverage.flatMap(group => {
      const checks = group.checks.filter(check => check.job === selectedJob);
      return checks.length ? [{ ...group, checks }] : [];
    });
  }
  const { pending } = checkRegistry({
    map,
    sources,
    inventories,
    validate: readYaml('.github/workflows/validate.yaml'),
    core: readYaml('.github/workflows/core.yaml'),
    local: localSuites,
    sourceOnly,
    requiredEvidence: workloadEvidence,
    selectedJob,
    runners: registeredRunners,
  });
  const counts = Object.entries(sources).map(([name, ids]) => `${name}=${ids.length}`);
  if (selectedJob) {
    console.log(`Verified test inventory for ${selectedJob} on ${process.env.RUNNER_OS ?? process.platform}`);
    return;
  }
  if (sourceOnly) {
    console.log('Coverage map, build and local commands, and source capabilities verified. No tests or compiled inventories ran.');
    return;
  }
  const total = map.coverage.reduce((count, group) => count + group.capabilities.length, 0);
  console.log(`Coverage mappings and inventories checked for ${total - pending.size} capabilities. Derived inventory: ${counts.join(', ')}`);
  // A skipped platform job earns nothing: these are credited only by its own check.
  console.log(`Awaiting local commands or platform inventories: ${pending.size} capabilities`);
  for (const { capability, package: owner, reason } of map.uncovered ?? []) {
    console.log(`Core capability not covered: ${capability} | ${owner ? `${owner} | ` : ''}${reason}`);
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  await main().catch(error => {
    console.error(error.message);
    process.exitCode = 1;
  });
}
