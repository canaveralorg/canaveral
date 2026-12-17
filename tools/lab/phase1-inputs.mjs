import { digest, read } from './phase1-transfer.mjs';
import { bootMedia } from './phase1-media.mjs';
import { parseRecord } from '../release/package.mjs';

export function supervisedBuild(path, pin) {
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

export function verifiedMedia(image, kernelPin, busybox, busyboxPin) {
  const kernel = read(image, 128 * 1024 * 1024);
  const tools = read(busybox, 16 * 1024 * 1024);
  if (digest(kernel) !== kernelPin || digest(tools) !== busyboxPin) {
    throw new Error('Boot media differs from the trusted input digests.');
  }
  const { initrd, marker } = bootMedia(kernel, tools);
  return { kernel, initrd, marker };
}
