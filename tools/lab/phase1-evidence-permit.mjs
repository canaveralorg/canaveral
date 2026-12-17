// The coordinator sends a length-prefixed Session echo, then the Setup with
// the destination permit. Detect delivery of Setup without decoding either
// payload. The relay can split or coalesce frames anywhere, even the prefix.
export function destinationPermitBoundary() {
  const prefix = Buffer.alloc(4);
  let prefixSize = 0;
  let remaining = 0;
  let frames = 0;
  return data => {
    if (data === null) throw new Error('Missing destination permit');
    const bytes = Buffer.from(data, 'base64');
    let offset = 0;
    while (offset < bytes.length) {
      if (remaining === 0) {
        const copied = bytes.copy(prefix, prefixSize, offset);
        prefixSize += copied;
        offset += copied;
        if (prefixSize < prefix.length) return false;
        prefixSize = 0;
        remaining = prefix.readUInt32BE();
        const limit = (frames === 0 ? 16 : 128) * 1024;
        if (!remaining || remaining > limit) throw new Error('Invalid destination setup stream frame');
      }
      const count = Math.min(remaining, bytes.length - offset);
      remaining -= count;
      offset += count;
      if (remaining === 0 && ++frames === 2) return true;
    }
    return false;
  };
}
