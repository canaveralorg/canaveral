#!/usr/bin/env node
// Grades the evidence that tools/lab/service-upgrade.md collects with
// service-upgrade-guest.sh: a 0.10.0-rc.1 single-voter container host whose
// daemon is upgraded first and whose host executor is restarted on the new
// binary afterwards. It reads five JSON files from one evidence directory and
// starts nothing: no Lima, guest, VM, registry or network operation.
//
// The verdict is pass only when every check passes. A check fails on evidence
// that contradicts the expected upgrade, and is inconclusive when the evidence
// it needs is missing, including a containerd listing the guest could not
// read. The task, host executor, containerd and mesh worker processes are
// required to survive the daemon-only upgrade. At the executor restart the old replica must be fenced and a new
// one must take its place, so no PID continuity is claimed there.
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

export const SCHEMA = 'canaveral-lab-service-upgrade/v1';
export const OLD_VERSION = 'canaverald 0.10.0-rc.1';
export const OLD_CLI_VERSION = 'canaveral 0.10.0-rc.1';
export const CGROUP_PARENT = '/canaveral-upgrade-lab/';
export const FILES = Object.freeze({
  rc1: 'rc1-ready.json',
  daemonTransition: 'daemon-transition.json',
  daemon: 'daemon-upgraded.json',
  executorTransition: 'executor-transition.json',
  executor: 'executor-restarted.json',
});
const EXPECTED = {
  rc1: { kind: 'snapshot', phase: 'rc1-ready' },
  daemonTransition: { kind: 'daemon-transition' },
  daemon: { kind: 'snapshot', phase: 'daemon-upgraded' },
  executorTransition: { kind: 'executor-transition' },
  executor: { kind: 'snapshot', phase: 'executor-restarted' },
};

// Text that must never appear in evidence: bearer credentials, private keys,
// session or join material and anything named like a password or token.
const CREDENTIALS = [
  /bearer\s+[A-Za-z0-9._~+/=-]{8,}/i,
  /-----BEGIN [A-Z ]*PRIVATE KEY-----/,
  /"(?:token|password|secret|credential|joinString|sessionToken|accessToken|privateKey)"\s*:/i,
  /operator-setup\.token/,
];

export function credentialFindings(text) {
  return CREDENTIALS.filter(pattern => pattern.test(text)).map(pattern => String(pattern));
}

class Missing extends Error {}
class Contradiction extends Error {}

// A value the check needs. Without it the check is inconclusive.
function need(value, what) {
  if (value === undefined || value === null) throw new Missing(`${what} is not recorded`);
  return value;
}
// A property the evidence must have. Without it the check fails.
function expect(condition, detail) {
  if (!condition) throw new Contradiction(detail);
}

const sameProcess = (a, b) => a.pid === b.pid && a.start_ticks === b.start_ticks;
const readyPermits = snapshot => need(need(snapshot.service, 'the service').observed, 'observed replicas')
  .filter(entry => entry.state === 'ready').map(entry => entry.permitId);

function soleReady(snapshot) {
  const ready = readyPermits(snapshot);
  expect(ready.length === 1, `expected one ready replica, saw ${ready.length}`);
  return ready[0];
}

function runningProcess(snapshot, role, release) {
  const unit = need(snapshot[role], `the ${role} unit`);
  expect(unit.active === true, `${unit.unit} is not running`);
  need(unit.pid, `the ${role} PID`);
  need(unit.start_ticks, `the ${role} start time`);
  expect(unit.release === release, `${unit.unit} runs the ${unit.release ?? 'unknown'} release, not the ${release} one`);
  return unit;
}

