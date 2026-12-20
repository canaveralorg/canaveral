// In-process tests for tools/lab/service-probe-guest.sh. They load the
// client embedded in the guest script into this process and drive it with a
// virtual clock and fake transports; they start no process, open no socket
// and touch no file other than reading the script.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { test } from 'node:test';

const script = readFileSync(new URL('./service-probe-guest.sh', import.meta.url), 'utf8');
const begin = "  cat <<'CLIENT'\n";
const end = '\nCLIENT\n';
const clientStart = script.indexOf(begin) + begin.length;
const clientEnd = script.indexOf(end, clientStart);
const source = script.slice(clientStart, clientEnd);

function load(requireModule = createRequire(import.meta.url), runtime = process) {
  const module = { exports: {} };
  // eslint-disable-next-line no-new-func
  new Function('module', 'exports', 'require', 'process', source)(module, module.exports, requireModule, runtime);
  return module.exports;
}
const probe = load();

const SERVICE = '01234567-0123-4567-89ab-0123456789ab';
const TASK = `cvl-${'0123456789abcdef'.repeat(4)}`;
const NAMESPACE = `org-${'a'.repeat(32)}`;
const BOOT = '11111111-2222-4333-8444-555555555555';
const LOCAL = '10.81.0.10';
const REMOTE = '10.81.0.70';
const base = ['cvl-lab-c2', NAMESPACE, TASK, SERVICE, LOCAL, REMOTE, '0'];

const u16 = value => { const b = Buffer.alloc(2); b.writeUInt16BE(value); return b; };
const u32 = value => { const b = Buffer.alloc(4); b.writeUInt32BE(value); return b; };
const ipv4 = text => Buffer.from(text.split('.').map(Number));

function buildReply({ id = 7, rcode = 0, tc = false, qr = true, name, type = 1, qdcount = 1, answers = [] }) {
  const header = Buffer.alloc(12);
  header.writeUInt16BE(id, 0);
  header.writeUInt16BE((qr ? 0x8000 : 0) | (tc ? 0x0200 : 0) | 0x0100 | rcode, 2);
  header.writeUInt16BE(qdcount, 4);
  header.writeUInt16BE(answers.length, 6);
  const question = Buffer.concat([probe.encodeName(name), u16(type), u16(1)]);
  const records = answers.map(answer => Buffer.concat([Buffer.from([0xc0, 0x0c]), u16(answer.type ?? 1),
    u16(answer.class ?? 1), u32(answer.ttl ?? 0), u16(answer.data.length), answer.data]));
  return Buffer.concat([header, question, ...records]);
}

function reply(check, options = {}) {
  const buffer = buildReply({ name: check.name, type: probe.TYPES[check.type], ...options });
  return { kind: 'reply', reply: probe.decodeReply(buffer), elapsed_us: 150 };
}

function healthy(check) {
  if (check.kind === 'service' || check.kind === 'ordinal') {
    return reply(check, { answers: check.addresses.map(address => ({ data: ipv4(address) })) });
  }
  if (check.kind === 'empty') return reply(check);
  if (check.kind === 'absent') return reply(check, { rcode: 3 });
  return reply(check, { rcode: 2 });
}

const identity = probe.parseIdentity(['4242', '987654', '4026532999', `/canaveral/r-1/${TASK}`, '10.81.0.11',
  '10.81.0.1', 'cvl', BOOT, `${LOCAL},10.81.0.11`]);

// A virtual clock: sleeping jumps to the due time, and each sample costs
// cost(seq) nanoseconds, charged on its first transport call.
function fakeIo({ dns = healthy, http = () => ({ connected: true, head: Buffer.from('HTTP/1.0 200 OK\r\n'), bytes: 900 }),
  cost = () => 10_000_000n, alive = () => ({ alive: true }), stopAfter = Infinity } = {}) {
  let now = 0n;
  let seq = 0;
  let charged = false;
  const charge = () => { if (!charged) { charged = true; now += cost(seq); } };
  const io = {
    written: [],
    runtime: () => ({ node: 'test', uid: 65534, gid: 65534 }),
    clock: () => ({ boot_id: BOOT, boottime_ns: String(5_000_000_000n + now), realtime_ns: String(1_800_000_000_000_000_000n + now),
      monotonic_ns: String(now) }),
    monotonicNs: () => now,
    stopped: () => seq >= stopAfter,
    write: record => io.written.push(JSON.parse(JSON.stringify(record))),
    sleepUntil: async due => { if (due > now) now = due; },
    clientAlive: () => { seq += 1; charged = false; return alive(seq); },
    dns: async check => { charge(); return dns(check, seq); },
    http: async target => { charge(); return http(target, seq); },
  };
  return io;
}

