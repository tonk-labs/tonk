import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFile, mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { Client, StreamableHTTPClientTransport } from '@modelcontextprotocol/client';
import { authoringGuide } from '../authoring.mjs';
import { startWorker } from '../worker-process.mjs';
import { createAgentTools } from '../browser.mjs';
import { createTonkHTTP } from '../http.mjs';
import { createSpaceSessions } from '../hosted/space-session.mjs';

assert.ok(
  process.env.TONK_WORKER_BINARY,
  'Build tonk-worker-host and set TONK_WORKER_BINARY; integration tests must not skip.',
);

test('generic MCP client authors and queries the ordinary native worker', async () => {
  const directory = await mkdtemp(join(tmpdir(), 'tonk-authoring-'));
  const worker = await startWorker({
    binary: process.env.TONK_WORKER_BINARY,
    dataDirectory: directory,
  });
  let app;
  let client;
  try {
    const created = await (
      await worker.request('/api/repository/authoring-test', {
        method: 'PUT',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ branch: { main: {} } }),
      })
    ).json();
    const subject = created.name.startsWith('did:') ? created.name : 'did:key:' + created.name;
    const agent = createAgentTools({
      subject,
      request: (path, options) => worker.request(path, options),
    });
    app = createTonkHTTP(async () => ({
      capabilities: agent.tools.map((tool) => tool.name),
      call: agent.call,
    }));
    client = new Client({ name: 'native-core-integration', version: '1' });
    await client.connect(
      new StreamableHTTPClientTransport(new URL('http://localhost/mcp'), {
        fetch: (url, options) => app.fetch(new Request(url, options)),
      }),
    );
    assert.deepEqual((await client.listTools()).tools.map((tool) => tool.name).sort(), [
      'tonk_evaluate',
      'tonk_guide',
      'tonk_query',
    ]);
    const backend = {
      async call(name, args) {
        const result = await client.callTool({ name, arguments: args });
        assert.notEqual(result.isError, true, JSON.stringify(result.content));
        return result.structuredContent;
      },
    };
    await backend.call('tonk_evaluate', {
      document: await readFile(
        new URL('../fixtures/authoring/tasks.notation', import.meta.url),
        'utf8',
      ),
    });
    // The rows a question found, as the notation they are.
    const found = async (document) => {
      const answer = await backend.call('tonk_query', { document });
      const [block] = answer.matches_after ?? answer.matches_before;
      assert.equal(block.error ?? null, null, document);
      return block.results.map((row) => row.text).sort();
    };
    const guide = authoringGuide({ topic: 'views' }).text;
    const example = (name) => {
      const marker = '<!-- tested-example: ' + name + ' -->';
      const block = guide.split(marker)[1]?.match(/```clj\n([\s\S]*?)```/);
      assert.ok(block, 'missing executable guide example ' + name);
      return block[1];
    };
    await backend.call('tonk_evaluate', { document: example('task-views') });
    await backend.call('tonk_evaluate', { document: example('space-home') });
    const [home, ...others] = await found('(select (?replica :home-view/ui ?page))');
    assert.deepEqual(others, []);
    for (const title of ['First task', 'Second task', 'Third task']) {
      assert.ok(home.includes(title), home);
    }
    const directory = await found('(select (app:tasks :task/directory {:html ?page}))');
    assert.equal(directory.length, 1);
    assert.ok(directory[0].includes('checkbox'), directory[0]);
    assert.deepEqual(
      await found('(select (?task :integration/task {:title ?title :done ?done}))'),
      [
        '(urn:test:task:one :integration/task {:done false :title "First task"})',
        '(urn:test:task:three :integration/task {:done true :title "Third task"})',
        '(urn:test:task:two :integration/task {:done false :title "Second task"})',
      ],
    );
    const root = await worker.request(
      '/api/repository/' + encodeURIComponent(subject) + '/branch/main/site',
      {
        method: 'POST',
        headers: { 'content-type': 'application/json', 'x-tonk-client-id': 'authoring-test' },
        body: JSON.stringify({ path: '/' }),
      },
    );
    assert.equal(root.status, 200, await root.text());

    // A page of the space, whose requests its session relays, may not have the
    // space converted. That it would be is `it_draws_a_space_of_an_earlier_release…`
    // of tonk-worker; this is that nobody is let in here.
    const sessions = createSpaceSessions({ resolveWorker: async () => worker });
    const { token } = sessions.issue({ tenantId: 'integration' }, subject);
    const asked = await sessions.fetch(
      new Request(
        'http://localhost/space-api/api/repository/' + subject + '/branch/main/move/convert',
        { method: 'POST', headers: { authorization: 'Bearer ' + token } },
      ),
    );
    assert.equal(asked.status, 403);
    assert.match(await asked.text(), /only tonk's own page may have a space moved/);

    // A question writes nothing, whatever it is given.
    const title = '(select (urn:test:task:one :task/title ?title))';
    await client.callTool({
      name: 'tonk_query',
      arguments: { document: '(assert (urn:test:task:one :task/title "Must not persist"))' },
    });
    assert.deepEqual(await found(title), ['(urn:test:task:one :task/title "First task")']);

    // The commands of the library run: a space is renamed, a component added.
    await backend.call('tonk_evaluate', {
      document: `(:tonk/rename-repository! {:space ${subject} :name "Workflow renamed"})`,
    });
    assert.deepEqual(await found(`(select (${subject} :repo/name ?name))`), [
      `(${subject} :repo/name "Workflow renamed")`,
    ]);
    await backend.call('tonk_evaluate', {
      document: '(:library/install! {:component tonk:library/notebook :time 1.0})',
    });
    // Refused until the component declares the name.
    assert.deepEqual(await found('(select (?notebook :notebook/title ?title))'), [
      '(id:notebook/scratch :notebook/title "Scratch")',
    ]);
  } finally {
    await client?.close();
    await app?.close();
    await worker.close();
    await rm(directory, { recursive: true, force: true });
  }
});
