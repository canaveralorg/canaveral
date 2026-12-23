import { lstatSync, readFileSync, readdirSync, readlinkSync } from 'node:fs';
import { join } from 'node:path';

// Candidate packages that contribute to the installed system. The first
// package capture exposes transitive packages that still need a disposition.
const packageReasons = new Map(Object.entries({
  'base-files': ['start', 'Debian filesystem layout and distribution metadata'],
  'libc6': ['start', 'Shared C library for Debian system binaries'],
  'systemd': ['start', 'PID 1, networkd, and service supervision'],
  'systemd-boot': ['update', 'UEFI boot entries, trial boot counting, and fallback'],
  'systemd-boot-efi': ['start', 'UEFI boot loader and unified kernel image stubs'],
  'systemd-container': ['review', 'Check which installed tools, if any, are needed for runtime add-ons'],
  udev: ['start', 'Device discovery and module autoloading'],
  kmod: ['start', 'Module loading for the boot disk and node hardware'],
  dbus: ['run', 'System bus for daemon and service-manager interactions'],
  'ca-certificates': ['update', 'TLS trust roots for downloads'],
  'systemd-sysext': ['install-runtimes', 'Activates system extension images'],
}));

function packageReason(name) {
  if (/^linux-image-(?:amd64|arm64|[0-9][a-z0-9.+~-]*-(?:amd64|arm64))$/.test(name)) {
    return ['start', 'Debian kernel and its matching modules'];
  }
  if (/^(?:initramfs-tools(?:-core|-bin)?|systemd-ukify)$/.test(name)) {
    return ['build', 'Assemble the initrd or UKI on the builder'];
  }
  if (/^(?:apt(?:-utils)?|dpkg|openssh-(?:server|client|sftp-server)|(?:ba|da)sh|perl(?:-base)?|containerd|runc|qemu(?:-.+)?)$/.test(name)) {
    return ['remove', 'Shell, package, SSH, interpreter, or runtime tooling outside the shipped core'];
  }
  return packageReasons.get(name) ?? ['review', 'Identify the retained files and the core capability that needs them'];
}

