// D125: lab guests are named cvl-lab-*. A Lima home that holds a guest, an
// operation lock or a pending create of the previous cnv-lab- prefix belongs
// to the older checkout that created it. Helpers that drive Lima directly
// refuse such a home, as tools/lab/lab does, instead of adopting, renaming or
// skipping anything in it. Nothing here changes the home.
import { lstatSync, readdirSync } from 'node:fs';
import { join } from 'node:path';

export const legacyPrefix = 'cnv-lab-';
export const legacyAdvice = 'Finish, stop and clean up cnv-lab- guests and pending creates with the older ' +
  'checkout that created them, in their own Lima home. This checkout creates and operates only cvl-lab- ' +
  'guests: use a separate empty CANAVERAL_LAB_HOME for them. Nothing was changed.';

// Entries of the home and its pending journal that name the previous prefix.
// An unreadable home or journal throws, so the caller fails closed.
export function legacyLabEntries(home) {
  const found = readdirSync(home).filter(name => name.includes(legacyPrefix));
  const journal = '.canaveral-lab-pending';
  if (lstatSync(join(home, journal), { throwIfNoEntry: false })?.isDirectory()) {
    found.push(...readdirSync(join(home, journal))
      .filter(name => name.includes(legacyPrefix)).map(name => `${journal}/${name}`));
  }
  return found.sort();
}

export function legacyHomeMessage(home, entries) {
  return `Refusing Lima home ${home}: it holds state of the previous cnv-lab- guest prefix: ` +
    `${entries.join(' ')}. ${legacyAdvice}`;
}
