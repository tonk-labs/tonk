// End-to-end check of passkeys, invites, agents and revocation against a
// running server, in headless Chrome with virtual authenticators (CDP's
// WebAuthn domain, with the PRF extension). Each person is a separate
// browser context with an authenticator of their own.
//
//   cargo build -p notion-dialog
//   node web/test/identity.e2e.mjs [path/to/chrome]
//
// It starts the server itself on a scratch data directory, kept by the
// same keeper the Worker runs (deploy/keeper.mjs), in memory: the
// restart halfway through starts the server on an empty directory and
// restores it, as a new container is.

import { spawn } from 'node:child_process';
import { mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { Keeper, memoryStore } from '../../deploy/keeper.mjs';

const root = join(dirname(fileURLToPath(import.meta.url)), '../..');
const chromePath = process.argv[2] || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const PORT = 4300 + Math.floor(Math.random() * 600);
const BASE = `http://localhost:${PORT}`;
const CODE = 'bootstrap-code-for-e2e';
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

let failures = 0;
function check(cond, what) {
  console.log(`${cond ? 'ok  ' : 'FAIL'} ${what}`);
  if (!cond) failures++;
}

// --- server -----------------------------------------------------------------

const MIRROR_KEY = 'e2e-mirror-key';
const keeper = new Keeper({
  call: (op, body) => fetch(`${BASE}/_mirror/${op}`, { method: 'POST', headers: { 'x-mirror-key': MIRROR_KEY }, body }),
  store: memoryStore(),
});
let server;
// Start the server on an empty directory and restore what the keeper has.
async function startServer() {
  const data = mkdtempSync(join(tmpdir(), 'nd-e2e-'));
  server = spawn(join(root, 'target/debug/notion-dialog'), ['--data', data, '--port', String(PORT), '--web', join(root, 'web')], {
    env: { ...process.env, NOTION_DIALOG_SIGN_IN_CODE: CODE, NOTION_DIALOG_MIRROR_KEY: MIRROR_KEY, NOTION_DIALOG_RESTORE: '1' },
    stdio: ['ignore', 'pipe', 'inherit'],
  });
  server.stdout.on('data', (d) => process.env.E2E_VERBOSE && process.stdout.write(d));
  for (let i = 0; i < 100; i++) {
    try {
      if (await keeper.phase() === 'restore') break;
    } catch {}
    await sleep(100);
  }
  await keeper.restore();
  for (let i = 0; i < 100; i++) {
    try { if ((await fetch(`${BASE}/auth/me`)).status !== 503) return; } catch {}
    await sleep(100);
  }
  throw new Error('server did not start');
}
async function stopServer() {
  server.kill();
  await new Promise((r) => server.once('exit', r));
}

// --- Chrome over CDP ------------------------------------------------------------

const profile = mkdtempSync(join(tmpdir(), 'nd-e2e-chrome-'));
const chrome = spawn(chromePath, [
  '--headless=new', '--remote-debugging-port=0', `--user-data-dir=${profile}`,
  '--no-first-run', '--no-default-browser-check', 'about:blank',
], { stdio: ['ignore', 'ignore', 'pipe'] });
const wsUrl = await new Promise((resolve, reject) => {
  let buf = '';
  chrome.stderr.on('data', (d) => {
    buf += d;
    const m = buf.match(/DevTools listening on (ws:\/\/\S+)/);
    if (m) resolve(m[1]);
  });
  chrome.once('exit', () => reject(new Error(`chrome exited: ${buf}`)));
});

const ws = new WebSocket(wsUrl);
await new Promise((r) => ws.addEventListener('open', r, { once: true }));
let nextId = 1;
const pending = new Map();
const eventWaiters = [];
ws.addEventListener('message', (e) => {
  const msg = JSON.parse(e.data);
  if (msg.id && pending.has(msg.id)) {
    const { resolve, reject } = pending.get(msg.id);
    pending.delete(msg.id);
    msg.error ? reject(new Error(JSON.stringify(msg.error))) : resolve(msg.result);
  } else if (msg.method) {
    if (process.env.E2E_VERBOSE && (msg.method === 'Runtime.exceptionThrown' || (msg.method === 'Runtime.consoleAPICalled' && msg.params.type === 'error'))) {
      console.log('  page:', JSON.stringify(msg.params.exceptionDetails?.exception?.description || msg.params.args?.map((a) => a.value ?? a.description)).slice(0, 400));
    }
    for (const w of [...eventWaiters]) if (w.match(msg)) { eventWaiters.splice(eventWaiters.indexOf(w), 1); w.resolve(msg); }
  }
});
function send(method, params = {}, sessionId) {
  const id = nextId++;
  ws.send(JSON.stringify({ id, method, params, sessionId }));
  return new Promise((resolve, reject) => pending.set(id, { resolve, reject }));
}

// A person: a browser context, one page, and a virtual passkey device.
async function person() {
  const { browserContextId } = await send('Target.createBrowserContext');
  const { targetId } = await send('Target.createTarget', { url: 'about:blank', browserContextId });
  const { sessionId } = await send('Target.attachToTarget', { targetId, flatten: true });
  const s = (m, p) => send(m, p, sessionId);
  await s('Page.enable');
  await s('Runtime.enable');
  // Headless Chrome shows one tab at a time, and WebAuthn answers only a
  // focused, visible page: let every person's page count as focused.
  await s('Emulation.setFocusEmulationEnabled', { enabled: true });
  await s('Emulation.setDeviceMetricsOverride', { width: 1280, height: 860, deviceScaleFactor: 1, mobile: false });
  await s('WebAuthn.enable', { enableUI: false });
  const { authenticatorId } = await s('WebAuthn.addVirtualAuthenticator', {
    options: {
      protocol: 'ctap2', ctap2Version: 'ctap2_1', transport: 'internal',
      hasResidentKey: true, hasUserVerification: true, isUserVerified: true,
      automaticPresenceSimulation: true, hasPrf: true,
    },
  });
  const p = {
    authenticatorId,
    async goto(url) {
      await s('Page.bringToFront');
      // Already there: stay (a same-address reload can leave Chrome's
      // virtual authenticator refusing the page).
      if (await p.eval('location.href').catch(() => '') === url) return;
      const loaded = new Promise((resolve) => eventWaiters.push({ match: (m) => m.sessionId === sessionId && m.method === 'Page.loadEventFired', resolve }));
      await s('Page.navigate', { url });
      await loaded;
      await sleep(300);
    },
    async eval(expression) {
      const r = await s('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
      if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
      return r.result.value;
    },
    async waitFor(expression, ms = 8000) {
      for (let t = 0; t < ms; t += 100) {
        if (await p.eval(expression).catch(() => false)) return true;
        await sleep(100);
      }
      return false;
    },
    // With E2E_SHOTS=dir, save a screenshot there.
    async shot(name) {
      if (!process.env.E2E_SHOTS) return;
      await sleep(400);
      const { data } = await s('Page.captureScreenshot', { format: 'png' });
      writeFileSync(join(process.env.E2E_SHOTS, `${name}.png`), Buffer.from(data, 'base64'));
    },
    async credentials() {
      return (await s('WebAuthn.getCredentials', { authenticatorId })).credentials;
    },
    // The browser's own fetch, with its cookies.
    api(command, args = {}) {
      return p.eval(`fetch('/api/${command}', { method: 'POST', headers: { 'content-type': 'application/json' }, body: ${JSON.stringify(JSON.stringify(args))} }).then(r => r.status)`);
    },
    // WebAuthn answers only the focused page.
    module: async (expr) => {
      await s('Page.bringToFront');
      return p.eval(`import('/js/identity.js').then(id => ${expr})`);
    },
  };
  return p;
}

// Join through the UI: type a name and press the button.
async function joinThroughUi(p, link, name) {
  await p.goto(link);
  await p.waitFor(`!!document.querySelector('.signed-out-form input')`);
  if (process.env.E2E_VERBOSE) {
    await p.eval(`window.__probe = document.querySelector('.signed-out-form input')`);
    await sleep(1500);
    console.log('  same form after 1.5s:', await p.eval(`window.__probe === document.querySelector('.signed-out-form input') && document.contains(window.__probe)`));
  }
  await p.eval(`(() => { const i = document.querySelector('.signed-out-form input'); i.value = ${JSON.stringify(name)}; document.querySelector('.signed-out-form .btn.primary').click(); })()`);
  const ok = await p.waitFor(`!!document.getElementById('sidebar') && !document.querySelector('.signed-out')`, 15000);
  if (!ok) console.log('  join failed:', await p.eval(`document.querySelector('.signed-out-error')?.textContent + ' | ' + location.href + ' | ' + document.querySelector('.signed-out-form .btn.primary')?.textContent + ' | ' + document.hasFocus() + ' ' + document.visibilityState`).catch((e) => e.message));
  return ok;
}

const me = (p) => p.eval(`fetch('/auth/me').then(r => r.json())`);

async function mcp(token, method, params) {
  const res = await fetch(`${BASE}/mcp`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', authorization: `Bearer ${token}` },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method, params }),
  });
  return { status: res.status, body: await res.json().catch(() => null) };
}

try {
  await startServer();

  // The owner claims the workspace with the bootstrap link.
  const owner = await person();
  await owner.goto(`${BASE}/`);
  check(await owner.waitFor(`document.body.innerText.includes('No one has claimed')`), 'an unclaimed workspace says so');
  await owner.goto(`${BASE}/join#${CODE}`);
  await owner.waitFor(`!!document.querySelector('.signed-out-form input')`);
  await owner.shot('1-claim');
  check(await joinThroughUi(owner, `${BASE}/join#${CODE}`, 'Olive'), 'the owner claims the workspace with a new passkey');
  let info = await me(owner);
  check(info.member?.level === 'admin' && info.owner === info.member.id, 'the owner is an admin and the owner');
  check((await owner.credentials()).length === 1, 'one passkey was made on the owner\'s authenticator');

  // The bootstrap link is spent.
  const intruder = await person();
  await intruder.goto(`${BASE}/join#${CODE}`);
  const spent = await intruder.module(`id.claim(${JSON.stringify(CODE)}, 'Mallory').then(() => 'joined', e => e.message)`);
  check(spent !== 'joined', `the bootstrap link works once (${spent})`);

  // An invite at write access.
  const link = await owner.module(`id.createInvite({ name: 'Gus', level: 'write' })`);
  check(link.startsWith(`${BASE}/join#`), 'the owner makes an invite link');
  const guest = await person();
  await guest.goto(link);
  await guest.waitFor(`!!document.querySelector('.signed-out-form input')`);
  await guest.shot('2-join');
  check(await joinThroughUi(guest, link, 'Gus'), 'the guest joins with the link');
  info = await me(guest);
  check(info.member?.level === 'write', 'the guest can edit');
  check(await guest.api('create_page', { title: 'Guest page' }) === 200, 'the guest writes a page');
  const reuse = await intruder.module(`id.claim(${JSON.stringify(link.split('#')[1])}, 'Mallory').then(() => 'joined', e => e.message)`);
  check(reuse !== 'joined', `an invite link works once (${reuse})`);
  if (process.env.E2E_VERBOSE) console.log('guest creds', (await guest.credentials()).length, 'intruder creds', (await intruder.credentials()).length, await me(guest));

  // A read-only invite.
  const readLink = await owner.module(`id.createInvite({ name: 'Rae', level: 'read' })`);
  const reader = await person();
  check(await joinThroughUi(reader, readLink, 'Rae'), 'a reader joins');
  check(await reader.api('get_workspace') === 200, 'a reader reads');
  check(await reader.api('create_page', { title: 'nope' }) === 403, 'a reader cannot write');
  const readerInvite = await reader.module(`id.createInvite({ name: 'X', level: 'read' }).then(() => 'made', e => e.message)`);
  check(readerInvite !== 'made', 'only admins invite');

  // Agents: the guest connects one with their passkey.
  const agent = await guest.module(`id.connectAgent({ name: 'Gus bot', level: 'write', days: 30 })`);
  check(agent.token?.startsWith('nd_agent_'), 'the guest connects an agent');
  let r = await mcp(agent.token, 'tools/call', { name: 'create_page', arguments: { title: 'Agent page' } });
  check(r.status === 200 && r.body?.result?.isError === false, 'the agent writes over MCP');
  const readAgent = await owner.module(`id.connectAgent({ name: 'Olive reader', level: 'read', days: 7 })`);
  r = await mcp(readAgent.token, 'tools/call', { name: 'create_page', arguments: { title: 'nope' } });
  check(r.body?.result?.isError === true, 'a read-only agent cannot write');
  r = await mcp(readAgent.token, 'tools/call', { name: 'get_workspace', arguments: {} });
  check(r.body?.result?.isError === false, 'a read-only agent reads');
  r = await mcp('nd_agent_' + '1'.repeat(44), 'tools/list', {});
  check(r.status === 401, 'an unknown agent key is refused');

  // Revoking the read agent.
  const roster = await owner.eval(`fetch('/auth/roster').then(r => r.json())`);
  const readGrant = roster.grants.find((g) => g.kind === 'agent' && g.label === 'Olive reader');
  check(await owner.eval(`fetch('/auth/revoke', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ cid: ${JSON.stringify(readGrant.cid)} }) }).then(r => r.status)`) === 200, 'the owner revokes an agent');
  r = await mcp(readAgent.token, 'tools/list', {});
  check(r.status === 401, 'a revoked agent is refused');

  // The members page renders for the owner.
  await owner.goto(`${BASE}/`);
  await owner.waitFor(`!!document.getElementById('sidebar')`);
  await owner.eval(`import('/js/dialogs.js').then(d => d.openSettings ? d.openSettings('members') : null)`).catch(() => {});
  const shown = await owner.waitFor(`document.body.innerText.includes('Open invites') || document.body.innerText.includes('Your devices')`, 4000);
  check(shown, 'the members page lists people, invites and devices');
  await owner.shot('3-members');
  await owner.eval(`import('/js/dialogs.js').then(d => d.openSettings('agents'))`).catch(() => {});
  await owner.waitFor(`document.body.innerText.includes('Connect an agent')`, 4000);
  await owner.shot('4-agents');

  // A new container: the keeper takes a snapshot, the server stops and
  // comes back on an empty disk, restored. Sessions are gone; device keys
  // sign in again, and every grant is still there.
  await sleep(2100);
  const synced = await keeper.sync();
  check(synced.content > 0 && synced.mutable > 0, `the keeper holds the workspace (${synced.content} content files, ${synced.mutable} others)`);
  await stopServer();
  await startServer();
  check(await reader.api('get_workspace') === 401, 'a restored server has no sessions');
  await owner.goto(`${BASE}/?after-restart`);
  check(await owner.waitFor(`!!document.getElementById('sidebar') && !document.querySelector('.signed-out')`), 'after a restart the owner is signed back in without a passkey');
  await guest.goto(`${BASE}/?after-restart`);
  check(await guest.waitFor(`!!document.getElementById('sidebar') && !document.querySelector('.signed-out')`), 'and so is the guest');
  check(await owner.api('get_workspace') === 200, 'and can use the workspace');
  r = await mcp(agent.token, 'tools/call', { name: 'get_workspace', arguments: {} });
  check(r.body?.result?.isError === false, 'the agent still works after a restart');
  const pages = await owner.eval(`fetch('/api/search', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ query: 'Guest page' }) }).then(r => r.json())`);
  check(JSON.stringify(pages).includes('Guest page'), 'the pages written before the restart are there');

  // Removing the guest ends their sessions and their agent.
  const guestId = (await me(guest)).member.id;
  check(await owner.eval(`fetch('/auth/remove', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ member: ${JSON.stringify(guestId)} }) }).then(r => r.status)`) === 200, 'the owner removes the guest');
  check(await guest.api('get_workspace') === 401, 'the removed guest is signed out');
  r = await mcp(agent.token, 'tools/list', {});
  check(r.status === 401, 'the removed guest\'s agent is refused');
  await guest.goto(`${BASE}/`);
  const back = await guest.module(`id.signIn().then(() => 'in', e => e.message)`);
  check(back !== 'in', `the removed guest cannot sign back in with their passkey (${back})`);

  // Signing out revokes the device; the passkey signs in again.
  await owner.goto(`${BASE}/`);
  await owner.eval(`fetch('/auth/signout', { method: 'POST' }).then(() => import('/js/identity.js')).then(id => id.forgetDevice())`);
  check(await owner.api('get_workspace') === 401, 'signed out');
  await owner.goto(`${BASE}/`);
  check(await owner.waitFor(`!!document.querySelector('.signed-out')`), 'the signed-out screen shows');
  await owner.shot('5-signed-out');
  const again = await owner.module(`id.signIn().then(r => r.member.level)`);
  check(again === 'admin', 'the owner signs in again with the same passkey');
  info = await me(owner);
  check(info.owner === info.member.id, 'as the same member');

  // A new passkey for the same account.
  await owner.module(`id.addPasskey('Olive')`);
  check((await owner.credentials()).length === 2, 'the owner adds a second passkey');
} catch (e) {
  console.error(e);
  failures++;
} finally {
  ws.close();
  chrome.kill();
  if (server) server.kill();
}
console.log(failures ? `${failures} failed` : 'all passed');
process.exit(failures ? 1 : 0);
