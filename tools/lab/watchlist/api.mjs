import { createServer } from 'node:http';

async function input(req) {
  const chunks = [];
  let bytes = 0;
  for await (const chunk of req) {
    bytes += chunk.length;
    if (bytes > 2048) return;
    chunks.push(chunk);
  }
  try {
    const data = JSON.parse(Buffer.concat(chunks).toString('utf8'));
    if (data && typeof data === 'object' && !Array.isArray(data)) return data;
  } catch { /* malformed input */ }
}

export function server(list, page, sync) {
  return createServer(async (req, res) => {
    res.setHeader('Cache-Control', 'no-store');
    res.setHeader('X-Content-Type-Options', 'nosniff');
    res.setHeader('Content-Security-Policy', "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src data:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'");
    function send(code, body, type = 'application/json') {
      res.writeHead(code, { 'Content-Type': type + '; charset=utf-8' });
      res.end(type === 'application/json' ? JSON.stringify(body) : body);
    }
    const fail = (code, error) => send(code, { error });
    const { method, url, headers } = req;
    try {
      if (!/^(127\.0\.0\.1|localhost)(:\d{1,5})?$/.test(headers.host ?? '')) return fail(403, 'Local access only');
      if (method === 'GET') {
        if (url === '/') return send(200, page, 'text/html');
        if (url === '/health') return send(200, 'Healthy', 'text/plain');
        if (url === '/api/list') return send(200, list.read());
        return fail(404, 'Not found');
      }
      if (headers['x-watchlist'] !== '1' || headers['content-type']?.split(';')[0] !== 'application/json' ||
          (headers.origin && headers.origin !== 'http://' + headers.host)) return fail(403, 'Local requests only');
      if (method === 'POST' && url === '/api/items') {
        const data = await input(req);
        const title = typeof data?.title === 'string' ? data.title.trim() : '';
        if (!title || [...title].length > 120 || /[\x00-\x1f]/.test(title) || !title.isWellFormed()) {
          return fail(400, 'Enter a title of 1 to 120 characters');
        }
        list.add(title);
      } else {
        const match = /^\/api\/items\/([0-9a-f-]{36})$/.exec(url);
        if (!match || !['PATCH','DELETE'].includes(method)) return fail(404, 'Not found');
        const watched = method === 'DELETE' ? null : (await input(req))?.watched;
        if (method === 'PATCH' && typeof watched !== 'boolean') return fail(400, 'Expected a watched flag');
        if (!list.update(match[1], watched)) return fail(404, 'Item no longer exists');
      }
      send(200, list.read());
      sync();
    } catch {
      if (!res.headersSent) fail(500, 'Could not save your change');
    }
  });
}
