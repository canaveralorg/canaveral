import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { measureErofs, measureUki, validateImage } from './debian-os/image.mjs';
import { readInventory, rootAllowlist, rootEntries } from './debian-os/inventory.mjs';

const cli = fileURLToPath(new URL('./debian-os.mjs', import.meta.url));
function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), 'debian-os-test-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  function write(name, data = '', mode = 0o644) {
    const path = join(dir, name);
    mkdirSync(dirname(path), { recursive: true });
    writeFileSync(path, data, { mode });
    return path;
  }
  return { dir, write };
}

function rootSlot() {
  const raw = Buffer.alloc(32768);
  raw.writeUInt32LE(0xe0f5e1e2, 1024);
  raw[1036] = 12;
  raw.writeUInt32LE(3, 1060);
  return raw;
}

function bootFile(machine) {
  const uki = Buffer.alloc(1024);
  uki.write('MZ');
  uki.writeUInt32LE(64, 60);
  uki.writeUInt32LE(0x4550, 64);
  uki.writeUInt16LE(machine, 68);
  uki.writeUInt16LE(2, 70);
  uki.writeUInt16LE(240, 84);
  uki.writeUInt16LE(0x20b, 88);
  uki.writeUInt16LE(10, 156);
  for (const [index, name, size, offset] of [[0, '.linux', 13, 512], [1, '.initrd', 7, 768]]) {
    const entry = 328 + index * 40;
    uki.write(name, entry);
    uki.writeUInt32LE(size, entry + 8);
    uki.writeUInt32LE(256, entry + 16);
    uki.writeUInt32LE(offset, entry + 20);
  }
  uki.write('fixture', 768);
  return uki;
}

function packageRecord(name, status = 'install ok installed') {
  return `Package: ${name}\nStatus: ${status}\nArchitecture: arm64\nVersion: 1.0\nInstalled-Size: 24\nDescription: fixture\n Package: continuation text`;
}

test('inventories installed Debian packages, built-ins, packs, firmware and module dependencies', t => {
  const { dir, write } = fixture(t);
  write('var/lib/dpkg/status', [packageRecord('systemd'), packageRecord('linux-image-6.12.63+deb13-arm64'),
    packageRecord('initramfs-tools'), packageRecord('apt'), packageRecord('unknown-package'),
    packageRecord('removed-package', 'deinstall ok config-files')].join('\n\n'));
  const modules = 'usr/lib/modules/6.12.63';
  const virtio = 'kernel/drivers/net/virtio_net.ko.xz';
  const dependency = 'kernel/drivers/virtio/virtio.ko.xz';
  const files = [virtio, dependency, 'kernel/drivers/net/wireless/intel/iwlwifi/iwlwifi.ko.zst',
    'kernel/drivers/net/ethernet/mellanox/mlx5/core/mlx5_core.ko', 'kernel/drivers/ufs/core/ufshcd-core.ko.gz',
    'kernel/drivers/net/can/vcan.ko'];
  for (const file of files) write(`${modules}/${file}`, 'driver');
  write(`${modules}/modules.builtin`, 'kernel/fs/erofs/erofs.ko\n');
  write(`${modules}/modules.dep`, `${virtio}: ${dependency}\n${dependency}:\n`);
  write(`${modules}/vmlinuz`, 'kernel');
  write('boot/initrd.img-6.12.63', 'generic initrd');
  write('usr/lib/firmware/iwlwifi-fixture.ucode', 'firmware');
  symlinkSync('usr/lib', join(dir, 'lib'));
  const inventory = readInventory(dir);
  assert.deepEqual(Object.fromEntries(inventory.packages.map(({ name, need }) => [name, need])), {
    systemd: 'start', 'linux-image-6.12.63+deb13-arm64': 'start', 'initramfs-tools': 'build', apt: 'remove', 'unknown-package': 'review',
  });
  const groups = new Map(inventory.drivers.map(driver => [driver.module, driver.group]));
  assert.deepEqual(files.map(path => groups.get(path)), ['core', 'review', 'wifi', 'network', 'storage', 'excluded']);
  assert.ok(inventory.drivers.some(driver => driver.builtIn && driver.group === 'core'));
  assert.deepEqual(inventory.dependencyReview, [{ release: '6.12.63', module: virtio, dependency, group: 'review' }]);
  assert.equal(inventory.firmware[0].bytes, 8);
  assert.equal(inventory.initrds[0].bytes, 14);
  assert.equal(inventory.kernels[0].bytes, 6);
  assert.equal(inventory.drivers.length, files.length + 1);
});

test('measures filesystem blocks and both UKI components on arm64 and amd64', t => {
  const { write } = fixture(t);
  assert.deepEqual(measureErofs(write('slot.raw', rootSlot())), { slotBytes: 32768, filesystemBytes: 12288 });
  for (const [machine, architecture] of [[0xaa64, 'arm64'], [0x8664, 'amd64']]) {
    assert.deepEqual(measureUki(write(architecture, bootFile(machine)), data => assert.equal(data.toString(), 'fixture')),
      { architecture, bytes: 1024, kernelBytes: 13, initrdBytes: 7 });
  }
});