test('service probe accepts only complete engine task names under both prefixes', () => {
  const withTask = task => base.map((arg, i) => (i === 2 ? task : arg));
  for (const prefix of ['cvl-', 'cnv-']) {
    const task = prefix + TASK.slice(4);
    assert.equal(probe.parsePlan(withTask(task)).task, task);
    for (const bad of [task.slice(0, -1), task + '0', prefix + 'client', prefix + 'f'.repeat(63) + 'g',
      prefix + 'A'.repeat(64), prefix + '/'.repeat(64), 'lab-' + TASK.slice(4)]) {
      assert.throws(() => probe.parsePlan(withTask(bad)), /TASK must be/);
    }
  }
});

test('service probe arguments accept the documented forms and refuse every malformed one', () => {
  const plan = probe.parsePlan(base);
  assert.equal(plan.samples, 1);
  assert.equal(plan.set, 'full');
  assert.equal(plan.uid, 65534);
  assert.equal(plan.local, 0);
  assert.equal(plan.socket, '/var/lib/canaveral-host/run/containerd.sock');
  const tuned = probe.parsePlan([...base.slice(0, 6), '1', '--samples', '400', '--interval-ms', '250', '--set', 'rapid',
    '--timeout-ms', '200', '--http', 'remote', '--http-path', '/hostname', '--uid', '1000', '--label', 'cut-40s',
    '--socket', '/run/x/containerd.sock', '--ctr', '/usr/local/bin/ctr']);
  assert.deepEqual([tuned.samples, tuned.interval_ms, tuned.set, tuned.timeout_ms, tuned.http, tuned.http_path, tuned.uid,
    tuned.label, tuned.local], [400, 250, 'rapid', 200, 'remote', '/hostname', 1000, 'cut-40s', 1]);
  assert.ok(Object.isFrozen(tuned));
  const replace = (index, value) => base.map((arg, i) => (i === index ? value : arg));
  for (const args of [
    base.slice(0, 6), [...base, 'extra'], replace(0, 'lima-c2'), replace(1, 'org-ABC'), replace(2, 'nginx'),
    // D125: a guest of the previous prefix, or a hostname rather than a guest name.
    replace(0, 'cnv-lab-c2'), replace(0, 'lima-cvl-lab-c2'),
    replace(3, SERVICE.toUpperCase()), replace(4, '8.8.8.8'), replace(5, '192.168.1.255'), replace(5, LOCAL),
    replace(4, '10.081.0.1'), replace(6, '2'), [...base, '--bogus', '1'], [...base, '--samples', '2', '--samples', '3'],
    [...base, '--samples'], [...base, '--samples', '0'], [...base, '--samples', '14401'], [...base, '--interval-ms', '99'],
    [...base, '--timeout-ms', '5001'], [...base, '--uid', '0'], [...base, '--set', 'all'], [...base, '--http', 'yes'],
    [...base, '--http-path', 'hostname'], [...base, '--http-path', '/a/../b'], [...base, '--http-path', '/a?b'],
    [...base, '--label', 'Cut'], [...base, '--socket', 'relative'], [...base, '--ctr', '/a/../ctr'],
  ]) {
    assert.throws(() => probe.parsePlan(args), probe.UsageError, JSON.stringify(args));
  }
});

test('service probe arguments keep the resolver below its query meter and bound the run', () => {
  assert.equal(probe.MAX_QUERIES_PER_SECOND, 24);
  assert.throws(() => probe.parsePlan([...base, '--samples', '10', '--interval-ms', '374']), /at least 375/);
  assert.equal(probe.parsePlan([...base, '--samples', '10', '--interval-ms', '375', '--timeout-ms', '375']).interval_ms, 375);
  assert.throws(() => probe.parsePlan([...base, '--set', 'rapid', '--samples', '10', '--interval-ms', '166']), /at least 167/);
  assert.equal(probe.parsePlan([...base, '--set', 'rapid', '--samples', '10', '--interval-ms', '167', '--timeout-ms', '150'])
    .interval_ms, 167);
  assert.throws(() => probe.parsePlan([...base, '--samples', '7201', '--interval-ms', '500', '--timeout-ms', '500']), /one hour/);
  assert.throws(() => probe.parsePlan([...base, '--samples', '2', '--interval-ms', '1000', '--timeout-ms', '1001']),
    /must not exceed --interval-ms/);
  assert.equal(probe.parsePlan([...base, '--interval-ms', '400', '--timeout-ms', '5000']).timeout_ms, 5000);
});

