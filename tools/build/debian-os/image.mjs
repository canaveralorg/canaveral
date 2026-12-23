import { execFileSync } from 'node:child_process';
import { closeSync, fstatSync, mkdtempSync, openSync, readSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { kernelCopies, rootAllowlist, rootEntries } from './inventory.mjs';

function fileBytes(stat, path) {
  if (!stat.isFile() || !Number.isSafeInteger(stat.size) || stat.size <= 0) {
    throw new Error(`Expected a nonempty regular file: ${path}`);
  }
  return stat.size;
}

function readArtifact(path, inspect) {
  const fd = openSync(path, 'r');
  try {
    const bytes = fileBytes(fstatSync(fd), path);
    function read(offset, length) {
      if (offset > bytes || length > bytes - offset) throw new Error(`Truncated artifact: ${path}`);
      const buffer = Buffer.alloc(length);
      if (readSync(fd, buffer, 0, length, offset) !== length) throw new Error(`Short read: ${path}`);
      return buffer;
    }
    return inspect(bytes, read);
  } finally {
    closeSync(fd);
  }
}

export function measureErofs(path) {
  return readArtifact(path, (slotBytes, read) => {
    // The slot includes repart padding. Use the single-device EROFS geometry.
    const superblock = read(1024, 128);
    const blockBits = superblock[12];
    const features = superblock.readUInt32LE(80);
    const extraDevices = superblock.readUInt16LE(86);
    if (superblock.readUInt32LE(0) !== 0xe0f5e1e2 || blockBits < 9 || blockBits > 16 ||
        (features & 0x80) !== 0 || extraDevices !== 0) {
      throw new Error(`Expected a single-device, 32-bit EROFS image: ${path}`);
    }
    const filesystemBytes = superblock.readUInt32LE(36) * 2 ** blockBits;
    if (filesystemBytes < 1024 + superblock.length || filesystemBytes > slotBytes) {
      throw new Error(`Invalid EROFS filesystem length: ${path}`);
    }
    return { slotBytes, filesystemBytes };
  });
}

const architectures = new Map([[0xaa64, 'arm64'], [0x8664, 'amd64']]);

export function measureUki(path, copyInitrd) {
  return readArtifact(path, (bytes, read) => {
    const dos = read(0, 64);
    const peOffset = dos.readUInt32LE(60);
    const pe = read(peOffset, 24);
    const architecture = architectures.get(pe.readUInt16LE(4));
    const count = pe.readUInt16LE(6);
    const optionalSize = pe.readUInt16LE(20);
    if (dos.toString('ascii', 0, 2) !== 'MZ' || pe.readUInt32LE(0) !== 0x4550 || !architecture ||
        count === 0 || count > 96 || optionalSize < 70 || read(peOffset + 24, 70).readUInt16LE(68) !== 10) {
      throw new Error(`Expected an arm64 or amd64 EFI application: ${path}`);
    }
    const tableOffset = peOffset + pe.length + optionalSize;
    const table = read(tableOffset, count * 40);
    const sections = new Map();
    for (let offset = 0; offset < table.length; offset += 40) {
      const name = table.toString('ascii', offset, offset + 8).replace(/\0.*$/, '');
      if (name !== '.linux' && name !== '.initrd') continue;
      const size = table.readUInt32LE(offset + 8);
      const rawSize = table.readUInt32LE(offset + 16);
      const start = table.readUInt32LE(offset + 20);
      if (sections.has(name) || !size || size > rawSize || start < tableOffset + table.length || rawSize > bytes - start) {
        throw new Error(`Invalid ${name} UKI section: ${path}`);
      }
      sections.set(name, { size, start });
    }
    if (!sections.has('.linux') || !sections.has('.initrd')) throw new Error(`UKI needs a kernel and initrd: ${path}`);
    const kernel = sections.get('.linux');
    const initrd = sections.get('.initrd');
    if (kernel.start < initrd.start + initrd.size && initrd.start < kernel.start + kernel.size) {
      throw new Error(`Overlapping UKI kernel and initrd: ${path}`);
    }
    if (copyInitrd) copyInitrd(read(initrd.start, initrd.size));
    return { architecture, bytes, kernelBytes: kernel.size, initrdBytes: initrd.size };
  });
}

export function measureImage(rootImage, ukiPath, packs) {
  const root = measureErofs(rootImage);
  const dir = mkdtempSync(join(tmpdir(), 'debian-os-image-'));
  try {
    const initrdPath = join(dir, 'initrd');
    const uki = measureUki(ukiPath, initrd => writeFileSync(initrdPath, initrd));
    const extracted = join(dir, 'root');
    execFileSync('fsck.erofs', [`--extract=${extracted}`, '--no-preserve-owner', '--preserve-perms', '--', rootImage]);
    const entries = rootEntries(extracted);
    const initrdList = execFileSync('lsinitramfs', [initrdPath], { encoding: 'utf8', maxBuffer: 8 * 1024 * 1024 });
    const initrdAllowlist = [...new Set(initrdList.split('\n').map(path => path.replace(/^\.\//, '')).filter(path => path && path !== '.'))].sort();
    if (!initrdAllowlist.length) throw new Error('Empty initrd listing');
    const packBytes = Object.fromEntries([...packs].map(([name, path]) => [name, fileBytes(statSync(path), path)]));
    return { architecture: uki.architecture,
      root, uki, coreBytes: root.filesystemBytes + uki.bytes, packBytes,
      kernelCopies: kernelCopies(entries), rootAllowlist: rootAllowlist(entries), initrdAllowlist };
  } finally {
    // fsck.erofs may preserve restrictive directory modes. This scratch tree
    // is removed after inventory by the same Linux build account that made it.
    rmSync(dir, { recursive: true, force: true });
  }
}

export function validateImage(report, policy) {
  const errors = [];
  if (!policy || !['arm64', 'amd64'].includes(policy.architecture) || !validLimit(policy.maxCoreBytes) ||
      !validLimit(policy.maxInitrdBytes) || !validAllowlist(policy.rootAllowlist, entry =>
        entry && typeof entry.path === 'string' && entry.path.startsWith('/') &&
        (entry.type === 'directory' || (entry.type === 'file' && typeof entry.executable === 'boolean') ||
        (entry.type === 'symlink' && typeof entry.target === 'string'))) ||
      !validAllowlist(policy.initrdAllowlist, path => typeof path === 'string' && path.length > 0) ||
      !policy.maxPackBytes || typeof policy.maxPackBytes !== 'object' || Array.isArray(policy.maxPackBytes) ||
      !Object.values(policy.maxPackBytes).every(validLimit)) {
    throw new Error('Policy requires architecture, positive core/initrd/pack limits, and both reviewed allowlists');
  }
  if (new Set(policy.rootAllowlist.map(entry => entry.path)).size !== policy.rootAllowlist.length ||
      new Set(policy.initrdAllowlist).size !== policy.initrdAllowlist.length) throw new Error('Duplicate allowlist paths');
  if (report.architecture !== policy.architecture) errors.push(`Architecture ${report.architecture} does not match ${policy.architecture}`);
  checkLimit('Core', report.coreBytes, policy.maxCoreBytes);
  checkLimit('Initrd', report.uki.initrdBytes, policy.maxInitrdBytes);
  for (const [name, bytes] of Object.entries(report.packBytes)) {
    if (!Object.hasOwn(policy.maxPackBytes, name)) errors.push(`Unlisted pack: ${name}`);
    else checkLimit(`Pack ${name}`, bytes, policy.maxPackBytes[name]);
  }
  for (const name of Object.keys(policy.maxPackBytes)) {
    if (!Object.hasOwn(report.packBytes, name)) errors.push(`Missing pack: ${name}`);
  }
  for (const copy of report.kernelCopies) errors.push(`Kernel copy in root: ${copy.path}`);
  const allowedRoot = new Map(policy.rootAllowlist.map(entry => [entry.path, entry]));
  for (const entry of report.rootAllowlist) {
    const allowed = allowedRoot.get(entry.path);
    if (!allowed) errors.push(`Unlisted root path: ${entry.path}`);
    else if (entry.type !== allowed.type || entry.executable !== allowed.executable || entry.target !== allowed.target) {
      errors.push(`Changed root entry: ${entry.path}`);
    }
    allowedRoot.delete(entry.path);
  }
  for (const path of allowedRoot.keys()) errors.push(`Missing root path: ${path}`);
  const allowedInitrd = new Set(policy.initrdAllowlist);
  for (const path of report.initrdAllowlist) {
    if (!allowedInitrd.delete(path)) errors.push(`Unlisted initrd path: ${path}`);
  }
  for (const path of allowedInitrd) errors.push(`Missing initrd path: ${path}`);
  return errors;

  function checkLimit(label, bytes, max) {
    if (bytes > max) errors.push(`${label} is ${bytes} bytes, above its ${max}-byte limit`);
  }
}

function validLimit(value) {
  return Number.isSafeInteger(value) && value > 0;
}

function validAllowlist(list, predicate) {
  return Array.isArray(list) && list.length > 0 && list.every(predicate);
}
