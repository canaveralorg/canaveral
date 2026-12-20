#!/bin/bash
# Streamed as root into one Linux ARM64 cluster lab guest by
# `tools/lab/lab run GUEST --root -- bash -s -- ARG... < tools/lab/service-probe-guest.sh`.
# See tools/lab/service-probe.md. It probes one two-replica Canaveral service
# across hosts from inside a named client task's network namespace, without
# changing the guest: it reads the disposable guest marker, the private
# containerd task list, /proc and the task's network namespace, and then runs
# the embedded DNS and HTTP client in that namespace as an unprivileged user.
# It writes no file, changes no unit, address, route, rule, sysctl or process,
# and signals nothing. Every result, a refusal included, is one JSON line on
# standard output.
#
# The whole script is one function called on the last line, with standard
# input from /dev/null: bash parses all of it before anything runs, so a
# truncated stream runs nothing and no child reads the rest of the script.
set -euo pipefail
export LC_ALL=C
export PATH=/usr/sbin:/usr/bin:/sbin:/bin
umask 077

schema=canaveral-lab-service-probe/v1
marker=/etc/canaveral-lab-guest
node=/opt/canaveral-lab/bin/node
proc=/proc
netns_dir=/run/netns
check_mode=canaveral-service-probe:check
run_mode=canaveral-service-probe:run
# The account that parses the arguments; the run uses --uid (default the same).
parse_uid=65534
cmd_timeout=10
max_tasks=64
uuid_re='^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'

usage() {
  cat >&2 <<'HELP'
Usage: tools/lab/lab run GUEST --root -- bash -s -- \
         GUEST NAMESPACE TASK SERVICE ADDRESS0 ADDRESS1 LOCAL [OPTION VALUE]... \
         < tools/lab/service-probe-guest.sh

  GUEST       the cvl-lab-* guest the command runs in (checked against its hostname)
  NAMESPACE   the organisation's containerd namespace, org-<32 hex>
  TASK        the client's running containerd task ID, cvl-... or cnv-...
  SERVICE     the service UUID
  ADDRESS0/1  the private IPv4 addresses of replicas 0 and 1
  LOCAL       0 or 1: the replica on this guest

  --samples N        planned samples, 1-14400 (default 1)
  --interval-ms N    sample period, 100-60000 (default 1000)
  --set full|rapid   the DNS checks per sample (default full)
  --timeout-ms N     per DNS query and HTTP fetch, 100-5000 (default 1000)
  --http both|remote|none   which replicas to fetch on TCP 8080 (default both)
  --http-path PATH   the path fetched (default /)
  --uid N            the unprivileged client account, 1-65534 (default 65534)
  --label TEXT       a run label, [a-z0-9-] (default probe)
  --socket PATH      the private containerd socket
  --ctr PATH         the ctr binary

Exit 0 every sample passed, 1 a check failed, 2 usage, 3 incomplete, 4 refused.
HELP
}

# Boot ID, CLOCK_BOOTTIME in the 10 ms steps of /proc/uptime, and the wall
# clock, as JSON members.
stamps() {
  local boot=unknown up=0 realtime
  read -r boot < "$proc/sys/kernel/random/boot_id" || boot=unknown
  [[ $boot =~ $uuid_re ]] || boot=unknown
  read -r up _ < "$proc/uptime" || up=0
  if [[ $up =~ ^([0-9]{1,10})\.([0-9]{2})$ ]]; then
    up="$((10#${BASH_REMATCH[1]}))${BASH_REMATCH[2]}0000000"
  else
    up=null
  fi
  realtime=$(date +%s%N)
  [[ $realtime =~ ^[0-9]{1,20}$ ]] || realtime=null
  printf '"boot_id":"%s","boottime_ns":"%s","realtime_ns":"%s"' "$boot" "$up" "$realtime"
}

