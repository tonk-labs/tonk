// notion-dialog behind a Worker: one container running the server, and
// its Durable Object keeping the server's data directory in SQLite
// storage (see keeper.mjs and server/src/mirror.rs). The container's disk
// goes whenever it stops, on a deploy or after it sleeps; the Durable
// Object's storage stays, so the workspace, its members and their access
// carry over. A fresh container waits for its files before it opens the
// workspace, and the Durable Object takes a snapshot shortly after each
// request that could change it.

import { Container } from '@cloudflare/containers';
import { Keeper, sqlStore, unframe } from './keeper.mjs';

// How long after a change to take a snapshot: changes in a burst (typing)
// share one.
const SETTLE_MS = 1500;

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

export class NotionDialog extends Container {
  defaultPort = 8080;
  sleepAfter = '2h';
  enableInternet = false;

  constructor(ctx, env) {
    super(ctx, env);
    const sql = ctx.storage.sql;
    sql.exec('CREATE TABLE IF NOT EXISTS mirror_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)');
    // The key the server wants on mirror routes: made once, kept here.
    let key = sql.exec("SELECT value FROM mirror_meta WHERE key = 'key'").toArray()[0]?.value;
    if (!key) {
      key = [...crypto.getRandomValues(new Uint8Array(32))].map((b) => b.toString(16).padStart(2, '0')).join('');
      sql.exec("INSERT INTO mirror_meta (key, value) VALUES ('key', ?)", key);
    }
    this.mirrorKey = key;
    this.store = sqlStore(ctx.storage);
    this.keeper = new Keeper({
      call: (op, body) => this.containerFetch(new Request(`http://container/_mirror/${op}`, {
        method: 'POST',
        headers: { 'x-mirror-key': this.mirrorKey },
        body,
      })),
      store: this.store,
    });
    this.ready = null;
    this.syncing = null;
    this.dirty = false;
    // Recent requests and syncs, for /_debug/do; in memory, so they last
    // as long as this object does.
    this.seen = [];
    this.syncs = [];
    this.bornAt = Date.now();
  }

  note(list, entry, keep = 500) {
    list.push(entry);
    if (list.length > keep) list.splice(0, list.length - keep);
  }

  // A new container has an empty disk until it is restored.
  onStart() {
    this.ready = null;
  }

  onStop() {
    this.ready = null;
  }

  // The container running and holding the workspace.
  ensureReady() {
    this.ready ??= (async () => {
      await this.startAndWaitForPorts(this.defaultPort);
      if (await this.keeper.phase() === 'restore') {
        const n = await this.keeper.restore();
        console.log(`restored ${n} files`);
      }
    })().catch((e) => {
      this.ready = null;
      throw e;
    });
    return this.ready;
  }

  // One snapshot at a time; a change during one makes another follow.
  sync() {
    if (this.seeding()) return Promise.resolve();
    if (this.syncing) {
      this.dirty = true;
      return this.syncing;
    }
    this.syncing = (async () => {
      do {
        this.dirty = false;
        await sleep(SETTLE_MS);
        const at = Date.now();
        const did = await this.keeper.sync();
        this.note(this.syncs, { at, ms: Date.now() - at, ...did });
      } while (this.dirty);
    })()
      .catch((e) => console.error('snapshot failed', e))
      .finally(() => { this.syncing = null; });
    return this.syncing;
  }

  async onActivityExpired() {
    if (this.container.running) {
      await this.sync();
      await this.stop();
    }
  }

  // Kept in storage, so a half-replaced copy is never restored, even if
  // this object restarts during a seed.
  seeding() {
    return this.ctx.storage.sql.exec("SELECT value FROM mirror_meta WHERE key = 'seeding'").toArray().length > 0;
  }

  // Whether `request` carries the team code as a bearer token.
  holdsTeamCode(request) {
    const code = this.env.TEAM_CODE ?? '';
    const given = (request.headers.get('authorization') ?? '').replace(/^Bearer /, '');
    const enc = new TextEncoder();
    const [a, b] = [enc.encode(code), enc.encode(given)];
    return !!code && a.length === b.length && crypto.subtle.timingSafeEqual(a, b);
  }

