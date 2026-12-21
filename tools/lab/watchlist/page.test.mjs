import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import test from 'node:test';
import assert from 'node:assert/strict';

const file = new URL('./index.html', import.meta.url);
const html = readFileSync(file, 'utf8');
const scripts = [...html.matchAll(/<script>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
assert.equal(scripts.length, 1, 'one inline script');

function load() {
  const ctx = { __WATCHLIST_TEST__: {}, Intl, AbortController, Promise, Map, Set, Array, Object, JSON, Math, Date, String, Number, isFinite };
  ctx.globalThis = ctx;
  vm.createContext(ctx);
  vm.runInContext(scripts[0], ctx);
  return ctx.__WATCHLIST_TEST__.core;
}
const core = load();

function env() {
  const timers = new Map();
  let tid = 0;
  let clock = 1_000_000;
  const calls = [];
  const e = {
    calls,
    timers,
    now: () => clock,
    setTimeout: (fn, ms) => { const id = ++tid; timers.set(id, { fn, at: clock + ms }); return id; },
    clearTimeout: (id) => { timers.delete(id); },
    advance(ms) {
      clock += ms;
      for (const [id, t] of [...timers].sort((a, b) => a[1].at - b[1].at)) {
        if (t.at <= clock && timers.has(id)) { timers.delete(id); t.fn(); }
      }
    },
    fetch(url, init) {
      return new Promise((resolve, reject) => {
        const call = {
          url, init,
          method: init.method,
          body: init.body === undefined ? undefined : JSON.parse(init.body),
          respond(status, body) {
            resolve({ status, ok: status >= 200 && status < 300, text: () => Promise.resolve(body === undefined ? '' : typeof body === 'string' ? body : JSON.stringify(body)) });
          },
          fail() { reject(new TypeError('Failed to fetch')); },
        };
        if (init.signal) init.signal.addEventListener('abort', () => reject(new Error('AbortError')));
        calls.push(call);
      });
    },
  };
  return e;
}
const plain = (v) => JSON.parse(JSON.stringify(v));
const tick = async () => { for (let i = 0; i < 10; i++) await new Promise((r) => setImmediate(r)); };
const item = (id, title, watched = false, createdAt = 1) => ({ id, title, watched, createdAt });
const list = (items, pending = 0, online = true) => ({ items, pending, online });
const last = (e) => e.calls[e.calls.length - 1];

async function started(initial = list([item('a', 'Arrival', false, 2), item('b', 'Brazil', true, 1)])) {
  const e = env();
  const store = core.createStore(e);
  store.start();
  last(e).respond(200, initial);
  await tick();
  return { e, store };
}

test('watchlist UI parseList keeps well-formed items and rejects bad shapes', () => {
  const r = core.parseList({ items: [item('a', 'A'), { id: 'b' }, item('a', 'dup'), null, { ...item('c', 'C'), createdAt: 'x' }], pending: 2, online: false });
  assert.deepEqual(plain(r.items.map((i) => i.id)), ['a']);
  assert.equal(r.pending, 2);
  assert.equal(r.online, false);
  assert.throws(() => core.parseList({}));
  assert.throws(() => core.parseList(null));
  const u = core.parseList({ items: [], pending: -1 });
  assert.equal(u.pending, null);
  assert.equal(u.online, null);
});

test('watchlist UI validateTitle trims and counts characters, not UTF-16 units', () => {
  assert.equal(core.validateTitle('   ').reason, 'empty');
  assert.deepEqual(plain(core.validateTitle('  Heat  ')), { ok: true, title: 'Heat' });
  assert.equal(core.validateTitle('\u{1F3AC}'.repeat(120)).ok, true);
  const long = core.validateTitle('x'.repeat(121));
  assert.equal(long.reason, 'long');
  assert.equal(long.length, 121);
});

test('watchlist UI first poll loads the list and the status panel reports it', async () => {
  const { e, store } = await started(list([item('a', 'Arrival')], 3, false));
  assert.equal(e.calls[0].url, '/api/list');
  assert.equal(e.calls[0].method, 'GET');
  assert.equal(e.calls[0].init.headers['X-Watchlist'], undefined);
  assert.equal(store.state.reach, 'ok');
  const s = core.statusModel(store.state, () => '14:02');
  assert.equal(s.pg.text, 'PostgreSQL offline');
  assert.equal(s.pg.state, 'off');
  assert.equal(s.sqlite.text, '3 changes saved in SQLite, waiting to sync');
  assert.equal(s.sqlite.asOf, '');
});

test('watchlist UI status texts for every database combination', async () => {
  const fmt = () => 't';
  const st = (l, reach = 'ok') => core.statusModel({ list: l, reach, syncedAt: 1 }, fmt);
  assert.equal(st(list([], 0, true)).sqlite.text, 'All changes synced');
  assert.equal(st(list([], 1, true)).sqlite.text, 'Syncing 1 change from SQLite');
  assert.equal(st(list([], 0, false)).sqlite.text, 'New changes will be saved in SQLite');
  assert.equal(st(list([], 1, false)).sqlite.text, '1 change saved in SQLite, waiting to sync');
  const stale = st(list([], 0, true), 'unreachable');
  assert.equal(stale.pg.state, 'unknown');
  assert.equal(stale.pg.asOf, 'as of t');
  assert.equal(core.statusModel({ list: null, reach: 'unreachable' }, fmt).pg.text, 'PostgreSQL status unknown');
});

test('watchlist UI writes carry the required headers, path and body', async () => {
  const { e, store } = await started();
  store.addFilm('  Heat ');
  let c = last(e);
  assert.equal(c.method, 'POST');
  assert.equal(c.url, '/api/items');
  assert.deepEqual(plain(c.body), { title: 'Heat' });
  assert.equal(c.init.headers['X-Watchlist'], '1');
  assert.equal(c.init.headers['Content-Type'], 'application/json');
  c.respond(201, list([item('h', 'Heat', false, 3), item('a', 'Arrival', false, 2), item('b', 'Brazil', true, 1)]));
  await tick();

  store.setWatched('a', true);
  c = last(e);
  assert.equal(c.method, 'PATCH');
  assert.equal(c.url, '/api/items/a');
  assert.deepEqual(plain(c.body), { watched: true });
  c.respond(200, list([item('h', 'Heat', false, 3), item('a', 'Arrival', true, 2), item('b', 'Brazil', true, 1)]));
  await tick();

  store.remove('b');
  e.advance(core.UNDO_MS);
  c = last(e);
  assert.equal(c.method, 'DELETE');
  assert.equal(c.url, '/api/items/b');
  assert.equal(c.init.body, undefined);
  assert.equal(c.init.headers['X-Watchlist'], '1');
  assert.equal(c.init.headers['Content-Type'], 'application/json');
});

test('watchlist UI ids are URL-encoded', async () => {
  const { e, store } = await started(list([item('a/b?c', 'Odd')]));
  store.setWatched('a/b?c', true);
  assert.equal(last(e).url, '/api/items/a%2Fb%3Fc');
});

test('watchlist UI a slow poll that started before a write cannot overwrite the write result', async () => {
  const { e, store } = await started();
  e.advance(3000); // next poll goes out
  const slowPoll = last(e);
  assert.equal(slowPoll.method, 'GET');
  store.setWatched('a', true);
  const write = last(e);
  assert.equal(write.method, 'PATCH');
  write.respond(200, list([item('a', 'Arrival', true, 2), item('b', 'Brazil', true, 1)]));
  await tick();
  slowPoll.respond(200, list([item('a', 'Arrival', false, 2), item('b', 'Brazil', true, 1)]));
  await tick();
  assert.equal(store.state.list.items.find((i) => i.id === 'a').watched, true);
});

test('watchlist UI no poll is sent while a write is outstanding, and one follows it', async () => {
  const { e, store } = await started();
  store.setWatched('a', true);
  const write = last(e);
  const count = e.calls.length;
  e.advance(10_000 - 1);
  assert.equal(e.calls.filter((c) => c.method === 'GET').length, 1, 'no GET while write in flight');
  write.respond(200, list([item('a', 'Arrival', true, 2)]));
  await tick();
  assert.equal(e.calls.length, count + 1);
  assert.equal(last(e).method, 'GET');
});

test('watchlist UI writes go out one at a time in order, and the view shows them at once', async () => {
  const { e, store } = await started();
  store.setWatched('a', true);
  store.addFilm('Heat');
  assert.equal(e.calls.filter((c) => c.method !== 'GET').length, 1);
  const v = core.deriveView(store.state, 'all', '');
  assert.equal(v.rows[0].provisional, true);
  assert.equal(v.rows[0].title, 'Heat');
  assert.equal(v.rows.find((r) => r.id === 'a').watched, true);
  assert.equal(v.rows.find((r) => r.id === 'a').busy, true);
  assert.deepEqual(plain(v.counts), { all: 3, unwatched: 1, watched: 2 });
  last(e).respond(200, list([item('a', 'Arrival', true, 2), item('b', 'Brazil', true, 1)]));
  await tick();
  assert.equal(last(e).method, 'POST');
});

test('watchlist UI repeated toggles coalesce and a toggle back to the current value cancels', async () => {
  const { e, store } = await started();
  store.setWatched('a', true);   // sending
  store.setWatched('a', false);  // queued
  store.setWatched('a', true);   // equals the sending value: queued one dropped
  assert.equal(store.state.ops.length, 0);
  store.setWatched('a', false);
  assert.equal(store.state.ops.length, 1);
  last(e).respond(200, list([item('a', 'Arrival', true, 2), item('b', 'Brazil', true, 1)]));
  await tick();
  assert.equal(last(e).method, 'PATCH');
  assert.deepEqual(plain(last(e).body), { watched: false });
});

test('watchlist UI remove waits for the Undo window and Undo cancels it', async () => {
  const { e, store } = await started();
  store.remove('a');
  let v = core.deriveView(store.state, 'all', '');
  assert.equal(v.rows.find((r) => r.id === 'a').removed, true);
  assert.equal(v.counts.all, 1);
  e.advance(core.UNDO_MS - 1);
  assert.equal(e.calls.some((c) => c.method === 'DELETE'), false);
  store.undoRemove('a');
  e.advance(core.UNDO_MS);
  assert.equal(e.calls.some((c) => c.method === 'DELETE'), false);
  v = core.deriveView(store.state, 'all', '');
  assert.equal(v.rows.find((r) => r.id === 'a').removed, false);
  assert.match(store.take().announcements.join('|'), /Removed ‘Arrival’.*Restored ‘Arrival’/);
});

test('watchlist UI leaving the page sends pending removals with keepalive', async () => {
  const { e, store } = await started();
  store.remove('a');
  store.flushRemovals();
  const c = last(e);
  assert.equal(c.method, 'DELETE');
  assert.equal(c.init.keepalive, true);
  assert.equal(c.init.headers['X-Watchlist'], '1');
  assert.equal(core.deriveView(store.state, 'all', '').rows.some((r) => r.id === 'a'), false);
  e.advance(core.UNDO_MS);
  assert.equal(e.calls.filter((x) => x.method === 'DELETE').length, 1, 'not sent twice');
});

test('watchlist UI a 404 on remove is treated as already removed', async () => {
  const { e, store } = await started();
  store.remove('a');
  e.advance(core.UNDO_MS);
  const del = last(e);
  assert.equal(del.method, 'DELETE');
  const earlierPoll = e.calls[e.calls.length - 2];
  assert.equal(earlierPoll.method, 'GET');
  del.respond(404, { error: 'not found' });
  await tick();
  assert.equal(store.state.notes.size, 0);
  // The poll that was in flight during the delete is discarded and followed by a fresh one.
  earlierPoll.respond(200, list([item('a', 'Arrival', false, 2), item('b', 'Brazil', true, 1)]));
  await tick();
  assert.equal(store.state.list.items.length, 2, 'stale poll from before the delete was not applied over… (list unchanged)');
  assert.equal(last(e).method, 'GET');
  last(e).respond(200, list([item('b', 'Brazil', true, 1)]));
  await tick();
  assert.equal(core.deriveView(store.state, 'all', '').rows.length, 1);
});

test('watchlist UI a server error on add restores the draft and names the reason', async () => {
  const { e, store } = await started();
  store.addFilm('Heat');
  last(e).respond(400, { error: 'title too long' });
  await tick();
  assert.equal(store.state.formNote.tone, 'error');
  assert.equal(store.state.formNote.text, 'Could not add ‘Heat’. title too long. Check the title before trying again.');
  assert.equal(store.take().restoreDraft, 'Heat');
});

test('watchlist UI a server error on toggle leaves a note on that row and resyncs', async () => {
  const { e, store } = await started();
  store.setWatched('a', true);
  last(e).respond(503, { error: 'Database unavailable' });
  await tick();
  assert.equal(store.state.notes.get('a').text, 'Could not mark this film as watched. Database unavailable.');
  assert.equal(last(e).method, 'GET');
  last(e).respond(200, list([item('a', 'Arrival', false, 2), item('b', 'Brazil', true, 1)]));
  await tick();
  assert.equal(core.deriveView(store.state, 'all', '').rows.find((r) => r.id === 'a').watched, false);
});

test('watchlist UI a network failure on add is unconfirmed, abandons queued writes, then resolves from the list', async () => {
  const { e, store } = await started();
  store.addFilm('Heat');
  store.setWatched('a', true);
  last(e).fail();
  await tick();
  assert.equal(store.state.reach, 'unreachable');
  assert.equal(store.state.formNote.tone, 'pending');
  assert.equal(store.state.notes.get('a').text, core.T.notSent);
  assert.equal(store.state.ops.length, 0);
  assert.equal(e.calls.filter((c) => c.method === 'PATCH').length, 0, 'queued write was not sent blindly');
  assert.equal(store.take().restoreDraft, null, 'draft not restored while outcome unknown');
  // Next poll shows the film did land.
  last(e).respond(200, list([item('h', 'Heat', false, 3), item('a', 'Arrival', false, 2), item('b', 'Brazil', true, 1)]));
  await tick();
  assert.equal(store.state.formNote.text, '‘Heat’ is on your list.');
  const out = store.take();
  assert.deepEqual(plain(out.resolvedAdds), ['Heat']);
  assert.match(out.announcements.join('|'), /responding again/);
});

test('watchlist UI an unconfirmed add that did not land restores the draft', async () => {
  const { e, store } = await started();
  store.addFilm('Arrival'); // same title as an existing film must not count
  last(e).fail();
  await tick();
  last(e).respond(200, list([item('a', 'Arrival', false, 2), item('b', 'Brazil', true, 1)]));
  await tick();
  assert.equal(store.state.formNote.text, '‘Arrival’ was not added. Check the title before trying again.');
  assert.equal(store.take().restoreDraft, 'Arrival');
});

test('watchlist UI an unconfirmed toggle resolves from the next list', async () => {
  const { e, store } = await started();
  store.setWatched('a', true);
  last(e).respond(502, '<html>bad gateway</html>');
  await tick();
  assert.equal(store.state.notes.get('a').tone, 'pending');
  last(e).respond(200, list([item('a', 'Arrival', true, 2)]));
  await tick();
  assert.equal(store.state.notes.has('a'), false);
});

test('watchlist UI timeouts abort and count as unreachable; polling backs off and recovers', async () => {
  const { e, store } = await started();
  e.advance(3000);
  assert.equal(e.calls.length, 2);
  e.advance(8000); // read timeout
  await tick();
  assert.equal(store.state.reach, 'unreachable');
  assert.ok(store.state.list, 'old list kept');
  assert.match(store.take().announcements.join('|'), /not responding/);
  e.advance(2999);
  assert.equal(e.calls.length, 2);
  e.advance(1); // first retry at 3 s
  assert.equal(e.calls.length, 3);
  last(e).fail();
  await tick();
  e.advance(5999);
  assert.equal(e.calls.length, 3, 'second retry waits 6 s');
  e.advance(1);
  assert.equal(e.calls.length, 4);
  last(e).respond(200, list([]));
  await tick();
  assert.equal(store.state.reach, 'ok');
  assert.equal(store.state.list.items.length, 0);
});

test('watchlist UI refresh while a poll is in flight queues exactly one more poll', async () => {
  const { e, store } = await started();
  store.refresh();
  const p = last(e);
  store.refresh();
  store.refresh();
  assert.equal(e.calls.length, 2);
  p.respond(200, list([]));
  await tick();
  assert.equal(e.calls.length, 3);
});

test('watchlist UI a first load failure keeps the store without a list and reads as failed', async () => {
  const e = env();
  const store = core.createStore(e);
  store.start();
  last(e).respond(500, { error: 'Database unavailable' });
  await tick();
  assert.equal(store.state.list, null);
  assert.equal(store.state.reach, 'failed');
  assert.equal(store.state.readFailure.message, 'Database unavailable');
  last(e); // nothing else
});

test('watchlist UI a malformed 200 reply is reported as unreadable', async () => {
  const e = env();
  const store = core.createStore(e);
  store.start();
  last(e).respond(200, '<!doctype html>');
  await tick();
  assert.equal(store.state.readFailure.kind, 'shape');
});

test('watchlist UI announces PostgreSQL going offline, returning and finishing sync', async () => {
  const { e, store } = await started(list([], 0, true));
  store.take();
  e.advance(3000); last(e).respond(200, list([], 2, false)); await tick();
  e.advance(3000); last(e).respond(200, list([], 2, true)); await tick();
  e.advance(3000); last(e).respond(200, list([], 0, true)); await tick();
  assert.deepEqual(plain(store.take().announcements), [core.T.annPgOffline, core.T.annPgOnline, core.T.annSynced]);
});

test('watchlist UI deriveView filters, searches without accents and orders newest first', () => {
  const state = {
    list: list([item('a', 'Amélie', false, 1), item('b', 'Brazil', true, 3), item('c', 'Alien', false, 2)]),
    sending: null, ops: [], deferred: new Map(), flushed: new Set(),
  };
  const ids = (f, qy) => plain(core.deriveView(state, f, qy).rows.map((r) => r.id));
  assert.deepEqual(ids('all', ''), ['b', 'c', 'a']);
  assert.deepEqual(ids('unwatched', ''), ['c', 'a']);
  assert.deepEqual(ids('watched', ''), ['b']);
  assert.deepEqual(ids('all', 'ame'), ['a']);
  assert.deepEqual(ids('all', 'AMÉ'), ['a']);
  const none = core.deriveView(state, 'watched', 'zzz');
  assert.equal(none.shown, 0);
  assert.equal(none.counts.all, 3);
});

test('watchlist UI copy has no exclamation marks and user titles stay as text', () => {
  const strings = Object.values(core.T).map((v) => (typeof v === 'function' ? v('<b>x</b>', 'all') : v));
  for (const s of strings) assert.ok(!String(s).includes('!'), s);
  assert.equal(core.T.nomatchQuery('<img src=x>', 'all'), 'No films match “<img src=x>”.');
});