# One JSON refusal line on standard output, the reason on standard error.
# Reasons are this script's own text, reduced to plain characters.
refuse() {
  local stage=$1 reason=$2 code=${3:-4}
  reason=${reason//[^A-Za-z0-9 ._:\/=-]/?}
  printf '{"kind":"refused","schema":"%s","stage":"%s","reason":"%s",%s}\n' \
    "$schema" "$stage" "$reason" "$(stamps)"
  printf 'service-probe: %s\n' "$reason" >&2
  exit "$code"
}

client_source() {
  cat <<'CLIENT'
'use strict';
// The service probe client. It runs inside the client task's network
// namespace as an unprivileged user, opens only UDP sockets to the task's own
// resolver and TCP connections to the two replica addresses on port 8080, and
// prints one bounded JSON record per sample. It never prints a reply body,
// a header or any other text the network sent.
const SCHEMA = 'canaveral-lab-service-probe/v1';
const MODE_CHECK = 'canaveral-service-probe:check';
const MODE_RUN = 'canaveral-service-probe:run';
const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const GUEST_RE = /^cvl-lab-[a-z0-9]([a-z0-9-]{0,22}[a-z0-9])?$/;
const NAMESPACE_RE = /^org-[0-9a-f]{32}$/;
// Execution::object uses the full lower-case SHA-256 digest after the prefix.
const TASK_RE = /^(cvl|cnv)-[0-9a-f]{64}$/;
const LABEL_RE = /^[a-z0-9][a-z0-9-]{0,31}$/;
const HTTP_PATH_RE = /^\/[A-Za-z0-9._~/-]{0,127}$/;
const ABSOLUTE_RE = /^\/[A-Za-z0-9._/-]{1,255}$/;
const DNS_PORT = 53;
const HTTP_PORT = 8080;
// The resolver drops a source's UDP queries above 32 a second (burst 32);
// stay well below it so the meter never causes a missing answer.
const MAX_QUERIES_PER_SECOND = 24;
const MAX_SAMPLES = 14400;
const MAX_RUN_MS = 3600 * 1000;
const ANSWER_CAP = 8;
const HTTP_HEAD_CAP = 512;
const HTTP_BYTE_CAP = 65536;
const RCODES = ['NOERROR', 'FORMERR', 'SERVFAIL', 'NXDOMAIN', 'NOTIMP', 'REFUSED'];
const TYPES = { A: 1, AAAA: 28 };
const RAPID = new Set(['service.cvl', 'service.cnv', 'ordinal0.cvl', 'ordinal1.cvl']);
const OPTIONS = new Set(['samples', 'interval-ms', 'set', 'timeout-ms', 'http', 'http-path', 'uid', 'label',
  'socket', 'ctr']);

class UsageError extends Error {}
class MalformedError extends Error {}

function ipv4Octets(text) {
  const match = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/.exec(text);
  if (!match) return null;
  const parts = match.slice(1);
  if (parts.some(part => part.length > 1 && part[0] === '0')) return null;
  const octets = parts.map(Number);
  return octets.every(octet => octet <= 255) ? octets : null;
}

// Project ranges are private. A public address is refused, so the probe never
// sends a request towards the internet.
function isPrivateIPv4(text) {
  const o = ipv4Octets(text);
  if (!o || o[3] === 0 || o[3] === 255) return false;
  return o[0] === 10 || (o[0] === 172 && o[1] >= 16 && o[1] <= 31) || (o[0] === 192 && o[1] === 168);
}

// Match guest_routes in the Linux project network. Each routed task has a
// connected host slice and the project's /20 via its resolver. Enrolled
// tasks have no outbound egress and therefore no default route.
function projectRoute(encoded, identity, plan) {
  let routes;
  try { routes = JSON.parse(encoded); } catch { return false; }
  if (!Array.isArray(routes) || routes.some(route => !route || typeof route.dst !== 'string' || route.dst === 'default')) {
    return false;
  }
  const via = routes.filter(route => route.gateway !== undefined);
  if (via.length !== 1 || via[0].gateway !== identity.resolver) return false;
  return [identity.address, identity.resolver, plan.address0, plan.address1].every(address => {
    const octets = ipv4Octets(address);
    if (!octets) return false;
    const [a, b, c] = octets;
    return via[0].dst === `${a}.${b}.${c & 240}.0/20`;
  });
}

function integer(name, text, min, max) {
  if (!/^[1-9][0-9]{0,6}$/.test(text) || Number(text) < min || Number(text) > max) {
    throw new UsageError(`${name} must be an integer from ${min} to ${max}`);
  }
  return Number(text);
}

function parsePlan(args) {
  const plan = {
    samples: 1, interval_ms: 1000, set: 'full', timeout_ms: 1000, http: 'both', http_path: '/', uid: 65534,
    label: 'probe', socket: '/var/lib/canaveral-host/run/containerd.sock',
    ctr: '/opt/canaveral-container-runtime/bin/ctr',
  };
  const positional = [];
  const seen = new Set();
  for (let i = 0; i < args.length; i += 1) {
    const arg = String(args[i]);
    if (!arg.startsWith('--')) { positional.push(arg); continue; }
    const key = arg.slice(2);
    if (!OPTIONS.has(key)) throw new UsageError('unknown option');
    if (seen.has(key)) throw new UsageError(`--${key} given twice`);
    if (i + 1 >= args.length) throw new UsageError(`--${key} needs a value`);
    seen.add(key);
    const value = String(args[++i]);
    switch (key) {
      case 'samples': plan.samples = integer('--samples', value, 1, MAX_SAMPLES); break;
      case 'interval-ms': plan.interval_ms = integer('--interval-ms', value, 100, 60000); break;
      case 'timeout-ms': plan.timeout_ms = integer('--timeout-ms', value, 100, 5000); break;
      case 'uid': plan.uid = integer('--uid', value, 1, 65534); break;
      case 'set':
        if (value !== 'full' && value !== 'rapid') throw new UsageError('--set must be full or rapid');
        plan.set = value; break;
      case 'http':
        if (!['both', 'remote', 'none'].includes(value)) throw new UsageError('--http must be both, remote or none');
        plan.http = value; break;
      case 'http-path':
        if (!HTTP_PATH_RE.test(value) || value.includes('..')) throw new UsageError('--http-path must be a plain absolute path');
        plan.http_path = value; break;
      case 'label':
        if (!LABEL_RE.test(value)) throw new UsageError('--label must be 1-32 of [a-z0-9-]');
        plan.label = value; break;
      default:
        if (!ABSOLUTE_RE.test(value) || value.includes('..')) throw new UsageError(`--${key} must be a plain absolute path`);
        plan[key] = value;
    }
  }
  if (positional.length !== 7) {
    throw new UsageError('expected GUEST NAMESPACE TASK SERVICE ADDRESS0 ADDRESS1 LOCAL');
  }
  const [guest, namespace, task, service, address0, address1, local] = positional;
  if (!GUEST_RE.test(guest)) throw new UsageError('GUEST must be a cvl-lab-* guest name');
  if (!NAMESPACE_RE.test(namespace)) throw new UsageError('NAMESPACE must be org-<32 hex>');
  if (!TASK_RE.test(task)) throw new UsageError('TASK must be a cvl- or cnv- containerd task ID');
  if (!UUID_RE.test(service)) throw new UsageError('SERVICE must be a lower-case hyphenated UUID');
  if (!isPrivateIPv4(address0) || !isPrivateIPv4(address1)) {
    throw new UsageError('ADDRESS0 and ADDRESS1 must be private IPv4 host addresses');
  }
  if (address0 === address1) throw new UsageError('ADDRESS0 and ADDRESS1 must differ');
  if (local !== '0' && local !== '1') throw new UsageError('LOCAL must be 0 or 1');
  Object.assign(plan, { guest, namespace, task, service, address0, address1, local: Number(local) });
  const perSample = checks(plan).length;
  if (perSample * 1000 > MAX_QUERIES_PER_SECOND * plan.interval_ms) {
    throw new UsageError(`--set ${plan.set} sends ${perSample} queries a sample; ` +
      `--interval-ms must be at least ${Math.ceil(perSample * 1000 / MAX_QUERIES_PER_SECOND)}`);
  }
  if (plan.samples > 1 && plan.timeout_ms > plan.interval_ms) {
    throw new UsageError('--timeout-ms must not exceed --interval-ms');
  }
  if (plan.samples * plan.interval_ms > MAX_RUN_MS) {
    throw new UsageError('--samples times --interval-ms must not exceed one hour');
  }
  return Object.freeze(plan);
}

// The task identity the guest script verified before it entered the
// namespace, as positional arguments.
function parseIdentity(args) {
  if (args.length !== 9) throw new UsageError('expected the nine identity fields');
  const [pid, start, inode, cgroup, address, resolver, search, boot, seen] = args.map(String);
  if (!/^[1-9][0-9]{0,9}$/.test(pid)) throw new UsageError('invalid task PID');
  if (!/^[0-9]{1,20}$/.test(start)) throw new UsageError('invalid task start time');
  if (!/^[1-9][0-9]{0,19}$/.test(inode)) throw new UsageError('invalid network namespace inode');
  if (cgroup !== '-' && !/^\/[A-Za-z0-9._:@/-]{0,511}$/.test(cgroup)) throw new UsageError('invalid cgroup');
  if (!isPrivateIPv4(address)) throw new UsageError('the task address must be a private IPv4 address');
  if (!isPrivateIPv4(resolver)) throw new UsageError('the resolver must be a private IPv4 address');
  if (search !== '-' && !/^[a-z0-9.]{1,63}( [a-z0-9.]{1,63}){0,5}$/.test(search)) throw new UsageError('invalid search list');
  if (!UUID_RE.test(boot)) throw new UsageError('invalid boot ID');
  const addresses = seen === '-' ? [] : seen.split(',');
  if (addresses.length > 64 || addresses.some(entry => !ipv4Octets(entry))) throw new UsageError('invalid task addresses');
  return Object.freeze({ pid: Number(pid), start_ticks: start, netns_inode: inode, cgroup: cgroup === '-' ? null : cgroup,
    address, resolver, search: search === '-' ? null : search, boot_id: boot, host_task_addresses: addresses });
}

// The DNS checks for one sample. Every name is in the project zones, which
// the resolver never forwards upstream.
function checks(plan) {
  const name = `svc-${plan.service}`;
  const addresses = [plan.address0, plan.address1];
  const local = plan.local;
  const service = [addresses[local], addresses[1 - local]];
  const all = [];
  for (const zone of ['cvl', 'cnv']) {
    all.push({ id: `service.${zone}`, name: `${name}.${zone}`, type: 'A', kind: 'service', rcode: 'NOERROR', addresses: service });
  }
  for (const zone of ['cvl', 'cnv']) {
    for (const ordinal of [0, 1]) {
      all.push({ id: `ordinal${ordinal}.${zone}`, name: `${name}-${ordinal}.${zone}`, type: 'A', kind: 'ordinal',
        rcode: 'NOERROR', addresses: [addresses[ordinal]] });
    }
  }
  all.push({ id: 'aaaa.cvl', name: `${name}.cvl`, type: 'AAAA', kind: 'empty', rcode: 'NOERROR', addresses: [] });
  // A leading zero is outside the name grammar: NXDOMAIN, decided from the name.
  all.push({ id: 'bad-label.cvl', name: `${name}-01.cvl`, type: 'A', kind: 'absent', rcode: 'NXDOMAIN', addresses: [] });
  // Ordinal 31 is well formed but has no replica: SERVFAIL on an enrolled host.
  all.push({ id: 'unknown.cvl', name: `${name}-31.cvl`, type: 'A', kind: 'unavailable', rcode: 'SERVFAIL', addresses: [] });
  return plan.set === 'rapid' ? all.filter(check => RAPID.has(check.id)) : all;
}

function httpTargets(plan) {
  if (plan.http === 'none') return [];
  const remote = 1 - plan.local;
  const targets = [{ id: 'http.remote', role: 'remote', ordinal: remote, address: remote ? plan.address1 : plan.address0 }];
  if (plan.http === 'both') {
    targets.unshift({ id: 'http.local', role: 'local', ordinal: plan.local, address: plan.local ? plan.address1 : plan.address0 });
  }
  return targets.map(target => ({ ...target, path: plan.http_path }));
}

function encodeName(name) {
  const parts = [];
  for (const label of name.toLowerCase().split('.')) {
    if (!/^[a-z0-9-]{1,63}$/.test(label)) throw new MalformedError('label');
    parts.push(Buffer.from([label.length]), Buffer.from(label, 'ascii'));
  }
  parts.push(Buffer.from([0]));
  const encoded = Buffer.concat(parts);
  if (encoded.length > 255) throw new MalformedError('name');
  return encoded;
}

// A standard query with RD set, as a stub resolver sends it.
function encodeQuery(id, name, type) {
  const header = Buffer.alloc(12);
  header.writeUInt16BE(id, 0);
  header.writeUInt16BE(0x0100, 2);
  header.writeUInt16BE(1, 4);
  const tail = Buffer.alloc(4);
  tail.writeUInt16BE(TYPES[type], 0);
  tail.writeUInt16BE(1, 2);
  return Buffer.concat([header, encodeName(name), tail]);
}

function readName(buffer, start) {
  const labels = [];
  let offset = start;
  let next = null;
  let jumps = 0;
  let length = 0;
  for (;;) {
    if (offset >= buffer.length) throw new MalformedError('name');
    const size = buffer[offset];
    if ((size & 0xc0) === 0xc0) {
      if (offset + 1 >= buffer.length || ++jumps > 32) throw new MalformedError('pointer');
      if (next === null) next = offset + 2;
      offset = ((size & 0x3f) << 8) | buffer[offset + 1];
      continue;
    }
    if (size & 0xc0) throw new MalformedError('label type');
    if (size === 0) break;
    if (offset + 1 + size > buffer.length) throw new MalformedError('label');
    labels.push(buffer.toString('latin1', offset + 1, offset + 1 + size).toLowerCase());
    length += size + 1;
    if (length > 255) throw new MalformedError('name');
    offset += 1 + size;
  }
  return { name: labels.join('.'), next: next === null ? offset + 1 : next };
}

function formatAddress(type, data) {
  if (type === TYPES.A && data.length === 4) return [...data].join('.');
  if (type === TYPES.AAAA && data.length === 16) {
    const groups = [];
    for (let i = 0; i < 16; i += 2) groups.push(data.readUInt16BE(i).toString(16));
    return groups.join(':');
  }
  return null;
}

function rcodeName(code) {
  return RCODES[code] || `RCODE${code}`;
}

// Decodes a reply's header, question and answer section. It throws
// MalformedError on anything that does not parse within its bounds.
function decodeReply(buffer) {
  if (!Buffer.isBuffer(buffer) || buffer.length < 12) throw new MalformedError('short');
  const flags = buffer.readUInt16BE(2);
  const counts = [4, 6, 8, 10].map(offset => buffer.readUInt16BE(offset));
  const reply = {
    id: buffer.readUInt16BE(0), qr: Boolean(flags & 0x8000), opcode: (flags >> 11) & 0xf, aa: Boolean(flags & 0x0400),
    tc: Boolean(flags & 0x0200), rd: Boolean(flags & 0x0100), ra: Boolean(flags & 0x0080), rcode: flags & 0xf,
    qdcount: counts[0], ancount: counts[1], nscount: counts[2], arcount: counts[3], question: null, answers: [],
  };
  let offset = 12;
  if (reply.qdcount > 1) throw new MalformedError('questions');
  if (reply.qdcount === 1) {
    const { name, next } = readName(buffer, offset);
    if (next + 4 > buffer.length) throw new MalformedError('question');
    reply.question = { name, type: buffer.readUInt16BE(next), class: buffer.readUInt16BE(next + 2) };
    offset = next + 4;
  }
  if (reply.ancount > 64) throw new MalformedError('answers');
  for (let i = 0; i < reply.ancount; i += 1) {
    const { name, next } = readName(buffer, offset);
    if (next + 10 > buffer.length) throw new MalformedError('record');
    const type = buffer.readUInt16BE(next);
    const rclass = buffer.readUInt16BE(next + 2);
    const ttl = buffer.readUInt32BE(next + 4);
    const size = buffer.readUInt16BE(next + 8);
    if (next + 10 + size > buffer.length) throw new MalformedError('rdata');
    reply.answers.push({ name, type, class: rclass, ttl, address: formatAddress(type, buffer.subarray(next + 10, next + 10 + size)) });
    offset = next + 10 + size;
  }
  return reply;
}

// Whether a decoded reply answers this query: `stray` for another ID, which
// the client ignores, `mismatch` for its ID with another question.
function matchReply(reply, check, id) {
  if (reply.id !== id) return 'stray';
  if (!reply.qr || reply.opcode !== 0 || !reply.question) return 'mismatch';
  const question = reply.question;
  if (question.name !== check.name.toLowerCase() || question.type !== TYPES[check.type] || question.class !== 1) return 'mismatch';
  return 'match';
}

function transportStatus(code) {
  if (['ECONNREFUSED', 'EHOSTUNREACH', 'ENETUNREACH', 'EHOSTDOWN'].includes(code)) return 'unreachable';
  return 'error';
}

function compareAddresses(check, actual) {
  const reasons = [];
  if (new Set(actual).size !== actual.length) reasons.push('duplicate_address');
  const expected = check.addresses;
  expected.forEach((address, index) => {
    if (!actual.includes(address)) {
      reasons.push(check.kind === 'service' ? (index === 0 ? 'missing_local' : 'missing_remote') : 'missing_address');
    }
  });
  if (actual.some(address => !expected.includes(address))) reasons.push('unexpected_address');
  if (reasons.length === 0 && actual.join(',') !== expected.join(',')) {
    reasons.push(check.kind === 'service' ? 'remote_first' : 'order');
  }
  return reasons;
}

// One bounded record for one DNS check. The answer list keeps at most
// ANSWER_CAP records; answer_count keeps the full count.
function classify(check, outcome) {
  const record = { id: check.id, name: check.name, type: check.type, expect: check.rcode, status: null,
    answers: [], answer_count: 0, other_records: 0, verdict: 'fail', reasons: [],
    elapsed_us: Number.isFinite(outcome.elapsed_us) ? outcome.elapsed_us : null };
  if (outcome.strays) record.strays = outcome.strays;
  if (outcome.kind === 'timeout') {
    record.status = 'timeout';
  } else if (outcome.kind === 'error') {
    record.status = transportStatus(outcome.code);
    record.error_code = outcome.code;
  } else if (outcome.kind === 'malformed') {
    record.status = 'malformed';
  } else {
    const reply = outcome.reply;
    record.status = rcodeName(reply.rcode);
    record.rcode = reply.rcode;
    record.flags = { aa: reply.aa, tc: reply.tc, rd: reply.rd, ra: reply.ra };
    const own = reply.answers.filter(answer => answer.class === 1 && answer.type === TYPES[check.type]);
    record.answer_count = own.length;
    record.other_records = reply.answers.length - own.length;
    record.answers = own.slice(0, ANSWER_CAP).map(answer => ({ address: answer.address, ttl: answer.ttl }));
    if (reply.tc) record.reasons.push('truncated');
    if (own.some(answer => answer.ttl !== 0)) record.reasons.push('ttl_nonzero');
    if (record.other_records) record.reasons.push('unexpected_records');
    if (record.status !== check.rcode) {
      record.reasons.push('status');
    } else if (check.kind === 'service' || check.kind === 'ordinal') {
      record.reasons.push(...compareAddresses(check, own.map(answer => answer.address)));
    } else if (own.length) {
      record.reasons.push('unexpected_records');
    }
  }
  if (record.status !== null && ['timeout', 'unreachable', 'error', 'malformed'].includes(record.status)) {
    record.reasons.push(record.status);
  }
  record.reasons = [...new Set(record.reasons)];
  record.verdict = record.reasons.length ? 'fail' : 'pass';
  return record;
}

// The status code of an HTTP/1.x status line, or null. Nothing else of the
// response is kept.
function parseStatusLine(head) {
  if (!head || head.length === 0) return null;
  const text = Buffer.from(head).toString('latin1');
  const end = text.indexOf('\r\n');
  if (end < 0) return null;
  const match = /^HTTP\/1\.[01] ([1-5][0-9]{2})(?: |$)/.exec(text.slice(0, end));
  return match ? Number(match[1]) : null;
}

function httpRequest(target) {
  return Buffer.from(`GET ${target.path} HTTP/1.0\r\nHost: ${target.address}:${HTTP_PORT}\r\n` +
    'User-Agent: canaveral-lab-service-probe\r\nAccept: */*\r\nConnection: close\r\n\r\n', 'latin1');
}

// One bounded record for one HTTP fetch: the status code, byte count and
// timings. The head is read for the status line only and never kept.
function httpRecord(target, result) {
  const status = parseStatusLine(result.head);
  let outcome;
  if (status !== null) outcome = 'response';
  else if (result.timed_out) outcome = result.connected ? 'timeout_after_connect' : 'timeout';
  else if (result.error_code === 'ECONNREFUSED') outcome = 'refused';
  else if (['EHOSTUNREACH', 'ENETUNREACH', 'EHOSTDOWN'].includes(result.error_code)) outcome = 'unreachable';
  else if (result.error_code === 'ECONNRESET' || result.error_code === 'EPIPE') outcome = 'reset';
  else if (result.error_code) outcome = 'error';
  else outcome = 'malformed';
  const reasons = [];
  if (outcome !== 'response') reasons.push(outcome);
  else if (status !== 200) reasons.push('status');
  const record = { id: target.id, role: target.role, ordinal: target.ordinal, address: target.address, path: target.path,
    outcome, status_code: status, bytes: Math.min(result.bytes || 0, HTTP_BYTE_CAP), truncated: Boolean(result.capped),
    connect_us: result.connect_us ?? null, first_byte_us: result.first_byte_us ?? null, elapsed_us: result.elapsed_us ?? null,
    verdict: reasons.length ? 'fail' : 'pass', reasons };
  if (result.error_code) record.error_code = result.error_code;
  return record;
}

// The process start time, in clock ticks since boot, from /proc/PID/stat.
function startTicksFromStat(text) {
  const close = text.lastIndexOf(')');
  if (close < 0) return null;
  const fields = text.slice(close + 2).trim().split(/\s+/);
  return /^[0-9]{1,20}$/.test(fields[19] || '') ? fields[19] : null;
}

function errorCode(error) {
  return error && typeof error.code === 'string' && /^[A-Z0-9_]{1,32}$/.test(error.code) ? error.code : 'UNKNOWN';
}

function newStats(ids) {
  const checksStats = {};
  for (const id of ids) {
    checksStats[id] = { pass: 0, fail: 0, statuses: {}, run: 0, longest_failure_run: 0, longest_failure_start_boottime_ns: null,
      longest_failure_end_boottime_ns: null, first_failure_boottime_ns: null, last_failure_boottime_ns: null, run_start: null };
  }
  return { checks: checksStats, samples: 0, failed: 0, run: 0, run_start: null, run_start_realtime: null,
    longest: { samples: 0, start_boottime_ns: null, end_boottime_ns: null, start_realtime_ns: null, end_realtime_ns: null },
    client_gone: 0 };
}

function track(stat, failed, boottime) {
  if (!failed) { stat.run = 0; stat.run_start = null; return; }
  if (stat.first_failure_boottime_ns === null) stat.first_failure_boottime_ns = boottime;
  stat.last_failure_boottime_ns = boottime;
  if (stat.run === 0) stat.run_start = boottime;
  stat.run += 1;
  if (stat.run > stat.longest_failure_run) {
    stat.longest_failure_run = stat.run;
    stat.longest_failure_start_boottime_ns = stat.run_start;
    stat.longest_failure_end_boottime_ns = boottime;
  }
}

function updateStats(stats, record) {
  stats.samples += 1;
  for (const entry of [...record.dns, ...record.http]) {
    const stat = stats.checks[entry.id];
    const key = entry.status ?? entry.outcome;
    stat[entry.verdict] += 1;
    stat.statuses[key] = (stat.statuses[key] || 0) + 1;
    track(stat, entry.verdict === 'fail', record.boottime_ns);
  }
  if (!record.client.alive) stats.client_gone += 1;
  const failed = record.verdict === 'fail';
  if (failed) {
    stats.failed += 1;
    if (stats.run === 0) { stats.run_start = record.boottime_ns; stats.run_start_realtime = record.realtime_ns; }
    stats.run += 1;
    if (stats.run > stats.longest.samples) {
      stats.longest = { samples: stats.run, start_boottime_ns: stats.run_start, end_boottime_ns: record.boottime_ns,
        start_realtime_ns: stats.run_start_realtime, end_realtime_ns: record.realtime_ns };
    }
  } else {
    stats.run = 0;
  }
}

function summaryRecord(plan, stats, state, clock) {
  const checksOut = {};
  for (const [id, stat] of Object.entries(stats.checks)) {
    const { run: _run, run_start: _start, ...kept } = stat;
    checksOut[id] = kept;
  }
  const complete = stats.samples === plan.samples && !state.interrupted && !state.aborted;
  const verdict = stats.failed > 0 || state.aborted ? 'fail' : complete ? 'pass' : 'incomplete';
  return { kind: 'summary', schema: SCHEMA, label: plan.label, verdict, slots: plan.samples, samples: stats.samples,
    slots_skipped: state.skipped, samples_failed: stats.failed, client_gone_samples: stats.client_gone,
    interrupted: state.interrupted, aborted: state.aborted || null, longest_failed_run: stats.longest, checks: checksOut, ...clock };
}

// A clock that cannot be read leaves an error code in the record instead of
// losing the record.
function safeClock(io) {
  try { return io.clock(); } catch (error) { return { clock_error: errorCode(error) }; }
}

function exitCode(summary) {
  return summary.verdict === 'pass' ? 0 : summary.verdict === 'fail' ? 1 : 3;
}

async function sample(plan, identity, io, list, targets, seq, slot) {
  // Include the boot stamp and PID check in the upper bound on this
  // sample, even if a /proc read stalls across an outage boundary.
  const started = io.monotonicNs();
  const clock = io.clock();
  const client = io.clientAlive(identity);
  const [dns, http] = await Promise.all([
    Promise.all(list.map(check => io.dns(check).then(outcome => classify(check, outcome),
      error => classify(check, { kind: 'error', code: errorCode(error) })))),
    Promise.all(targets.map(target => io.http(target).then(result => httpRecord(target, result),
      error => httpRecord(target, { error_code: errorCode(error) })))),
  ]);
  const failed = [...dns, ...http].filter(entry => entry.verdict === 'fail').map(entry => entry.id);
  if (!client.alive) failed.unshift('client');
  return { kind: 'sample', schema: SCHEMA, label: plan.label, seq, slot, ...clock, client,
    verdict: failed.length ? 'fail' : 'pass', failed, dns, http,
    elapsed_us: Number((io.monotonicNs() - started + 999n) / 1000n) };
}

// Samples on a fixed schedule: slot k is due interval_ms * k after the start.
// A sample that overruns its slot skips the slots it covered instead of
// queueing them, so the run never exceeds samples * interval_ms plus one
// timeout and never sends a burst.
async function runProbe(plan, identity, io) {
  const list = checks(plan);
  const targets = httpTargets(plan);
  const stats = newStats([...list.map(check => check.id), ...targets.map(target => target.id)]);
  const state = { skipped: 0, interrupted: false, aborted: null };
  io.write(startRecord(plan, identity, io));
  const start = io.monotonicNs();
  const interval = BigInt(plan.interval_ms) * 1000000n;
  let slot = 0;
  let seq = 0;
  while (slot < plan.samples) {
    await io.sleepUntil(start + BigInt(slot) * interval);
    if (io.stopped()) { state.interrupted = true; break; }
    seq += 1;
    let record;
    try {
      record = await sample(plan, identity, io, list, targets, seq, slot);
    } catch (error) {
      state.aborted = errorCode(error);
      break;
    }
    updateStats(stats, record);
    io.write(record);
    const elapsed = io.monotonicNs() - start;
    const reached = Number(elapsed / interval);
    const next = Math.max(slot + 1, reached + (elapsed % interval === 0n ? 0 : 1));
    state.skipped += Math.min(next, plan.samples) - (slot + 1);
    slot = next;
    if (io.stopped()) { state.interrupted = seq < plan.samples; break; }
  }
  const summary = summaryRecord(plan, stats, state, safeClock(io));
  io.write(summary);
  return exitCode(summary);
}

function startRecord(plan, identity, io) {
  const ordinals = [plan.address0, plan.address1].map((address, ordinal) => ({ ordinal, address,
    declared_local: ordinal === plan.local, seen_on_host: identity.host_task_addresses.includes(address) }));
  return { kind: 'start', schema: SCHEMA, label: plan.label, guest: plan.guest, ...safeClock(io), runtime: io.runtime(),
    client: { namespace: plan.namespace, task: plan.task, ...identity, netns_verified: true },
    service: plan.service, ordinals,
    locality_matches: ordinals.every(entry => entry.seen_on_host === entry.declared_local),
    plan: { samples: plan.samples, interval_ms: plan.interval_ms, set: plan.set, timeout_ms: plan.timeout_ms,
      http: plan.http, http_path: plan.http_path, uid: plan.uid },
    checks: checks(plan).map(({ id, name, type, rcode, addresses }) => ({ id, name, type, expect: rcode, addresses })),
    http_targets: httpTargets(plan) };
}

// The real clocks, sockets and /proc reads. Tests replace this object.
function systemIo(plan, identity) {
  const dgram = require('node:dgram');
  const net = require('node:net');
  const fs = require('node:fs');
  const crypto = require('node:crypto');
  const bootId = fs.readFileSync('/proc/sys/kernel/random/boot_id', 'utf8').trim();
  const hr = () => process.hrtime.bigint();
  const since = start => Number((hr() - start) / 1000n);
  let stopped = false;
  let wake = null;
  const stop = () => { stopped = true; if (wake) wake(); };
  for (const signal of ['SIGINT', 'SIGTERM', 'SIGHUP']) {
    process.on(signal, () => { if (stopped) process.exit(3); stop(); });
  }
  process.stdout.on('error', () => process.exit(3));
  return {
    runtime: () => ({ node: process.version, uid: process.getuid(), gid: process.getgid() }),
    clock() {
      const uptime = /^(\d+)\.(\d{2}) /.exec(fs.readFileSync('/proc/uptime', 'utf8'));
      return { boot_id: bootId, boottime_ns: uptime ? String(BigInt(uptime[1] + uptime[2]) * 10000000n) : null,
        realtime_ns: String(BigInt(Date.now()) * 1000000n), monotonic_ns: String(hr()) };
    },
    monotonicNs: hr,
    stopped: () => stopped,
    write: record => process.stdout.write(`${JSON.stringify(record)}\n`),
    sleepUntil(due) {
      const wait = Number((due - hr()) / 1000000n);
      if (stopped || wait <= 0) return Promise.resolve();
      return new Promise(resolve => {
        const timer = setTimeout(() => { wake = null; resolve(); }, wait);
        wake = () => { clearTimeout(timer); wake = null; resolve(); };
      });
    },
    clientAlive() {
      let text;
      try { text = fs.readFileSync(`/proc/${identity.pid}/stat`, 'utf8'); } catch { return { alive: false, reason: 'gone' }; }
      const start = startTicksFromStat(text);
      return start === identity.start_ticks ? { alive: true } : { alive: false, reason: 'replaced' };
    },
    dns(check) {
      return new Promise(resolve => {
        const id = crypto.randomInt(0, 65536);
        const socket = dgram.createSocket('udp4');
        const started = hr();
        let strays = 0;
        let done = false;
        const finish = outcome => {
          if (done) return;
          done = true;
          clearTimeout(timer);
          try { socket.close(); } catch { /* already closed */ }
          resolve({ ...outcome, strays, elapsed_us: since(started) });
        };
        const timer = setTimeout(() => finish({ kind: 'timeout' }), plan.timeout_ms);
        const failed = error => finish({ kind: 'error', code: errorCode(error) });
        socket.on('error', failed);
        socket.on('message', (buffer, from) => {
          if (from.address !== identity.resolver || from.port !== DNS_PORT) { strays += 1; return; }
          let reply;
          try { reply = decodeReply(buffer); } catch {
            if (buffer.length >= 2 && buffer.readUInt16BE(0) === id) finish({ kind: 'malformed' }); else strays += 1;
            return;
          }
          const match = matchReply(reply, check, id);
          if (match === 'stray') strays += 1;
          else finish(match === 'match' ? { kind: 'reply', reply } : { kind: 'malformed' });
        });
        // A disappearing attachment can fail connect through its callback.
        // Sending on that unconnected socket interprets the callback as a
        // port. A late success must not send after the timer closed it either.
        const connected = error => {
          if (done) return;
          if (error) { failed(error); return; }
          try {
            socket.send(encodeQuery(id, check.name, check.type), error => {
              if (error) failed(error);
            });
          } catch (error) { failed(error); }
        };
        try { socket.connect(DNS_PORT, identity.resolver, connected); } catch (error) { failed(error); }
      });
    },
    http(target) {
      return new Promise(resolve => {
        const started = hr();
        let head = Buffer.alloc(0);
        let bytes = 0;
        let connectUs = null;
        let firstUs = null;
        let done = false;
        const socket = net.connect({ host: target.address, port: HTTP_PORT, family: 4 });
        const finish = extra => {
          if (done) return;
          done = true;
          clearTimeout(timer);
          socket.destroy();
          resolve({ connected: connectUs !== null, head, bytes, connect_us: connectUs, first_byte_us: firstUs,
            elapsed_us: since(started), ...extra });
        };
        const timer = setTimeout(() => finish({ timed_out: true }), plan.timeout_ms);
        socket.on('connect', () => { connectUs = since(started); socket.write(httpRequest(target)); });
        socket.on('data', chunk => {
          if (firstUs === null) firstUs = since(started);
          bytes += chunk.length;
          if (head.length < HTTP_HEAD_CAP) head = Buffer.concat([head, chunk.subarray(0, HTTP_HEAD_CAP - head.length)]);
          if (bytes >= HTTP_BYTE_CAP) finish({ capped: true });
        });
        socket.on('end', () => finish({}));
        socket.on('error', error => finish({ error_code: errorCode(error) }));
      });
    },
  };
}

function ownNetnsInode() {
  const link = require('node:fs').readlinkSync('/proc/self/ns/net');
  const match = /^net:\[([0-9]+)\]$/.exec(link);
  return match ? match[1] : null;
}

function refusal(stage, reason, clock) {
  return { kind: 'refused', schema: SCHEMA, stage, reason, ...clock };
}

async function main(argv) {
  const mode = argv[0];
  try {
    if (mode === MODE_CHECK) {
      const plan = parsePlan(argv.slice(1));
      process.stdout.write(`${[plan.namespace, plan.task, plan.socket, plan.ctr, plan.uid].join('\n')}\n`);
      return 0;
    }
    if (mode !== MODE_RUN) throw new UsageError('unknown mode');
    const split = argv.indexOf('--');
    if (split < 0) throw new UsageError('expected -- before the probe arguments');
    const identity = parseIdentity(argv.slice(2, split));
    const plan = parsePlan(argv.slice(split + 1));
    const io = systemIo(plan, identity);
    // The guest script entered this namespace and dropped root; prove both.
    if (ownNetnsInode() !== identity.netns_inode) {
      io.write(refusal('namespace', 'the client is not in the task network namespace', safeClock(io)));
      return 4;
    }
    if (process.getuid() === 0 || process.getuid() !== plan.uid) {
      io.write(refusal('identity', 'the client must run as the unprivileged --uid', safeClock(io)));
      return 4;
    }
    if (!projectRoute(argv[1], identity, plan)) {
      io.write(refusal('namespace', 'the project route and resolver do not match the client and replicas', safeClock(io)));
      return 4;
    }
    // A hard stop past the planned run and one timeout, in case a socket hangs.
    const limit = setTimeout(() => process.exit(3), plan.samples * plan.interval_ms + plan.timeout_ms + 30000);
    const code = await runProbe(plan, identity, io);
    clearTimeout(limit);
    return code;
  } catch (error) {
    if (error instanceof UsageError) {
      process.stderr.write(`service-probe: ${error.message}\n`);
      return 2;
    }
    throw error;
  }
}

module.exports = {
  SCHEMA, MODE_CHECK, MODE_RUN, MAX_QUERIES_PER_SECOND, ANSWER_CAP, HTTP_BYTE_CAP, TYPES, UsageError, MalformedError,
  isPrivateIPv4, parsePlan, parseIdentity, projectRoute, checks, httpTargets, encodeName, encodeQuery, decodeReply, matchReply,
  classify, compareAddresses, parseStatusLine, httpRequest, httpRecord, startTicksFromStat, newStats, updateStats,
  summaryRecord, exitCode, runProbe, startRecord, refusal, systemIo,
};

if (process.argv[1] === MODE_CHECK || process.argv[1] === MODE_RUN) {
  main(process.argv.slice(1)).then(code => process.exit(code), error => {
    process.stderr.write(`service-probe: ${errorCode(error)}\n`);
    process.exit(1);
  });
}
CLIENT
}

# Proof that this is a disposable lab guest before anything else is read:
# root, Linux ARM64 in a VM, the root-owned 0600 marker lab provisioning
# writes, and the Lima hostname for exactly this guest.
guard() {
  local virt hostname
  [[ $guest =~ ^cvl-lab-[a-z0-9]([a-z0-9-]{0,22}[a-z0-9])?$ ]] ||
    refuse usage 'GUEST must be a cvl-lab- guest name: finish a cnv-lab- guest with the older checkout that created it' 2
  [[ $EUID == 0 ]] || refuse guard 'run as guest root: tools/lab/lab run GUEST --root'
  [[ $(uname -s) == Linux && $(uname -m) == aarch64 ]] || refuse guard 'requires a Linux ARM64 guest'
  [[ -f $marker && ! -L $marker && $(stat -c '%u %a' -- "$marker") == '0 600' ]] ||
    refuse guard "missing the root-owned 0600 disposable guest marker $marker"
  virt=$(systemd-detect-virt --vm 2>/dev/null || true)
  [[ -n $virt && $virt != none ]] || refuse guard 'systemd-detect-virt reports no virtual machine'
  read -r hostname < "$proc/sys/kernel/hostname" || hostname=
  [[ $hostname == "lima-$guest" ]] || refuse guard "the hostname is not lima-$guest"
  local tool
  for tool in nsenter setpriv ip timeout readlink stat awk grep head env date; do
    command -v "$tool" >/dev/null || refuse guard "missing $tool"
  done
  [[ -x $node && -f $node ]] || refuse guard "missing $node"
}

netns_inode() {
  local link
  link=$(readlink -- "$proc/$1/ns/net" 2>/dev/null) || return 1
  [[ $link =~ ^net:\[([0-9]+)\]$ ]] || return 1
  printf '%s\n' "${BASH_REMATCH[1]}"
}

start_ticks() {
  local line rest fields
  read -r line < "$proc/$1/stat" || return 1
  rest=${line##*) }
  read -r -a fields <<<"$rest"
  [[ ${fields[19]:-} =~ ^[0-9]{1,20}$ ]] || return 1
  printf '%s\n' "${fields[19]}"
}

in_netns() {
  local pid=$1
  shift
  timeout "$cmd_timeout" nsenter --target "$pid" --net -- "$@"
}

task_address() {
  in_netns "$1" ip -4 -o addr show scope global 2>/dev/null | awk '{sub(/\/.*/, "", $4); print $4}'
}

# Network namespaces that belong to the guest rather than to a workload:
# the init process, this shell, every named namespace and every canaverald
# or containerd process (the mesh worker's namespace among them).
host_netns_inodes() {
  local path comm inode
  netns_inode 1 || true
  netns_inode $$ || true
  for path in "$netns_dir"/*; do
    if [[ -e $path ]]; then stat -L -c '%i' -- "$path" 2>/dev/null || true; fi
  done
  for path in "$proc"/[0-9]*; do
    read -r comm < "$path/comm" 2>/dev/null || continue
    if [[ $comm == canaverald || $comm == containerd ]]; then
      inode=$(netns_inode "${path##*/}") && printf '%s\n' "$inode"
    fi
  done
}

main() {
  if [[ ${1:-} == --help ]]; then usage; exit 0; fi
  guest=${1:-}
  guard
  local client fields namespace task socket ctr uid tasks row pid status inode host address addresses links routes
  local resolv nameserver search cgroup start boot seen other_pid other_status other_inode other_address count=0
  client=$(client_source)
  # Parse every argument with the client itself, unprivileged and outside any
  # workload namespace, so the guest script and the client agree on them.
  if ! fields=$(setpriv --reuid="$parse_uid" --regid="$parse_uid" --clear-groups --no-new-privs -- \
    env -i LC_ALL=C "$node" -e "$client" "$check_mode" "$@"); then
    refuse usage 'invalid arguments, see --help' 2
  fi
  { read -r namespace; read -r task; read -r socket; read -r ctr; read -r uid; } <<<"$fields"
  [[ -S $socket && ! -L $socket && $(stat -c '%u' -- "$socket") == 0 ]] ||
    refuse identity 'the private containerd socket is missing or not owned by root'
  [[ -x $ctr && -f $ctr ]] || refuse identity 'the ctr binary is missing'

  # The client: one running task in the organisation's namespace on the
  # private Canaveral containerd.
  tasks=$(timeout "$cmd_timeout" "$ctr" --address "$socket" --namespace "$namespace" tasks list 2>/dev/null) ||
    refuse identity 'cannot list the tasks of the namespace'
  row=$(awk -v id="$task" 'NR > 1 && $1 == id {print $2, $3}' <<<"$tasks")
  read -r pid status <<<"$row" || true
  [[ ${status:-} == RUNNING ]] || refuse identity 'the client task is not running in the namespace'
  [[ $pid =~ ^[1-9][0-9]{0,9}$ && -d $proc/$pid ]] || refuse identity 'the client task has no live PID'
  start=$(start_ticks "$pid") || refuse identity 'cannot read the client start time'

  # The task's own network namespace, never one of the guest's.
  inode=$(netns_inode "$pid") || refuse namespace 'cannot read the client network namespace'
  while read -r host; do
    [[ $host != "$inode" ]] || refuse namespace 'the client shares a guest network namespace'
  done < <(host_netns_inodes)
  links=$(in_netns "$pid" ip -d -o link show 2>/dev/null) || refuse namespace 'cannot list the client links'
  [[ $(awk -F': ' '$2 != "lo" {n++} END {print n + 0}' <<<"$links") == 1 ]] ||
    refuse namespace 'the client namespace must hold exactly one link besides lo'
  if grep -q -w wireguard <<<"$links"; then refuse namespace 'the client namespace holds a WireGuard link'; fi
  addresses=$(task_address "$pid") || true
  [[ -n $addresses && $(grep -c . <<<"$addresses") == 1 ]] ||
    refuse namespace 'the client namespace must hold exactly one global IPv4 address'
  address=$addresses
  routes=$(in_netns "$pid" ip -j -4 route show 2>/dev/null) ||
    refuse namespace 'cannot read the client routes'
  resolv=$(head -c 4096 -- "$proc/$pid/root/etc/resolv.conf" 2>/dev/null) || refuse identity 'cannot read the client resolver file'
  nameserver=$(awk '$1 == "nameserver" {print $2; exit}' <<<"$resolv")
  [[ -n $nameserver ]] || refuse identity 'the client has no resolver'
  search=$(awk '$1 == "search" {$1 = ""; sub(/^ /, ""); print; exit}' <<<"$resolv")
  [[ $search =~ ^[a-z0-9.]{1,63}( [a-z0-9.]{1,63}){0,5}$ ]] || search=-
  cgroup=$(awk -F: '$1 == "0" {print $3; exit}' "$proc/$pid/cgroup" 2>/dev/null) || true
  [[ $cgroup =~ ^/[A-Za-z0-9._:@/-]{0,511}$ ]] || cgroup=-
  read -r boot < "$proc/sys/kernel/random/boot_id"

  # Addresses of every running task of the namespace on this guest, so the
  # record shows which replica is local.
  seen=
  while read -r _ other_pid other_status; do
    [[ $other_status == RUNNING && $other_pid =~ ^[1-9][0-9]{0,9}$ ]] || continue
    count=$((count + 1))
    (( count <= max_tasks )) || break
    other_inode=$(netns_inode "$other_pid") || continue
    [[ $other_inode != "$(netns_inode 1)" ]] || continue
    other_address=$(task_address "$other_pid" | head -n 1) || continue
    if [[ -n $other_address ]]; then seen=${seen:+$seen,}$other_address; fi
  done < <(awk 'NR > 1' <<<"$tasks")

  [[ $(start_ticks "$pid") == "$start" ]] || refuse identity 'the client task changed while it was checked'
  exec nsenter --target "$pid" --net -- \
    setpriv --reuid="$uid" --regid="$uid" --clear-groups --inh-caps=-all --bounding-set=-all --no-new-privs -- \
    env -i LC_ALL=C "$node" -e "$client" "$run_mode" \
    "$routes" "$pid" "$start" "$inode" "$cgroup" "$address" "$nameserver" "$search" "$boot" "${seen:--}" -- "$@"
}

main "$@" </dev/null
