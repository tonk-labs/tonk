// Inventory first. Deleting while paging shifts results and skips resources.
// Only dedicated PR resources belong here, never shared bindings or stores.
const containerName =
  /^(?:tonk-mcp-pr-([1-9]\d*)-tonkruntime|notion-dialog-pr-([1-9]\d*)-notiondialog)$/;
const resources = [
  ['containers/applications', containerName],
  // Remove callers before their service bindings. Deleting a Worker also
  // removes its Durable Object classes, assets and Worker secrets.
  ['workers/scripts', /^tonk-access-service-pr-([1-9]\d*)$/],
  ['workers/scripts', /^(?:tonk-mcp(?:-worker)?|tonk-host-worker|notion-dialog)-pr-([1-9]\d*)$/],
  ['storage/kv/namespaces', /^tonk-access-(?:revocations|servability|test-inbox)-pr-([1-9]\d*)$/],
  ['d1/database', /^tonk-(?:access-control|access-ingest|accounts)-pr-([1-9]\d*)$/],
  ['r2/buckets', /^tonk-mcp-pr-([1-9]\d*)-checkpoints$/],
];

export function plan(inventory, target) {
  if (target !== 'sweep' && !/^[1-9]\d*$/.test(target)) throw Error('Expected PR number or sweep');
  const groups = new Map();
  function add(number, item) {
    if (target !== 'sweep' && number !== target) return;
    if (!groups.has(number)) groups.set(number, []);
    groups.get(number).push(item);
  }
  for (const [path, pattern] of resources) {
    for (const row of inventory[path]) {
      const name = row.title ?? row.name ?? row.id;
      const match = pattern.exec(name);
      if (!match) continue;
      const id = row.uuid ?? row.id ?? row.name;
      add(match[1] ?? match[2], { name, path: path + '/' + encodeURIComponent(id) });
    }
  }
  // Registry tags can outlive the container application.
  for (const [name, tags] of inventory.images) {
    const match = containerName.exec(name);
    if (!match) continue;
    for (const tag of tags) {
      if (!/^[\w][\w.-]*$/.test(tag)) throw Error('Invalid image tag');
      add(match[1] ?? match[2], { name, tag });
    }
  }
  return groups;
}

const registry = 'https://registry.cloudflare.com/v2/';

export async function cleanup(env, request = fetch) {
  const {
    CLOUDFLARE_ACCOUNT_ID: account,
    CLOUDFLARE_API_TOKEN: token,
    GITHUB_REPOSITORY: repo,
    GH_TOKEN: github,
    PREVIEW_PR: target,
  } = env;
  if (!/^[a-f0-9]{32}$/.test(account) || !token || !repo || !github)
    throw Error('Missing credentials');
  const dryRun = env.DRY_RUN !== '0';
  const base = `https://api.cloudflare.com/client/v4/accounts/${account}/`;

  async function send(url, authorization, method = 'GET', data) {
    const response = await request(url, {
      method,
      headers: { authorization, 'content-type': 'application/json' },
      body: JSON.stringify(data),
      redirect: 'error',
      signal: AbortSignal.timeout(30000),
    });
    if (!response.ok && !(method === 'DELETE' && response.status === 404)) {
      throw Error(`${method} ${new URL(url).pathname} failed (${response.status})`);
    }
    return response;
  }

  async function cf(path, method, data) {
    const response = await send(base + path, 'Bearer ' + token, method, data);
    if (response.status === 404 || response.status === 204) return;
    const body = await response.json();
    if (!body.success) throw Error('Cloudflare rejected ' + path);
    return body;
  }

  async function list(path) {
    const items = [];
    let cursor;
    for (let page = 1; ; page++) {
      const query = new URLSearchParams({ per_page: 100, page });
      if (cursor) query.set(path === 'containers/applications' ? 'page_token' : 'cursor', cursor);
      const { result, result_info: info } = await cf(path + '?' + query);
      const rows = result.buckets ?? result;
      items.push(...rows);
      cursor = info?.next_page_token ?? info?.cursor;
      if (!cursor && !(page < info?.total_pages || items.length < info?.total_count)) return items;
      if (!rows.length && !cursor) throw Error('Incomplete list ' + path);
    }
  }

  // Wrangler uses short-lived registry credentials. Renew during large sweeps.
  let authorization, expires;
  async function imageRequest(url, method) {
    if (!url.startsWith(registry)) throw Error('Unexpected registry URL');
    if (!authorization || Date.now() >= expires) {
      const { result } = await cf(
        'containers/registries/registry.cloudflare.com/credentials',
        'POST',
        {
          expiration_minutes: 5,
          permissions: dryRun ? ['pull'] : ['pull', 'push'],
        },
      );
      authorization = 'Basic ' + Buffer.from('v1:' + result.password).toString('base64');
      expires = Date.now() + 240000;
    }
    return send(url, authorization, method);
  }

  const inventory = { images: [] };
  for (const [path] of resources) inventory[path] ??= await list(path);
  const failures = [];
  // Registry availability should not prevent reclaiming Worker namespaces.
  try {
    let url = registry + '_catalog?tags=true';
    while (url) {
      const response = await imageRequest(url);
      const { repositories } = await response.json();
      for (const [key, tags] of Object.entries(repositories)) {
        if (key.startsWith(account + '/'))
          inventory.images.push([key.slice(account.length + 1), tags]);
      }
      url = response.headers.get('link')?.match(/<([^>]+)>;\s*rel="next"/)?.[1];
    }
  } catch (error) {
    console.error('Cannot list registry images', error.message);
    failures.push('image registry');
  }

  const groups = plan(inventory, target);
  for (const [number, items] of groups) {
    try {
      // A queued close or a retry can arrive after a reopen.
      const response = await send(
        `https://api.github.com/repos/${repo}/pulls/${number}`,
        'Bearer ' + github,
      );
      const pr = await response.json();
      if (pr.state !== 'closed' || String(pr.number) !== number) continue;
      for (const { name, path, tag } of items) {
        console.log(dryRun ? 'Would delete' : 'Deleting', tag ? name + ':' + tag : name);
        if (dryRun) continue;
        if (tag) {
          await imageRequest(`${registry}${account}/${name}/manifests/${tag}`, 'DELETE');
          continue;
        }
        if (path.startsWith('r2/buckets/')) {
          for (const { key } of await list(path + '/objects')) {
            const parts = key.split('/');
            if (parts.some((part) => part === '.' || part === '..'))
              throw Error('Invalid object path');
            await cf(path + '/objects/' + parts.map(encodeURIComponent).join('/'), 'DELETE');
          }
        }
        await cf(path, 'DELETE');
      }
    } catch (error) {
      console.error('Cleanup failed for PR #' + number, error.message);
      failures.push('PR #' + number);
    }
  }
  if (failures.length) throw Error('Incomplete cleanup for ' + failures.join(', '));
}

if (import.meta.main) await cleanup(process.env);