test('service probe asks only project-zone names: service, both ordinals, both zones, AAAA, a bad label and an unknown name', () => {
  const plan = probe.parsePlan(base);
  const list = probe.checks(plan);
  assert.deepEqual(list.map(check => [check.id, check.name, check.type, check.rcode, check.addresses]), [
    ['service.cvl', `svc-${SERVICE}.cvl`, 'A', 'NOERROR', [LOCAL, REMOTE]],
    ['service.cnv', `svc-${SERVICE}.cnv`, 'A', 'NOERROR', [LOCAL, REMOTE]],
    ['ordinal0.cvl', `svc-${SERVICE}-0.cvl`, 'A', 'NOERROR', [LOCAL]],
    ['ordinal1.cvl', `svc-${SERVICE}-1.cvl`, 'A', 'NOERROR', [REMOTE]],
    ['ordinal0.cnv', `svc-${SERVICE}-0.cnv`, 'A', 'NOERROR', [LOCAL]],
    ['ordinal1.cnv', `svc-${SERVICE}-1.cnv`, 'A', 'NOERROR', [REMOTE]],
    ['aaaa.cvl', `svc-${SERVICE}.cvl`, 'AAAA', 'NOERROR', []],
    ['bad-label.cvl', `svc-${SERVICE}-01.cvl`, 'A', 'NXDOMAIN', []],
    ['unknown.cvl', `svc-${SERVICE}-31.cvl`, 'A', 'SERVFAIL', []],
  ]);
  assert.ok(list.every(check => /\.(cvl|cnv)$/.test(check.name)));
  // With replica 1 local, the service answer still lists the local one first.
  const swapped = probe.checks(probe.parsePlan(base.map((arg, i) => (i === 6 ? '1' : arg))));
  assert.deepEqual(swapped[0].addresses, [REMOTE, LOCAL]);
  assert.deepEqual(swapped[2].addresses, [LOCAL]);
  const rapid = probe.checks(probe.parsePlan([...base, '--set', 'rapid']));
  assert.deepEqual(rapid.map(check => check.id), ['service.cvl', 'service.cnv', 'ordinal0.cvl', 'ordinal1.cvl']);
  assert.deepEqual(probe.httpTargets(plan).map(target => [target.id, target.address, target.ordinal, target.path]),
    [['http.local', LOCAL, 0, '/'], ['http.remote', REMOTE, 1, '/']]);
  assert.deepEqual(probe.httpTargets(probe.parsePlan([...base, '--http', 'remote'])).map(target => target.id), ['http.remote']);
  assert.deepEqual(probe.httpTargets(probe.parsePlan([...base, '--http', 'none'])), []);
});

test('service probe identity fields are validated before the client runs', () => {
  assert.equal(identity.pid, 4242);
  assert.equal(identity.resolver, '10.81.0.1');
  assert.deepEqual(identity.host_task_addresses, [LOCAL, '10.81.0.11']);
  const good = ['4242', '987654', '4026532999', '-', '10.81.0.11', '10.81.0.1', '-', BOOT, '-'];
  assert.equal(probe.parseIdentity(good).cgroup, null);
  assert.equal(probe.parseIdentity(good).search, null);
  const replace = (index, value) => good.map((arg, i) => (i === index ? value : arg));
  for (const args of [good.slice(1), replace(0, '0'), replace(1, 'x'), replace(2, '0'), replace(3, 'relative'),
    replace(3, '/a b'), replace(4, '1.1.1.1'), replace(5, '9.9.9.9'), replace(6, 'cvl;rm'), replace(7, 'boot'),
    replace(8, 'nope')]) {
    assert.throws(() => probe.parseIdentity(args), probe.UsageError, JSON.stringify(args));
  }
});

test('service probe verifies the routed project gateway without a default route', () => {
  const net = { address: '10.128.0.11', resolver: '10.128.0.1' };
  const endpoints = { address0: '10.128.0.10', address1: '10.128.0.70' };
  const project = { dst: '10.128.0.0/20', gateway: net.resolver, dev: 'eth0' };
  const connected = { dst: '10.128.0.0/26', dev: 'eth0', protocol: 'kernel', scope: 'link' };
  const outbound = { dst: 'default', gateway: net.resolver, dev: 'eth0' };
  const valid = (routes, identity = net, plan = endpoints) =>
    probe.projectRoute(JSON.stringify(routes), identity, plan);
  assert.equal(valid([connected, project]), true);
  assert.equal(valid([project, connected], { address: '10.128.0.12', resolver: '10.128.0.3' }), false);
  assert.equal(valid([project], net, { ...endpoints, address1: '10.128.16.70' }), false);
  for (const bad of [[], [connected], [outbound], [project, outbound], [project, { ...project, gateway: '10.128.0.2' }],
    [{ ...project, dst: '10.128.16.0/20' }], {}, [null]]) {
    assert.equal(valid(bad), false, JSON.stringify(bad));
  }
  assert.equal(probe.projectRoute('invalid', net, endpoints), false);
  assert.match(shellCode(), /in_netns "\$pid" ip -j -4 route show\s/);
  assert.doesNotMatch(shellCode(), /route show default/);
});

