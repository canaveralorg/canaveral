/** What a release contains. Packaging and verification both read this list. */
import { parseVersion } from './version.mjs';

export const BINARIES = ['canaverald', 'canaveral'];
/** Cargo package of each binary, for its dependency closure. */
export const PACKAGES = { canaverald: 'canaverald', canaveral: 'canaveral-cli' };
/**
 * Supported targets. `glibc` and `macos` are the oldest system each binary
 * must run on: glibc 2.36 is that of Debian 12. Packaging refuses a binary
 * that needs a newer one.
 */
export const TARGETS = {
  'linux-x86_64': { os: 'linux', arch: 'x86_64', triple: 'x86_64-unknown-linux-gnu', glibc: '2.36' },
  'linux-arm64': { os: 'linux', arch: 'arm64', triple: 'aarch64-unknown-linux-gnu', glibc: '2.36' },
  'macos-arm64': { os: 'macos', arch: 'arm64', triple: 'aarch64-apple-darwin', macos: '15.0' },
};
/** The standard library notices of the pinned Rust toolchain, in every archive. */
export const STD_NOTICES = 'RUST_STD_NOTICES.html';
export const RECORD = 'release.json';
export const SUMS = 'SHA256SUMS';

/**
 * Files copied into the release byte for byte and covered by SHA256SUMS, as
 * asset name to path in the repository. The install script chooses the
 * release at runtime, so the same bytes can serve multiple releases.
 */
export const EXTRA_ASSETS = { 'install.sh': 'tools/release/install.sh' };
/**
 * Files that may exist next to SHA256SUMS without being listed in it, because
 * they are made from it: the keyless Sigstore bundle that signs SHA256SUMS
 * under the identity of the release workflow at the release tag.
 */
export const SIGNATURE = 'SHA256SUMS.sigstore.json';
export const DETACHED_ASSETS = [SIGNATURE];
/** The current release repository. */
export const REPOSITORY = 'canaveralorg/canaveral';
export const SIGNING_ISSUER = 'https://token.actions.githubusercontent.com';
/** The certificate identity of a release's signature: the release workflow at the release tag. */
export function signingIdentity(version) {
  const tag = `v${parseVersion(version).version}`;
  // RC1 is the only core release signed before the repository transfer.
  const repository = tag === 'v0.10.0-rc.1' ? 'seventwo-studio/canaveral' : REPOSITORY;
  return `https://github.com/${repository}/.github/workflows/release.yaml@refs/tags/${tag}`;
}

export function archiveRoot(version, target) {
  parseVersion(version);
  if (!Object.hasOwn(TARGETS, target)) throw new Error(`Unknown release target ${target}.`);
  return `canaveral-${version}-${target}`;
}
export const archiveName = (version, target) => archiveRoot(version, target) + '.tar.gz';
export const sbomName = (version, target) => archiveName(version, target) + '.cdx.json';

/** Every file SHA256SUMS must list, in the order it lists them. */
export function coveredAssets(version, extras = EXTRA_ASSETS) {
  const names = [RECORD, ...Object.keys(extras)];
  for (const target of Object.keys(TARGETS)) names.push(archiveName(version, target), sbomName(version, target));
  return names.sort();
}
