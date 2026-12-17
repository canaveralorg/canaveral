// A successful receipt covers a single local KVM lifecycle in one phase1 host.
import { randomBytes } from 'node:crypto';
import { digest, read, transfer } from './phase1-transfer.mjs';
import { bootMedia } from './phase1-media.mjs';

async function boot(guest, pin, image, kernelPin, busybox, busyboxPin) {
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
  };
  const sent = new Date().toISOString();
  const reply = await transfer(guest, 'boot-guest',
    [id, pin, kernelPin, expected.initrd_sha256, expected.base_sha256, marker], [kernel, initrd]);
  const received = new Date().toISOString();
  if (Object.entries(expected).some(([key, value]) => reply[key] !== value) ||
      typeof reply.commit !== 'string' || !/^[0-9a-f]{40}$/.test(reply.commit) ||
      reply.result !== 'real_qemu_kvm_boot passed' ||
      ![reply.kernel_release, reply.qemu_package].every(s => typeof s === 'string' && /^[\w.:+~-]{1,128}$/.test(s)) ||
      !Number.isSafeInteger(reply.uid) || reply.uid <= 0 ||
      !Number.isSafeInteger(reply.started) || !Number.isSafeInteger(reply.finished) ||
      reply.started <= 0 || reply.finished < reply.started) {
    throw new Error('Guest did not confirm the requested boot probe.');
  }
  console.log(JSON.stringify({
    guest, ...expected, busybox_sha256: busyboxPin, commit: reply.commit, uid: reply.uid,
    guest_kernel: reply.kernel_release, qemu_system_arm_package: reply.qemu_package,
    host_sent: sent, host_received: received, guest_start_unix: reply.started,
    guest_finish_unix: reply.finished, result: reply.result,
  }));
}

try {
  await boot(...process.argv.slice(2));
} catch (error) {
  console.error('lab: boot-probe failed:', error.message);
  process.exitCode = 1;
}