function task(snapshot, prefix, search) {
  need(snapshot.running_tasks, 'a readable containerd task list');
  expect(snapshot.running_tasks === 1, `expected one running task, saw ${snapshot.running_tasks}`);
  const current = need(snapshot.task, 'the running task');
  need(current.pid, 'the task PID');
  need(current.start_ticks, 'the task start time');
  expect(current.prefix === prefix, `the task ${current.id} is not a ${prefix}- object`);
  const cgroup = need(current.cgroup, 'the task cgroup');
  expect(cgroup.startsWith(CGROUP_PARENT) && cgroup.endsWith('/' + current.id),
    `the task cgroup ${cgroup} is not the member cgroup of ${current.id} under ${CGROUP_PARENT}`);
  need(current.address, 'the task address');
  expect(need(current.resolver, 'the task resolver').search === search,
    `the task resolver searches ${current.resolver.search}, not ${search}`);
  return current;
}

function resolves(current, zone) {
  const answer = need(need(current.dns, 'the DNS answers')[zone], `the .${zone} answer`);
  expect(answer.rcode === 'noerror', `svc-<service>.${zone} answered ${answer.rcode} from the task`);
  expect(answer.addresses.length === 1 && answer.addresses[0] === current.address,
    `svc-<service>.${zone} answered ${answer.addresses.join(',') || 'nothing'}, not the task address ${current.address}`);
}

function noObjects(snapshot, prefix) {
  const prefixes = need(need(snapshot.inventory, 'the containerd inventory').prefixes, 'the inventory prefixes');
  for (const kind of ['containers', 'tasks', 'snapshots', 'member_cgroups']) {
    const count = need(prefixes[kind], `the ${kind} inventory`)[prefix] ?? 0;
    expect(count === 0, `${count} ${prefix}- ${kind.replace('_', ' ')} remain`);
  }
}

function envelope(snapshot, expected) {
  expect(need(snapshot.journal_envelope, 'the container journal envelope') === expected,
    `the container journal is ${snapshot.journal_envelope}, not ${expected}`);
}

function sameService(a, b) {
  expect(need(a.service, 'the service').id === need(b.service, 'the service').id, 'the service ID changed');
  expect(a.service.generation === b.service.generation, 'the service generation changed');
  expect(a.ids?.service === b.ids?.service && a.service.id === a.ids?.service, 'the evidence names another service');
}

const observedFor = (observed, permit) => (observed ?? []).filter(entry => entry.permitId === permit);

// The old permit in the committed changes the executor step read from the
// watch. They are not polls. Older receipts have none. Each observation must
// bind to this organisation, project, service, generation and replica.
function watchedFor(watch, rc1, permit) {
  if (watch === undefined) return [];
  expect(watch.source === 'watch', `the watch proof has source ${watch.source}`);
  const ids = need(rc1.ids, 'the service IDs');
  const [baseline] = observedFor(rc1.service.observed, permit);
  const generation = need(rc1.service.generation, 'the service generation');
  const entries = observedFor(need(watch.observations, 'the watch observations'), permit);
  for (const entry of entries) {
    for (const key of ['organisation', 'project', 'service']) {
      expect(entry[key] === need(ids[key], `the ${key} ID`), `the watch observed permit ${permit} in another ${key}`);
    }
    expect(entry.generation === generation && entry.observedGeneration === generation,
      `the watch observed permit ${permit} in another generation`);
    expect(entry.replica === need(baseline.replica, 'the old replica'), `the watch observed permit ${permit} on another replica`);
  }
  return entries;
}

