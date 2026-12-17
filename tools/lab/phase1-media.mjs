import { createHash } from 'node:crypto';

const sha256 = bytes => createHash('sha256').update(bytes).digest();
const empty = Buffer.alloc(0);

function checkKernel(kernel) {
  // The ARM64 Linux Image has a 64-byte boot header. Its effective image
  // size can include zero-filled memory beyond the end of the file.
  if (!Buffer.isBuffer(kernel) || kernel.length <= 64 ||
      kernel.readUInt32LE(56) !== 0x644d5241 ||
      kernel.readBigUInt64LE(16) < 64n || (kernel[24] & 1) !== 0) {
    throw new Error('Expected a raw little-endian ARM64 Linux Image.');
  }
}

function checkBusybox(busybox) {
  const invalid = () => new Error('Expected a static little-endian ARM64 BusyBox ELF executable.');
  if (!Buffer.isBuffer(busybox) || busybox.length < 64 || busybox.length > 0xffffffff ||
      busybox.readUInt32BE(0) !== 0x7f454c46 ||
      busybox[4] !== 2 || busybox[5] !== 1 || busybox[6] !== 1 ||
      busybox.readUInt16LE(18) !== 183 || busybox.readUInt32LE(20) !== 1 ||
      busybox.readUInt16LE(52) !== 64 || busybox.readUInt16LE(54) !== 56) {
    throw invalid();
  }
  const type = busybox.readUInt16LE(16);
  const entry = busybox.readBigUInt64LE(24);
  const table = busybox.readBigUInt64LE(32);
  const count = busybox.readUInt16LE(56);
  const limit = BigInt(busybox.length);
  if ((type !== 2 && type !== 3) || count === 0 || count === 0xffff ||
      table < 64n || table + BigInt(count * 56) > limit) {
    throw invalid();
  }

  let executableEntry = false;
  for (let index = 0; index < count; index++) {
    const at = Number(table) + index * 56;
    const segment = busybox.readUInt32LE(at);
    if (segment === 3) throw invalid(); // PT_INTERP
    if (segment !== 1 && segment !== 2) continue; // PT_LOAD and PT_DYNAMIC
    const offset = busybox.readBigUInt64LE(at + 8);
    const address = busybox.readBigUInt64LE(at + 16);
    const size = busybox.readBigUInt64LE(at + 32);
    const memorySize = busybox.readBigUInt64LE(at + 40);
    if (offset + size > limit || size > memorySize) throw invalid();

    if (segment === 1) {
      const executable = (busybox.readUInt32LE(at + 4) & 1) !== 0;
      if (executable && entry >= address && entry < address + size) executableEntry = true;
      continue;
    }

    // Static PIE can have a dynamic table for self-relocation.
    if (size % 16n !== 0n) throw invalid();
    let terminated = false;
    for (let position = Number(offset); position < Number(offset + size); position += 16) {
      const tag = busybox.readBigInt64LE(position);
      if (tag === 0n) { // DT_NULL
        terminated = true;
        break;
      }
      if (tag === 1n || tag === 0x7ffffffdn || tag === 0x7fffffffn) throw invalid(); // Library dependencies
    }
    if (!terminated) throw invalid();
  }
  if (!executableEntry) throw invalid();
}

function padding(length, alignment) {
  return Buffer.alloc((alignment - length % alignment) % alignment);
}

function newcEntry(inode, name, mode, data, major, minor) {
  const filename = Buffer.from(`${name}\0`, 'ascii');
  // newc: inode, mode, uid, gid, nlink, mtime, filesize, dev(2), rdev(2), namesize, check.
  const fields = [inode, mode, 0, 0, 1, 0, data.length, 0, 0, major, minor, filename.length, 0];
  const header = Buffer.from('070701' + fields.map(value => value.toString(16).padStart(8, '0')).join(''), 'ascii');
  return [header, filename, padding(header.length + filename.length, 4), data, padding(data.length, 4)];
}

/** Build the lab initramfs from buffers whose expected SHA-256 digests the caller verified. */
export function bootMedia(kernel, busybox) {
  checkKernel(kernel);
  checkBusybox(busybox);

  const marker = 'CANAVERAL_PHASE1_BOOT_' + createHash('sha256')
    .update('canaveral-phase1-boot-media-v1\0').update(sha256(kernel)).update(sha256(busybox)).digest('hex');
  const init = Buffer.from(`#!/bin/busybox sh
exec </dev/null >/dev/console 2>&1
/bin/busybox printf '%s\\n' '${marker}'
while /bin/busybox sleep 5; do
    /bin/busybox printf '%s\\n' 'CANAVERAL_PHASE1_HEARTBEAT'
done
`, 'ascii');

  const entries = [
    ['bin', 0o40755],
    ['bin/busybox', 0o100755, busybox],
    ['dev', 0o40755],
    ['dev/console', 0o20600, empty, 5, 1],
    ['dev/null', 0o20666, empty, 1, 3],
    ['init', 0o100755, init],
    ['TRAILER!!!', 0],
  ];
  const chunks = entries.flatMap(([name, mode, data = empty, major = 0, minor = 0], index) =>
    newcEntry(index + 1, name, mode, data, major, minor));
  const length = chunks.reduce((total, chunk) => total + chunk.length, 0);
  return { initrd: Buffer.concat([...chunks, padding(length, 512)]), marker };
}