  // What this object saw lately: requests' wait for the container and
  // their round trip to it, and each snapshot it took.
  debug(request) {
    if (!this.holdsTeamCode(request)) return new Response('not found', { status: 404 });
    const slow = (list, key) => [...list].sort((a, b) => b[key] - a[key]).slice(0, 30);
    return Response.json({
      born: this.bornAt,
      running: this.container.running,
      syncing: !!this.syncing,
      requests: this.seen.length,
      slowestReady: slow(this.seen, 'ready'),
      slowestContainer: slow(this.seen, 'container'),
      syncs: this.syncs.slice(-60),
      slowestSyncs: slow(this.syncs, 'ms'),
    });
  }

  // Replace the workspace with a data directory made elsewhere (deploy/
  // seed.mjs): `begin` stops the container and forgets the files kept
  // here, `files` keeps framed files, `done` lets the next request restore
  // from them. Only for a caller holding the team code.
  async seed(op, request) {
    if (!this.holdsTeamCode(request)) return new Response('not found', { status: 404 });
    const sql = this.ctx.storage.sql;
    if (op === 'begin') {
      sql.exec("INSERT OR REPLACE INTO mirror_meta (key, value) VALUES ('seeding', '1')");
      // No request starts the container from here on, but one may be
      // starting or restoring it already: let it finish, then stop it, so
      // nothing restores from the copy while it is replaced.
      await this.ready?.catch(() => {});
      await this.syncing;
      if (this.container.running) await this.destroy();
      this.ready = null;
      this.store.clear();
      return Response.json(this.store.size());
    }
    if (!this.seeding()) return new Response('no seed has begun', { status: 409 });
    if (op === 'files') {
      for (const [path, bytes] of unframe(new Uint8Array(await request.arrayBuffer()))) {
        this.store.seed(path, bytes);
      }
      return Response.json(this.store.size());
    }
    if (op === 'done') {
      sql.exec("DELETE FROM mirror_meta WHERE key = 'seeding'");
      return Response.json(this.store.size());
    }
    return new Response('not found', { status: 404 });
  }

  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname.startsWith('/_mirror')) return new Response('not found', { status: 404 });
    if (url.pathname === '/_debug/do') return this.debug(request);
    if (url.pathname.startsWith('/_seed/') && request.method === 'POST') {
      return this.seed(url.pathname.slice('/_seed/'.length), request);
    }
    if (this.seeding()) {
      return new Response('The workspace is being replaced; try again in a few minutes.', { status: 503, headers: { 'retry-after': '30' } });
    }
    // The server checks each request's Origin against the address members
    // use: the Worker's own origin.
    this.envVars = {
      PUBLIC_URL: url.origin,
      NOTION_DIALOG_TEAM_CODE: this.env.TEAM_CODE ?? '',
      NOTION_DIALOG_MIRROR_KEY: this.mirrorKey,
      NOTION_DIALOG_RESTORE: '1',
    };
    // Server-Timing, for profiling from outside: `ready` is the wait for
    // the container (a start and restore, or nothing), `container` the
    // round trip to it; the server adds its own `app`.
    const t0 = Date.now();
    try {
      await this.ensureReady();
    } catch (e) {
      console.error('starting the workspace failed', e);
      return new Response('The workspace is starting; try again in a moment.', { status: 503, headers: { 'retry-after': '5' } });
    }
    const t1 = Date.now();
    const upstream = await this.containerFetch(request);
    const t2 = Date.now();
    // Every command is a POST, reads included; a snapshot of nothing new
    // is cheap.
    if (request.method !== 'GET') this.ctx.waitUntil(this.sync());
    const response = new Response(upstream.body, upstream);
    response.headers.append('server-timing', `ready;dur=${t1 - t0}, container;dur=${t2 - t1}`);
    this.note(this.seen, { at: t0, what: `${request.method} ${url.pathname}`, status: upstream.status, ready: t1 - t0, container: t2 - t1 });
    return response;
  }
}

export default {
  async fetch(request, env) {
    return env.NOTION_DIALOG.getByName('workspace').fetch(request);
  },
};
