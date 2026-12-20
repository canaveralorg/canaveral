// Derives conservative measured-lab clock bounds for one guest from
// bracketed samples. See docs/lab.md#lab-loss-clock-measurement.
//
// A sample is one guest CLOCK_MONOTONIC reading taken between the Mac's
// send and receive stamps of its request. Real time is the Mac's monotonic
// clock. Every value is an integer derived from observed stamps; nothing
// is assumed about a guest's rate. A window that breaks an assumption is
// refused, never repaired.
const million = 1_000_000n;
const nominalPpm = 1_000_000n;
// /proc/uptime prints CLOCK_BOOTTIME truncated to centiseconds.
const bootQuantum = 10_000_000n;
const decimal = /^(0|[1-9][0-9]{0,19})$/;

// The loss detector samples silence in five-second intervals (see
// src/apps/daemon/README.md), so the guest timer probe uses that period.
export const timerPeriodMs = 5000;
// A pair of consecutive samples whose Mac wall clock elapsed differs from
// its monotonic elapsed by more than this shows a Mac sleep or clock step.
// 500 ppm is the NTP kernel slew limit; 2 ms covers two millisecond reads.
export const macSleepCheck = Object.freeze({ slew_ppm: 500, resolution_ns: 2_000_000 });

function refuse(condition, message) {
  if (!condition) throw new Error(message);
}

export function floorDiv(a, b) {
  const q = a / b;
  return a % b !== 0n && (a < 0n) !== (b < 0n) ? q - 1n : q;
}
export const ceilDiv = (a, b) => -floorDiv(-a, b);
const abs = n => (n < 0n ? -n : n);
const big = value => {
  refuse(typeof value === 'string' && decimal.test(value), 'malformed sample');
  return BigInt(value);
};

// Validate and convert the recorded samples of one guest on one boot.
function readings(samples, boot) {
  refuse(Array.isArray(samples) && samples.length >= 3, 'fewer than three samples');
  const rows = samples.map(sample => {
    const reply = sample?.reply;
    refuse(reply?.seq === sample.seq, 'reply out of sequence');
    refuse(reply.boot === boot, 'guest boot changed during the window');
    const row = {
      s: big(sample.mac_sent_ns), r: big(sample.mac_received_ns), m: big(reply.monotonic_ns),
      ma: big(reply.monotonic_after_ns), u: big(reply.boottime_ns),
    };
    refuse(Number.isSafeInteger(sample.mac_wall_sent_ms), 'malformed Mac wall stamp');
    row.ws = BigInt(sample.mac_wall_sent_ms) * million;
    refuse(row.r >= row.s && row.ma >= row.m && row.u % bootQuantum === 0n, 'malformed clock bracket');
    refuse(Array.isArray(reply.timers) && Number.isSafeInteger(reply.timers_dropped) && reply.timers_dropped >= 0,
      'malformed timer report');
    row.timers = reply.timers.map(pair => {
      refuse(Array.isArray(pair) && pair.length === 2, 'malformed timer report');
      const [start, end] = pair.map(big);
      refuse(end >= start, 'malformed timer report');
      return end - start;
    });
    row.dropped = reply.timers_dropped;
    return row;
  });
  for (let k = 1; k < rows.length; k++) {
    const [prev, row] = [rows[k - 1], rows[k]];
    refuse(row.s >= prev.r, 'overlapping Mac brackets');
    refuse(row.m > prev.ma, 'guest monotonic clock did not advance');
    const mono = row.s - prev.s;
    const wall = row.ws - prev.ws;
    const tolerance = (mono * BigInt(macSleepCheck.slew_ppm)) / million + BigInt(macSleepCheck.resolution_ns);
    refuse(abs(wall - mono) <= tolerance, 'Mac sleep or clock step during the window');
  }
  return rows;
}

// CLOCK_BOOTTIME minus CLOCK_MONOTONIC grows only at suspend. Each sample
// bounds it to [lo, hi]; a constant offset must fit every bound or the boot
// clock moved. Because the offset never shrinks, between samples i < j it
// can still have grown by at most q_j - p_i: the smallest hi from j on minus
// the largest lo up to i. Fast bounds charge that undetectable gain.
function bootOffset(rows) {
  let p;
  for (const row of rows) {
    const lo = row.u - row.ma;
    row.hi = row.u + bootQuantum - row.m;
    p = p === undefined || lo > p ? lo : p;
    row.p = p;
  }
  let q;
  for (let k = rows.length - 1; k >= 0; k--) {
    q = q === undefined || rows[k].hi < q ? rows[k].hi : q;
    rows[k].q = q;
  }
  refuse(rows.at(-1).p < rows[0].q, 'guest boot clock moved against its monotonic clock (suspend or discontinuity)');
  return rows.reduce((most, row) => (row.q - row.p > most ? row.q - row.p : most), 0n);
}

