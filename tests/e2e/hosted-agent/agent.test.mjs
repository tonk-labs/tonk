// The hosted agent end to end, with no person and no LLM host: this script
// is the MCP client, and Playwright is the person approving it.
//
//   TONK_E2E_ORIGIN           the provider origin, e.g. a PR preview's workers.dev URL
//   TONK_E2E_CAPTURED_EMAILS  where activation emails are read back; defaults to the
//                             origin (a preview records mail to `.test` addresses)
//   TONK_E2E_HEADED=1         watch the browser
//   TONK_E2E_TRACE            where to write a Playwright trace when a step fails
//
// See "Testing end to end" in plans/2026-10-28-hosted-agent-peer.md.

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import {
  Client,
  StreamableHTTPClientTransport,
  UnauthorizedError,
} from '@modelcontextprotocol/client';
import { loopback, provider } from './lib/oauth.mjs';
import { inbox } from './lib/inbox.mjs';
import {
  launch,
  boot,
  passkeyOf,
  signUp,
  createSpace,
  syncedSpaces,
  approve,
  revoke,
} from './lib/browser.mjs';
import { showCard } from './lib/card-host.mjs';
import { showView } from './lib/view-host.mjs';

const origin = new URL(process.env.TONK_E2E_ORIGIN ?? 'http://localhost:8787').origin;
const endpoint = new URL('/mcp', origin);
const run = process.env.GITHUB_RUN_ID
  ? `${process.env.GITHUB_RUN_ID}-${process.env.GITHUB_RUN_ATTEMPT ?? 1}`
  : randomBytes(4).toString('hex');
// Two spaces the test makes: one granted read and write, one read.
const writableName = `e2e write ${run}`;
const readableName = `e2e read ${run}`;
const agent = `e2e ${run}`;
// Writes per session, sent all at once. Each write holds the space's
// writer lock through pull, evaluate and push, so they run one by one; 8
// of them came close to the writer's 45 s deadline on the preview.
const WRITES = 4;
// What approving may upload before it answers: the agent space and its
// grants (30 to 60 measured), plus mounting the chosen spaces in a browser
// that never had them (about 100), but never the agent's library, which
// is about 190 more.
const APPROVAL_UPLOADS = 80;
const NEW_BROWSER_APPROVAL_UPLOADS = 180;

const NOTE = `attribute!: &e2e-note-label
  description: Which run, session and write made this note
  the: e2e.note/label
  as: text
concept!: &e2e-note
  description: A note the end-to-end test writes
  with:
    label: e2e-note-label
`;
const note = (label) =>
  `e2e-note!:\n  this: urn:e2e:${label.replaceAll(' ', ':')}\n  label: "${label}"\n`;
const NOTES = 'e2e-note:\n  label: ?label\n';
// How long a write the agent makes may take to reach an open view: the
// provider's `live.rs` tells the view's peer, which pulls.
const LIVE = 30_000;
// How long after the person revokes a grant the agent may still be
// answered. A grant this profile issued is revoked at the access service,
// which the writer's next pull meets. A grant from a share link is revoked
// by the agent's own key after the passkey, and timed from when the access
// service acknowledged it. Both are today's measures with room to spare,
// to tighten once the numbers are known. `revoking_refuses_reads_and_writes` in
// rust/tonk-worker/src/router/hosted/mcp/tests.rs runs the same scenario
// against a local access service with the same budgets: keep the two in
// step.
const REVOKE_BUDGET = 30_000;
const LINK_REVOKE_BUDGET = 60_000;

// OAuth as a host runs it, approved in `browser`: the token.
const authorize = async (browser, { name, grants, signIn, expectEmpty = false, openingBrowser, budget = APPROVAL_UPLOADS }) => {
  const callback = await loopback();
  try {
    let authorizationUrl;
    const auth = provider({
      redirectUrl: callback.url,
      name,
      navigate: (url) => (authorizationUrl = url),
    });
    const transport = new StreamableHTTPClientTransport(endpoint, { authProvider: auth });
    await assert.rejects(
      new Client({ name: 'tonk-e2e', version: '0' }).connect(transport),
      UnauthorizedError,
    );
    assert.ok(authorizationUrl, 'the client was never sent to /authorize');
    assert.equal(new URL(authorizationUrl).origin, origin);

    if (openingBrowser) {
      // The OS opened the app's link in its default browser; the person
      // copied the resulting approval page into their signed-in browser.
      await openingBrowser.page.goto(authorizationUrl.toString());
      await openingBrowser.page.waitForURL(url => url.pathname === '/settings/agent');
      await browser.page.goto(openingBrowser.page.url());
      const page = browser.page.frameLocator('tonk-site > iframe');
      await page.getByText(/open the original connection link from your app here/).waitFor();
      // Following that instruction starts a fresh browser-bound request
      // for the same client. The existing account can now approve it.
    }

    const cost = await approve(browser.page, { authorizationUrl, agent: name, grants, signIn, expectEmpty });
    const answer = await callback.answered;
    // Approval has to finish while the request is still pending, on a
    // person's link rather than CI's: it may only push the grants, not
    // a whole space's history.
    const spent = cost.stop();
    console.log(`approval: ${JSON.stringify(spent)}`);
    assert.ok(
      spent.uploads <= budget,
      `approval made ${spent.uploads} uploads (budget ${budget})`,
    );
    assert.ok(answer.get('code'), `the callback carried no code: ${answer}`);
    // The whole callback, so the SDK checks `iss` (RFC 9207) too.
    await transport.finishAuth(answer);
    const token = auth.tokens()?.access_token;
    assert.ok(token, 'no access token after the code was redeemed');
    return token;
  } finally {
    await callback.close();
  }
};


