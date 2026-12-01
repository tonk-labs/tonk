// Run against a matching Tonk browser + hosted /mcp deployment:
// TONK_E2E_ORIGIN=https://... node --test notebook.test.mjs
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { readFile, writeFile } from 'node:fs/promises';
import { test } from 'node:test';
import {
  Client,
  StreamableHTTPClientTransport,
  UnauthorizedError,
} from '@modelcontextprotocol/client';
import { approve, createSpace, launch, signUp, syncedSpaces } from './lib/browser.mjs';
import { inbox } from './lib/inbox.mjs';
import { loopback, provider } from './lib/oauth.mjs';

test(
  'browser and hosted MCP edits of one notebook paragraph survive reload',
  { timeout: 360000 },
  async (t) => {
    const origin = new URL(process.env.TONK_E2E_ORIGIN ?? 'http://localhost:8081').origin;
    const endpoint = new URL('/mcp', origin);
    const run = randomUUID();
    const spaceName = 'Notebook test ' + run;
    const person = await launch({});
    t.after(() => person.close({}));
    const { page } = person;
    const mail = inbox({ run, base: process.env.TONK_E2E_CAPTURED_EMAILS || origin });
    await signUp(page, { origin, address: mail.address, inbox: mail });
    t.diagnostic('Browser owner signed in');
    await createSpace(page, { origin, name: spaceName });
    const space = (await syncedSpaces(page, [spaceName]))[spaceName];
    const key = await page.evaluate(
      async (subject) =>
        (await (await fetch('/api/profile')).json()).space.find((row) => row.subject === subject)
          .key,
      space,
    );
    const branch = '/api/repository/' + encodeURIComponent(key) + '/branch/main';
    const block = 'id:notebook/scratch/3';
    const doc = branch + '/document/' + encodeURIComponent(block);
    const request = (url, init) =>
      page.evaluate(
        async ([url, init]) => {
          const response = await fetch(url, init);
          if (!response.ok) throw Error(url + ' returned ' + response.status);
          return response.json();
        },
        [url, init],
      );
    const notebook = await readFile(
      new URL('../../../rust/tonk-core/assets/library/notebook.yaml', import.meta.url),
      'utf8',
    );
    await request(branch + '/evaluate?transact=true', {
      method: 'POST',
      headers: { 'content-type': 'application/yaml' },
      body: notebook,
    });
    const base = await request(doc);
    assert.ok(base.text && base.heads.length);
    await request(branch + '/sync/push', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: '{}',
    });

    t.diagnostic('Installed and published the notebook');
    const cb = await loopback();
    t.after(() => cb.close());
    let authorizationUrl;
    const auth = provider({
      redirectUrl: cb.url,
      name: 'Notebook collaboration test',
      navigate: (url) => (authorizationUrl = url),
    });
    const transport = new StreamableHTTPClientTransport(endpoint, { authProvider: auth });
    const login = new Client({ name: 'notebook-test', version: '1' });
    await assert.rejects(login.connect(transport), UnauthorizedError);
    assert.equal(new URL(authorizationUrl).origin, origin);
    const cost = await approve(page, {
      authorizationUrl,
      agent: 'Notebook editor',
      grants: { [spaceName]: 'write' },
    });
    cost.stop();
    await transport.finishAuth(await cb.answered);
    const connect = async () => {
      const client = new Client({ name: 'notebook-test', version: '1' });
      await client.connect(
        new StreamableHTTPClientTransport(endpoint, {
          requestInit: { headers: { authorization: 'Bearer ' + auth.tokens().access_token } },
        }),
      );
      t.after(() => client.close());
      return client;
    };
    const agent = await connect();
    const call = async (client, name, document) => {
      const result = await client.callTool({ name, arguments: { space, document } });
      assert.ok(!result.isError, JSON.stringify(result.content));
      return result.structuredContent;
    };
    const query =
      'notebook/document-block:\n  this: ' + block + '\n  source: ?text\n  heads: ?heads\n';
    const read = async (client) =>
      (await call(client, 'tonk_query', query)).matches_after[0].results[0].fields;
    const seen = await read(agent);
    assert.equal(seen.source, base.text);
    assert.deepEqual(seen.heads.split(' ').sort(), [...base.heads].sort());

    await page.goto(
      new URL('/space/' + encodeURIComponent(key) + '/notebook/id%3Anotebook%2Fscratch', origin)
        .href,
    );
    const editor = page
      .frameLocator('tonk-site > iframe')
      .frameLocator('tonk-site > iframe')
      .locator('tonk-notebook tonk-prose');
    const paragraph = (el) => el.editor?.view.state.doc.lastChild?.textContent;
    const waitForText = async (expected) => {
      for (let attempt = 0; attempt < 90; attempt++) {
        if ((await editor.evaluate(paragraph)) === expected) return;
        await page.waitForTimeout(1000);
      }
      assert.equal(await editor.evaluate(paragraph), expected);
    };
    await waitForText(base.text);
    t.diagnostic('Browser and hosted agent both read the original paragraph');
    const left = 'Browser ' + run + ' ';
    const right = ' MCP ' + run;
    const command =
      'document/splice!:\n  this: cmd:' +
      run +
      '\n  document: ' +
      block +
      '\n  heads: ' +
      JSON.stringify(seen.heads) +
      '\n  at: ' +
      base.text.length +
      '\n  delete: 0\n  text: ' +
      JSON.stringify(right) +
      '\n  time: ' +
      Math.floor(Date.now() / 1000) +
      '\n';
    // Place the caret in the paragraph, then type through Chromium's input
    // subsystem while the second client sends an HTTP MCP tools/call.
    await editor.evaluate((el, original) => {
      const { view } = el.editor;
      const { doc } = view.state;
      if (doc.lastChild.textContent !== original)
        throw Error('browser no longer has original paragraph');
      view.focus();
      const start = doc.content.size - doc.lastChild.nodeSize + 1;
      const { node, offset } = view.domAtPos(start);
      const selection = node.ownerDocument.getSelection();
      selection.collapse(node, offset);
    }, base.text);
    await Promise.all([page.keyboard.insertText(left), call(agent, 'tonk_evaluate', command)]);
    const expected = left + base.text + right;
    await waitForText(expected);
    await page.reload();
    await waitForText(expected);
    const browser = await request(doc);
    assert.equal(browser.text, expected);
    assert.equal(new Set(browser.heads).size, 2);
    const reopened = await read(await connect());
    assert.equal(reopened.source, expected);
    assert.deepEqual(reopened.heads.split(' ').sort(), [...browser.heads].sort());
    const history = await request(branch + '/query', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        predicate: 'document/changes',
        terms: { document: block, since: seen.heads },
      }),
    });
    const changes = history.map((row) => row.fields);
    assert.deepEqual(changes.map((change) => change.change).sort(), [...browser.heads].sort());
    assert.equal(new Set(changes.map((change) => change.author)).size, 2);
    const individual = [];
    for (const change of changes) {
      assert.match(change.author, /^did:/);
      assert.deepEqual(change.parents.split(' ').sort(), [...base.heads].sort());
      individual.push({
        change: change.change,
        author: change.author,
        text: (await request(doc + '?heads=' + encodeURIComponent(change.change))).text,
      });
    }
    assert.deepEqual(
      individual.map((version) => version.text).sort(),
      [left + base.text, base.text + right].sort(),
    );
    if (process.env.TONK_NOTEBOOK_RECEIPT) {
      await writeFile(
        process.env.TONK_NOTEBOOK_RECEIPT,
        JSON.stringify(
          {
            origin,
            block,
            base,
            expected,
            browser,
            agent: reopened,
            changes,
            individual,
          },
          null,
          2,
        ),
      );
    }
  },
);
