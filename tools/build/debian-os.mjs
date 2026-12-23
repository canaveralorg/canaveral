import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { parseArgs } from 'node:util';
import { measureImage, validateImage } from './debian-os/image.mjs';
import { readInventory } from './debian-os/inventory.mjs';

const usage = `Usage:
  node tools/build/debian-os.mjs inventory STAGED_DEBIAN_ROOT
  node tools/build/debian-os.mjs measure ROOT_SLOT.raw BOOT.efi [--pack NAME=FILE ...] [--policy POLICY.json]

Capture inventory before pruning Debian's package database and kernel modules.
Measure uses fsck.erofs on the Linux build host and supports plain and zstd
cpio initrds. Pass a reviewed policy to enforce root/initrd allowlists and
core/initrd/per-pack byte limits.
Use a separate policy for each architecture and daemon variant.`;

try {
  const { positionals, values } = parseArgs({ allowPositionals: true, options: {
    help: { type: 'boolean', short: 'h' },
    pack: { type: 'string', multiple: true },
    policy: { type: 'string' },
  } });
  const [command, ...args] = positionals;
  if (values.help) console.log(usage);
  else if (command === 'inventory' && args.length === 1 && !values.pack && !values.policy) {
    console.log(JSON.stringify(readInventory(resolve(args[0])), null, 2));
  } else if (command === 'measure' && args.length === 2) {
    const packs = new Map();
    for (const pack of values.pack ?? []) {
      const match = /^([a-z][a-z0-9-]*)=(.+)$/.exec(pack);
      if (!match || packs.has(match[1])) throw new Error(`Invalid or duplicate pack: ${pack}`);
      packs.set(match[1], resolve(match[2]));
    }
    const report = measureImage(resolve(args[0]), resolve(args[1]), packs);
    console.log(JSON.stringify(report, null, 2));
    if (values.policy) {
      const errors = validateImage(report, JSON.parse(readFileSync(values.policy, 'utf8')));
      for (const error of errors) console.error(error);
      if (errors.length) process.exitCode = 1;
    }
  } else throw new Error(usage);
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
