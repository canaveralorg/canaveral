// Streamed to the Linux workers. /proc/uptime exposes CLOCK_BOOTTIME
// truncated to centiseconds. Keep the two monotonic reads around it.
import { readFileSync as readClockFile } from 'node:fs';
import { execFileSync as readClockSetting } from 'node:child_process';

function phase1ClockDiscipline() {
  const options = { encoding: 'utf8', env: { LC_ALL: 'C' }, timeout: 2000 };
  const processes = readClockSetting('/usr/bin/ps', ['-e', '-o', 'comm='], options);
  const daemons = new Set(['systemd-timesyn', 'systemd-timesyncd', 'chronyd', 'chrony',
    'ntpd', 'ntpsec', 'openntpd', 'ptp4l', 'phc2sys', 'timemaster', 'ts2phc']);
  const time_daemons = [...new Set(processes.trim().split(/\s+/).filter(name => daemons.has(name))
    .map(name => name === 'systemd-timesyn' ? 'systemd-timesyncd' : name))].sort();
  const settings = readClockSetting('/usr/sbin/adjtimex', ['--print'], options);
  const tick = /^[ \t]*tick:[ \t]+(\d+)[ \t]*$/m.exec(settings);
  const frequency = /^[ \t]*frequency:[ \t]+(-?\d+)[ \t]*$/m.exec(settings);
  if (!tick || !frequency) throw new Error('Cannot read phase 1 guest adjtimex settings');
  return { time_daemons, tick_us: Number(tick[1]), frequency_scaled_ppm: Number(frequency[1]) };
}

export function phase1ClockSample() {
  const discipline = phase1ClockDiscipline();
  const boot = readClockFile('/proc/sys/kernel/random/boot_id', 'utf8').trim();
  const monotonic = process.hrtime.bigint();
  const uptime = /^(\d+)\.(\d{2}) /.exec(readClockFile('/proc/uptime', 'utf8'));
  if (!uptime) throw new Error('Invalid phase 1 guest uptime');
  const realtime = BigInt(Date.now()) * 1_000_000n;
  const monotonicAfter = process.hrtime.bigint();
  return {
    boot, discipline,
    boottime_ns: String(BigInt(uptime[1] + uptime[2]) * 10_000_000n),
    monotonic_ns: String(monotonic),
    monotonic_after_ns: String(monotonicAfter),
    realtime_ns: String(realtime),
  };
}
