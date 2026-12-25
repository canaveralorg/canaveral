import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';

import { fileURLToPath } from 'node:url';
import { parse } from 'yaml';
import {
  assertFixtureRequiresSetup, checkRegistry, checkRunners, checkSkippedTests, configLimits, deriveCapabilities, leaseInventories,
  localSuites, suiteCommands, parseLeaseInventory, registeredRunners, replicationCapabilities, repositoryWorkflows, rustInventory, rustMembers, rustRuns,
  selectRustTests, swiftTestNames, triggerIssues, workloadCapabilities,
} from './check-coverage.mjs';

test('workload driver methods, reconciliation states and limits are derived from Rust', () => {
  const { trait, state, limit } = workloadCapabilities();
  assert.deepEqual(trait, ['observe', 'create', 'seal_create', 'start', 'stop', 'destroy'].map(method => `WorkloadDriver.${method}`));
  assert.ok(state.includes('OperationStatus.Indeterminate'));
  assert.ok(state.includes('ReconcileStep.Held'));
  assert.ok(state.includes('VolumeOperation.ResolveDetach'));
  assert.ok(state.includes('VolumeExposure.Path'));
  assert.ok(state.includes('VolumeEvent.DetachUnknown'));
  assert.ok(state.includes('VolumeEngineState.OwnershipMismatch'));
  assert.ok(state.includes('PermanentRunUpdate.MarkDispatched'));
  assert.ok(state.includes('PermanentConditionType.ScalingDown'));
  assert.deepEqual(limit, ['MAX_RECONCILE_STEPS_PER_WAKE', 'MAX_SERVICE_REPLICAS', 'MAX_SERVICE_CONTAINERS', 'SERVICE_OBSERVATION_STALE_SECONDS']);
});

import { concurrencyGroup, condition, coreJobsInput, coreResultsOutput, gateEnv, gateName, gateTimeout, proofUpload, runName } from './ci-plan.mjs';
import { derive as deriveContainer, rustRuns as containerRuns } from './container.coverage.mjs';
import { rustRuns as vmRuns } from './vm.coverage.mjs';

test('Swift inventory selects the workflow filter within the registered target', () => {
  const inventory = [
    'CanaveralVMHelperTests.ProtocolTests/testWire',
    'CanaveralVMHelperTests.WatchdogProcessTests/testProcess',
    'CanaveralVMHelperTests.UnselectedTests/testAbsent',
    'OtherTarget.ProtocolTests/testOtherTarget',
    'warning: SwiftPM diagnostic',
  ].join('\n');
  assert.deepEqual(swiftTestNames(inventory, 'CanaveralVMHelperTests', 'ProtocolTests|WatchdogProcessTests'), [
    'CanaveralVMHelperTests::ProtocolTests.testWire',
    'CanaveralVMHelperTests::WatchdogProcessTests.testProcess',
  ]);
});

test('privileged inventory selects only its explicitly launched ignored cases', () => {
  const all = ['portable', 'preflight', 'wire', 'unrelated'];
  const ignored = ['preflight', 'wire', 'unrelated'];
  assert.deepEqual(selectRustTests(all, ignored, ['preflight', 'wire']), {
    names: ['preflight', 'wire'], skipped: [],
  });
  assert.throws(() => selectRustTests(all, ignored, ['missing']), /Missing explicit ignored test/);
  assert.throws(() => selectRustTests(all, ignored, ['portable']), /Missing explicit ignored test/);
});

import { mcpTools } from './mcp.coverage.mjs';

test('MCP tool inventory derives both plain and scoped tool definitions', () => {
  const sources = ['        tool("environment_status",', '        target_tool(', '            "files_read",'].join('\n');
  assert.deepEqual(mcpTools(() => sources), ['environment_status', 'files_read']);
});

function fixture() {
  const command = 'cargo test -p canaveral-domain --locked';
  return {
    map: { coverage: [{ capabilities: ['api:list'], checks: [{ job: 'core/foundation', tests: ['http::verified'] }] }] },
    sources: { api: ['api:list'] },
    inventories: { 'core/foundation': { commands: [command], tests: new Set(['http::verified']) } },
    validate: {
      'run-name': runName,
      on: { pull_request: { types: ['opened', 'synchronize', 'reopened', 'labeled', 'ready_for_review', 'converted_to_draft', 'edited'] } },
      concurrency: { group: concurrencyGroup, 'cancel-in-progress': "${{ github.event_name == 'pull_request' }}" },
      jobs: {
        detect: {},
        core: { uses: './.github/workflows/core.yaml', needs: 'detect', if: condition('core'), with: { jobs: coreJobsInput } },
        'ci-required': { name: gateName, needs: ['detect', 'core'], if: '${{ always() }}', 'timeout-minutes': gateTimeout,
          permissions: { contents: 'read', actions: 'read', 'pull-requests': 'read' }, steps: [
          { run: 'node tools/ci/ci-gate.mjs', env: { ...gateEnv } },
          { uses: 'actions/upload-artifact@' + 'a'.repeat(40), if: proofUpload.if, with: { ...proofUpload.with } },
          { if: 'cancelled()', run: 'exit 1' },
        ] },
      },
    },
    core: { on: { workflow_call: { outputs: { results: { value: coreResultsOutput } } } },
      jobs: { foundation: { if: condition('core/foundation'), steps: [{ run: 'cargo build -p canaveral-domain --locked' }] } } },
    local: { 'core/foundation': { platforms: ['ubuntu-24.04'], steps: [{ run: command }] } },
    scopes: { paths: { core: [] }, cargo: { core: { packages: ['canaveral-domain'] } }, jobs: { 'core/foundation': ['core'] } },
  };
}

