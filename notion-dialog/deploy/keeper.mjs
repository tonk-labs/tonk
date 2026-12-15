// The keeper's half of the server's mirror protocol (server/src/mirror.rs):
// it holds a copy of the server's data directory and gives it back to a
// server that starts without one. The Worker keeps it in its Durable
// Object's SQLite storage; tests keep it in memory.
//
// A store has:
//   list()                  -> [{ path, mutable }]
//   read(path)              -> Uint8Array
//   writeContent(path, b)   a content file, never rewritten
//   replaceMutable(entries) every other file, [[path, bytes]], replacing
//                           those it held before
//   seed(path, b)           one file of a data directory made elsewhere
//   clear()                 forget every file
//   size()                  { files, bytes } held

const utf8 = new TextEncoder();
const fromUtf8 = new TextDecoder();

// Files framed as u32 path length, path, u64 length, bytes; big-endian.
export function frame(files) {
  const parts = [];
  let size = 0;
  for (const [path, bytes] of files) {
    const p = utf8.encode(path);
    const head = new Uint8Array(4 + p.length + 8);
    const view = new DataView(head.buffer);
    view.setUint32(0, p.length);
    head.set(p, 4);
    view.setBigUint64(4 + p.length, BigInt(bytes.length));
    parts.push(head, bytes);
    size += head.length + bytes.length;
  }
  const out = new Uint8Array(size);
  let at = 0;
  for (const part of parts) {
    out.set(part, at);
    at += part.length;
  }
  return out;
}

export function unframe(bytes) {
  const out = [];
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  let at = 0;
  while (at < bytes.length) {
    const n = view.getUint32(at);
    const path = fromUtf8.decode(bytes.subarray(at + 4, at + 4 + n));
    at += 4 + n;
    const len = Number(view.getBigUint64(at));
    at += 8;
    if (at + len > bytes.length) throw new Error('a truncated frame');
    out.push([path, bytes.slice(at, at + len)]);
    at += len;
  }
  return out;
}

// Whether `path` is a content file, named by its content and never
// rewritten: the rule server/src/mirror.rs keeps.
export function immutable(path) {
  return path.split('/').some((seg) => seg === 'archive' || seg === 'blob');
}

function unbase64url(text) {
  const s = atob(text.replace(/-/g, '+').replace(/_/g, '/'));
  return Uint8Array.from(s, (c) => c.charCodeAt(0));
}

// A restore request carries at most this much file data, except a single
// larger file, which goes alone (the server takes up to 512 MiB).
const BATCH_BYTES = 4 << 20;
const BATCH_FILES = 256;

export class Keeper {
  // `call(op, body)` POSTs to /_mirror/<op> on the server, with its key.
  constructor({ call, store }) {
    this.call = call;
    this.store = store;
  }

  async request(op, body) {
    const res = await this.call(op, body);
    if (!res.ok) throw new Error(`mirror ${op}: ${res.status} ${await res.text()}`);
    return res;
  }

  // 'restore' while the server waits for its files, 'serving' after.
  async phase() {
    return (await (await this.request('state')).json()).phase;
  }

  // Give a waiting server every file this keeper holds, content files
  // first, then let it start. How many files.
  async restore() {
    const files = this.store.list();
    files.sort((a, b) => a.mutable - b.mutable);
    let batch = [];
    let size = 0;
    const send = async () => {
      if (batch.length) await this.request('restore', frame(batch));
      batch = [];
      size = 0;
    };
    for (const { path } of files) {
      const bytes = this.store.read(path);
      if (batch.length && size + bytes.length > BATCH_BYTES) await send();
      batch.push([path, bytes]);
      size += bytes.length;
      if (size >= BATCH_BYTES || batch.length >= BATCH_FILES) await send();
    }
    await send();
    await this.request('done');
    await this.serving();
    return files.length;
  }

  // After `done` the server stops its restore listener and opens the
  // workspace before it listens again, which takes seconds on a large one:
  // wait until it answers as serving, so no request meets a closed port.
  async serving({ timeoutMs = 120_000, everyMs = 250 } = {}) {
    const until = Date.now() + timeoutMs;
    for (;;) {
      try {
        if (await this.phase() === 'serving') return;
      } catch (e) {
        if (Date.now() >= until) throw new Error(`the server did not start serving: ${e.message}`);
      }
      if (Date.now() >= until) throw new Error('the server did not start serving');
      await new Promise((r) => setTimeout(r, everyMs));
    }
  }