export function grade(evidence) {
  const checks = [];
  const check = (id, run) => {
    try {
      const detail = run();
      if (detail === 'not_shown') {
        checks.push({ id, status: 'not_shown', detail: 'phase 1 showed no HTTP answer, so HTTP is not graded' });
      } else {
        checks.push({ id, status: 'pass', ...(detail ? { detail } : {}) });
      }
    } catch (error) {
      if (error instanceof Missing) checks.push({ id, status: 'inconclusive', detail: error.message });
      else if (error instanceof Contradiction) checks.push({ id, status: 'fail', detail: error.message });
      else checks.push({ id, status: 'inconclusive', detail: `unreadable evidence: ${error.message}` });
    }
  };
  const { rc1, daemonTransition: dt, daemon, executorTransition: et, executor } = evidence.records ?? {};

  check('evidence.complete', () => {
    for (const [name, file] of Object.entries(FILES)) {
      const record = need(evidence.records?.[name], file);
      expect(record.schema === SCHEMA, `${file} has schema ${record.schema}`);
      for (const [key, value] of Object.entries(EXPECTED[name])) {
        expect(record[key] === value, `${file} has ${key} ${record[key]}, not ${value}`);
      }
    }
  });
  check('evidence.no_credentials', () => {
    for (const [name, text] of Object.entries(evidence.texts ?? {})) {
      const found = credentialFindings(text);
      expect(found.length === 0, `${FILES[name]} contains credential-like text`);
    }
    need(Object.keys(evidence.texts ?? {}).length ? true : null, 'the evidence text');
  });
  check('evidence.same_guest_and_boot', () => {
    const records = Object.entries(FILES).map(([name, file]) => need(evidence.records?.[name], file));
    const guests = new Set(records.map(record => record.guest));
    const boots = new Set(records.map(record => record.boot_id));
    expect(guests.size === 1, 'the evidence comes from more than one guest');
    expect(boots.size === 1, 'the guest booted again between phases');
  });
  check('evidence.builds', () => {
    const builds = need(need(rc1, FILES.rc1).builds, 'the staged builds');
    for (const record of [daemon, executor]) {
      expect(JSON.stringify(need(record, 'a snapshot').builds) === JSON.stringify(builds), 'the staged builds changed between phases');
    }
    expect(builds.old.version === OLD_VERSION, `the old binary reported ${builds.old.version}`);
    expect(builds.old.sha256 !== builds.new.sha256 && builds.old.build !== builds.new.build,
      'the old and new builds are the same');
    // Each release's operator CLI is its own staged binary, of the same version.
    for (const release of ['old', 'new']) {
      const build = builds[release];
      need(build.cli_sha256, `the ${release} CLI digest`);
      const version = need(build.cli_version, `the ${release} CLI version`);
      expect(version === String(build.version).replace(/^canaverald /, 'canaveral ') && version.startsWith('canaveral '),
        `the ${release} CLI reported ${version}, not the version of its canaverald`);
    }
    expect(builds.old.cli_version === OLD_CLI_VERSION, `the old CLI reported ${builds.old.cli_version}`);
    expect(new Set([builds.old.sha256, builds.old.cli_sha256, builds.new.sha256, builds.new.cli_sha256]).size === 4,
      'a staged CLI is one of the daemons or the other CLI');
    return `old ${builds.old.build} ${builds.old.version}, new ${builds.new.build} ${builds.new.version}`;
  });

  // Phase 1: everything on 0.10.0-rc.1.
  check('rc1.releases', () => {
    const snapshot = need(rc1, FILES.rc1);
    runningProcess(snapshot, 'serve', 'old');
    runningProcess(snapshot, 'executor', 'old');
  });
  check('rc1.ready', () => {
    const snapshot = need(rc1, FILES.rc1);
    const permit = soleReady(snapshot);
    expect(need(snapshot.queue_permits, 'the executor queue').includes(permit), `the executor queue lacks permit ${permit}`);
  });
  check('rc1.task', () => {
    const snapshot = need(rc1, FILES.rc1);
    task(snapshot, 'cnv', 'cnv');
    noObjects(snapshot, 'cvl');
  });
  check('rc1.dns_cnv', () => resolves(need(need(rc1, FILES.rc1).task, 'the running task'), 'cnv'));
  check('rc1.journal', () => envelope(need(rc1, FILES.rc1), 'CNVREPL4'));

  // Phase 2: serve replaced, executor and task untouched.
  check('daemon.transition', () => {
    const record = need(dt, FILES.daemonTransition);
    const before = need(record.before, 'the state before the daemon upgrade');
    const after = need(record.after, 'the state after the daemon upgrade');
    expect(need(before.serve, 'serve before').release === 'old', 'serve was not the old release before the upgrade');
    expect(need(after.serve, 'serve after').release === 'new', 'serve is not the new release after the upgrade');
    expect(!sameProcess(before.serve, after.serve), 'serve is the same process after the upgrade');
    const baseline = need(need(before.sample, 'the first sample').task, 'the task before the upgrade');
    const executorBefore = need(before.executor, 'the executor before the upgrade');
    const samples = need(record.samples, 'the samples');
    expect(samples.length > 0, 'no samples were taken while serve was replaced');
    expect(samples.some(sample => sample.serve !== 'active'), 'no sample saw serve stopped');
    // A contradiction in any sample fails; an unreadable task list only
    // leaves its sample unknown.
    const unread = [];
    for (const sample of samples) {
      expect(sample.executor && sameProcess(sample.executor, executorBefore), `the host executor changed at ${sample.at}`);
      if (sample.task_read === 'error') { unread.push(sample.at); continue; }
      expect(sample.task && sample.task.id === baseline.id && sameProcess(sample.task, baseline),
        `the task changed or vanished at ${sample.at}`);
    }
    need(unread.length ? null : true, `a readable containerd task list at ${unread.join(', ')}`);
    return `${samples.length} samples kept task PID ${baseline.pid}`;
  });
  check('daemon.isolation', () => {
    const record = need(dt, FILES.daemonTransition);
    const before = need(record.before, 'the state before the daemon upgrade');
    const after = need(record.after, 'the state after the daemon upgrade');
    const samples = need(record.samples, 'the samples');
    for (const role of ['containerd', 'mesh']) {
      const first = need(before[role], `${role} before the upgrade`);
      expect(first.active === true, `${first.unit} was not running before the upgrade`);
      need(first.pid, `the ${role} PID`);
      need(first.start_ticks, `the ${role} start time`);
      expect(sameProcess(need(after[role], `${role} after the upgrade`), first), `${first.unit} changed through the daemon upgrade`);
      for (const sample of samples) {
        need(role in sample ? true : null, `${role} in the sample at ${sample.at}`);
        expect(sample[role] && sameProcess(sample[role], first), `${first.unit} changed or stopped at ${sample.at}`);
      }
      const phase1 = need(need(need(rc1, FILES.rc1)[role], `${role} in phase 1`).pid, `the ${role} PID in phase 1`);
      const phase2 = need(need(daemon, FILES.daemon)[role], `${role} in phase 2`);
      expect(sameProcess(phase2, rc1[role]) && phase2.pid === phase1, `${first.unit} is another process in phase 2`);
    }
    return `containerd and the mesh worker kept their processes through ${samples.length} samples`;
  });
  check('daemon.releases', () => {
    const snapshot = need(daemon, FILES.daemon);
    const serve = runningProcess(snapshot, 'serve', 'new');
    const executorUnit = runningProcess(snapshot, 'executor', 'old');
    const baseline = runningProcess(need(rc1, FILES.rc1), 'executor', 'old');
    expect(sameProcess(executorUnit, baseline) && executorUnit.exe_sha256 === baseline.exe_sha256,
      'the host executor is not the same 0.10.0-rc.1 process');
    expect(!sameProcess(serve, need(rc1.serve, 'serve in phase 1')), 'serve was not restarted');
    const after = need(need(dt, FILES.daemonTransition).after, 'the state after the daemon upgrade').serve;
    expect(sameProcess(serve, need(after, 'serve after the upgrade')), 'serve restarted again after the upgrade step');
  });
  check('daemon.task_identity', () => {
    const before = task(need(rc1, FILES.rc1), 'cnv', 'cnv');
    const current = task(need(daemon, FILES.daemon), 'cnv', 'cnv');
    for (const field of ['id', 'pid', 'start_ticks', 'cgroup', 'address']) {
      expect(current[field] === before[field], `the task ${field} changed through the daemon-only upgrade`);
    }
    return `task ${current.id.slice(0, 16)}… PID ${current.pid}`;
  });
  check('daemon.service', () => {
    sameService(need(rc1, FILES.rc1), need(daemon, FILES.daemon));
    expect(soleReady(daemon) === soleReady(rc1), 'the ready permit changed through the daemon-only upgrade');
  });
  check('daemon.dns_cnv', () => resolves(need(need(daemon, FILES.daemon).task, 'the running task'), 'cnv'));
  check('daemon.gate', () => {
    expect(need(need(daemon, FILES.daemon).local_status, 'the local status').gate === 'open', 'the mesh gate is not open');
  });
  check('daemon.journal', () => envelope(need(daemon, FILES.daemon), 'CNVREPL4'));

  // Phase 3: executor restarted on the new binary.
  check('executor.transition', () => {
    const record = need(et, FILES.executorTransition);
    const before = need(record.before, 'the state before the executor restart');
    const after = need(record.after, 'the state after the executor restart');
    expect(need(before.executor, 'the executor before').release === 'old', 'the executor was not the old release');
    expect(need(after.executor, 'the executor after').release === 'new', 'the executor is not the new release');
    expect(!sameProcess(before.executor, after.executor), 'the executor is the same process');
    expect(sameProcess(need(before.serve, 'serve before'), need(after.serve, 'serve after')) &&
      after.serve.release === 'new', 'serve changed during the executor restart');
    expect(before.permit === soleReady(need(daemon, FILES.daemon)), 'the restart started from another permit');
  });
  check('executor.fence', () => {
    const old = soleReady(need(rc1, FILES.rc1));
    const record = need(et, FILES.executorTransition);
    const seen = need(record.samples, 'the samples').flatMap(sample => observedFor(sample.observed, old));
    const final = observedFor(need(executor, FILES.executor).service?.observed, old);
    const polled = [...seen, ...final];
    const [original] = observedFor(rc1.service.observed, old);
    const replica = need(original.replica, 'the RC1 replica');
    const generation = need(rc1.service.generation, 'the RC1 generation');
    expect(original.generation === generation, 'the old permit belongs to another generation');
    for (const entry of polled) {
      expect(entry.generation === generation && entry.replica === replica,
        `a poll observed permit ${old} on another replica or generation`);
    }
    const watched = watchedFor(record.watch, rc1, old);
    const all = [...polled, ...watched];
    expect(!all.some(entry => entry.stopEvidence === 'exit_confirmed'), `control committed an exit for permit ${old}`);
    const baseline = need(original.exits, 'the RC1 exit count');
    expect(Number.isSafeInteger(baseline) && baseline >= 0, 'the RC1 exit count is invalid');
    // Missing counts cannot show that the old task was contained without
    // counting an exit. A contradictory count in either source still fails.
    for (const entry of all) {
      if (entry.exits != null) {
        expect(entry.exits === baseline, `the exit count changed for permit ${old}`);
      }
    }
    need(all.every(entry => entry.exits != null) || null, `the exit count for permit ${old} in every observation`);
    // Missing historical changes might contradict a poll. Only older receipts
    // that did not attempt a watch can stand on their polls alone.
    if (record.watch !== undefined) {
      need(record.watch.end === 'checkpoint' || null, 'a completed watch through the checkpoint');
    }
    const fenced = entry => entry.state === 'stopped' && entry.stopEvidence === 'absence_confirmed';
    if (polled.some(fenced)) return `permit ${old} stopped with absence_confirmed, seen by a poll`;
    need(watched.some(fenced) || null, `a stopped absence_confirmed observation of permit ${old}`);
    return `permit ${old} stopped with absence_confirmed, in a committed change read from the watch`;
  });
  check('executor.replacement', () => {
    const snapshot = need(executor, FILES.executor);
    sameService(need(rc1, FILES.rc1), snapshot);
    const old = soleReady(rc1);
    const permit = soleReady(snapshot);
    expect(permit !== old, 'the old permit is still the ready one');
    const entry = snapshot.service.observed.find(item => item.permitId === permit);
    expect(entry.replica === observedFor(rc1.service.observed, old)[0].replica, 'the new permit serves another replica');
    expect(entry.exits === 0, `the new permit counted ${entry.exits} exits`);
    expect(need(snapshot.queue_permits, 'the executor queue').includes(permit), `the executor queue lacks permit ${permit}`);
    return `permit ${old} replaced by ${permit}`;
  });
  check('executor.old_task_gone', () => {
    const before = task(need(daemon, FILES.daemon), 'cnv', 'cnv');
    const snapshot = need(executor, FILES.executor);
    const current = task(snapshot, 'cvl', 'cvl');
    expect(current.id !== before.id && !sameProcess(current, before), 'the old task is still the running one');
    const tasks = need(need(snapshot.inventory, 'the containerd inventory').tasks, 'the task inventory');
    expect(!tasks.some(item => item.id === before.id), `the old task ${before.id} is still listed`);
    expect(!need(snapshot.inventory.member_cgroups, 'the member cgroups').some(path => path.endsWith('/' + before.id)),
      'the old member cgroup remains');
    noObjects(snapshot, 'cnv');
  });
  check('executor.dns_cvl_and_cnv', () => {
    const current = need(need(executor, FILES.executor).task, 'the running task');
    resolves(current, 'cvl');
    resolves(current, 'cnv');
  });
  check('executor.releases', () => {
    const snapshot = need(executor, FILES.executor);
    runningProcess(snapshot, 'executor', 'new');
    const serve = runningProcess(snapshot, 'serve', 'new');
    expect(sameProcess(serve, runningProcess(need(daemon, FILES.daemon), 'serve', 'new')),
      'serve restarted after the daemon upgrade');
    expect(need(snapshot.local_status, 'the local status').gate === 'open', 'the mesh gate is not open');
  });
  check('executor.journal', () => envelope(need(executor, FILES.executor), 'CNVREPL5'));

  // HTTP is diagnostic: it is graded only once phase 1 showed the image serves.
  check('http', () => {
    const baseline = need(need(rc1, FILES.rc1).task, 'the running task').http;
    if (baseline !== 'ok') return 'not_shown';
    for (const [name, record] of [['daemon-upgraded', daemon], ['executor-restarted', executor]]) {
      expect(need(need(record, name).task, 'the running task').http === 'ok', `HTTP failed from the task in ${name}`);
    }
  });

  const statuses = new Set(checks.map(item => item.status));
  const verdict = statuses.has('fail') ? 'fail' : statuses.has('inconclusive') ? 'inconclusive' : 'pass';
  return {
    schema: SCHEMA,
    verdict,
    // What a pass shows about process continuity, stated so that no reader
    // takes the executor restart for an uninterrupted workload.
    continuity: {
      daemon_upgrade: 'the same task process (PID and start time) ran throughout',
      executor_restart: 'the old replica was fenced and replaced by a new task; no PID continuity is claimed',
    },
    checks,
  };
}