test('a local test plan cannot cover a missing build or opt a hosted job out of the gate', () => {
  const data = fixture();
  data.scopes.localJobs = { 'core/foundation': ['core'] };
  assert.throws(() => checkRegistry(data), /Invalid local-only suite/);
  delete data.scopes.jobs['core/foundation'];
  assert.throws(() => checkRegistry(data), /core\/foundation has no inputs/);
  delete data.core.jobs.foundation;
  assert.doesNotThrow(() => checkRegistry(data));
  delete data.local['core/foundation'];
  assert.throws(() => checkRegistry(data), /Invalid local-only suite/);
});

test('complete registry passes', () => {
  assert.doesNotThrow(() => checkRegistry(fixture()));
});

test('a source check gives no test credit and the local command must exist', () => {
  const data = fixture();
  const [group] = data.map.coverage;
  const check = group.checks[0];
  assert.deepEqual([...checkRegistry({ ...data, sourceOnly: true }).pending], group.capabilities);
  check.localCommands = ['cargo test -p canaveral-domain --locked --lib'];
  assert.throws(() => checkRegistry(data), /Missing developer command/);
  data.local[check.job].steps.push({ run: check.localCommands[0] });
  assert.doesNotThrow(() => checkRegistry(data));
});

test('a local inventory check cannot be bypassed or moved before its suite', () => {
  const data = fixture();
  const job = data.local['core/foundation'];
  const check = { run: 'node tools/ci/check-coverage.mjs --job core/foundation' };
  data.inventories['core/foundation'].localCheck = true;
  job.steps.unshift(check);
  assert.throws(() => checkRegistry(data), /inventory check must be the final step of core\/foundation/);
  job.steps.push(job.steps.shift());
  assert.doesNotThrow(() => checkRegistry(data));
  check.if = "runner.os == 'Linux'";
  assert.throws(() => checkRegistry(data), /absent or conditional in local suite core\/foundation/);
});

test('all references to split Rust suites point to a job that runs their target', () => {
  const jobs = ['core/foundation', 'core/foundation-store', 'core/installer', 'core/installer-no-default'];
  const map = parse(readFileSync(new URL('./coverage.yaml', import.meta.url), 'utf8'));
  const targets = new Map(jobs.map(job => [job, new Set(rustRuns.filter(run => run.job === job)
    .flatMap(run => run.targets.map(target => target + (run.suffix ?? ''))))]));
  for (const { checks } of map.coverage) {
    for (const { job, tests = [] } of checks) {
      if (!targets.has(job)) continue;
      for (const name of tests) assert.ok(targets.get(job).has(name.split('::', 1)[0]), `${job} does not run ${name}`);
    }
  }
});

test('Foundation runs the default daemon and installer targets once on each Unix runner', () => {
  const commands = suiteCommands(localSuites);
  const foundation = 'core/foundation';
  const installer = 'core/installer';
  const daemon = rustRuns.find(run => run.job === foundation && run.targets.includes('canaverald-bin'));
  for (const target of ['canaverald-bin', 'install_commands', 'installer']) {
    assert.deepEqual(rustRuns.filter(run => [foundation, installer].includes(run.job) && run.targets.includes(target)), [daemon]);
  }
  assert.deepEqual(registeredRunners[foundation], ['ubuntu-24.04', 'macos-15']);
  assert.deepEqual(registeredRunners[installer], registeredRunners[foundation]);
  assert.deepEqual(commands[foundation].filter(run => run === daemon.command),
    ['cargo test -p canaverald -p canaveral-domain-access -p canaveral-cli --locked']);
  assert.deepEqual(commands[installer].filter(run => run.startsWith('cargo test ')),
    ['cargo test -p canaveral-install --all-features --locked']);
});

