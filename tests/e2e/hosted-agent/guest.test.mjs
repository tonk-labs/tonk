// The browser is the space owner. Both guests connect without the owner's
// browser, cookies, or passkey. The client supplies ChatGPT's per-call metadata.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import { Client, StreamableHTTPClientTransport, UnauthorizedError } from '@modelcontextprotocol/client';
import { launch, signUp, createSpace, syncedSpaces } from './lib/browser.mjs';
import { inbox } from './lib/inbox.mjs';
import { loopback, provider } from './lib/oauth.mjs';

async function connect(origin) {
  const endpoint = new URL('/mcp/guest', origin);
  const callback = await loopback();
  try {
    let authorization;
    const auth = provider({ redirectUrl: callback.url, name: 'Guest test', navigate: url => { authorization = url; } });
    const transport = new StreamableHTTPClientTransport(endpoint, { authProvider: auth });
    await assert.rejects(new Client({ name: 'guest-test', version: '1' }).connect(transport), UnauthorizedError);
    const answer = await fetch(authorization, { redirect: 'manual' });
    assert.equal(answer.status, 303);
    const location = new URL(answer.headers.get('location'));
    assert.equal(location.origin + location.pathname, callback.url);
    await transport.finishAuth(location.searchParams);
    const client = new Client({ name: 'guest-test', version: '1' });
    await client.connect(new StreamableHTTPClientTransport(endpoint, { authProvider: auth }));
    return client;
  } finally {
    await callback.close();
  }
}

test('a guest passlink belongs only to its connection and chat until Leave', async (t) => {
  const origin = new URL(process.env.TONK_E2E_ORIGIN ?? 'http://localhost:8787').origin;
  const first = await connect(origin);
  t.after(() => first.close());
  const second = await connect(origin);
  t.after(() => second.close());
  const owner = await launch();
  t.after(() => owner.close());
  const id = randomBytes(6).toString('hex');
  const mail = inbox({ run: id, base: process.env.TONK_E2E_CAPTURED_EMAILS || origin });
  await signUp(owner.page, { origin, address: mail.address, inbox: mail });
  const name = 'Guest test ' + id;
  await createSpace(owner.page, { origin, name });
  const space = (await syncedSpaces(owner.page, [name]))[name];
  const invite = role => owner.page.evaluate(async ({ space, role }) => {
    const response = await fetch(`/api/repository/${space}/invite`, {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ role })
    });
    if (!response.ok) throw Error('Passlink creation returned ' + response.status);
    return (await response.json()).url;
  }, { space, role });
  const call = (client, chat, name, args) => client.callTool({
    name, arguments: args, ...(chat && { _meta: { 'openai/session': chat } })
  });
  const read = { space, document: '(concept :guest/title :the guest.test/title :as text)\n(select (?it :guest/title ?title))\n' };
  const edit = { space, document: '(concept :guest/title :the guest.test/title :as text)\n(assert (id:guest :guest/title "Guest title"))\n' };
  const link = await invite('write');
  const joined = await call(first, 'chat-a', 'tonk_join_space', { link });
  assert.equal(joined.structuredContent?.access, 'write', joined.content?.[0]?.text);
  assert.equal(joined.structuredContent.space, space);
  assert.equal((await call(first, 'chat-a', 'tonk_query', read)).isError, false);
  assert.equal((await call(first, 'chat-a', 'tonk_evaluate', edit)).isError, false);
  for (const [client, chat] of [[first, 'chat-b'], [first, null], [second, 'chat-a']]) {
    assert.equal((await call(client, chat, 'tonk_query', read)).isError, true);
    assert.equal((await call(client, chat, 'tonk_evaluate', edit)).isError, true);
  }
  const joinedRead = await call(first, 'chat-b', 'tonk_join_space', { link: await invite('read') });
  assert.equal(joinedRead.structuredContent?.access, 'read');
  assert.equal((await call(first, 'chat-b', 'tonk_evaluate', edit)).isError, true);
  assert.equal((await call(first, 'chat-a', 'tonk_leave_space', { space })).structuredContent?.left, true);
  assert.equal((await call(first, 'chat-a', 'tonk_query', read)).isError, true);
  assert.equal((await call(first, 'chat-a', 'tonk_evaluate', edit)).isError, true);
  assert.equal((await call(first, 'chat-b', 'tonk_query', read)).isError, false);
});