export function loadEvidence(directory) {
  const records = {};
  const texts = {};
  const problems = [];
  for (const [name, file] of Object.entries(FILES)) {
    const path = join(directory, file);
    if (!existsSync(path)) continue;
    const text = readFileSync(path, 'utf8');
    texts[name] = text;
    try {
      records[name] = JSON.parse(text);
    } catch {
      problems.push(`${file} is not JSON`);
    }
  }
  return { records, texts, problems };
}

export function gradeDirectory(directory) {
  const evidence = loadEvidence(directory);
  const result = grade(evidence);
  if (evidence.problems.length) {
    result.checks.unshift(...evidence.problems.map(detail => ({ id: 'evidence.parse', status: 'inconclusive', detail })));
    if (result.verdict === 'pass') result.verdict = 'inconclusive';
  }
  return result;
}

export const EXIT = Object.freeze({ pass: 0, fail: 1, usage: 2, inconclusive: 3 });

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  const [command, directory, ...rest] = process.argv.slice(2);
  if (command !== 'grade' || !directory || rest.length || !existsSync(directory)) {
    process.stderr.write('Usage: node tools/lab/service-upgrade.mjs grade EVIDENCE_DIRECTORY\n');
    process.exit(EXIT.usage);
  }
  const result = gradeDirectory(directory);
  process.stdout.write(JSON.stringify(result, null, 2) + '\n');
  process.exit(EXIT[result.verdict]);
}
