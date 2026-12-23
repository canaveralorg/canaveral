import { zstdDecompressSync } from 'node:zlib';

const newcHeaderBytes = 110;
const zstdMagic = 0xfd2fb528;
const utf8 = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true });

function align4(offset) {
  return Math.ceil(offset / 4) * 4;
}

function cpioEntry(buffer, offset) {
  const nameStart = offset + newcHeaderBytes;
  if (nameStart > buffer.length) throw new Error('Truncated initrd cpio header');
  const header = buffer.toString('latin1', offset + 6, nameStart);
  if (!/^[\da-fA-F]{104}$/.test(header)) throw new Error('Invalid initrd cpio header');
  const size = Number.parseInt(header.slice(48, 56), 16);
  const nameSize = Number.parseInt(header.slice(88, 96), 16);
  const nameEnd = nameStart + nameSize;
  const fileEnd = align4(nameEnd) + size;
  if (nameSize < 2 || fileEnd > buffer.length || buffer[nameEnd - 1] !== 0) {
    throw new Error('Invalid initrd cpio entry length or filename');
  }
  const name = buffer.subarray(nameStart, nameEnd);
  const terminator = name.indexOf(0);
  if (terminator === 0 || name.subarray(terminator).some(byte => byte !== 0)) {
    throw new Error('Invalid initrd cpio filename');
  }
  const path = utf8.decode(name.subarray(0, terminator));
  if (path === 'TRAILER!!!' && size !== 0) throw new Error('Invalid initrd cpio trailer');
  return { path, next: fileEnd };
}

// Find a frame boundary without handing the following ukify padding or frame
// to the decompressor. Node's zstd implementation validates the frame itself.
function zstdFrameEnd(buffer, start) {
  const descriptor = buffer[start + 4];
  if (descriptor === undefined) throw new Error('Truncated initrd zstd frame header');
  const singleSegment = (descriptor & 0x20) !== 0;
  const dictionaryBytes = [0, 1, 2, 4][descriptor & 3];
  const contentSizeBytes = [singleSegment ? 1 : 0, 2, 4, 8][descriptor >> 6];
  let offset = start + 5 + (singleSegment ? 0 : 1) + dictionaryBytes + contentSizeBytes;
  for (;;) {
    if (offset + 3 > buffer.length) throw new Error('Truncated initrd zstd block header');
    const block = buffer.readUIntLE(offset, 3);
    const type = (block >> 1) & 3;
    if (type === 3) throw new Error('Invalid initrd zstd block type');
    offset += 3 + (type === 1 ? 1 : block >> 3);
    if (block & 1) break;
  }
  const end = offset + ((descriptor & 4) !== 0 ? 4 : 0);
  if (end > buffer.length) throw new Error('Truncated initrd zstd frame');
  return end;
}

export function listInitrdPaths(initrd) {
  const paths = new Set();
  function readMembers(buffer, allowZstd) {
    let offset = 0;
    while (offset < buffer.length) {
      if (buffer[offset] === 0) {
        offset++;
        continue;
      }
      if (allowZstd && offset + 4 <= buffer.length && buffer.readUInt32LE(offset) === zstdMagic) {
        const end = zstdFrameEnd(buffer, offset);
        readMembers(zstdDecompressSync(buffer.subarray(offset, end)), false);
        offset = end;
        continue;
      }
      const magic = buffer.toString('latin1', offset, offset + 6);
      if (offset % 4 !== 0 || (magic !== '070701' && magic !== '070702')) {
        throw new Error(`Unrecognized initrd data at byte ${offset}`);
      }
      const { path, next } = cpioEntry(buffer, offset);
      if (path !== 'TRAILER!!!' && path !== '.' && path !== './') paths.add(path.replace(/^\.\//, ''));
      offset = next;
    }
  }
  readMembers(initrd, true);
  if (!paths.size) throw new Error('Empty initrd listing');
  return [...paths].sort();
}
