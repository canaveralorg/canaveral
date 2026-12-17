// A successful receipt covers a single local KVM lifecycle in one phase1 host.
import { randomBytes } from 'node:crypto';
import { digest, read, transfer } from './phase1-transfer.mjs';
import { bootMedia } from './phase1-media.mjs';
import { parseRecord } from '../release/package.mjs';

const supervisorTest = 'node_enrolment::control::renewal_tests::vm_placement_tests::process::separate_supervisor_confirms_real_kvm_watchdog_halt';

// Keep boot-clock nanoseconds as decimal strings in receipts. Converting
// them to JSON numbers would round values on long-running hosts.
function renewalEvidence({ observations, helper_sha256, supervisor_sha256 }) {
  const invalid = () => { throw new Error('Invalid supervised KVM observations.'); };
  if (![helper_sha256, supervisor_sha256].every(s => typeof s === 'string' && /^[a-f0-9]{64}$/.test(s)) ||
      !Array.isArray(observations) || observations.length !== 4 ||
      !observations.every(s => typeof s === 'string')) invalid();
  const boot = /^QEMU run ([a-f0-9-]+) boot marker observed at boot-clock (\d+) ns \(first due (\d+) ns\)$/.exec(observations[0]);
  const arm = /^run ([a-f0-9-]+) first due (\d+) ns, renewed request (\d+) ns, renewed due (\d+) ns$/.exec(observations[1]);
  const live = /^QEMU run ([a-f0-9-]+) reported Running at boot-clock (\d+) ns \(first due (\d+) ns, renewed due (\d+) ns\)$/.exec(observations[2]);
  const halt = /^QEMU run ([a-f0-9-]+) halt record observed at boot-clock (\d+) ns \(renewed completion bound (\d+) ns\); Stopped observed at (\d+) ns$/.exec(observations[3]);
  if (!boot || !arm || !live || !halt ||
      !/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(boot[1]) || /^0+$/.test(boot[1].replaceAll('-', '')) ||
      [arm, live, halt].some(row => row[1] !== boot[1]) ||
      boot[3] !== arm[2] || live[3] !== arm[2] || live[4] !== arm[4]) invalid();
  const times = {
    boot: boot[2], first_due: arm[2], renewed_sent: arm[3], renewed_due: arm[4],
    running: live[2], halt_record: halt[2], complete_by: halt[3], stopped: halt[4],
  };
  const [marker, first, sent, due, running, recorded, bound, stopped] = Object.values(times).map(BigInt);
  const start = first - 90_000_000_000n;
  if (start < 0n || marker < start || marker >= start + 30_000_000_000n ||
      sent < marker || sent < start + 12_000_000_000n || sent >= first ||
      due !== sent + 90_000_000_000n || running <= first || running >= due ||
      bound !== due + 2_200_000_000n || recorded < due || recorded > bound ||
      stopped < recorded || stopped > bound || bound > 0xffffffffffffffffn) invalid();
  return { generation: boot[1], boot_clock_ns: times, helper_sha256, supervisor_sha256 };
}

function supervisedBuild(path, pin) {
  const bytes = read(path, 65536);
  if (digest(bytes) !== pin) throw new Error('The phase1.json digest differs from the builder pin.');
  const { target, commit, binaries } = parseRecord(bytes);
  const names = ['canaverald', 'canaveral', 'qemu-helper', 'qemu-native', 'vm-supervisor'];
  if (target !== 'linux-arm64' || typeof commit !== 'string' || !/^[0-9a-f]{40}$/.test(commit) ||
      !Array.isArray(binaries) || binaries.length !== names.length ||
      names.some((name, i) => binaries[i].name !== name || !/^[a-f0-9]{64}$/.test(binaries[i].sha256))) {
    throw new Error('Expected a supervised phase 1 build.');
  }
  return { commit, helper_sha256: binaries[2].sha256, supervisor_sha256: binaries[4].sha256 };
}

async function boot(verb, guest, pin, image, kernelPin, busybox, busyboxPin, manifest) {
  const renewal = verb === 'renewal-probe';
  if (!renewal && verb !== 'boot-probe') throw new Error('Invalid probe arguments.');
  const kernel = read(image, 128 * 1024 * 1024);
  const tools = read(busybox, 16 * 1024 * 1024);
  if (digest(kernel) !== kernelPin || digest(tools) !== busyboxPin) {
    throw new Error('Boot media differs from the trusted input digests.');
  }
  const { initrd, marker } = bootMedia(kernel, tools);
  const id = randomBytes(16).toString('hex');
  const expected = {
    run_id: id, build_sha256: pin, kernel_sha256: kernelPin, initrd_sha256: digest(initrd),
    base_sha256: digest(Buffer.alloc(1024 * 1024)), marker,
    ...(renewal ? supervisedBuild(manifest, pin) : {}),
  };
  const sent = new Date().toISOString();
  const args = [id, pin, kernelPin, expected.initrd_sha256, expected.base_sha256, marker];
  if (renewal) args.unshift('renewal', expected.commit);
  const reply = await transfer(guest, 'boot-guest', args, [kernel, initrd], renewal ? 510_000 : undefined);
  const received = new Date().toISOString();
  if (Object.entries(expected).some(([key, value]) => reply[key] !== value) ||
      typeof reply.commit !== 'string' || !/^[0-9a-f]{40}$/.test(reply.commit) ||
      reply.result !== (renewal ? supervisorTest + ' passed' : 'real_qemu_kvm_boot passed') ||
      ![reply.kernel_release, reply.qemu_package].every(s => typeof s === 'string' && /^[\w.:+~-]{1,128}$/.test(s)) ||
      !Number.isSafeInteger(reply.uid) || reply.uid <= 0 ||
      !Number.isSafeInteger(reply.started) || !Number.isSafeInteger(reply.finished) ||
      reply.started <= 0 || reply.finished < reply.started) {
    throw new Error(`Guest did not confirm the requested ${verb}.`);
  }
  console.log(JSON.stringify({
    guest, ...expected, busybox_sha256: busyboxPin, commit: reply.commit, uid: reply.uid,
    guest_kernel: reply.kernel_release, qemu_system_arm_package: reply.qemu_package,
    host_sent: sent, host_received: received, guest_start_unix: reply.started,
    guest_finish_unix: reply.finished, result: reply.result,
    ...(renewal ? renewalEvidence(reply) : {}),
  }));
}

try {
  await boot(...process.argv.slice(2));
} catch (error) {
  console.error(`lab: ${process.argv[2]} failed:`, error.message);
  process.exitCode = 1;
}
