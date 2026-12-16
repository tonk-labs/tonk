import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { cleanup, plan } from '../preview-cleanup.mjs';

test('Cloudflare cleanup can start on public repos and never checks out PR code', () => {
  const workflow = (name) =>
    readFileSync(new URL(`../../.github/workflows/${name}.yml`, import.meta.url), 'utf8');
  for (const name of ['publish', 'notion-dialog']) {
    const yaml = workflow(name);
    assert.equal(yaml.includes('pull_request_target:'), false, name);
    assert.match(yaml, /pull_request:\n    types: \[opened, synchronize, reopened, closed\]/);
  }
  const publish = workflow('publish');
  const cleanup = publish.slice(publish.indexOf('  cleanup-preview:'));
  assert.match(cleanup, /github.event.action == 'closed'/);
  assert.match(cleanup, /ref: refs\/heads\/main/);
  assert.match(cleanup, /secrets.CLOUDFLARE_PREVIEW_API_TOKEN/);
  assert.doesNotMatch(cleanup, /secrets\.CLOUDFLARE_API_TOKEN/);
  assert.match(publish, /schedule:\n    - cron:/);
});

const fixtures = {
  'workers/scripts': [
    'tonk-mcp-worker-pr-7',
    'tonk-access-service-pr-7',
    'tonk-mcp-pr-7',
    'notion-dialog-pr-7',
    'tonk-mcp-pr-70',
    'tonk-mcp-dev',
    'tonk-mcp-pr-7-copy',
  ].map((id) => ({ id })),
  'containers/applications': [{ name: 'tonk-mcp-pr-7-tonkruntime', id: 'app' }],
  'storage/kv/namespaces': ['revocations', 'test-inbox', 'servability'].map((id) => ({
    id,
    title: `tonk-access-${id}-pr-7`,
  })),
  'd1/database': [
    { name: 'tonk-access-control-pr-7', uuid: 'control' },
    { name: 'tonk-access-ingest-pr-7', uuid: 'ingest' },
  ],
  'r2/buckets': [{ name: 'tonk-mcp-pr-7-checkpoints' }, { name: 'tonk-spaces-preview' }],
  images: [
    ['notion-dialog-pr-7-notiondialog', ['abc']],
    ['tonk-mcp-tonkruntime', ['dev']],
  ],
};

test('only exact PR resources, containers and callers first, including orphan images', () => {
  const groups = plan(fixtures, '7');
  assert.deepEqual([...groups.keys()], ['7']);
  assert.deepEqual(
    groups.get('7').map((item) => item.path ?? item.tag),
    [
      'containers/applications/app',
      'workers/scripts/tonk-access-service-pr-7',
      'workers/scripts/tonk-mcp-worker-pr-7',
      'workers/scripts/tonk-mcp-pr-7',
      'workers/scripts/notion-dialog-pr-7',
      'storage/kv/namespaces/revocations',
      'storage/kv/namespaces/test-inbox',
      'storage/kv/namespaces/servability',
      'd1/database/control',
      'd1/database/ingest',
      'r2/buckets/tonk-mcp-pr-7-checkpoints',
      'abc',
    ],
  );
  for (const invalid of ['', undefined, '07', '7/', '.*'])
    assert.throws(() => plan(fixtures, invalid));
});

const account = 'a'.repeat(32);
const env = {
  CLOUDFLARE_ACCOUNT_ID: account,
  CLOUDFLARE_API_TOKEN: 'preview',
  GITHUB_REPOSITORY: 'owner/repo',
  GH_TOKEN: 'github',
  PREVIEW_PR: '7',
  DRY_RUN: '0',
};

function cloud({ state = 'closed', fail = '' } = {}) {
  const deletes = [];
  async function request(url, options) {
    const { pathname, searchParams } = new URL(url);
    const path = pathname.split('/' + account + '/').at(-1);
    const ok = (result, result_info) => Response.json({ success: true, result, result_info });
    if (options.method === 'DELETE') {
      deletes.push(path);
      if (path === fail) return new Response('', { status: 403 });
      return new Response(null, { status: 204 });
    }
    if (url.startsWith('https://api.github.com/')) {
      assert.equal(options.headers.authorization, 'Bearer github');
      const number = Number(pathname.split('/').at(-1));
      return Response.json({ number, state: number === 7 ? state : 'open' });
    }
    if (path.endsWith('/credentials')) return ok({ password: 'registry' });
    if (path === '/v2/_catalog') {
      if (!searchParams.has('last'))
        return Response.json(
          { repositories: {} },
          {
            headers: { link: '<https://registry.cloudflare.com/v2/_catalog?last=x>; rel="next"' },
          },
        );
      return Response.json({
        repositories: { [account + '/notion-dialog-pr-7-notiondialog']: ['abc'] },
      });
    }
    if (path === 'containers/applications' && !searchParams.has('page_token')) {
      return ok([], { next_page_token: 'next' });
    }
    if (path === 'd1/database') {
      const page = Number(searchParams.get('page'));
      return ok([fixtures[path][page - 1]], { total_count: 2, count: 1 });
    }
    if (path.endsWith('/objects')) {
      if (searchParams.has('cursor')) return ok([{ key: 'checkpoint/b/state.json' }]);
      return ok([{ key: 'checkpoint/a b/state.json' }], { cursor: 'next' });
    }
    assert.ok(Array.isArray(fixtures[path]), path);
    return ok(fixtures[path]);
  }
  return { request, deletes };
}

test('sweep follows each pagination scheme and empties buckets before deletion', async () => {
  const { request, deletes } = cloud();
  await cleanup({ ...env, PREVIEW_PR: 'sweep' }, request);
  assert.deepEqual(deletes, [
    ...plan(fixtures, '7')
      .get('7')
      .slice(0, 10)
      .map((item) => item.path),
    'r2/buckets/tonk-mcp-pr-7-checkpoints/objects/checkpoint/a%20b/state.json',
    'r2/buckets/tonk-mcp-pr-7-checkpoints/objects/checkpoint/b/state.json',
    'r2/buckets/tonk-mcp-pr-7-checkpoints',
    'notion-dialog-pr-7-notiondialog/manifests/abc',
  ]);
});

test('reopened PRs, unknown state and dry runs cannot delete anything', async () => {
  for (const state of ['open', undefined, 'unknown']) {
    const { request, deletes } = cloud({ state });
    await cleanup({ ...env, DRY_RUN: state ? '0' : undefined }, request);
    assert.deepEqual(deletes, []);
  }
});

test('a denied Worker deletion fails the job and preserves backing data for retry', async () => {
  const { request, deletes } = cloud({ fail: 'workers/scripts/tonk-access-service-pr-7' });
  await assert.rejects(cleanup(env, request), /Incomplete cleanup for PR #7/);
  assert.deepEqual(deletes, [
    'containers/applications/app',
    'workers/scripts/tonk-access-service-pr-7',
  ]);
});

test('registry failure is reported but does not strand Durable Object classes', async () => {
  const { request, deletes } = cloud();
  await assert.rejects(
    cleanup(env, (url, options) =>
      url.endsWith('/credentials') ? new Response(null, { status: 503 }) : request(url, options),
    ),
    /registry/,
  );
  assert.ok(deletes.includes('workers/scripts/tonk-mcp-pr-7'));
});
