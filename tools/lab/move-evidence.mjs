import { phase1ClockMapping, phase1Ordering } from './phase1-evidence.mjs';

const uuidPattern = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/;
const nil = '00000000-0000-0000-0000-000000000000';
const maxU64 = 0xffffffffffffffffn;
const lease = 90_000_000_000n;
// The grace beyond renewed_due_ns in which a native halt must be confirmed.
const kvmBound = 2_200_000_000n;
const appleBound = 3_200_000_000n;
// Lab sanity check on the two outer samples, never a stop allowance.
const maximumBracket = 1_000_000_000n;
const roles = ['source', 'destination'];
const positions = [
  'source_grant', 'after_source_retirement', 'after_destination_permit',
  'destination_grant', 'after_destination_release',
];
const identities = [
  'run', 'workload', 'source', 'destination', 'source_boot', 'destination_boot',
  'source_run', 'destination_run',
];
const permits = ['source_permit', 'destination_permit'];
const ownerTimes = [
  'first_sent_ns', 'first_due_ns', 'marker_ns', 'renewed_sent_ns',
  'renewed_due_ns', 'complete_by_ns', 'confirmed_ns',
];
const haltTimes = ['running_ns', 'halt_record_ns', 'stopped_ns'];

function requireEvidence(condition, field) {
  if (!condition) throw new Error(`Invalid move evidence: ${field}.`);
}

function isUuid(value) {
  return typeof value === 'string' && value.length === 36 && uuidPattern.test(value) && value !== nil;
}

function hasFields(value, fields) {
  return value !== null && typeof value === 'object' && !Array.isArray(value) &&
    Object.keys(value).length === fields.length && fields.every(field => Object.hasOwn(value, field));
}

function parseReceipt(raw, role) {
  requireEvidence(typeof raw === 'string', `${role} receipt`);
  try {
    return JSON.parse(raw, (_key, value, context) => {
      if (typeof value !== 'number') return value;
      // Read the Rust u64 token before JavaScript can round it.
      const { source } = context;
      requireEvidence(/^(?:0|[1-9][0-9]{0,19})$/.test(source), `${role} integer`);
      const integer = BigInt(source);
      requireEvidence(integer <= maxU64, `${role} integer`);
      return integer;
    });
  } catch {
    throw new Error(`Invalid move evidence: ${role} JSON.`);
  }
}

function checkMedia(bytes, pin, field) {
  requireEvidence(Array.isArray(bytes) && bytes.length === 32 &&
    bytes.every((byte, i) => byte === BigInt(parseInt(pin.slice(i * 2, i * 2 + 2), 16))), field);
  return bytes.map(Number);
}

function checkPositions(control) {
  let previous;
  for (const field of positions) {
    const position = control[field];
    requireEvidence(hasFields(position, ['term', 'leader', 'index']), field);
    const { term, leader, index } = position;
    requireEvidence(typeof term === 'bigint' && term > 0n && isUuid(leader) &&
      typeof index === 'bigint' && index > 0n, field);
    requireEvidence(!previous || (index > previous.index &&
      (term > previous.term || (term === previous.term && leader === previous.leader))), field);
    previous = { term, leader, index };
    const exact = value => value <= BigInt(Number.MAX_SAFE_INTEGER) ? Number(value) : String(value);
    control[field] = { term: exact(term), leader, index: exact(index) };
  }
}

function checkOwner(owner, role, control, media, grace) {
  requireEvidence(hasFields(owner, [
    'session', 'host', 'boot', 'workload', 'execution', 'permit', 'native_halt', ...ownerTimes,
  ]), role);
  const { session, native_halt: halt } = owner;
  requireEvidence(hasFields(session, ['run', 'slot', 'media']) &&
    session.run === control.run && session.slot === role, `${role} session`);
  session.media = checkMedia(session.media, media, `${role} media`);
  requireEvidence(owner.host === control[role] && owner.boot === control[`${role}_boot`] &&
    owner.workload === control.workload && owner.execution === control[`${role}_run`] &&
    owner.permit === control[`${role}_permit`], `${role} identity`);

  requireEvidence(hasFields(halt, haltTimes) &&
    ownerTimes.every(field => typeof owner[field] === 'bigint') &&
    haltTimes.every(field => typeof halt[field] === 'bigint'), `${role} timestamps`);
  const [start, first, marker, sent, due, bound, confirmed] = ownerTimes.map(field => owner[field]);
  const [running, recorded, stopped] = haltTimes.map(field => halt[field]);
  requireEvidence(first === start + lease && marker >= start && marker < start + 30_000_000_000n &&
    sent >= marker && sent >= start + 12_000_000_000n && sent < first &&
    due === sent + lease && bound === due + grace &&
    running > first && running < due && recorded >= due && recorded <= stopped &&
    stopped <= bound && confirmed >= due && confirmed <= bound, `${role} timing`);

  for (const field of ownerTimes) owner[field] = String(owner[field]);
  for (const field of haltTimes) halt[field] = String(halt[field]);
  return owner;
}