test('service probe encodes a standard query and refuses malformed, looping or overlong replies', () => {
  const query = probe.encodeQuery(0x1234, 'Svc-A.cvl', 'AAAA');
  assert.equal(query.toString('hex'), `123401000001000000000000${'05737663 2d61 03 63766c 00'.replace(/ /g, '')}001c0001`);
  const check = { name: 'svc-a.cvl', type: 'A' };
  const decoded = probe.decodeReply(buildReply({ id: 9, name: 'svc-a.cvl', answers: [{ data: ipv4('10.1.2.3'), ttl: 0 }] }));
  assert.equal(decoded.question.name, 'svc-a.cvl');
  assert.deepEqual(decoded.answers, [{ name: 'svc-a.cvl', type: 1, class: 1, ttl: 0, address: '10.1.2.3' }]);
  assert.equal(probe.matchReply(decoded, check, 9), 'match');
  const loop = Buffer.concat([buildReply({ name: 'a.cvl', answers: [] }).subarray(0, 12), Buffer.from([0xc0, 0x0c]), u16(1), u16(1)]);
  assert.throws(() => probe.decodeReply(loop), probe.MalformedError);
  const full = buildReply({ name: 'a.cvl', answers: [{ data: ipv4('10.0.0.1') }] });
  assert.throws(() => probe.decodeReply(full.subarray(0, full.length - 2)), probe.MalformedError);
  assert.throws(() => probe.decodeReply(Buffer.alloc(11)), probe.MalformedError);
  assert.throws(() => probe.decodeReply(buildReply({ name: 'a.cvl', qdcount: 2 })), probe.MalformedError);
  assert.throws(() => probe.encodeName(`${'a'.repeat(64)}.cvl`), probe.MalformedError);
  assert.throws(() => probe.encodeName('a..cvl'), probe.MalformedError);
});

test('service probe matches replies by ID and question and ignores strays', () => {
  const check = { name: 'svc-a.cvl', type: 'A' };
  const ok = probe.decodeReply(buildReply({ id: 5, name: 'SVC-A.cvl' }));
  assert.equal(probe.matchReply(ok, check, 5), 'match');
  assert.equal(probe.matchReply(ok, check, 6), 'stray');
  assert.equal(probe.matchReply(probe.decodeReply(buildReply({ id: 5, name: 'svc-b.cvl' })), check, 5), 'mismatch');
  assert.equal(probe.matchReply(probe.decodeReply(buildReply({ id: 5, name: 'svc-a.cvl', type: 28 })), check, 5), 'mismatch');
  assert.equal(probe.matchReply(probe.decodeReply(buildReply({ id: 5, qr: false, name: 'svc-a.cvl' })), check, 5), 'mismatch');
});

test('service probe classifies local-first answers with TTL 0 and fails order, missing, extra and nonzero TTL', () => {
  const [service, , ordinal0] = probe.checks(probe.parsePlan(base));
  const pass = probe.classify(service, healthy(service));
  assert.equal(pass.verdict, 'pass');
  assert.equal(pass.status, 'NOERROR');
  assert.deepEqual(pass.answers, [{ address: LOCAL, ttl: 0 }, { address: REMOTE, ttl: 0 }]);
  const with_ = answers => probe.classify(service, reply(service, { answers }));
  assert.deepEqual(with_([{ data: ipv4(REMOTE) }, { data: ipv4(LOCAL) }]).reasons, ['remote_first']);
  assert.deepEqual(with_([{ data: ipv4(LOCAL) }]).reasons, ['missing_remote']);
  assert.deepEqual(with_([{ data: ipv4(REMOTE) }]).reasons, ['missing_local']);
  assert.deepEqual(with_([{ data: ipv4(LOCAL) }, { data: ipv4(REMOTE) }, { data: ipv4('10.81.0.99') }]).reasons,
    ['unexpected_address']);
  assert.deepEqual(with_([{ data: ipv4(LOCAL), ttl: 5 }, { data: ipv4(REMOTE) }]).reasons, ['ttl_nonzero']);
  assert.deepEqual(with_([{ data: ipv4(LOCAL) }, { data: ipv4(LOCAL) }, { data: ipv4(REMOTE) }]).reasons, ['duplicate_address']);
  assert.deepEqual(probe.classify(ordinal0, reply(ordinal0, { answers: [{ data: ipv4(REMOTE) }] })).reasons,
    ['missing_address', 'unexpected_address']);
  const many = Array.from({ length: 12 }, (_, i) => ({ data: ipv4(`10.81.1.${i + 1}`) }));
  const capped = with_(many);
  assert.equal(capped.answers.length, probe.ANSWER_CAP);
  assert.equal(capped.answer_count, 12);
  assert.ok(capped.answers.every(answer => Object.keys(answer).join() === 'address,ttl'), 'answer owner names are not recorded');
  assert.ok(probe.classify(service, reply(service, { tc: true, answers: [{ data: ipv4(LOCAL) }, { data: ipv4(REMOTE) }] }))
    .reasons.includes('truncated'));
});

