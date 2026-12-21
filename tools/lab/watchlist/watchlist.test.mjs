import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { DatabaseSync } from 'node:sqlite';
import { openList } from './store.mjs';
import { server } from './api.mjs';

function history() {
  const events = new Map();
  return {
    events,
    async append(key, item) { if (!events.has(key)) events.set(key, item); },
    async snapshot() {
      const current = new Map();
      for (const item of events.values()) current.set(item.id, item);
      return [...current.values()].filter(item => !item.deleted);
    },
  };
}

test('watchlist replays SQLite edits in order after a lost commit reply and restart', async t => {
  const dir = mkdtempSync(join(tmpdir(), 'watchlist-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const file = join(dir, 'list.sqlite');
  const remote = history();
  let list = openList(file);
  for (let i = 0; i < 10; i++) list.add('Movie ' + i);
  const items = list.read().items;
  list.update(items[0].id, true);
  list.update(items[1].id, null);
  const expected = list.read().items;
  const fault = async (...args) => {
    await remote.append(...args);
    if (remote.events.size === 4) throw Error('reply lost');
  };
  await assert.rejects(list.sync({ ...remote, append: fault }), /reply lost/);
  assert.equal(list.read().pending, 9);
  list.close();
  list = openList(file);
  assert.deepEqual(list.read().items, expected);
  await list.sync(remote);
  await list.sync(remote);
  assert.equal(remote.events.size, 12);
  assert.deepEqual(list.read(), { items: expected, online: true, pending: 0 });
  list.close();
  const db = new DatabaseSync(file);
  assert.equal(db.prepare('PRAGMA integrity_check').get().integrity_check, 'ok');
  db.close();
});

test('watchlist keeps edits made during a PostgreSQL snapshot and serializes sync', async () => {
  const list = openList(':memory:');
  const remote = history();
  const { promise, resolve } = Promise.withResolvers();
  const reading = list.sync({ ...remote, snapshot: () => promise });
  list.add('Moon');
  await list.sync(remote);
  assert.equal(remote.events.size, 0);
  resolve([]);
  await reading;
  assert.equal(list.read().items[0].title, 'Moon');
  await list.sync(remote);
  assert.equal(remote.events.size, 1);
  list.close();
});

test('watchlist serves private offline edits and rejects foreign origins and malformed changes', async t => {
  const list = openList(':memory:');
  const app = server(list, 'Screening Room', () => {});
  await new Promise(resolve => app.listen(0, '127.0.0.1', resolve));
  t.after(() => { app.close(); list.close(); });
  const base = 'http://127.0.0.1:' + app.address().port;
  const headers = { 'x-watchlist': '1', 'content-type': 'application/json' };
  const write = (body, path = '', method = 'POST', extra = {}) => fetch(base + '/api/items' + path,
    { method, headers: { ...headers, ...extra }, body: JSON.stringify(body) });
  assert.equal(await (await fetch(base + '/health')).text(), 'Healthy');
  assert.equal(await (await fetch(base)).text(), 'Screening Room');
  for (const title of [false, ' ', 'x'.repeat(121), '\\u0000'.replace('\\u0000', '\u0000'), '\ud800']) {
    assert.equal((await write({ title })).status, 400);
  }
  for (const bad of [{ origin: 'https://other.invalid' }, { 'x-watchlist': '' }, { 'content-type': 'text/plain' }]) {
    assert.equal((await write({ title: 'Moon' }, '', 'POST', bad)).status, 403);
  }
  const created = await (await write({ title: ' Moon ' })).json();
  assert.equal(created.items[0].title, 'Moon');
  assert.equal(created.pending, 1);
  const path = '/' + created.items[0].id;
  assert.equal((await write({}, path, 'PATCH')).status, 400);
  assert.equal((await (await write({ watched: true }, path, 'PATCH')).json()).items[0].watched, true);
  assert.equal((await write(undefined, path, 'DELETE')).status, 200);
  assert.deepEqual(await (await fetch(base + '/api/list')).json(), { items: [], pending: 3, online: false });
});