test('a new account can approve an agent with only its own space', async (t) => {
  const person = await launch();
  t.after(() => person.close());
  const mail = inbox({ run: 'empty-' + run, base: process.env.TONK_E2E_CAPTURED_EMAILS || origin });
  await signUp(person.page, { origin, address: mail.address, inbox: mail });
  const openingBrowser = await launch();
  t.after(() => openingBrowser.close());
  const token = await authorize(person, {
    name: 'Empty account agent', grants: {}, expectEmpty: true, openingBrowser,
  });
  const client = new Client({ name: 'empty-account-test', version: '1' });
  t.after(() => client.close());
  await client.connect(new StreamableHTTPClientTransport(endpoint, {
    requestInit: { headers: { authorization: `Bearer ${token}` } },
  }));
  const result = await client.callTool({ name: 'tonk_list_spaces', arguments: {} });
  assert.deepEqual(result.structuredContent.spaces.map(space => space.home), [true]);
});

test('a person can add one guest space and defer the rest across reload', async (t) => {
  const person = await launch();
  t.after(() => person.close());
  const page = person.page;
  const spaceName = 'Add from browser ' + run;
  const keep = 'Keep on browser ' + run;
  await createSpace(page, { origin, name: spaceName });
  await createSpace(page, { origin, name: keep });
  const mail = inbox({ run: 'picker-' + run, base: process.env.TONK_E2E_CAPTURED_EMAILS || origin });
  await signUp(page, { origin, address: mail.address, inbox: mail });
  await boot(page, origin);
  const hub = page.frameLocator('tonk-site > iframe');
  const picker = hub.locator('[data-browser-spaces]');
  await picker.getByRole('button', { name: 'Add ' + spaceName, exact: true }).click({ timeout: 60_000 });
  await picker.getByRole('button', { name: 'Add ' + keep, exact: true }).waitFor();
  await picker.getByRole('button', { name: 'not now' }).click();
  await picker.waitFor({ state: 'hidden' });
  await boot(page, origin);
  assert.equal(await page.evaluate(async () => (await (await fetch('/api/profile')).json()).browser_spaces ?? null), null);
  await syncedSpaces(page, [spaceName]);
});

test('a view link lends one space to the existing agent after a matching-code approval', async (t) => {
  const person = await launch();
  t.after(() => person.close());
  const page = person.page;
  const spaceName = 'Lending ' + run;
  const mail = inbox({ run: 'lend-' + run, base: process.env.TONK_E2E_CAPTURED_EMAILS || origin });
  await signUp(page, { origin, address: mail.address, inbox: mail });
  const name = 'ChatGPT lending ' + run;
  const token = await authorize(person, { name, grants: {}, expectEmpty: true });
  const client = new Client({ name: 'lend-test', version: '1' });
  t.after(() => client.close());
  await client.connect(new StreamableHTTPClientTransport(endpoint, {
    requestInit: { headers: { authorization: `Bearer ${token}` } },
  }));
  await createSpace(page, { origin, name: spaceName });
  const hub = page.frameLocator('tonk-site > iframe');
  const { [spaceName]: space } = await syncedSpaces(page, [spaceName]);
  const granted = async () => (await client.callTool({ name: 'tonk_list_spaces', arguments: {} })).structuredContent.spaces;
  assert.equal((await granted()).length, 1);
  const result = await client.callTool({
    name: 'tonk_request_view_access',
    arguments: { url: `${origin}/space/${space}/notebook`, access: 'write' },
  });
  assert.notEqual(result.isError, true);
  const { code, open_tonk } = result.structuredContent;
  await page.goto(open_tonk);
  const panel = hub.locator('[data-agent-panel="lend"]').first();
  await panel.waitFor({ timeout: 60_000 });
  assert.equal(await panel.locator('[data-lend-code]').innerText(), code);
  assert.equal(await panel.locator('[data-lend-agent]').innerText(), name);
  assert.equal(await panel.locator('[data-lend-space]').innerText(), spaceName);
  await panel.getByRole('radiogroup').getByText('read', { exact: true }).click();
  assert.equal(await panel.getByRole('radio', { name: 'read', exact: true }).isChecked(), true);
  // Simulate dismissing the OS prompt once, then use the real virtual passkey on retry.
  await page.evaluate(() => {
    const credentials = navigator.credentials;
    const get = credentials.get.bind(credentials);
    credentials.get = () => {
      credentials.get = get;
      return Promise.reject(new DOMException('User cancelled', 'NotAllowedError'));
    };
  });
  const allow = hub.getByRole('button', { name: 'allow read access' });
  await allow.click();
  await panel.getByText('Passkey cancelled. You can try again.').waitFor();
  assert.equal((await granted()).length, 1);
  await allow.click();
  const receipt = hub.locator('[data-lent-receipt]').filter({ hasText: spaceName });
  const problem = hub.locator('[data-agent-error]:visible, [data-lend-status]:visible').filter({ hasText: /.+/ });
  await receipt.or(problem).first().waitFor({ timeout: 120_000 }).catch(async error => {
    const step = await hub.locator('[data-agent-approval]').getAttribute('data-agent-step');
    throw new Error(`Lending stopped on the ${step} step`, { cause: error });
  });
  if (await problem.count()) assert.fail(await problem.first().innerText());
  const lent = (await granted()).find(row => row.subject === space || row.space === space);
  assert.equal(lent?.access, 'read', 'the existing agent receives only the chosen role');
  assert.equal(lent.canShare ?? false, false);
  const read = await client.callTool({ name: 'tonk_query', arguments: { space, document: 'concept:\n' } });
  assert.notEqual(read.isError, true);
  const write = await client.callTool({ name: 'tonk_evaluate', arguments: { space, document: NOTE } });
  assert.equal(write.isError, true, 'the chosen read grant refuses a write');
  const handle = new URL(open_tonk).searchParams.get('request');
  assert.equal((await page.request.post(new URL('/mcp/lend/' + handle, origin).href)).status(), 410);
});