test('service probe tells NXDOMAIN of a bad label, SERVFAIL, an empty AAAA, an unknown rcode and transport failures apart', () => {
  const list = probe.checks(probe.parsePlan(base));
  const byId = Object.fromEntries(list.map(check => [check.id, check]));
  for (const check of list) assert.equal(probe.classify(check, healthy(check)).verdict, 'pass', check.id);
  const aaaa = byId['aaaa.cvl'];
  const aaaaAnswer = probe.classify(aaaa, reply(aaaa, { answers: [{ type: 28, data: Buffer.alloc(16, 1) }] }));
  assert.deepEqual([aaaaAnswer.verdict, aaaaAnswer.reasons, aaaaAnswer.answers[0].address],
    ['fail', ['unexpected_records'], '101:101:101:101:101:101:101:101']);
  const bad = byId['bad-label.cvl'];
  assert.deepEqual(probe.classify(bad, reply(bad, { rcode: 2 })).reasons, ['status']);
  assert.equal(probe.classify(bad, reply(bad, { rcode: 2 })).status, 'SERVFAIL');
  const unknown = byId['unknown.cvl'];
  const nx = probe.classify(unknown, reply(unknown, { rcode: 3 }));
  assert.deepEqual([nx.status, nx.verdict], ['NXDOMAIN', 'fail']);
  const odd = probe.classify(unknown, reply(unknown, { rcode: 9 }));
  assert.deepEqual([odd.status, odd.rcode, odd.reasons], ['RCODE9', 9, ['status']]);
  const refused = probe.classify(unknown, reply(unknown, { rcode: 5 }));
  assert.equal(refused.status, 'REFUSED');
  const service = byId['service.cvl'];
  assert.deepEqual(probe.classify(service, reply(service, { rcode: 2 })).reasons, ['status']);
  assert.deepEqual(probe.classify(service, { kind: 'timeout', elapsed_us: 1000000, strays: 2 }),
    { id: 'service.cvl', name: service.name, type: 'A', expect: 'NOERROR', status: 'timeout', answers: [], answer_count: 0,
      other_records: 0, verdict: 'fail', reasons: ['timeout'], elapsed_us: 1000000, strays: 2 });
  const unreachable = probe.classify(service, { kind: 'error', code: 'ECONNREFUSED' });
  assert.deepEqual([unreachable.status, unreachable.error_code, unreachable.reasons], ['unreachable', 'ECONNREFUSED', ['unreachable']]);
  assert.equal(probe.classify(service, { kind: 'error', code: 'EPERM' }).status, 'error');
  assert.equal(probe.classify(service, { kind: 'malformed' }).status, 'malformed');
});

test('service probe HTTP records keep the status code and byte count and never a body or header', () => {
  const [local, remote] = probe.httpTargets(probe.parsePlan([...base, '--http-path', '/hostname']));
  const request = probe.httpRequest(remote).toString('latin1');
  assert.equal(request, `GET /hostname HTTP/1.0\r\nHost: ${REMOTE}:8080\r\nUser-Agent: canaveral-lab-service-probe\r\n` +
    'Accept: */*\r\nConnection: close\r\n\r\n');
  const head = Buffer.from('HTTP/1.0 200 OK\r\nSet-Cookie: session=secret-token\r\n\r\nroot:x:0:0:BODY-TEXT');
  const ok = probe.httpRecord(remote, { connected: true, head, bytes: 900, connect_us: 400, first_byte_us: 900, elapsed_us: 1200 });
  assert.deepEqual([ok.outcome, ok.status_code, ok.bytes, ok.verdict, ok.role, ok.ordinal], ['response', 200, 900, 'pass', 'remote', 1]);
  const text = JSON.stringify(ok);
  for (const secret of ['secret-token', 'Set-Cookie', 'BODY-TEXT', 'root:x', 'OK']) assert.ok(!text.includes(secret), secret);
  const cases = [
    [{ connected: true, head: Buffer.from('HTTP/1.1 404 Not Found\r\n'), bytes: 30 }, 'response', ['status']],
    [{ error_code: 'ECONNREFUSED' }, 'refused', ['refused']],
    [{ error_code: 'EHOSTUNREACH' }, 'unreachable', ['unreachable']],
    [{ timed_out: true }, 'timeout', ['timeout']],
    [{ connected: true, timed_out: true }, 'timeout_after_connect', ['timeout_after_connect']],
    [{ connected: true, error_code: 'ECONNRESET' }, 'reset', ['reset']],
    [{ connected: true, head: Buffer.from('SSH-2.0-x\r\n'), bytes: 11 }, 'malformed', ['malformed']],
    [{ connected: true, head: Buffer.from('HTTP/1.0 200'), bytes: 12 }, 'malformed', ['malformed']],
  ];
  for (const [result, outcome, reasons] of cases) {
    const record = probe.httpRecord(local, result);
    assert.deepEqual([record.outcome, record.reasons, record.verdict], [outcome, reasons, 'fail'], JSON.stringify(result));
  }
  assert.equal(probe.httpRecord(local, { bytes: 10 ** 9, capped: true, head: Buffer.from('HTTP/1.0 200 OK\r\n') }).bytes,
    probe.HTTP_BYTE_CAP);
  assert.equal(probe.parseStatusLine(Buffer.from('HTTP/2 200\r\n')), null);
});