// Slowest rate a (ppm, at most nominal) from the whole window, and the
// largest time the guest clock missed against a over any pair of samples:
// max over i<j of ceil(a (r_j - s_i) / 10^6) - (m_j - m_i). Using a slower
// rate never needs a larger allowance, so the plan's separate checks hold.
export function slowBound(rows) {
  const first = rows[0];
  const last = rows.at(-1);
  const raw = floorDiv((last.m - first.m) * million, last.r - first.s);
  refuse(raw >= 1n, 'guest clock rate below 1 ppm');
  const a = raw < nominalPpm ? raw : nominalPpm;
  let best; let lost = 0n;
  for (const row of rows) {
    if (best !== undefined) {
      const missing = ceilDiv(a * row.r + best, million) - row.m;
      if (missing > lost) lost = missing;
    }
    const c = million * row.m - a * row.s;
    if (best === undefined || c > best) best = c;
  }
  return { raw_ppm: raw, ppm: a, lost_ns: lost };
}

// Fastest rate b (ppm, at least nominal) from the whole window, and the
// largest gain over b over any pair: max over i<j of
// (m_j + q_j) - (m_i + p_i) - floor(b (s_j - r_i) / 10^6), where q and p
// bound the boot clock's gain over the monotonic clock (zero when absent).
export function fastBound(rows) {
  const first = rows[0];
  const last = rows.at(-1);
  const span = last.s - first.r;
  refuse(span > 0n, 'window too short for a rate bound');
  const raw = ceilDiv((last.m - first.m) * million, span);
  const b = raw > nominalPpm ? raw : nominalPpm;
  let best; let gain = 0n;
  for (const row of rows) {
    if (best !== undefined) {
      const excess = row.m + (row.q ?? 0n) - floorDiv(b * row.s + best, million);
      if (excess > gain) gain = excess;
    }
    const d = million * (row.m + (row.p ?? 0n)) - b * row.r;
    if (best === undefined || d < best) best = d;
  }
  return { raw_ppm: raw, ppm: b, gain_ns: gain };
}

// Bounds for one guest window. `minimumNs` is the shortest Mac-observed
// window accepted. Returns the per-bound values and their derivation.
export function guestClockBounds(samples, { boot, minimumNs }) {
  const rows = readings(samples, boot);
  const first = rows[0];
  const last = rows.at(-1);
  refuse(last.s - first.r >= BigInt(minimumNs), 'window shorter than the minimum');
  const slow = slowBound(rows);
  const monotonicGain = fastBound(rows.map(({ s, r, m }) => ({ s, r, m }))).gain_ns;
  const bootGainBound = bootOffset(rows);
  const fast = fastBound(rows);
  const observerError = fast.gain_ns;
  const timers = rows.flatMap(row => row.timers);
  const dropped = rows.reduce((most, row) => (row.dropped > most ? row.dropped : most), 0);
  const period = BigInt(timerPeriodMs) * million;
  const deviations = timers.map(elapsed => elapsed - period);
  const wake = deviations.reduce((most, d) => (abs(d) > most ? abs(d) : most), 0n);
  const timerReason = dropped ? 'the guest dropped timer events' : timers.length ? null : 'no guest timer events';
  const roundTrips = rows.map(row => row.r - row.s);
  const bounds = {
    slow_ppm: String(slow.ppm), lost_ns: String(slow.lost_ns),
    fast_ppm: String(fast.ppm), observer_error_ns: String(observerError),
    controller_error_ns: timerReason ? null : String(observerError + wake),
  };
  return {
    samples: rows.length,
    bounds,
    derivation: {
      window_mac_ns: { inner: String(last.s - first.r), outer: String(last.r - first.s) },
      guest_monotonic_elapsed_ns: String(last.m - first.m),
      slow_rate: { raw_floor_ppm: String(slow.raw_ppm), reported_ppm: String(slow.ppm), clamped: slow.raw_ppm > nominalPpm },
      missing_against_slow_rate_ns: String(slow.lost_ns),
      fast_rate: { raw_ceil_ppm: String(fast.raw_ppm), reported_ppm: String(fast.ppm), clamped: fast.raw_ppm < nominalPpm },
      monotonic_gain_over_fast_rate_ns: String(monotonicGain),
      boot_gain_over_fast_rate_ns: String(fast.gain_ns),
      rate_uncertainty_ppm: String(fast.raw_ppm - slow.raw_ppm),
      largest_undetectable_boot_offset_growth_ns: String(bootGainBound),
      round_trip_ns: {
        min: String(roundTrips.reduce((a, b) => (b < a ? b : a))),
        max: String(roundTrips.reduce((a, b) => (b > a ? b : a))),
      },
      timer: {
        period_ns: String(period), events: timers.length, dropped,
        max_late_ns: String(deviations.reduce((a, d) => (d > a ? d : a), 0n)),
        max_early_ns: String(deviations.reduce((a, d) => (-d > a ? -d : a), 0n)),
        wake_error_ns: String(wake), refused: timerReason,
      },
    },
  };
}