// Order matters: select common hardware before the corresponding pack.
const driverRules = [
  [/^(?:drivers\/net\/wireless|net\/(?:wireless|mac80211))\//, 'wifi', 'Wi-Fi NICs and wireless protocol support'],
  [/^(?:drivers\/net\/(?:can|hamradio)|net\/can)\//, 'excluded', 'Fieldbus and amateur radio do not carry the node network'],
  [/^drivers\/gpu\//, 'excluded', 'GPU drivers belong in runtime add-ons'],
  [/^drivers\/net\/(?:virtio_net|ethernet\/intel\/(?:e1000\/e1000|e1000e\/e1000e|igb\/igb|igc\/igc)|ethernet\/realtek\/r8169)$/, 'core', 'Common wired or virtual node network'],
  [/^(?:drivers\/net|net)\//, 'network', 'Additional network devices and protocol modules'],
  [/^(?:drivers\/(?:ata\/(?:ahci|libahci|libata)|nvme\/host\/(?:nvme|nvme-core)|block\/virtio_blk|scsi\/(?:sd_mod|scsi_mod|scsi_common|virtio_scsi)|usb\/storage\/(?:usb-storage|uas)|usb\/host\/(?:xhci-hcd|xhci-pci|xhci-plat-hcd))|fs\/(?:erofs\/erofs|ext4\/ext4|jbd2\/jbd2|mbcache))$/, 'core', 'Common UEFI boot and state storage or its filesystems'],
  [/^(?:drivers\/(?:ata|nvme|scsi|block|ufs|mmc|md|mtd|usb\/(?:storage|host))|fs)\//, 'storage', 'Additional storage controllers, media, or filesystems'],
];

const moduleSuffix = /\.ko(?:\.(?:xz|zst|gz))?$/;
const modulePath = /^\/(?:usr\/)?lib\/modules\/([^/]+)\/(.+)$/;
const duplicateKernel = /^\/(?:usr\/)?lib\/modules\/[^/]+\/(?:vmlinuz|vmlinux|Image)(?:\.(?:gz|xz|zst))?$/;

function driverGroup(path) {
  const name = path.replace(/^kernel\//, '').replace(moduleSuffix, '');
  const [, group, reason] = driverRules.find(([pattern]) => pattern.test(name)) ??
    [null, 'review', 'Check hardware ownership and dependencies before selecting a destination'];
  return { group, reason };
}

export function rootEntries(root) {
  const entries = [];
  function walk(directory, relative) {
    for (const name of readdirSync(directory).sort()) {
      const file = join(directory, name);
      const path = `${relative}/${name}`;
      const stat = lstatSync(file);
      if (stat.isSymbolicLink()) entries.push({ path, type: 'symlink', target: readlinkSync(file) });
      else if (stat.isFile()) entries.push({ path, type: 'file', executable: Boolean(stat.mode & 0o111), bytes: stat.size });
      else if (stat.isDirectory()) {
        entries.push({ path, type: 'directory' });
        walk(file, path);
      } else throw new Error(`Unsupported filesystem entry: ${path}`);
    }
  }
  walk(root, '');
  return entries;
}

export function readInventory(root) {
  const status = readFileSync(join(root, 'var/lib/dpkg/status'), 'utf8');
  // Debian control continuation lines start with whitespace. Only top-level
  // fields are relevant here, and removed packages can retain status records.
  const packages = status.trim().split(/\n(?:\s*\n)+/).flatMap(paragraph => {
    const fields = Object.fromEntries([...paragraph.matchAll(/^(\S+): (.*)$/gm)].map(([, key, value]) => [key, value]));
    if (!fields.Status?.endsWith(' ok installed')) return [];
    if (!fields.Package || !fields.Architecture || !fields.Version) throw new Error('Incomplete installed dpkg record');
    const [need, reason] = packageReason(fields.Package);
    return [{ name: fields.Package, architecture: fields.Architecture, version: fields.Version, need, reason,
      installedKiB: fields['Installed-Size'] === undefined ? null : Number(fields['Installed-Size']) }];
  }).sort((a, b) => a.name.localeCompare(b.name) || a.architecture.localeCompare(b.architecture));
  if (!packages.length) throw new Error('No installed packages in dpkg status');

  const entries = rootEntries(root);
  const drivers = [];
  const firmware = [];
  const initrds = [];
  const dependencies = [];
  for (const entry of entries) {
    const { path, type } = entry;
    if (type !== 'directory' && /^\/(?:usr\/)?lib\/firmware\//.test(path)) firmware.push(entry);
    if (type !== 'directory' && /^\/boot\/initrd(?:[.-]|$)/.test(path)) initrds.push(entry);
    const match = modulePath.exec(path);
    if (!match || type === 'directory') continue;
    const [, release, module] = match;
    if (moduleSuffix.test(module)) {
      drivers.push({ release, module, builtIn: false, ...driverGroup(module), bytes: entry.bytes ?? null });
    } else if (module === 'modules.builtin' || module === 'modules.dep') {
      if (type !== 'file') throw new Error(`Expected a regular module index: ${path}`);
      const lines = readFileSync(join(root, path.slice(1)), 'utf8').trim().split('\n').filter(Boolean);
      if (module === 'modules.builtin') {
        for (const builtIn of lines) drivers.push({ release, module: builtIn, builtIn: true, ...driverGroup(builtIn) });
      } else {
        dependencies.push({ release, lines });
      }
    }
  }
  if (!drivers.length) throw new Error('No kernel modules or built-in module index in the root');

  // Surface crossings for review. A core module cannot use a dependency that
  // disappears into a pack. The builder must also resolve softdeps and firmware.
  const groups = new Map(drivers.map(({ release, module, group }) => [`${release}/${module}`, group]));
  const dependencyReview = dependencies.flatMap(({ release, lines }) => lines.flatMap(line => {
    const [module, list] = line.split(':');
    if (list === undefined) throw new Error(`Malformed modules.dep entry: ${line}`);
    if (groups.get(`${release}/${module}`) !== 'core') return [];
    return list.trim().split(/\s+/).filter(Boolean).flatMap(dependency => {
      const group = groups.get(`${release}/${dependency}`) ?? 'missing';
      return group === 'core' ? [] : [{ release, module, dependency, group }];
    });
  }));
  return { packages, drivers, firmware, initrds, kernels: kernelCopies(entries),
    dependencyIndexes: dependencies.map(({ release }) => release), dependencyReview };
}

export function rootAllowlist(entries) {
  return entries.map(({ bytes, ...entry }) => entry);
}

export function kernelCopies(entries) {
  return entries.filter(({ path, type }) => duplicateKernel.test(path) && type !== 'directory');
}