test('service probe reads the start time from /proc stat text with spaces and parentheses in the name', () => {
  const fields = Array.from({ length: 50 }, (_, i) => String(i + 3));
  fields[19] = '987654';
  assert.equal(probe.startTicksFromStat(`4242 (we(i)rd name) ${fields.join(' ')}`), '987654');
  assert.equal(probe.startTicksFromStat('4242 no-paren'), null);
  assert.equal(probe.startTicksFromStat('4242 (x) S 1 2'), null);
});

test('service probe samples on a fixed schedule, skips overrun slots and summarises the longest failed run', async () => {
  const plan = probe.parsePlan([...base, '--set', 'rapid', '--samples', '10', '--interval-ms', '200', '--timeout-ms', '150',
    '--http', 'remote', '--label', 'cut-10s']);
  const cut = seq => seq >= 3 && seq <= 5;
  const io = fakeIo({
    cost: seq => (seq === 6 ? 450_000_000n : 10_000_000n),
    dns: (check, seq) => {
      if (!cut(seq)) return healthy(check);
      if (check.id.startsWith('service')) return reply(check, { answers: [{ data: ipv4(LOCAL) }] });
      if (check.id === 'ordinal1.cvl') return reply(check, { rcode: 2 });
      return healthy(check);
    },
    http: (target, seq) => (cut(seq) ? { timed_out: true } : { connected: true, head: Buffer.from('HTTP/1.0 200 OK\r\n'), bytes: 900 }),
  });
  const code = await probe.runProbe(plan, identity, io);
  assert.equal(code, 1);
  const [start, ...rest] = io.written;
  const summary = rest.pop();
  assert.equal(start.kind, 'start');
  assert.equal(start.locality_matches, true);
  assert.deepEqual(start.ordinals.map(entry => [entry.ordinal, entry.declared_local, entry.seen_on_host]), [[0, true, true], [1, false, false]]);
  assert.equal(start.client.task, TASK);
  assert.deepEqual(rest.map(record => [record.seq, record.slot, record.verdict]), [
    [1, 0, 'pass'], [2, 1, 'pass'], [3, 2, 'fail'], [4, 3, 'fail'], [5, 4, 'fail'], [6, 5, 'pass'], [7, 8, 'pass'], [8, 9, 'pass'],
  ]);
  assert.deepEqual(rest.map(record => record.monotonic_ns), ['0', '200000000', '400000000', '600000000', '800000000', '1000000000',
    '1600000000', '1800000000']);
  assert.deepEqual(rest[2].failed, ['service.cvl', 'service.cnv', 'ordinal1.cvl', 'http.remote']);
  for (const record of rest) {
    assert.match(record.boottime_ns, /^[0-9]+$/);
    assert.match(record.realtime_ns, /^[0-9]+$/);
    assert.equal(record.boot_id, BOOT);
  }
  assert.deepEqual([summary.kind, summary.verdict, summary.slots, summary.samples, summary.slots_skipped, summary.samples_failed],
    ['summary', 'fail', 10, 8, 2, 3]);
  assert.deepEqual(summary.longest_failed_run, { samples: 3, start_boottime_ns: '5400000000', end_boottime_ns: '5800000000',
    start_realtime_ns: '1800000000400000000', end_realtime_ns: '1800000000800000000' });
  assert.deepEqual(summary.checks['ordinal1.cvl'].statuses, { NOERROR: 5, SERVFAIL: 3 });
  assert.deepEqual(summary.checks['http.remote'].statuses, { response: 5, timeout: 3 });
  assert.equal(summary.checks['service.cvl'].longest_failure_run, 3);
  assert.equal(summary.checks['ordinal0.cvl'].fail, 0);
  assert.ok(io.written.every(record => JSON.stringify(record).length < 8192), 'every record is bounded');
});

