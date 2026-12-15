/** The pinned Rust toolchain and the notices of the standard library it links into every binary. */
import { execFileSync } from 'node:child_process';
import { lstatSync, readFileSync } from 'node:fs';
import { join } from 'node:path';

/** Where a toolchain keeps the licences of the standard library and the packages it vendors. */
export const STD_NOTICES_SOURCE = ['share', 'doc', 'rust', 'COPYRIGHT-library.html'];

/** Read the channel `rust-toolchain.toml` pins. */
export function toolchainChannel(text) {
  const channel = /^\s*channel\s*=\s*"([^"]+)"\s*$/m.exec(text)?.[1];
  if (!channel) throw new Error('rust-toolchain.toml does not pin a channel.');
  return channel;
}

/**
 * The standard library notices of the pinned toolchain, as `{ version, bytes }`.
 * The installed rustc must be the pinned one, so the notices describe the
 * library the release was built with.
 */
export function rustStdNotices(root, rustc = args => execFileSync('rustc', args, { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] })) {
  const channel = toolchainChannel(readFileSync(join(root, 'rust-toolchain.toml'), 'utf8'));
  const version = rustc(['--version']);
  if (!version.startsWith(`rustc ${channel} `)) throw new Error(`rustc reports ${JSON.stringify(version.trim())}, not the pinned channel ${channel}.`);
  const path = join(rustc(['--print', 'sysroot']).trim(), ...STD_NOTICES_SOURCE);
  let regular = false;
  try { regular = lstatSync(path).isFile(); } catch (error) { if (error.code !== 'ENOENT') throw error; }
  if (!regular) throw new Error(`The Rust ${channel} toolchain has no ${STD_NOTICES_SOURCE.join('/')}, so the standard library notices are missing.`);
  return { version: channel, bytes: readFileSync(path) };
}