test('pinned hosted evidence rejects omitted capabilities and unrelated tests', () => {
  const setup = fixture();
  const job = 'core/foundation';
  setup.requiredEvidence = { 'feature:stop-proof': { job, test: 'http::positive_stop' } };
  setup.inventories[job].tests.add('http::positive_stop');
  assert.throws(() => checkRegistry(setup), /feature:stop-proof requires http::positive_stop/);
  setup.map.coverage[0].capabilities.push('feature:stop-proof');
  assert.throws(() => checkRegistry(setup), /feature:stop-proof requires http::positive_stop/);
  setup.map.coverage[0].checks[0].tests.push('http::positive_stop');
  checkRegistry(setup);
});

test('the lab jobs run each Node suite once and check native ACLs on macOS', () => {
  const commands = suiteCommands(localSuites);
  for (const [id, runner] of [['lab-linux', 'ubuntu-24.04'], ['lab-macos', 'macos-15']]) {
    const job = `core/${id}`;
    const check = `node tools/ci/check-coverage.mjs --job ${job}`;
    assert.deepEqual(registeredRunners[job], [runner]);
    assert.equal(localSuites[job].steps.at(-1).run, check);
    const suites = ['node --test tools/lab/lab.test.mjs'];
    if (id === 'lab-macos') suites.push('node --test tools/release/install.test.mjs');
    assert.deepEqual(commands[job].filter(command => command.startsWith('node ')), [check, ...suites]);
  }
});

test('a registered platform job must keep every runner in its matrix', () => {
  assert.deepEqual(registeredRunners['core/installer'], ['ubuntu-24.04', 'macos-15']);
  const core = parse(readFileSync(new URL('../../.github/workflows/core.yaml', import.meta.url), 'utf8'));
  assert.deepEqual(checkRunners(core, registeredRunners, localSuites), []);
  const matrix = core.jobs.installer.strategy.matrix;
  const os = matrix.os;
  matrix.os = os.filter(runner => !runner.startsWith('macos'));
  assert.deepEqual(checkRunners(core, registeredRunners, localSuites), [
    'Hosted job core/installer must run on exactly ubuntu-24.04, macos-15',
  ]);
  matrix.os = os;
  matrix.include = [{ os: 'macos-15', experimental: true }];
  assert.equal(checkRunners(core, registeredRunners, localSuites).length, 1);

  const data = fixture();
  const runners = { 'core/foundation': ['ubuntu-24.04'] };
  assert.throws(() => checkRegistry({ ...data, runners }), /core\/foundation must run on exactly ubuntu-24.04/);
  data.core.jobs.foundation['runs-on'] = 'ubuntu-24.04';
  assert.doesNotThrow(() => checkRegistry({ ...data, runners }));
});

test('default pull request events omit required review and retarget runs', () => {
  const data = fixture();
  data.validate.on.pull_request = null;
  assert.throws(() => checkRegistry(data), /The unfiltered pull_request workflow must call core.yaml/);
});

test('missing derived capability fails', () => {
  const data = fixture();
  data.map.coverage.pop();
  assert.throws(() => checkRegistry(data), /Missing capability api:list/);
});

test('snapshot receiver and compaction limits are derived from Rust', () => {
  const limits = configLimits();
  assert.ok(limits.includes('snapshot_total_bytes'));
  assert.ok(limits.includes('snapshot_frame_bytes'));
  assert.ok(limits.includes('compaction.entries'));
  assert.ok(limits.includes('compaction.bytes'));
  assert.ok(limits.includes('compaction.retained_entries'));
});

test('installer public surface is derived from Rust and CLI inventory', () => {
  const sources = deriveCapabilities({
    paths: { '/test': { get: { operationId: 'test' } } },
    components: { schemas: { ErrorCode: { enum: ['test'] }, TestState: { enum: ['ready'] } } },
  }, { commands: new Set(['login']), daemon: new Set(['install']), installerFlags: new Set(['install --allow-state-format-change']) });
  assert.ok(sources.daemon.includes('daemon:install'));
  assert.ok(sources['installer-cli'].includes('installer-cli:install --allow-state-format-change'));
  assert.ok(sources.trait.includes('trait:Host.run_as'));
  assert.ok(sources.trait.includes('trait:FixtureDaemon.state_format'));
  assert.ok(sources['installer-phase'].includes('installer-phase:RestoreStart'));
  assert.ok(sources['installer-error'].includes('installer-error:StateFormatChange'));
  assert.ok(sources['installer-platform'].includes('installer-platform:MacOs'));
});

