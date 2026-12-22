import { DatabaseSync } from 'node:sqlite';
import { randomUUID } from 'node:crypto';

// One private writer. Each event contains the whole resulting item. An event
// ID remains stable if the connection dies after PostgreSQL commits.
export function openList(file) {
  const db = new DatabaseSync(file);
  db.exec(`
    PRAGMA journal_mode=WAL;
    PRAGMA synchronous=FULL;
    CREATE TABLE IF NOT EXISTS items (id TEXT PRIMARY KEY, body TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS outbox (event TEXT PRIMARY KEY, body TEXT NOT NULL);
  `);
  const transaction = fn => {
    db.exec('BEGIN IMMEDIATE');
    try {
      fn();
      db.exec('COMMIT');
    } catch (error) {
      db.exec('ROLLBACK');
      throw error;
    }
  };
  const save = db.prepare('INSERT OR REPLACE INTO items VALUES (?, ?)');
  const drop = db.prepare('DELETE FROM items WHERE id = ?');
  const enqueue = db.prepare('INSERT INTO outbox VALUES (?, ?)');
  const next = db.prepare('SELECT * FROM outbox ORDER BY rowid LIMIT 1');
  const count = db.prepare('SELECT count(*) AS n FROM outbox');
  const ack = db.prepare('DELETE FROM outbox WHERE event = ?');
  const find = db.prepare('SELECT body FROM items WHERE id = ?');
  const pending = () => count.get().n;
  const rows = db.prepare('SELECT body FROM items');
  let syncing = false;
  let online = false;
  function change(item) {
    const body = JSON.stringify(item);
    transaction(() => {
      if (item.deleted) drop.run(item.id);
      else save.run(item.id, body);
      enqueue.run(randomUUID(), body);
    });
  }
  return {
    close: () => db.close(),
    read() {
      const items = rows.all().map(row => JSON.parse(row.body));
      items.sort((a, b) => b.createdAt - a.createdAt || a.id.localeCompare(b.id));
      return { items, pending: pending(), online };
    },
    add(title) {
      change({ id: randomUUID(), title, watched: false, createdAt: Date.now() });
    },
    update(id, watched) {
      const row = find.get(id);
      if (!row) return false;
      const item = JSON.parse(row.body);
      if (watched === null) change({ id, deleted: true });
      else if (item.watched !== watched) change({ ...item, watched });
      return true;
    },
    async sync(remote) {
      if (syncing) return;
      syncing = true;
      try {
        for (let row; (row = next.get());) {
          await remote.append(row.event, JSON.parse(row.body));
          ack.run(row.event);
        }
        // A request can commit locally while the network read is in flight.
        // Never replace a view containing edits missing from this snapshot.
        const items = await remote.snapshot();
        // Avoid rewriting the WAL on every healthy, idle poll.
        const differs = () => rows.all().length !== items.length ||
          items.some(item => find.get(item.id)?.body !== JSON.stringify(item));
        if (!pending() && differs()) {
          transaction(() => {
            db.exec('DELETE FROM items');
            for (const item of items) save.run(item.id, JSON.stringify(item));
          });
        }
        online = true;
      } catch (error) {
        online = false;
        throw error;
      } finally {
        syncing = false;
      }
    },
  };
}

export function postgres(pool) {
  return {
    async append(event, item) {
      await pool.query(
        'INSERT INTO changes (event, item, body) VALUES ($1, $2, $3) ON CONFLICT (event) DO NOTHING',
        [event, item.id, item],
      );
    },
    async snapshot() {
      const result = await pool.query(`
        SELECT DISTINCT ON (item) body FROM changes ORDER BY item, seq DESC
      `);
      return result.rows.map(row => row.body).filter(item => !item.deleted);
    },
  };
}