function grade({ run, media, receipts }, graces) {
  requireEvidence(isUuid(run), 'run');
  requireEvidence(typeof media === 'string' && media.length === 64 && /^[0-9a-f]+$/.test(media), 'media pin');
  requireEvidence(hasFields(receipts, ['control', ...roles]), 'receipts');

  const control = parseReceipt(receipts.control, 'control');
  requireEvidence(hasFields(control, ['media', ...identities, ...permits, ...positions]), 'control');
  const ids = identities.map(field => control[field]);
  requireEvidence(control.run === run && ids.every(isUuid) &&
    new Set(ids).size === ids.length, 'control identities');
  requireEvidence(permits.every(key => typeof control[key] === 'bigint' && control[key] > 0n) &&
    control.source_permit !== control.destination_permit, 'control permits');
  control.media = checkMedia(control.media, media, 'control media');
  checkPositions(control);
  const owners = {};
  for (const role of roles) {
    owners[role] = checkOwner(parseReceipt(receipts[role], role), role, control, media, graces[role]);
  }
  for (const [role, receipt] of Object.entries(owners)) {
    control[`${role}_permit`] = receipt.permit = String(receipt.permit);
  }
  return { control, source: owners.source, destination: owners.destination };
}

// Two KVM owners. Anything but run, media and receipts is ignored, so no
// option can widen a bound.
export function moveEvidence(options) {
  const { run, media, receipts } = options ?? {};
  return grade({ run, media, receipts }, { source: kvmBound, destination: kvmBound });
}

// One Apple owner and one KVM owner. The Apple side is appointed, not
// inferred from the receipts, so swapped roles fail on the timing bound.
export function mixedMoveEvidence(options) {
  const { run, media, receipts, apple } = options ?? {};
  requireEvidence(roles.includes(apple), 'apple role');
  return grade({ run, media, receipts }, {
    source: apple === 'source' ? appleBound : kvmBound,
    destination: apple === 'destination' ? appleBound : kvmBound,
  });
}

// The Apple owner's BootClock is already on the Mac's continuous timeline.
// Bracket the Linux reads with that clock, including when KVM is the source.
// A committed retirement alone says nothing about a cross-clock time gap.
export function mixedMoveOrdering(options, calibrations) {
  const evidence = mixedMoveEvidence(options);
  const { apple } = options;
  const { mac, linux } = calibrations ?? {};
  const native = evidence[apple];
  const timestamp = ns => typeof ns === 'string' &&
    /^[1-9][0-9]{0,19}$/.test(ns) && BigInt(ns) <= maxU64;
  for (const sample of [mac?.before, mac?.after]) {
    requireEvidence(sample?.boot === native.boot && timestamp(sample.ns), 'Apple clock sample');
  }
  for (const sample of [linux?.before, linux?.permit, linux?.after]) {
    requireEvidence(timestamp(sample?.mac_sent_ns) && timestamp(sample.mac_received_ns) &&
      BigInt(sample.mac_sent_ns) <= BigInt(sample.mac_received_ns), 'Linux clock bracket');
  }
  const start = BigInt(mac.before.ns);
  const end = BigInt(mac.after.ns);
  requireEvidence(start <= BigInt(native.first_sent_ns) &&
    end >= BigInt(native.confirmed_ns) && end >= BigInt(native.native_halt.stopped_ns),
    'Apple clock window');
  // The Mac samples immediately enclose the Linux calibration sequence.
  // Even a small offset between the two samplers could turn overlap into
  // apparent separation. Charge the full possible offset in each direction.
  const leading = BigInt(linux.before.mac_sent_ns) - start;
  const trailing = end - BigInt(linux.after.mac_received_ns);
  requireEvidence([leading, trailing].every(n => n >= 0n && n <= maximumBracket),
    'Mac samples must closely bracket Linux calibration');
  const guest = phase1ClockMapping(linux);
  const onHost = (role, ns) => {
    if (role === apple) return { earliest_ns: ns, latest_ns: ns };
    const mapped = guest.map(evidence[role].boot, ns);
    return {
      earliest_ns: String(BigInt(mapped.earliest_ns) - leading),
      latest_ns: String(BigInt(mapped.latest_ns) + trailing),
    };
  };
  const { confirmed_ns, native_halt: { stopped_ns } } = evidence.source;
  const source = onHost('source', BigInt(confirmed_ns) > BigInt(stopped_ns) ? confirmed_ns : stopped_ns);
  const destination = onHost('destination', evidence.destination.first_sent_ns);
  return {
    ...phase1Ordering(source, destination),
    leading_bracket_ns: String(leading),
    trailing_bracket_ns: String(trailing),
    source_last_execution_by: source,
    destination_start_not_before: destination,
  };
}
