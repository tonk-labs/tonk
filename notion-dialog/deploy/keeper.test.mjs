// The keeper's SQLite store over node:sqlite, shaped like a Durable
// Object's `ctx.storage` (sql.exec(...).toArray() and transactionSync).
//
//   node deploy/keeper.test.mjs

import { DatabaseSync } from 'node:sqlite';
import assert from 'node:assert/strict';
import { frame, unframe, sqlStore, immutable, Keeper, memoryStore } from './keeper.mjs';

function storage() {
  const db = new DatabaseSync(':memory:');
  return {
    sql: {
      exec(query, ...bindings) {
        const stmt = db.prepare(query);
        const rows = /^\s*select/i.test(query) ? stmt.all(...bindings) : (stmt.run(...bindings), []);
        return { toArray: () => rows };
      },
    },
    transactionSync(fn) {
      db.exec('BEGIN');
      try {
        const out = fn();
        db.exec('COMMIT');
        return out;
      } catch (e) {
        db.exec('ROLLBACK');
        throw e;
      }
    },
  };
}

const big = new Uint8Array(3 * (1 << 20) + 17).map((_, i) => i % 251);
const files = [['a/archive/x', new Uint8Array([1, 2, 3])], ['peer.key', new Uint8Array(0)], ['b/blob/big', big]];
assert.deepEqual(unframe(frame(files)), files);

const s = storage();
const store = sqlStore(s);
store.writeContent('b/blob/big', big);
store.writeContent('a/archive/x', new Uint8Array([1, 2, 3]));
store.replaceMutable([['peer.key', new Uint8Array([9])], ['workspace/memory/branch/main', new Uint8Array([4])]]);
assert.deepEqual(store.read('b/blob/big'), big, 'a file over a row is kept in chunks');
assert.equal(s.sql.exec('SELECT count(*) AS n FROM mirror_chunks WHERE path = ?', 'b/blob/big').toArray()[0].n, 4);
store.replaceMutable([['peer.key', new Uint8Array([10])]]);
const list = store.list().map((f) => `${f.path}:${f.mutable}`).sort();
assert.deepEqual(list, ['a/archive/x:0', 'b/blob/big:0', 'peer.key:1'], 'mutable files not sent again are dropped; content stays');
assert.deepEqual(store.read('peer.key'), new Uint8Array([10]));
assert.deepEqual(sqlStore(s).read('a/archive/x'), new Uint8Array([1, 2, 3]), 'a second open reads the same tables');

// Seeding: a data directory made elsewhere replaces what the store held,
// each file kept as content or not by the server's rule.
assert.ok(immutable('workspace/archive/index/abc') && immutable('profile/blob/x'));
assert.ok(!immutable('peer.key') && !immutable('workspace/memory/branch/main'));
store.clear();
assert.deepEqual(store.list(), [], 'clearing forgets every file');
assert.equal(s.sql.exec('SELECT count(*) AS n FROM mirror_chunks').toArray()[0].n, 0, 'and its chunks');
store.seed('workspace/archive/index/abc', big);
store.seed('workspace/memory/branch/main', new Uint8Array([7]));
store.seed('peer.key', new Uint8Array([8]));
assert.deepEqual(
  store.list().map((f) => `${f.path}:${f.mutable}`).sort(),
  ['peer.key:1', 'workspace/archive/index/abc:0', 'workspace/memory/branch/main:1'],
);
assert.deepEqual(store.size(), { files: 3, bytes: big.length + 2 });
assert.deepEqual(store.read('workspace/archive/index/abc'), big);
store.replaceMutable([['peer.key', new Uint8Array([8])]]);
assert.deepEqual(
  store.list().map((f) => f.path).sort(),
  ['peer.key', 'workspace/archive/index/abc'],
  'a seeded mutable file the next snapshot leaves out is dropped, as any other',
);

// A restore ends only once the server serves: after `done` it reopens the
// workspace with its port closed, and a request then would fail.
{
  const seen = [];
  let states = 0;
  const call = async (op) => {
    seen.push(op);
    if (op !== 'state') return new Response('{}');
    states += 1;
    if (states <= 2) throw new Error('connection refused');
    return Response.json({ phase: states === 3 ? 'restore' : 'serving' });
  };
  const k = new Keeper({ call, store: memoryStore() });
  await k.restore();
  assert.deepEqual(seen, ['done', 'state', 'state', 'state', 'state'], 'restore waits out a closed port until the server serves');
  const never = new Keeper({ call: async () => { throw new Error('connection refused'); }, store: memoryStore() });
  await assert.rejects(never.serving({ timeoutMs: 50, everyMs: 10 }), /did not start serving/);
}
console.log('keeper store: all passed');