test('replication traits, limits, membership and gate changes are derived from Rust', () => {
  const names = replicationCapabilities();
  assert.ok(names.trait.includes('ConsensusGate.authorize'));
  assert.ok(names.trait.includes('ConsensusGate.requires_leader_proof'));
  assert.ok(names.trait.includes('ConsensusGate.requires_single_voter'));
  assert.ok(names.trait.includes('ConsensusGate.allow_node_relay'));
  assert.ok(names.trait.includes('ConsensusGate.apply_leader_command'));
  assert.ok(names.trait.includes('ConsensusGate.authorize_timed_loss'));
  assert.ok(names.trait.includes('ConsensusGate.validate_loss_target'));
  assert.ok(names.trait.includes('ConsensusGate.lookup_loss_outcome'));
  assert.ok(names.trait.includes('ConsensusGate.renewal_clock'));
  assert.ok(names.trait.includes('ConsensusGate.renewal_execution_key'));
  assert.ok(names.trait.includes('ConsensusGate.retired_renewal_execution_key'));
  assert.ok(names['leader-command-op'].includes('propose_leader_command'));
  assert.ok(names['leader-command-op'].includes('leader_command_authority'));
  assert.ok(names['renewal-op'].includes('sign_renewal'));
  assert.ok(names['renewal-op'].includes('lookup_renewal_confirmation'));
  assert.ok(names['renewal-error'].includes('RenewalMembershipChanged'));
  assert.deepEqual(names['loss-history-op'], [
    'assigned_configuration',
    'historical_loss_pins',
    'oldest_historical_loss_pin',
    'loss_pin_summary',
    'loss_commit_evidence',
    'lookup_loss_outcome',
    'oldest_retained_loss_slot',
  ]);
  assert.ok(names.trait.includes('MembershipDomainEffect.eligible_learner'));
  assert.ok(names.trait.includes('MembershipPolicy.allow'));
  assert.ok(names.trait.includes('ReceiveFrames.receive_frame'));
  assert.ok(names['membership-op'].includes('transition'));
  assert.ok(names['membership-op'].includes('committed_trust_evidence'));
  assert.ok(names['membership-op'].includes('apply_membership'));
  assert.ok(names['membership-error'].includes('LearnerBehind'));
  assert.ok(names['gate-change'].includes('Purge'));
  assert.ok(names['replication-limit'].includes('MAX_IN_FLIGHT'));
});

test('unserved API route can be declared uncovered with an owner and reason', () => {
  const data = fixture();
  data.sources.api.push('api:future');
  data.map.uncovered = [{ capability: 'api:future', package: 'Node enrolment', reason: 'Route not served' }];
  assert.doesNotThrow(() => checkRegistry(data));

  data.map.uncovered[0].reason = '';
  assert.throws(() => checkRegistry(data), /needs a package and reason/);

  data.map.uncovered = [{ capability: 'api:list', package: 'Node enrolment', reason: 'Route not served' }];
  assert.throws(() => checkRegistry(data), /Duplicate capability api:list/);

  data.sources.error = ['error:missing'];
  data.map.uncovered[0].capability = 'error:missing';
  assert.throws(() => checkRegistry(data), /Unknown or non-API uncovered capability error:missing/);
});

test('missing or ignored test fails', () => {
  const data = fixture();
  data.map.coverage[0].checks[0].tests = ['http::unlisted'];
  assert.throws(() => checkRegistry(data), /Unknown or ignored test http::unlisted/);
});

test('nonexistent hosted job fails', () => {
  const data = fixture();
  data.map.coverage[0].checks[0].job = 'core/unknown';
  assert.throws(() => checkRegistry(data), /Unknown hosted job core\/unknown/);
});

test('job missing from ci-required fails', () => {
  const data = fixture();
  data.validate.jobs['ci-required'].needs.pop();
  assert.throws(() => checkRegistry(data), /core\/foundation is missing from the mandatory ci-required set/);
});

test('job skipped on pull requests fails', () => {
  const data = fixture();
  data.core.jobs.foundation.if = "github.event_name == 'workflow_dispatch'";
  assert.throws(() => checkRegistry(data), /core\/foundation is missing from the mandatory ci-required set/);
});

test('a registered area flag is a sanctioned hosted job condition', () => {
  const data = fixture();
  assert.doesNotThrow(() => checkRegistry(data));
  delete data.core.jobs.foundation.if;
  assert.throws(() => checkRegistry(data), /Unsanctioned condition for job core\/foundation/);
});

test('a workflow job missing from the area map fails the check', () => {
  const data = fixture();
  delete data.scopes.jobs['core/foundation'];
  assert.throws(() => checkRegistry(data), /Job core\/foundation has no inputs in tools\/ci\/ci-areas.json/);
  const top = fixture();
  top.validate.jobs.sibling = { needs: 'detect', if: condition('sibling') };
  top.validate.jobs['ci-required'].needs.push('sibling');
  assert.throws(() => checkRegistry(top), /Job sibling has no inputs in tools\/ci\/ci-areas.json/);
  top.scopes.jobs.sibling = ['core'];
  assert.doesNotThrow(() => checkRegistry(top));
});

