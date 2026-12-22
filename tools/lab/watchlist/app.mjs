import { readFileSync } from 'node:fs';
import pg from 'pg';
import { server } from './api.mjs';
import { openList, postgres } from './store.mjs';

const list = openList('/config/watchlist.sqlite');
const page = readFileSync(new URL('./index.html', import.meta.url));
const pool = new pg.Pool({
  host: '/media/socket', user: 'watchlist', database: 'watchlist', port: 5432,
  max: 1, connectionTimeoutMillis: 2000, statement_timeout: 3000, query_timeout: 5000,
});
pool.on('error', () => console.error('PostgreSQL connection closed'));
const remote = postgres(pool);
let disconnected = false;
async function sync() {
  try {
    await list.sync(remote);
    if (disconnected && list.read().online) {
      disconnected = false;
      console.log('PostgreSQL connected');
    }
  } catch {
    if (!disconnected) console.error('Sync unavailable. Keeping changes in SQLite.');
    disconnected = true;
  }
}
await sync();
setInterval(sync, 5000);
server(list, page, sync).listen(8096, '127.0.0.1');