  // Take what changed since the last sync: new content files, then the
  // small files that name them, then tell the server it can forget them.
  async sync() {
    const snap = await (await this.request('snapshot')).json();
    let bytes_ = 0;
    for (let i = 0; i < snap.content.length; i += BATCH_FILES) {
      const paths = snap.content.slice(i, i + BATCH_FILES);
      const res = await this.request('files', JSON.stringify(paths));
      for (const [path, bytes] of unframe(new Uint8Array(await res.arrayBuffer()))) {
        this.store.writeContent(path, bytes);
        bytes_ += bytes.length;
      }
    }
    this.store.replaceMutable(Object.entries(snap.mutable).map(([path, b64]) => [path, unbase64url(b64)]));
    await this.request('ack', JSON.stringify(snap.id));
    return { content: snap.content.length, mutable: Object.keys(snap.mutable).length, bytes: bytes_ };
  }
}

// A store in memory, for tests.
export function memoryStore() {
  const files = new Map();
  return {
    files,
    list: () => [...files].map(([path, f]) => ({ path, mutable: f.mutable })),
    read: (path) => files.get(path).bytes,
    writeContent: (path, bytes) => files.set(path, { bytes, mutable: 0 }),
    replaceMutable(entries) {
      for (const [path, f] of files) if (f.mutable) files.delete(path);
      for (const [path, bytes] of entries) files.set(path, { bytes, mutable: 1 });
    },
    seed: (path, bytes) => files.set(path, { bytes, mutable: immutable(path) ? 0 : 1 }),
    clear: () => files.clear(),
    size: () => ({ files: files.size, bytes: [...files.values()].reduce((n, f) => n + f.bytes.length, 0) }),
  };
}

// A store in a Durable Object's SQLite storage. Rows hold at most 2 MB,
// so files are kept in 1 MB chunks.
export function sqlStore(storage) {
  const sql = storage.sql;
  const CHUNK = 1 << 20;
  sql.exec('CREATE TABLE IF NOT EXISTS mirror_files (path TEXT PRIMARY KEY, mutable INTEGER NOT NULL, chunks INTEGER NOT NULL)');
  sql.exec('CREATE TABLE IF NOT EXISTS mirror_chunks (path TEXT NOT NULL, seq INTEGER NOT NULL, data BLOB NOT NULL, PRIMARY KEY (path, seq))');
  const put = (path, bytes, mutable) => {
    sql.exec('DELETE FROM mirror_chunks WHERE path = ?', path);
    const chunks = Math.max(1, Math.ceil(bytes.length / CHUNK));
    for (let i = 0; i < chunks; i++) {
      sql.exec('INSERT INTO mirror_chunks (path, seq, data) VALUES (?, ?, ?)', path, i, bytes.slice(i * CHUNK, (i + 1) * CHUNK));
    }
    sql.exec('INSERT OR REPLACE INTO mirror_files (path, mutable, chunks) VALUES (?, ?, ?)', path, mutable, chunks);
  };
  const remove = (path) => {
    sql.exec('DELETE FROM mirror_chunks WHERE path = ?', path);
    sql.exec('DELETE FROM mirror_files WHERE path = ?', path);
  };
  return {
    list: () => sql.exec('SELECT path, mutable FROM mirror_files').toArray(),
    read(path) {
      const parts = sql.exec('SELECT data FROM mirror_chunks WHERE path = ? ORDER BY seq', path).toArray()
        .map((r) => new Uint8Array(r.data));
      const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
      let at = 0;
      for (const p of parts) {
        out.set(p, at);
        at += p.length;
      }
      return out;
    },
    writeContent: (path, bytes) => storage.transactionSync(() => put(path, bytes, 0)),
    replaceMutable(entries) {
      storage.transactionSync(() => {
        const keep = new Set(entries.map(([path]) => path));
        for (const { path } of sql.exec('SELECT path FROM mirror_files WHERE mutable = 1').toArray()) {
          if (!keep.has(path)) remove(path);
        }
        for (const [path, bytes] of entries) put(path, bytes, 1);
      });
    },
    seed: (path, bytes) => storage.transactionSync(() => put(path, bytes, immutable(path) ? 0 : 1)),
    clear() {
      storage.transactionSync(() => {
        sql.exec('DELETE FROM mirror_chunks');
        sql.exec('DELETE FROM mirror_files');
      });
    },
    size() {
      const files = sql.exec('SELECT count(*) AS n FROM mirror_files').toArray()[0].n;
      const bytes = sql.exec('SELECT coalesce(sum(length(data)), 0) AS n FROM mirror_chunks').toArray()[0].n;
      return { files, bytes };
    },
  };
}