test('service probe passes a single healthy iteration with every full check and exits 0', async () => {
  const io = fakeIo();
  assert.equal(await probe.runProbe(probe.parsePlan(base), identity, io), 0);
  assert.deepEqual(io.written.map(record => record.kind), ['start', 'sample', 'summary']);
  assert.equal(io.written[1].dns.length, 9);
  assert.equal(io.written[1].http.length, 2);
  assert.equal(io.written[2].verdict, 'pass');
  assert.equal(probe.exitCode(io.written[2]), 0);
});

test('service probe handles a failed or late UDP connect after the task loses its network', async () => {
  const check = probe.checks(probe.parsePlan(base))[0];
  for (const stage of ['connect', 'send', 'timeout', 'open']) {
    let connecting;
    let sends = 0;
    let closes = 0;
    const failure = Object.assign(new Error('no route'), { code: 'ENETUNREACH' });
    const socket = {
      on() {},
      connect(port, address, cb) {
        assert.equal(port, 53);
        assert.equal(address, '10.81.0.1');
        if (stage === 'open') throw failure;
        connecting = cb;
      },
      send() { sends += 1; throw failure; },
      close() { closes += 1; },
    };
    const fake = load(name => {
      if (name === 'node:dgram') return { createSocket: () => socket };
      if (name === 'node:fs') return { readFileSync: () => BOOT };
      return createRequire(import.meta.url)(name);
    }, { argv: [], hrtime: process.hrtime, stdout: { on() {} }, on() {} });
    const io = fake.systemIo({ timeout_ms: stage === 'timeout' ? 1 : 100 }, { resolver: '10.81.0.1' });
    const pending = io.dns(check);
    if (stage === 'timeout') await pending;
    if (connecting) connecting(stage === 'connect' ? failure : undefined);
    const result = await pending;
    assert.equal(result.kind, stage === 'timeout' ? 'timeout' : 'error');
    if (stage !== 'timeout') assert.equal(result.code, failure.code);
    assert.equal(sends, stage === 'send' ? 1 : 0);
    assert.equal(closes, 1);
  }
});

test('service probe records a gone or replaced client and an interruption, and still writes the summary', async () => {
  const plan = probe.parsePlan([...base, '--samples', '5', '--interval-ms', '400', '--timeout-ms', '300']);
  const gone = fakeIo({ alive: seq => (seq === 2 ? { alive: false, reason: 'gone' } : { alive: true }), stopAfter: 3 });
  assert.equal(await probe.runProbe(plan, identity, gone), 1);
  const summary = gone.written.at(-1);
  assert.deepEqual(gone.written[2].failed, ['client']);
  assert.deepEqual(gone.written[2].client, { alive: false, reason: 'gone' });
  assert.deepEqual([summary.kind, summary.verdict, summary.interrupted, summary.samples, summary.client_gone_samples],
    ['summary', 'fail', true, 3, 1]);
  const stopped = fakeIo({ stopAfter: 2 });
  assert.equal(await probe.runProbe(plan, identity, stopped), 3);
  assert.deepEqual([stopped.written.at(-1).verdict, stopped.written.at(-1).samples], ['incomplete', 2]);
  const broken = fakeIo();
  let calls = 0;
  const clock = broken.clock;
  broken.clock = () => { calls += 1; if (calls === 3) throw Object.assign(new Error('x'), { code: 'EIO' }); return clock(); };
  assert.equal(await probe.runProbe(plan, identity, broken), 1);
  assert.deepEqual([broken.written.at(-1).verdict, broken.written.at(-1).aborted], ['fail', 'EIO']);
  const blind = fakeIo();
  blind.clock = () => { throw Object.assign(new Error('x'), { code: 'ENOENT' }); };
  assert.equal(await probe.runProbe(plan, identity, blind), 1);
  assert.deepEqual([blind.written[0].kind, blind.written[0].clock_error], ['start', 'ENOENT']);
  assert.deepEqual([blind.written.at(-1).kind, blind.written.at(-1).aborted, blind.written.at(-1).clock_error],
    ['summary', 'ENOENT', 'ENOENT']);
  const failing = fakeIo({ dns: () => { throw Object.assign(new Error('x'), { code: 'EMFILE' }); } });
  assert.equal(await probe.runProbe(probe.parsePlan(base), identity, failing), 1);
  assert.equal(failing.written[1].dns[0].error_code, 'EMFILE');
});

