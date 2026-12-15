/** Licence texts of the packages linked into one target's binaries. */
import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';

const LICENSE_FILE = /^(?:licen[cs]e|copying|copyright|notice|unlicense)/i;
const APACHE = /^\s*Apache License\s+Version 2\.0, January 2004/;

function texts(item) {
  const names = readdirSync(item.directory, { withFileTypes: true }).filter(entry => entry.isFile() && LICENSE_FILE.test(entry.name)).map(entry => entry.name);
  if (item.licenseFile && !names.includes(item.licenseFile)) names.push(item.licenseFile);
  return names.sort().map(name => readFileSync(join(item.directory, name), 'utf8').replaceAll('\r\n', '\n').replace(/[ \t]+$/gm, '').trim());
}

/**
 * List every registry package with its licence, source and licence texts.
 * A package published without a licence file must offer Apache-2.0, whose
 * standard text is then reproduced, or be named in the repository's notices.
 */
export function createLicenses(closure, notices) {
  const numbers = new Map(), index = [], missing = [];
  const number = text => numbers.get(text) ?? numbers.set(text, numbers.size + 1).get(text);
  const packages = [...closure.packages.values()].filter(item => item.registry).map(item => ({ item, found: texts(item) }));
  const apache = packages.flatMap(({ found }) => found).find(text => APACHE.test(text));
  for (const { item, found } of packages) {
    let where = found.map(text => `text ${number(text)}`).join(', ');
    if (!where) {
      if (notices.includes(`[${item.name} ${item.version}]`)) where = 'see THIRD_PARTY_NOTICES.md';
      else if (apache && /\bApache-2\.0\b(?! WITH)/.test(item.license ?? '') && !/ AND /.test(item.license)) where = `Apache-2.0, text ${number(apache)}`;
      else { missing.push(`${item.name} ${item.version} (${item.license})`); continue; }
    }
    index.push(`${item.name} ${item.version}\n  Licence: ${item.license ?? 'see the licence text'}\n  Source: https://crates.io/crates/${item.name}/${item.version}\n  Terms: ${where}`);
  }
  if (missing.length) throw new Error(`These packages ship without a licence file. Add each to THIRD_PARTY_NOTICES.md as [name version]: ${missing.join(', ')}.`);
  const rule = '='.repeat(72);
  return Buffer.from([
    'Licences of the Rust packages linked into canaverald and canaveral.',
    ...index,
    ...[...numbers].map(([text, id]) => `${rule}\nText ${id}\n${rule}\n\n${text}`),
  ].join('\n\n') + '\n');
}
