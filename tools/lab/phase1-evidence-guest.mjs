// Streamed to the Linux workers. /proc/uptime exposes CLOCK_BOOTTIME
// truncated to centiseconds. Keep the two monotonic reads around it.
import { readFileSync as readClockFile } from 'node:fs';

export function phase1ClockSample() {
  const boot = readClockFile('/proc/sys/kernel/random/boot_id', 'utf8').trim();
  const monotonic = process.hrtime.bigint();
  const uptime = /^(\d+)\.(\d{2}) /.exec(readClockFile('/proc/uptime', 'utf8'));
  if (!uptime) throw new Error('Invalid phase 1 guest uptime');
  const realtime = BigInt(Date.now()) * 1_000_000n;
  const monotonicAfter = process.hrtime.bigint();
  return {
    boot,
    boottime_ns: String(BigInt(uptime[1] + uptime[2]) * 10_000_000n),
    monotonic_ns: String(monotonic),
    monotonic_after_ns: String(monotonicAfter),
    realtime_ns: String(realtime),
  };
}