test('rejects truncated images, impossible EROFS geometry, and out-of-bounds UKI sections', t => {
  const { write } = fixture(t);
  const raw = rootSlot();
  const uki = bootFile(0xaa64);
  assert.throws(() => measureErofs(write('short', raw.subarray(0, 512))), /Truncated artifact/);
  raw.writeUInt32LE(10, 1060);
  assert.throws(() => measureErofs(write('oversized', raw)), /Invalid EROFS filesystem length/);
  assert.throws(() => measureUki(write('truncated-uki', uki.subarray(0, 1000))), /Invalid .initrd UKI section/);
  uki.writeUInt32LE(512, 388);
  assert.throws(() => measureUki(write('overlapping-uki', uki)), /Overlapping UKI kernel and initrd/);
});

test('the CLI measures fixture artifacts and enforces a reviewed policy', t => {
  const { dir, write } = fixture(t);
  const root = write('slot.raw', rootSlot());
  const uki = write('boot.efi', bootFile(0xaa64));
  const pack = write('wifi.raw', 'pack');
  const binary = write('tree/usr/bin/example', 'example', 0o755);
  write('tree/etc/config', 'config');
  symlinkSync('example', join(dirname(binary), 'alias'));
  const allowlist = rootAllowlist(rootEntries(join(dir, 'tree')));
  // Use host-tool stand-ins. They check the CLI passes the intended slot and
  // the exact embedded initrd payload, without building any OS image.
  write('bin/fsck.erofs', `#!/bin/sh
[ "$5" = "$FIXTURE_DIR/slot.raw" ] || exit 3
cp -R "$FIXTURE_DIR/tree" "\${1#--extract=}"
`, 0o755);
  write('bin/lsinitramfs', `#!/bin/sh
[ "$(cat "$1")" = fixture ] || exit 3
printf '.\\n./init\\nusr/lib/modules\\n'
`, 0o755);
  const policy = { architecture: 'arm64', maxCoreBytes: 13312, maxInitrdBytes: 7, maxPackBytes: { wifi: 4 },
    rootAllowlist: allowlist, initrdAllowlist: ['init', 'usr/lib/modules'] };
  const policyFile = write('policy.json', JSON.stringify(policy));
  function run() {
    return spawnSync(process.execPath, [cli, 'measure', root, uki, '--pack', `wifi=${pack}`, '--policy', policyFile],
      { encoding: 'utf8', env: { ...process.env, PATH: `${dir}/bin:${process.env.PATH}`, FIXTURE_DIR: dir } });
  }
  const accepted = run();
  assert.equal(accepted.status, 0, accepted.stderr);
  assert.equal(JSON.parse(accepted.stdout).coreBytes, 13312);
  assert.deepEqual(JSON.parse(accepted.stdout).packBytes, { wifi: 4 });
  write('tree/usr/bin/ssh', 'unexpected', 0o755);
  write('tree/usr/lib/modules/6.12/vmlinuz', 'kernel');
  const rejected = run();
  assert.equal(rejected.status, 1);
  assert.match(rejected.stderr, /Unlisted root path: \/usr\/bin\/ssh/);
  assert.match(rejected.stderr, /Kernel copy in root: \/usr\/lib\/modules\/6.12\/vmlinuz/);
  assert.equal(JSON.parse(rejected.stdout).coreBytes, 13312);
});

test('rejects size growth, changed entry types or links, missing entries, and wrong architecture', () => {
  const report = { architecture: 'amd64', coreBytes: 101, uki: { initrdBytes: 21 }, packBytes: { wifi: 11, storage: 1 },
    kernelCopies: [], rootAllowlist: [{ path: '/sbin/tool', type: 'symlink', target: 'other' },
      { path: '/usr/bin/service', type: 'file', executable: true }], initrdAllowlist: ['init', 'bin/sh'] };
  const policy = { architecture: 'arm64', maxCoreBytes: 100, maxInitrdBytes: 20, maxPackBytes: { wifi: 10, network: 1 },
    rootAllowlist: [{ path: '/sbin/tool', type: 'symlink', target: 'tool' }, { path: '/usr/bin/service', type: 'file', executable: false },
      { path: '/etc', type: 'directory' }], initrdAllowlist: ['init', 'conf'] };
  assert.deepEqual(validateImage(report, policy), [
    'Architecture amd64 does not match arm64', 'Core is 101 bytes, above its 100-byte limit',
    'Initrd is 21 bytes, above its 20-byte limit', 'Pack wifi is 11 bytes, above its 10-byte limit',
    'Unlisted pack: storage', 'Missing pack: network', 'Changed root entry: /sbin/tool', 'Changed root entry: /usr/bin/service',
    'Missing root path: /etc', 'Unlisted initrd path: bin/sh', 'Missing initrd path: conf',
  ]);
  assert.throws(() => validateImage(report, { ...policy, rootAllowlist: [] }), /reviewed allowlists/);
});
