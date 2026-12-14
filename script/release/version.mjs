/** The versions and tags a release may carry, and their order. */

const NUMBER = '(0|[1-9]\\d*)';
const VERSION = new RegExp(`^${NUMBER}\\.${NUMBER}\\.${NUMBER}(?:-rc\\.([1-9]\\d*))?$`);

/** Parse `X.Y.Z` or `X.Y.Z-rc.N`. Everything else is refused with the reason. */
export function parseVersion(version) {
  // The installer compares releases without build metadata, so two builds that
  // differ only there count as one version with conflicting binaries.
  if (String(version).includes('+')) throw new Error(`Version ${version} has build metadata. The installer ignores it when it compares releases; use a new version instead.`);
  const match = VERSION.exec(version);
  if (!match) throw new Error(`Version ${version} is not X.Y.Z or X.Y.Z-rc.N.`);
  const [major, minor, patch, rc] = match.slice(1).map(part => part === undefined ? undefined : Number(part));
  if (![major, minor, patch, rc ?? 1].every(Number.isSafeInteger)) throw new Error(`Version ${version} has a number that is too large.`);
  return { version, major, minor, patch, rc };
}

/** Return the version a `vX.Y.Z` or `vX.Y.Z-rc.N` tag names. */
export function versionFromTag(tag) {
  if (!String(tag).startsWith('v')) throw new Error(`Tag ${tag} does not start with v.`);
  return parseVersion(tag.slice(1)).version;
}

/**
 * Negative, zero or positive as `left` precedes, equals or follows `right`.
 * This is `semver::Version::cmp_precedence`, which `canaveral-install` uses to
 * refuse downgrades, limited to the versions `parseVersion` accepts.
 */
export function compareVersions(left, right) {
  const a = parseVersion(left), b = parseVersion(right);
  for (const part of ['major', 'minor', 'patch']) if (a[part] !== b[part]) return Math.sign(a[part] - b[part]);
  if (a.rc === b.rc) return 0;
  // A candidate precedes its final release.
  return Math.sign((a.rc ?? Infinity) - (b.rc ?? Infinity));
}