test('scoped jobs must have at least one known area', () => {
  const data = fixture();
  data.scopes.jobs['core/foundation'] = [];
  assert.throws(() => checkRegistry(data), /nonempty list of known areas/);
});

test('a sibling job outside coverage must still be accounted for', () => {
  const data = fixture();
  data.validate.jobs.sibling = {};
  assert.throws(() => checkRegistry(data), /Job sibling is missing from ci-required accounting/);
});

test('test command removed from the local plan fails even when a build is present', () => {
  const data = fixture();
  data.local['core/foundation'].steps.pop();
  assert.throws(() => checkRegistry(data), /A test command is absent or conditional/);
});

const leaseChecks = [
  'lease-model::proofs/PinInduction/none/pass',
  'lease-model::projection/RaftProjectionPairSix/none/pass',
  'lease-model::mutations/PinInduction/volatile-pin/Retention',
  'lease-model::loss-composition/LossComposition/none/pass',
  'lease-model::joint-composition/JointLease/none/pass',
  'lease-model::joint-signing/JointLeaseSigning/none/pass/SignatureSafe',
  'lease-model::witnesses/TargetPin/none/NoUnrelatedCarry/NoUnrelatedCarry',
];

function leaseFixture() {
  const data = fixture();
  const suites = leaseInventories(leaseChecks.join('\n'));
  Object.assign(data.inventories, suites);
  for (const [job, suite] of Object.entries(suites)) {
    (data.scopes.localJobs ??= {})[job] = ['core'];
    data.local[job] = { platforms: ['ubuntu-24.04'], steps: suite.commands.map(run => ({ run })) };
  }
  data.map.coverage.push({
    capabilities: ['feature:lease-fixture'],
    checks: Object.entries(suites).map(([job, suite]) => ({ job, tests: [...suite.tests] })),
  });
  return data;
}

test('lease inventory rejects a missing suite or duplicate check', () => {
  assert.throws(() => parseLeaseInventory(leaseChecks.slice(0, 2).join('\n')), /incomplete lease inventory/);
  assert.throws(() => parseLeaseInventory([...leaseChecks, leaseChecks[0]].join('\n')), /Duplicate/);
});