test('the hosted agent connects, is approved, and reads and writes spaces', async (t) => {
  const mail = inbox({ run, base: process.env.TONK_E2E_CAPTURED_EMAILS || origin });
  let elsewhere;
  const person = await launch({
    headed: !!process.env.TONK_E2E_HEADED,
    trace: process.env.TONK_E2E_TRACE,
  });
  // Each step needs the one before it, so the first failure skips the rest
  // rather than burying its cause under theirs.
  let failed = false;
  const step = (name, run) =>
    t.test(name, { skip: failed && 'an earlier step failed' }, async () => {
      try {
        await run();
      } catch (error) {
        failed = true;
        throw error;
      }
    });
  const sessions = [];
  try {
    await step('/mcp refuses a request without a valid token', async () => {
      for (const authorization of [undefined, 'Bearer not-a-token']) {
        const response = await fetch(endpoint, {
          method: 'POST',
          headers: {
            'content-type': 'application/json',
            accept: 'application/json, text/event-stream',
            ...(authorization && { authorization }),
          },
          body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/list' }),
        });
        assert.equal(response.status, 401, `with ${authorization ?? 'no token'}`);
        assert.match(
          response.headers.get('www-authenticate') ?? '',
          /resource_metadata="[^"]+\/\.well-known\/oauth-protected-resource\/mcp"/,
        );
      }
    });

    // Subjects by name, of the spaces the person grants.
    let granted;
    await step('a fresh person signs up, confirms their email and makes two spaces', async () => {
      await signUp(person.page, { origin, address: mail.address, inbox: mail });
      await createSpace(person.page, { origin, name: writableName });
      await createSpace(person.page, { origin, name: readableName });
      granted = await syncedSpaces(person.page, [writableName, readableName]);
    });

    let token;
    await step('OAuth runs to a token, approved on /settings/agent', async () => {
      token = await authorize(person, {
        name: agent,
        grants: { [writableName]: 'share', [readableName]: 'read' },
      });
    });

    const connect = async (bearer = token) => {
      const client = new Client({ name: 'tonk-e2e', version: '0' });
      await client.connect(
        new StreamableHTTPClientTransport(endpoint, {
          requestInit: { headers: { authorization: `Bearer ${bearer}` } },
        }),
      );
      sessions.push(client);
      return client;
    };
    const call = async (client, name, args) => {
      const result = await client.callTool({ name, arguments: args });
      assert.notEqual(result.isError, true, `${name}: ${JSON.stringify(result.content)}`);
      return result;
    };
    // Call `name` until the agent is refused, from `since` for at most
    // `budget` ms: how long the refusal took, and what it said. `args` is
    // called for each attempt.
    const untilRefused = async (client, name, args, { since, budget }) => {
      for (;;) {
        const result = await client.callTool({ name, arguments: args() });
        const ms = Date.now() - since;
        const text = JSON.stringify(result.content);
        // Past the budget fails whether this call was refused or not: a
        // refusal that arrives late is a late revocation.
        if (ms > budget)
          assert.fail(
            `${name} was ${result.isError ? 'refused only' : 'still answered'} ${ms} ms ` +
              `after the revocation (budget ${budget} ms): ${text.slice(0, 400)}`,
          );
        if (result.isError) return { ms, text };
        await new Promise((resolve) => setTimeout(resolve, 500));
      }
    };

    // The agent sees exactly the spaces it was granted, and each allows
    // what it was granted.
    const spaces = {};
    await step('the agent lists its grants, reads both and writes only one', async () => {
      spaces.writable = granted[writableName];
      spaces.readable = granted[readableName];
      const client = await connect();
      const tools = (await client.listTools()).tools.map((tool) => tool.name);
      for (const name of ['tonk_list_spaces', 'tonk_query', 'tonk_evaluate', 'tonk_guide']) {
        assert.ok(tools.includes(name), `tools/list lacks ${name}: ${tools}`);
      }
      const listed = (await call(client, 'tonk_list_spaces', {})).structuredContent.spaces;
      // The agent's own space is listed too, marked as such. The rest come
      // from the grants the approval kept in it.
      assert.equal(
        listed.filter((space) => space.home).length,
        1,
        `listed ${JSON.stringify(listed)}`,
      );
      assert.deepEqual(
        Object.fromEntries(
          listed
            .filter((space) => !space.home)
            .map(({ subject, name, access }) => [subject, { name, access }]),
        ),
        {
          [spaces.writable]: { name: writableName, access: 'write' },
          [spaces.readable]: { name: readableName, access: 'read' },
        },
        `listed ${JSON.stringify(listed)}`,
      );
      for (const space of [spaces.writable, spaces.readable]) {
        await call(client, 'tonk_query', { space, document: 'concept:\n' });
      }
      const refused = await client.callTool({
        name: 'tonk_evaluate',
        arguments: { space: spaces.readable, document: NOTE },
      });
      assert.equal(refused.isError, true, `${readableName} was granted Read but took a write`);
      await call(client, 'tonk_evaluate', { space: spaces.writable, document: NOTE });
    });

    let passlink;
    await step('a person approves a passlink in chat and can copy it privately', async () => {
      const client = await connect();
      const listed = (await call(client, 'tonk_list_spaces', {})).structuredContent.spaces;
      assert.equal(listed.find(space => space.subject === spaces.writable)?.canShare, true);
      const tool = (await client.listTools()).tools.find(tool => tool.name === 'tonk_create_share_link');
      const proposal = await call(client, tool.name, { space: spaces.writable });
      assert.equal(proposal.structuredContent.card.kind, 'ask');
      assert.ok(!proposal._meta?.passlink);
      const { contents: [resource] } = await client.readResource({ uri: tool._meta.ui.resourceUri });
      const card = await showCard({
        result: proposal,
        resource: { html: resource.text, csp: resource._meta.ui.csp },
        answers: {
          tonk_proposal_apply: async args => {
            const receipt = await call(await connect(), 'tonk_proposal_apply', args);
            passlink = receipt._meta?.passlink;
            assert.ok(passlink && !JSON.stringify([receipt.content, receipt.structuredContent]).includes(passlink));
            return receipt;
          },
        },
      });
      try {
        const frame = card.card();
        await frame.getByRole('button', { name: 'make passlink', exact: true }).click();
        const copy = frame.getByRole('button', { name: 'copy passlink', exact: true });
        await copy.waitFor();
        await frame.evaluate(() => Object.defineProperty(navigator, 'clipboard', { value: undefined }));
        await copy.click();
        assert.ok((await frame.getByRole('textbox', { name: 'Passlink to copy' }).inputValue()) === passlink);
        const context = (await card.asked()).filter(message => message.method === 'ui/update-model-context');
        assert.ok(!JSON.stringify(context).includes(passlink));
      } finally {
        await card.close();
      }
    });

    const labels = [];
    await step('concurrent writes from two sessions on one token all land', async () => {
      const [first] = sessions;
      const second = await connect();
      const writes = [first, second].flatMap((client, session) =>
        Array.from({ length: WRITES }, (_, index) => {
          const label = `${run} ${session} ${index}`;
          labels.push(label);
          return call(client, 'tonk_evaluate', { space: spaces.writable, document: note(label) });
        }),
      );
      await Promise.all(writes);
    });

    await step('a fresh session reads every write back (dialog-db#705)', async () => {
      // A new MCP session is a new space writer: nothing it reads can come
      // from the memory of the sessions that wrote.
      const reader = await connect();
      const read = JSON.stringify(
        (await call(reader, 'tonk_query', { space: spaces.writable, document: NOTES }))
          .structuredContent,
      );
      const lost = labels.filter((label) => !read.includes(label));
      assert.deepEqual(lost, [], `${lost.length} of ${labels.length} writes were lost`);
    });

    // The raw response, which the SDK client does not show: the call's
    // trace id, and the time of each step from the front to the space
    // writer.
    await step('a tool call answers its trace and the time of each step', async () => {
      const post = (body, session) =>
        fetch(endpoint, {
          method: 'POST',
          headers: {
            'content-type': 'application/json',
            accept: 'application/json, text/event-stream',
            authorization: `Bearer ${token}`,
            ...(session && { 'mcp-session-id': session }),
          },
          body: JSON.stringify(body),
        });
      const initialized = await post({
        jsonrpc: '2.0',
        id: 1,
        method: 'initialize',
        params: {
          protocolVersion: '2025-06-18',
          capabilities: {},
          clientInfo: { name: 'tonk-e2e', version: '0' },
        },
      });
      assert.equal(initialized.status, 200, await initialized.clone().text());
      const session = initialized.headers.get('mcp-session-id');
      assert.ok(session, 'initialize answered no session id');
      const response = await post(
        {
          jsonrpc: '2.0',
          id: 2,
          method: 'tools/call',
          params: { name: 'tonk_query', arguments: { space: spaces.writable, document: NOTES } },
        },
        session,
      );
      assert.equal(response.status, 200);
      const trace = response.headers.get('x-tonk-trace') ?? '';
      const timing = response.headers.get('server-timing') ?? '';
      console.log(`trace ${trace}: ${timing}`);
      assert.match(trace, /^[0-9a-f]{16}$/, 'the call answered no trace id');
      // A failed call answers only the steps it reached, so say why first.
      const { result } = await response.json();
      assert.equal(
        result?.isError,
        false,
        `trace ${trace} failed: ${JSON.stringify(result?.content).slice(0, 600)}`,
      );
      const steps = timing.split(',').map((entry) => entry.trim().split(';')[0]);
      for (const name of ['access', 'writer', 'writer.pull', 'writer.eval', 'total']) {
        assert.ok(steps.includes(name), `${name} missing from ${timing}`);
      }
    });

    await step('the person approves a space requested by the agent and retains it after revocation', async () => {
      const name = `Research / ${run}`;
      const client = await connect();
      const proposal = await call(client, 'tonk_create_space', { name });
      assert.equal(proposal.structuredContent.card.kind, 'ask');
      const before = (await call(client, 'tonk_list_spaces', {})).structuredContent.spaces;
      assert.ok(!before.some((space) => space.name === name));
      let subject;
      const create = (await client.listTools()).tools.find(tool => tool.name === 'tonk_create_space');
      const { contents: [resource] } = await client.readResource({ uri: create._meta.ui.resourceUri });
      const card = await showCard({
        result: proposal,
        resource: { html: resource.text, csp: resource._meta.ui.csp },
        answers: {
          tonk_create_space_confirm: async (args) => {
            // ChatGPT answers a card on a fresh transport for the same connection.
            const result = await call(await connect(), 'tonk_create_space_confirm', args);
            subject = result.structuredContent.space;
            return result;
          },
        },
      });
      try {
        await card.card().getByRole('button', { name: 'Create space', exact: true }).click();
        await card.card().getByRole('status').filter({ hasText: 'You own it' }).waitFor();
        assert.ok(subject);
      } finally {
        await card.close();
      }
      await boot(person.page, origin);
      assert.equal((await syncedSpaces(person.page, [name]))[name], subject);
      const listed = (await call(client, 'tonk_list_spaces', {})).structuredContent.spaces;
      assert.equal(listed.find((space) => space.subject === subject)?.access, 'write');
      await call(client, 'tonk_evaluate', { space: subject, document: NOTE });
      await call(client, 'tonk_evaluate', {
        space: subject,
        document: 'library/install!:\n  component: tonk:library/notebook\n  time: 1.0\n',
      });
      const scratch = await call(await connect(), 'tonk_query', {
        space: subject, document: 'notebook:\n  this: id:notebook/scratch\n  title: ?title\n',
      });
      assert.match(JSON.stringify(scratch.structuredContent), /Scratch/);
      await revoke(person.page, { agent, space: subject });
      const readRefusal = await untilRefused(client, 'tonk_query', () => ({ space: subject, document: 'concept:\n' }), {
        since: Date.now(), budget: REVOKE_BUDGET,
      });
      assert.match(readRefusal.text, /revoked|no access/i);
      const refused = await client.callTool({
        name: 'tonk_evaluate', arguments: { space: subject, document: note('revoked agent') },
      });
      assert.equal(refused.isError, true, 'agent write succeeded after revocation');
      assert.match(JSON.stringify(refused.content), /revoked|no access/i);
      const labels = await person.page.evaluate(async ([space, document, query]) => {
        const branch = `/api/repository/${encodeURIComponent(space)}/branch/main`;
        const sync = async (operation) => {
          for (let attempt = 1; ; attempt++) {
            const response = await fetch(branch + '/sync/' + operation, { method: 'POST' });
            if (response.ok) return;
            const { error } = await response.json();
            if (response.status !== 503 || error?.code !== 'SYNC_UNAVAILABLE' || attempt >= 3)
              throw new Error(`owner ${operation} returned ${response.status}: ${JSON.stringify(error)}`);
            await new Promise(resolve => setTimeout(resolve, attempt * 1000));
          }
        };
        await sync('pull');
        const write = await fetch(branch + '/evaluate?transact=true', {
          method: 'POST', headers: { 'content-type': 'application/yaml' }, body: document,
        });
        if (!write.ok) throw new Error(await write.text());
        await sync('push');
        const read = await fetch(branch + '/evaluate?transact=false', {
          method: 'POST', headers: { 'content-type': 'application/yaml' }, body: query,
        });
        if (!read.ok) throw new Error(await read.text());
        return JSON.stringify((await read.json()).matches_after);
      }, [subject, note('owner after revocation'), NOTES]);
      assert.match(labels, /owner after revocation/);
      assert.doesNotMatch(labels, /revoked agent/);
    });

    await step('the agent joins a shared space from a link, read only, then is revoked', async () => {
      const name = `e2e join ${run}`;
      await boot(person.page, origin);
      await createSpace(person.page, { origin, name });
      const subject = (await syncedSpaces(person.page, [name]))[name];
      const link = await person.page.evaluate(async (space) => {
        const response = await fetch(`/api/repository/${space}/invite`, {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ role: 'read' }),
        });
        if (!response.ok)
          throw new Error(`invite answered ${response.status}: ${await response.text()}`);
        return (await response.json()).url;
      }, subject);
      const client = await connect();
      const tools = (await client.listTools()).tools;
      const join = tools.find((tool) => tool.name === 'tonk_join_space');
      assert.ok(join?._meta?.ui?.resourceUri, 'tonk_join_space shows no card');
      const accept = tools.find((tool) => tool.name === 'tonk_join_accept');
      assert.deepEqual(accept?._meta?.ui?.visibility, ['app'], 'the accept tool is the model’s');

      const joined = (await call(client, 'tonk_join_space', { link })).structuredContent;
      assert.deepEqual(joined, { space: subject, name, access: 'read' });
      const listed = (await call(client, 'tonk_list_spaces', {})).structuredContent.spaces;
      assert.deepEqual(
        listed
          .filter((space) => space.subject === subject)
          .map(({ name, access }) => ({ name, access })),
        [{ name, access: 'read' }],
        `listed ${JSON.stringify(listed)}`,
      );
      await call(client, 'tonk_query', { space: subject, document: 'concept:\n' });
      const refused = await client.callTool({
        name: 'tonk_evaluate',
        arguments: { space: subject, document: NOTE },
      });
      assert.equal(refused.isError, true, `${name} was joined read only but took a write`);
      const again = (await call(client, 'tonk_join_space', { link })).structuredContent;
      assert.equal(again.access, 'read');

      // Revoked from "your agents" in the person's browser, which pulls
      // the agent space to see the link's grants, then answers the
      // passkey with the virtual one.
      const asked = Date.now();
      const removal = await person.page.evaluate(
        async ({ space, deadline }) => {
          const agents = async () => (await fetch('/api/agents')).json();
          let agent;
          while (!agent && Date.now() < deadline) {
            agent = (await agents()).find((each) =>
              each.spaces?.some((held) => held.subject === space && held.viaLink),
            );
            if (!agent) await new Promise((resolve) => setTimeout(resolve, 2000));
          }
          if (!agent) throw new Error('the link grant never listed under your agents');
          const response = await fetch(`/api/agents/${encodeURIComponent(agent.key)}/revoke`, {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ space }),
          });
          if (!response.ok)
            throw new Error(`revoke answered ${response.status}: ${await response.text()}`);
          const answer = await response.json();
          while (Date.now() < deadline) {
            const held = (await agents())
              .find((each) => each.key === agent.key)
              ?.spaces?.find((each) => each.subject === space);
            if (!held) return { pending: answer.pending, removed: true };
            if (held.removal?.state === 'failed') return { pending: answer.pending, failed: held.removal.reason };
            await new Promise((resolve) => setTimeout(resolve, 1500));
          }
          return { pending: answer.pending, removed: false };
        },
        { space: subject, deadline: Date.now() + 180_000 },
      );
      assert.equal(removal.pending, true, 'a link grant asks for the passkey');
      assert.deepEqual(removal, { pending: true, removed: true }, JSON.stringify(removal));
      // The removal includes the wait for the grant to list and for the
      // passkey, so the refusal is timed from the service's acknowledgement.
      const since = Date.now();
      console.log(`revoke a grant from a share link: acknowledged after ${since - asked} ms`);
      // Not necessarily on the next call: the hosted agent drops the space
      // from its own list once the retraction syncs. Refusal of cached
      // grants by the access service itself is checked natively in
      // `the_account_withdraws_a_link_grant_as_its_agent`.
      const { ms, text } = await untilRefused(
        client,
        'tonk_query',
        () => ({ space: subject, document: 'concept:\n' }),
        { since, budget: LINK_REVOKE_BUDGET },
      );
      console.log(`revoke a grant from a share link: tonk_query refused after ${ms} ms: ${text.slice(0, 300)}`);
    });

    // A view, as a host shows `tonk_open_space`: first as a host that
    // frames nothing (route B, the view's own peer in a Web Worker), then
    // as one that frames the provider (route A, the provider's page with
    // its service worker as the peer). Route B runs again in a browser
    // with no SharedWorker, where each view runs a peer of its own over
    // the one store. Each must show what the agent wrote, then a write it
    // makes while the view is open.
    for (const [route, frames, shared] of [
      ['B', false, true],
      ['B without SharedWorker', false, false],
      ['A', true, true],
    ]) {
      await step(
        `a shown view renders the space and follows a write (route ${route})`,
        async () => {
          const client = await connect();
          const open = (await client.listTools()).tools.find(
            (tool) => tool.name === 'tonk_open_space',
          );
          assert.ok(open, 'tools/list lacks tonk_open_space');
          const resource = await client.readResource({ uri: open._meta.ui.resourceUri });
          // The notes' directory page: every e2e-note, each with its label.
          const result = await call(client, 'tonk_open_space', {
            space: spaces.writable,
            path: '/e2e-note',
          });
          const view = await showView({
            client,
            result,
            resource,
            frames,
            shared,
            headed: !!process.env.TONK_E2E_HEADED,
          });
          try {
            const started = Date.now();
            await view.shows(labels.slice(0, 3));
            console.log(`route ${route}: shown in ${Date.now() - started} ms`);
            assert.ok(view.calls.includes('tonk_view_access'), `the view called ${view.calls}`);
            // The view sizes itself to the page: three notes, not a
            // fixed card.
            const height = await view.height();
            console.log(`route ${route}: reported ${height} px`);
            assert.ok(height >= 40 && height < 4000, `the view reported a height of ${height}`);
            const framed = view
              .frames()
              .some((frame) => frame.url().startsWith(`${origin}/view-frame`));
            assert.equal(
              framed,
              frames,
              frames ? 'the view fell back to route B' : 'the view framed the provider',
            );
            const live = `${run} live ${route}`;
            const wrote = Date.now();
            await call(client, 'tonk_evaluate', { space: spaces.writable, document: note(live) });
            await view.shows([live], LIVE);
            console.log(`route ${route}: a write showed in ${Date.now() - wrote} ms`);
            // A write the person makes in their own Tonk app, which
            // reaches the space through their browser, not the agent.
            const theirs = `${run} theirs ${route}`;
            await boot(person.page, origin);
            const made = Date.now();
            await person.page.evaluate(
              async ([space, document]) => {
                const response = await fetch(`/api/repository/${space}/branch/main/evaluate`, {
                  method: 'POST',
                  headers: { 'content-type': 'application/yaml' },
                  body: document,
                });
                if (!response.ok)
                  throw new Error(`evaluate answered ${response.status}: ${await response.text()}`);
              },
              [spaces.writable, note(theirs)],
            );
            await view.shows([theirs], LIVE);
            console.log(`route ${route}: the person's write showed in ${Date.now() - made} ms`);
            if (!frames) {
              // Shown again, the view signs as the key it kept and reads
              // the store it pulled into before it pulls again.
              const reopened = Date.now();
              await view.again();
              const stores = () => view.logged('tonk view:').filter((line) => / store$/.test(line));
              while (stores().length < 2 && Date.now() - reopened < 60_000)
                await new Promise((resolve) => setTimeout(resolve, 100));
              assert.deepEqual(
                stores()
                  .slice(1)
                  .map((line) => line.replace(/^\w+: /, '')),
                ['tonk view: kept store'],
                'the view shown again did not open the store it kept',
              );
              // With SharedWorker every view of the space is served by the
              // one peer; without, each runs its own.
              const kind = shared ? 'tonk view: shared peer' : 'tonk view: own peer';
              assert.ok(
                view.logged(kind).length >= 2,
                `the views did not use the expected peers: ${view.logged('tonk view:')}`,
              );
              await view.shows([live, theirs]);
              console.log(`route ${route}: shown again in ${Date.now() - reopened} ms`);
            }
          } finally {
            if (view.violations.length)
              console.log(`route ${route} CSP: ${view.violations.join('\n')}`);
            await view.close();
          }
        },
      );
    }

    await step('full space home supports navigation and honors task write access', async () => {
      const garden = await readFile(new URL('./fixtures/garden.yaml', import.meta.url), 'utf8');
      const client = await connect();
      const tool = (await client.listTools()).tools.find((tool) => tool.name === 'tonk_open_space');
      const resource = await client.readResource({ uri: tool._meta.ui.resourceUri });
      await boot(person.page, origin);
      for (const [space, edit] of [[spaces.writable, true], [spaces.readable, false]]) {
        // The owner seeds both disposable spaces, including the one shared read-only.
        await person.page.evaluate(async ([space, document]) => {
          const branch = '/api/repository/' + encodeURIComponent(space) + '/branch/main';
          const response = await fetch(branch + '/evaluate?transact=true', {
            method: 'POST', headers: { 'content-type': 'application/yaml' }, body: document,
          });
          if (!response.ok) throw Error(await response.text());
          const pushed = await fetch(branch + '/sync/push', { method: 'POST' });
          if (!pushed.ok) throw Error(await pushed.text());
        }, [space, garden]);
        const result = await call(client, 'tonk_open_space', { space, path: '/', size: 'full' });
        assert.equal(result.structuredContent.show, 'live');
        assert.equal(result.structuredContent.edit, edit);
        const view = await showView({ client, result, resource, frames: false });
        const taskExists = async () => {
          const answer = await call(client, 'tonk_query', {
            space, document: 'garden-task:\n  this: id:test-seedlings\n  title: ?title',
          });
          return answer.structuredContent.page.rows > 0;
        };
        try {
          await view.shows(['Planting day', 'Water seedlings']);
          const guest = view.relay().frameLocator('iframe');
          await guest.getByRole('link', { name: 'Task details' }).click();
          await guest.getByRole('heading', { name: 'Planting day' }).waitFor({ state: 'detached' });
          await guest.getByRole('button', { name: 'Finish task' }).click();
          if (edit) {
            await guest.getByText('Water seedlings').waitFor({ state: 'detached' });
            const deadline = Date.now() + LIVE;
            while (await taskExists()) {
              assert.ok(Date.now() < deadline, 'completed task did not sync');
              await new Promise((resolve) => setTimeout(resolve, 500));
            }
          } else {
            await view.relay().getByText('This space is read-only for this connection.', { exact: true }).waitFor();
            assert.equal(await taskExists(), true);
          }
          await view.again();
          await view.shows(['Planting day', 'Turn compost']);
          const reopened = view.relay().frameLocator('iframe');
          await reopened.getByText('Water seedlings').waitFor({ state: edit ? 'detached' : 'visible' });
          assert.equal(await taskExists(), !edit);
        } finally {
          await view.close();
        }
      }
    });

    // What a person who made their spaces earlier meets: a browser with
    // no account on it, so the approval page signs them in first and has
    // to list spaces this browser has never seen.
    await step(
      'the same person approves another agent from a browser with no account on it',
      async () => {
        await boot(person.page, origin);
        elsewhere = await launch({
          headed: !!process.env.TONK_E2E_HEADED,
          passkey: await passkeyOf(person),
        });
        const again = await authorize(elsewhere, {
          name: `${agent} elsewhere`,
          grants: { [readableName]: 'read' },
          signIn: mail.address,
          budget: NEW_BROWSER_APPROVAL_UPLOADS,
        });
        const recipient = await connect(again);
        const listed = (await call(recipient, 'tonk_list_spaces', {})).structuredContent
          .spaces;
        assert.deepEqual(
          listed.filter((space) => !space.home).map(({ subject, access }) => ({ subject, access })),
          [{ subject: granted[readableName], access: 'read' }],
          `listed ${JSON.stringify(listed)}`,
        );
        const joined = await call(recipient, 'tonk_join_accept', { link: passlink, access: 'read' });
        assert.equal(joined.structuredContent.space, spaces.writable);
        await call(recipient, 'tonk_query', { space: spaces.writable, document: 'concept:\n' });
      },
    );

    // The person takes access away from their agents list, and the agent's
    // next calls on that space are refused within the budget. Each is
    // timed from the moment the person asked. A grant from a share link is
    // revoked and timed in the join step above.
    for (const [kind, space, budget] of [['an approved grant', () => spaces.writable, REVOKE_BUDGET]]) {
      await step(`revoking ${kind} refuses the agent within ${budget} ms`, async () => {
        const subject = space();
        const client = await connect();
        const read = { space: subject, document: 'concept:\n' };
        // Answered before, so a refusal after is the revocation's.
        await call(client, 'tonk_query', read);
        await boot(person.page, origin);
        const since = Date.now();
        await revoke(person.page, { agent, space: subject });
        console.log(`revoke ${kind}: answered in ${Date.now() - since} ms`);
        // A read, then a write that needs a fresh upload: both must be
        // refused, each timed from the moment the person asked.
        let probe = 0;
        for (const [name, args] of [
          ['tonk_query', () => read],
          ['tonk_evaluate', () => ({ space: subject, document: note(`${run} probe ${probe++}`) })],
        ]) {
          const { ms, text } = await untilRefused(client, name, args, { since, budget });
          console.log(`revoke ${kind}: ${name} refused after ${ms} ms: ${text.slice(0, 300)}`);
          assert.match(text, /revoked|no access/i, `refused for another reason: ${text}`);
        }
      });
    }
  } finally {
    await Promise.allSettled(sessions.map((client) => client.close()));
    await person.close({ keepTrace: failed });
    await elsewhere?.close();
  }
});
