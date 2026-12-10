// notion-dialog behind a Worker: one container running the server, and
// its Durable Object keeping the server's data directory in SQLite
// storage (see keeper.mjs and server/src/mirror.rs). The container's disk
// goes whenever it stops, on a deploy or after it sleeps; the Durable
// Object's storage stays, so the workspace, its members and their access
// carry over. A fresh container waits for its files before it opens the
// workspace, and the Durable Object takes a snapshot shortly after each
// request that could change it.

import { Container } from '@cloudflare/containers';
import { Keeper, sqlStore } from './keeper.mjs';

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
    this.keeper = new Keeper({
      call: (op, body) => this.containerFetch(new Request(`http://container/_mirror/${op}`, {
        method: 'POST',
        headers: { 'x-mirror-key': this.mirrorKey },
        body,
      })),
      store: sqlStore(ctx.storage),
    });
    this.ready = null;
    this.syncing = null;
    this.dirty = false;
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
    if (this.syncing) {
      this.dirty = true;
      return this.syncing;
    }
    this.syncing = (async () => {
      do {
        this.dirty = false;
        await sleep(SETTLE_MS);
        await this.keeper.sync();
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

  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname.startsWith('/_mirror')) return new Response('not found', { status: 404 });
    // The server checks each request's Origin against the address members
    // use, and passkeys are bound to its host: the Worker's own origin.
    this.envVars = {
      PUBLIC_URL: url.origin,
      // The code of the link that claims the workspace while no one has.
      NOTION_DIALOG_SIGN_IN_CODE: this.env.TEAM_CODE ?? '',
      NOTION_DIALOG_MIRROR_KEY: this.mirrorKey,
      NOTION_DIALOG_RESTORE: '1',
    };
    try {
      await this.ensureReady();
    } catch (e) {
      console.error('starting the workspace failed', e);
      return new Response('The workspace is starting; try again in a moment.', { status: 503, headers: { 'retry-after': '5' } });
    }
    const response = await this.containerFetch(request);
    // Every command is a POST, reads included; a snapshot of nothing new
    // is cheap.
    if (request.method !== 'GET') this.ctx.waitUntil(this.sync());
    return response;
  }
}

export default {
  async fetch(request, env) {
    return env.NOTION_DIALOG.getByName('workspace').fetch(request);
  },
};