test('lease inventory rejects a missing configuration before starting TLC', () => {
  const directory = mkdtempSync(join(tmpdir(), 'lease-inventory-'));
  try {
    const runner = join(directory, 'check.sh');
    copyFileSync(new URL('../../src/core/cluster/models/lease/check.sh', import.meta.url), runner);
    const result = spawnSync('sh', [runner, 'inventory'], { encoding: 'utf8' });
    assert.equal(result.status, 1);
    assert.match(result.stderr, /^Missing TLC configuration or module: \w+\.cfg \/ \w+\.tla\n$/);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test('lease inventory rejects a configuration that drops a pinned property', () => {
  const directory = mkdtempSync(join(tmpdir(), 'lease-declarations-'));
  try {
    const source = new URL('../../src/core/cluster/models/lease/', import.meta.url);
    for (const file of readdirSync(source)) {
      if (/\.(cfg|tla|sh)$/.test(file)) copyFileSync(new URL(file, source), join(directory, file));
    }
    const config = join(directory, 'RaftProjectionPairSix.cfg');
    const original = readFileSync(config, 'utf8');
    assert.match(original, /^PROPERTY ProjectionStep$/m);
    assert.equal(spawnSync('sh', [join(directory, 'check.sh'), 'inventory'], { encoding: 'utf8' }).status, 0);
    writeFileSync(config, original.replace(/^PROPERTY ProjectionStep\n/m, ''));
    const result = spawnSync('sh', [join(directory, 'check.sh'), 'inventory'], { encoding: 'utf8' });
    assert.equal(result.status, 1);
    assert.match(result.stderr, /^Configuration RaftProjectionPairSix\.cfg declares ".*", pinned ".*prop:ProjectionStep.*"\n$/);
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
});

test('removing a mapped lease mutation fails coverage', () => {
  const data = leaseFixture();
  data.inventories['core/lease-mutations'].tests.delete(leaseChecks[2]);
  assert.throws(() => checkRegistry(data), /Unknown or ignored test .*volatile-pin/);
});

test('a hosted lease check without a capability mapping fails coverage', () => {
  const data = leaseFixture();
  assert.doesNotThrow(() => checkRegistry(data));
  data.map.coverage.at(-1).checks.pop();
  assert.throws(() => checkRegistry(data), /Missing coverage mapping .*NoUnrelatedCarry/);
});

test('a selected lease job checks only its own suite mappings', () => {
  const data = leaseFixture();
  const selectedJob = 'core/lease-proofs';
  // The --job run keeps only the selected job's checks, as main() does.
  data.sources = {};
  data.map.coverage = data.map.coverage.flatMap(group => {
    const checks = group.checks.filter(check => check.job === selectedJob);
    return checks.length ? [{ ...group, checks }] : [];
  });
  assert.doesNotThrow(() => checkRegistry({ ...data, selectedJob }));
  data.map.coverage.at(-1).checks[0].tests = [];
  assert.throws(() => checkRegistry({ ...data, selectedJob }), /Missing coverage mapping .*proofs\/PinInduction/);
  assert.doesNotThrow(() => checkRegistry({ ...data, selectedJob: 'core/foundation', map: fixture().map }));
});

test('an uncovered capability requires a reason and cannot also be covered', () => {
  const data = fixture();
  data.map.uncovered = [{ capability: 'feature:hardware-trial', reason: 'Requires a native host' }];
  assert.doesNotThrow(() => checkRegistry(data));
  data.map.uncovered[0].reason = ' ';
  assert.throws(() => checkRegistry(data), /require a feature capability and a reason/);
  data.map.uncovered[0].reason = 'Requires a native host';
  data.map.coverage[0].capabilities.push('feature:hardware-trial');
  assert.throws(() => checkRegistry(data), /Duplicate capability feature:hardware-trial/);
});

test('undeclared skipped test fails', () => {
  const declared = { quarantine: [], extended: [] };
  assert.throws(() => checkSkippedTests(declared, new Set(['http::hidden_skip']), '2026-12-01'),
    /Undeclared skipped test http::hidden_skip/);
});

test('expired quarantine fails', () => {
  const declared = {
    quarantine: [{ test: 'http::quarantined', owner: 'core', expires: '2026-12-01', issue: '#1' }],
    extended: [],
  };
  assert.throws(() => checkSkippedTests(declared, new Set(['http::quarantined']), '2026-12-01'),
    /Invalid or expired quarantine for http::quarantined/);
});

test('test commands match their effective checkout-relative working directory', () => {
  const data = fixture();
  const runner = data.local['core/foundation'];
  runner.defaults = { run: { 'working-directory': 'crates/package' } };
  data.inventories['core/foundation'].commands = [{ command: runner.steps[0].run, cwd: './crates/package' }];
  assert.doesNotThrow(() => checkRegistry(data));
  runner.steps[0]['working-directory'] = '.';
  assert.throws(() => checkRegistry(data), /A test command is absent or conditional/);
});

test('platform inventory must run in its job and rejects missing tests there', () => {
  const data = fixture();
  const suite = data.inventories['core/foundation'];
  const runner = data.local['core/foundation'];
  suite.deferred = true;
  suite.tests = new Set(['http::other']);
  assert.throws(() => checkRegistry(data), /A test command is absent or conditional/);
  runner.steps.push({ run: 'node tools/ci/check-coverage.mjs --job core/foundation' });
  assert.doesNotThrow(() => checkRegistry(data));
  assert.throws(() => checkRegistry({ ...data, selectedJob: 'core/foundation' }), /Unknown or ignored test http::verified/);
  suite.tests.add('http::verified');
  assert.doesNotThrow(() => checkRegistry({ ...data, selectedJob: 'core/foundation' }));
});

test('no workflow runs on pull_request_target, workflow_run or a schedule', () => {
  assert.deepEqual(triggerIssues(repositoryWorkflows()), []);
  assert.deepEqual(triggerIssues({
    'a.yaml': { on: { pull_request_target: { types: ['opened'] } } },
    'b.yaml': { on: ['push', 'workflow_run'] },
    'c.yaml': { on: 'pull_request_target' },
    'd.yaml': { on: { pull_request: null, push: null } },
    'e.yaml': { on: { schedule: [{ cron: '0 3 * * *' }], workflow_dispatch: null } },
  }), [
    'Workflow a.yaml must not run on pull_request_target',
    'Workflow b.yaml must not run on workflow_run',
    'Workflow c.yaml must not run on pull_request_target',
    'Workflow e.yaml must not run on a schedule',
  ]);
});

test('supervisor registration derives the Rust surface and requires mapped proofs', async () => {
  const { derive } = await import('./supervisor.coverage.mjs');
  const sources = {};
  derive((kind, names) => {
    sources[kind] = names.map(name => `${kind}:${name}`);
  }, rustMembers);
  assert.ok(sources['supervisor-command'].includes('supervisor-command:Arm'));
  assert.ok(sources['supervisor-outcome'].includes('supervisor-outcome:DriverTimedOut'));
  assert.ok(sources['supervisor-record-error'].includes('supervisor-record-error:UnsupportedVersion'));
  assert.ok(sources.trait.includes('trait:SupervisorStore.load'));
  const data = fixture();
  data.sources = { ...data.sources, ...sources };
  assert.throws(() => checkRegistry(data), /Missing capability supervisor-command:Arm/);
});

test('container registration derives its contract and requires a real native fixture', () => {
  const sources = {};
  deriveContainer((kind, names) => {
    sources[kind] = names.map(name => kind + ':' + name);
  }, rustMembers);
  assert.ok(sources['container-operation'].includes('container-operation:seal_operations_through'));
  assert.ok(sources['container-operation'].includes('container-operation:AttachedNetwork.open'));
  assert.ok(sources['container-operation'].includes('container-operation:Runtime.create_with_registry_images_and_network'));
  assert.ok(sources['container-lifecycle'].includes('container-lifecycle:Unknown'));
  assert.ok(sources['container-limit'].includes('container-limit:processes'));
  const native = containerRuns.find(run =>
    run.job === 'core/container-native' && run.targets.includes('containerd_native'));
  assert.ok(sources['registry-operation'].includes('registry-operation:RegistryClient.resolve'));
  assert.ok(sources['registry-operation'].includes('registry-operation:Runtime.create_with_registry_images'));
  assert.ok(sources['registry-operation'].includes('registry-operation:PulledImage.process'));
  assert.ok(sources['registry-error'].includes('registry-error:DigestMismatch'));
  assert.ok(sources['registry-error'].includes('registry-error:UnpackBudget'));
  assert.ok(sources['registry-limit'].includes('registry-limit:total_bytes'));
  assert.deepEqual(native.requiredSetup, { containerd_native: ['CNV_CONTAINER_FIXTURE'] });
  const data = fixture();
  data.sources = { ...data.sources, ...sources };
  assert.throws(() => checkRegistry(data), /Missing capability container-lifecycle:Unknown/);
});

test('native inventory rejects fixtures that silently skip missing setup', () => {
  const setup = 'CNV_FC_STORE';
  const message = `fixture requires ${setup}`;
  assert.throws(() => assertFixtureRequiresSetup('fixture', setup, () => ({ status: 0, stderr: '' })),
    /must refuse to run/);
  assert.throws(() => assertFixtureRequiresSetup('fixture', setup, () => ({ status: 1, stderr: message })),
    /must refuse to run/);
  assert.throws(() => assertFixtureRequiresSetup('fixture', setup, () => ({ status: 2, stdout: message, stderr: '' })),
    /must refuse to run/);
});

test('Firecracker inventory runs both setup refusals with the other variable set', () => {
  const spec = vmRuns.find(run => run.job === 'core/vm-firecracker');
  const variables = ['CNV_FC_STORE', 'CNV_FC_FIXTURE_NS'];
  const previous = variables.map(variable => process.env[variable]);
  for (const variable of variables) process.env[variable] = 'set';
  const withheld = [];
  try {
    const result = rustInventory(spec, new Set(), {
      invokeTest(file, args) {
        if (file === 'cargo') return JSON.stringify({
          reason: 'compiler-artifact', executable: 'fixture', profile: { test: true },
          target: { name: 'firecracker_native', kind: ['test'] },
        });
        assert.equal(file, 'fixture');
        assert.deepEqual(args, ['--list', '--format', 'terse']);
        assert.deepEqual(withheld, variables);
        return 'boot: test';
      },
      execute(file, args, { env }) {
        assert.equal(file, 'fixture');
        assert.deepEqual(args, []);
        const missing = variables.filter(variable => !Object.hasOwn(env, variable));
        assert.equal(missing.length, 1);
        withheld.push(missing[0]);
        return { status: 2, stderr: `fixture requires ${missing[0]}` };
      },
    });
    assert.deepEqual([...result.names], ['firecracker_native::boot']);
  } finally {
    for (const [index, variable] of variables.entries()) {
      if (previous[index] === undefined) delete process.env[variable];
      else process.env[variable] = previous[index];
    }
  }
});

test('Firecracker setup records its commit and dirty state', {
  skip: process.platform === 'win32' && 'the setup runs on Linux',
}, () => {
  const root = mkdtempSync(join(tmpdir(), 'firecracker-setup-'));
  const script = fileURLToPath(new URL('./build-firecracker-fixture.sh', import.meta.url));
  const head = 'a'.repeat(40);
  try {
    writeFileSync(join(root, 'sudo'), '#!/bin/sh\nexit 1\n', { mode: 0o700 });
    writeFileSync(join(root, 'git'), `#!/bin/sh\ncase "$2" in\n  rev-parse) echo ${head};;\n  status) [ "$FIXTURE_DIRTY" = false ] || echo ' M changed';;\n  *) exit 2;;\nesac\n`, { mode: 0o700 });
    for (const dirty of ['false', 'true']) {
      const { stdout, status, stderr } = spawnSync('/bin/bash', [script], {
        env: { PATH: `${root}:/usr/bin:/bin`, FIXTURE_DIRTY: dirty }, encoding: 'utf8',
      });
      assert.equal(status, 1);
      assert.match(stderr, /Required hosted \/dev\/kvm is absent/);
      assert.equal(stdout.trim(), `Firecracker fixture source ${head} dirty=${dirty}`);
    }
  } finally {
    rmSync(root, { recursive: true });
  }
});

test('image cache derives its public surface and inventories the platform job', async () => {
  const { derive, rustRuns } = await import('./image-cache.coverage.mjs');
  const capabilities = new Map();
  derive((kind, names) => capabilities.set(kind, names), rustMembers);
  assert.deepEqual(capabilities.get('image-operation'), [
    'create', 'open', 'retire', 'forget_project', 'inspect', 'fetch', 'pin', 'unpin', 'scrub', 'collect',
  ]);
  assert.ok(capabilities.get('image-state').includes('Quarantined'));
  assert.ok(capabilities.get('image-error').includes('JournalBehind'));
  assert.ok(capabilities.get('image-limit').includes('fetch_time'));
  assert.deepEqual(capabilities.get('trait'), ['Origin.open']);
  assert.deepEqual(rustRuns, [{
    job: 'core/storage-image',
    command: 'cargo test -p canaveral-image-cache --all-features --locked',
    targets: ['canaveral_image_cache'],
    platformJob: true,
  }]);
});

test('static proof commands must run in a mandatory job', () => {
  const data = fixture();
  data.map.coverage[0].checks = [{ job: 'core/foundation', commands: ['npm run check:fixture'] }];
  assert.throws(() => checkRegistry(data), /Proof command npm run check:fixture is absent/);
  data.core.jobs.foundation.steps.push({ run: 'npm run check:fixture' });
  assert.doesNotThrow(() => checkRegistry(data));
  data.core.jobs.foundation.steps.at(-1).if = 'failure()';
  data.local['core/foundation'].steps.push({ run: 'npm run check:fixture' });
  assert.throws(() => checkRegistry(data), /Proof command npm run check:fixture is absent/);
});

test('only the per-job check credits a capability whose evidence is in a deferred suite', () => {
  const job = 'core/portable';
  const command = 'cargo test -p canaveral-domain --lib --locked';
  const data = fixture();
  data.scopes.localJobs = { [job]: ['core'] };
  data.local[job] = { platforms: ['macos-15', 'windows-2025'],
    steps: [{ run: command }, { run: `node tools/ci/check-coverage.mjs --job ${job}` }],
  };
  data.inventories[job] = { commands: [command], tests: new Set(), deferred: true };
  data.sources.trait = ['trait:Port.list'];
  data.map.coverage.push({ capabilities: ['trait:Port.list'], checks: [{ job, tests: ['portable::list'] }] });
  // Centrally the suite is not inventoried: a skipped or absent job run earns nothing.
  assert.deepEqual([...checkRegistry(data).pending], ['trait:Port.list']);
  data.inventories[job].tests = new Set(['portable::list']);
  assert.deepEqual([...checkRegistry({ ...data, selectedJob: job }).pending], []);
  data.inventories[job].tests = new Set(['portable::other']);
  assert.throws(() => checkRegistry({ ...data, selectedJob: job }), /Unknown or ignored test portable::list/);
});

test('client and daemon status commands have separate coverage IDs', () => {
  const cli = { commands: new Set(), daemon: new Set(), installerFlags: new Set() };
  const targets = ['canaveral-bin', 'canaverald-bin'];
  rustInventory({ targets, collectCli: true, command: 'cargo test --locked' }, cli, {
    invokeTest(file, args) {
      if (file === 'cargo') {
        return ['canaveral', 'canaverald'].map(name => JSON.stringify({
          reason: 'compiler-artifact', executable: name, profile: { test: true },
          target: { name, kind: ['bin'] },
        })).join('\n');
      }
      if (args.includes('--list')) return '';
      const module = file === 'canaverald' ? 'local_cli' : 'cli';
      assert.equal(args[1], `${module}::tests::subcommand_inventory`);
      return 'CORE_CLI_SUBCOMMANDS=["status"]\nCORE_INSTALLER_CLI_FLAGS=[]';
    },
  });
  assert.deepEqual([...cli.commands], ['status']);
  assert.deepEqual([...cli.daemon], ['status']);
});

test('Windows installer inventory never invokes Unix command discovery', () => {
  const result = rustInventory({ targets: ['canaverald-bin'], command: 'cargo test --locked' }, {}, {
    invokeTest(file, args) {
      if (file === 'cargo') return JSON.stringify({
        reason: 'compiler-artifact', executable: 'canaverald.exe', profile: { test: true },
        target: { name: 'canaverald', kind: ['bin'] },
      });
      assert.ok(args.includes('--list'));
      return args.includes('--ignored') ? '' : 'installer_test: test\n';
    },
  });
  assert.ok(result.names.has('canaverald-bin::installer_test'));
});
