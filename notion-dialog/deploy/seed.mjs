// Replace a deployed workspace with a data directory made elsewhere, such
// as one `notion-dialog compact` wrote. Everything the deployment held is
// lost: its pages, members and sign-ins.
//
//   NOTION_DIALOG_TEAM_CODE=... node deploy/seed.mjs URL DATA_DIR
//
// The Worker stops the container and empties its copy (/_seed/begin),
// keeps the files sent (/_seed/files), then lets the next request restore
// from them (/_seed/done). See worker.mjs.

import { readdir, readFile } from 'node:fs/promises';
import { join, relative, sep } from 'node:path';
import { frame } from './keeper.mjs';

const BATCH_BYTES = 8 << 20;

const [url, dir] = process.argv.slice(2);
const code = process.env.NOTION_DIALOG_TEAM_CODE;
if (!url || !dir || !code) {
  console.error('usage: NOTION_DIALOG_TEAM_CODE=... node deploy/seed.mjs URL DATA_DIR');
  process.exit(2);
}

async function* walk(at) {
  for (const entry of await readdir(at, { withFileTypes: true })) {
    const path = join(at, entry.name);
    if (entry.isDirectory()) yield* walk(path);
    else if (entry.isFile()) yield path;
    else throw new Error(`${path} is neither a file nor a directory`);
  }
}

async function post(op, body) {
  const res = await fetch(new URL(`/_seed/${op}`, url), {
    method: 'POST',
    headers: { authorization: `Bearer ${code}` },
    body,
  });
  if (!res.ok) throw new Error(`${op}: ${res.status} ${await res.text()}`);
  return res.json();
}

let files = 0;
let bytes = 0;
let batch = [];
let size = 0;
const send = async () => {
  if (!batch.length) return;
  const held = await post('files', frame(batch));
  process.stdout.write(`\r${held.files} files, ${(held.bytes / 1e6).toFixed(0)} MB`);
  batch = [];
  size = 0;
};

await post('begin');
for await (const path of walk(dir)) {
  const data = new Uint8Array(await readFile(path));
  if (batch.length && size + data.length > BATCH_BYTES) await send();
  batch.push([relative(dir, path).split(sep).join('/'), data]);
  size += data.length;
  files += 1;
  bytes += data.length;
}
await send();
const held = await post('done');
console.log();
if (held.files !== files || held.bytes !== bytes) {
  console.error(`sent ${files} files, ${bytes} bytes, but the Worker holds ${held.files}, ${held.bytes}`);
  process.exit(1);
}
console.log(`seeded ${files} files, ${bytes} bytes; the next request restores them`);
