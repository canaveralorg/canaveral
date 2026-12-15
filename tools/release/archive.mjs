/** Reproducible tar.gz archives: regular files only, fixed owner and time. */
import { gunzipSync, gzipSync } from 'node:zlib';

const BLOCK = 512;
/** 2000-01-01T00:00:00Z. Extraction tools warn about files from 1970. */
const MTIME = 946684800;
const MAX_UNPACKED = 1024 ** 3;

function header(name, mode, size) {
  if (!/^[\x21-\x7e]{1,100}$/.test(name)) throw new Error(`Archive member name ${name} must be 1 to 100 printable ASCII characters.`);
  const block = Buffer.alloc(BLOCK);
  const octal = (value, offset, width) => block.write(value.toString(8).padStart(width - 1, '0') + '\0', offset, 'latin1');
  block.write(name, 0, 'latin1');
  octal(mode, 100, 8);
  octal(0, 108, 8);
  octal(0, 116, 8);
  octal(size, 124, 12);
  octal(MTIME, 136, 12);
  block.write('        0', 148, 'latin1');
  block.write('ustar\x0000', 257, 'latin1');
  block.write(block.reduce((sum, byte) => sum + byte, 0).toString(8).padStart(6, '0') + '\0 ', 148, 'latin1');
  return block;
}

function tar(files) {
  const blocks = [];
  for (const { name, mode, bytes } of files) {
    blocks.push(header(name, mode, bytes.length), bytes, Buffer.alloc((BLOCK - bytes.length % BLOCK) % BLOCK));
  }
  return Buffer.concat([...blocks, Buffer.alloc(2 * BLOCK)]);
}

/** Pack `{ name, mode, bytes }` files in the order given. */
export function pack(files) {
  const bytes = gzipSync(tar(files), { level: 9 });
  // zlib records the build platform here. 255 means unknown.
  bytes[9] = 255;
  return bytes;
}

/** Read an archive `pack` made. Any other tar feature or layout is refused. */
export function unpack(bytes) {
  const raw = gunzipSync(bytes, { maxOutputLength: MAX_UNPACKED });
  const files = [];
  for (let offset = 0; offset < raw.length && raw[offset] !== 0;) {
    const text = (start, length) => raw.toString('latin1', offset + start, offset + start + length).split('\0')[0];
    const size = Number.parseInt(text(124, 12), 8), mode = Number.parseInt(text(100, 8), 8), name = text(0, 100);
    offset += BLOCK;
    if (!Number.isSafeInteger(size) || size < 0 || !Number.isSafeInteger(mode) || offset + size > raw.length) throw new Error('Archive has an invalid member header.');
    files.push({ name, mode, bytes: raw.subarray(offset, offset + size) });
    offset += Math.ceil(size / BLOCK) * BLOCK;
  }
  // Rebuilding proves there is no link, owner, time or trailing data.
  if (!tar(files).equals(raw)) throw new Error('Archive was not made by the release tooling.');
  return files;
}