// The guest script outside the embedded client, without comments or help.
function shellCode() {
  const outside = script.slice(0, clientStart) + script.slice(clientEnd);
  const help = outside.indexOf("<<'HELP'\n");
  const helpEnd = outside.indexOf('\nHELP\n', help);
  return (outside.slice(0, help) + outside.slice(helpEnd + 6)).split('\n').filter(line => !/^\s*#/.test(line)).join('\n');
}

test('service probe guest script stays read-only: no writes, signals, units, rules, sysctls or child processes in the client', () => {
  const shell = shellCode();
  const forbidden = /\b(kill|pkill|killall|rm|rmdir|mkdir|mv|cp|ln|tee|touch|chmod|chown|mount|umount|sysctl|systemctl|systemd-run|nft|iptables|ip6tables|conntrack|modprobe|truncate|dd|install|ethtool|tc)\b/;
  shell.split('\n').forEach((line, index) => assert.doesNotMatch(line, forbidden, `line ${index + 1}: ${line}`));
  assert.doesNotMatch(shell, /\bip\b[^\n]*\b(add|del|delete|set|flush|replace|change|exec)\b/);
  // Redirections go only to standard error or /dev/null; quoted awk programs are not redirections.
  const unquoted = shell.replace(/'[^'\n]*'/g, "''");
  for (const match of unquoted.matchAll(/(?<![<>=!-])>(?!&2|\/dev\/null|>)/g)) {
    assert.fail(`file redirection near: ${unquoted.slice(Math.max(0, match.index - 40), match.index + 20)}`);
  }
  const ctrLines = shell.split('\n').filter(line => line.includes('"$ctr"') && !line.includes('-x $ctr'));
  assert.equal(ctrLines.length, 1);
  assert.match(ctrLines[0], /--namespace "\$namespace" tasks list/);
  assert.equal(shell.match(/\bexec\b/g).length, 1);
  for (const pattern of [/child_process/, /writeFile|appendFile|createWriteStream|unlink|rename|mkdir|chmod|chown|symlink/,
    /process\.kill/, /require\('node:https?'\)/, /\bspawn\b|\bexecFile\b/]) {
    assert.doesNotMatch(source, pattern);
  }
  assert.deepEqual([...source.matchAll(/\b(?:net\.connect|socket\.connect)\(([^)]*)/g)].map(match => match[1].trim()),
    ['DNS_PORT, identity.resolver, connected', '{ host: target.address, port: HTTP_PORT, family: 4 }']);
});

test('service probe guest script guards the guest before reading the task and runs the client unprivileged in the task namespace', () => {
  const shell = shellCode();
  const mainBody = shell.slice(shell.indexOf('\nmain() {'));
  const order = ['guard\n', "$check_mode", 'tasks list', 'host_netns_inodes', 'exec nsenter'];
  const positions = order.map(token => mainBody.indexOf(token));
  assert.ok(positions.every(position => position > 0), JSON.stringify(positions));
  assert.deepEqual([...positions].sort((a, b) => a - b), positions);
  const guard = shell.slice(shell.indexOf('\nguard() {'), shell.indexOf('\nnetns_inode() {'));
  for (const token of ['$EUID == 0', 'aarch64', "'%u %a'", "'0 600'", 'systemd-detect-virt --vm', '"lima-$guest"']) {
    assert.ok(guard.includes(token), token);
  }
  // D125: the guard admits only cvl-lab- guests, first, like the client.
  assert.ok(guard.trimStart().startsWith('guard() {\n  local virt hostname\n  [[ $guest =~ ^cvl-lab-[a-z0-9]([a-z0-9-]{0,22}[a-z0-9])?$ ]] ||'));
  assert.doesNotMatch(shell, /\^cnv-lab-/);
  assert.match(mainBody, /exec nsenter --target "\$pid" --net -- \\\n\s+setpriv --reuid="\$uid" --regid="\$uid" --clear-groups --inh-caps=-all --bounding-set=-all --no-new-privs -- \\\n\s+env -i LC_ALL=C "\$node" -e "\$client" "\$run_mode"/);
  assert.match(mainBody, /setpriv --reuid="\$parse_uid" --regid="\$parse_uid" --clear-groups --no-new-privs/);
  assert.ok(script.trimEnd().endsWith('main "$@" </dev/null'));
  // The client refuses to sample unless it is in the verified namespace and unprivileged.
  assert.match(source, /ownNetnsInode\(\) !== identity\.netns_inode/);
  assert.match(source, /process\.getuid\(\) === 0 \|\| process\.getuid\(\) !== plan\.uid/);
  assert.deepEqual(probe.refusal('namespace', 'x', { boot_id: BOOT }),
    { kind: 'refused', schema: probe.SCHEMA, stage: 'namespace', reason: 'x', boot_id: BOOT });
});
