// What a new person's first visit asks the library for, before they have done anything.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { launch } from './lib/browser.mjs';

const origin = new URL(process.env.TONK_E2E_ORIGIN ?? 'http://localhost:8787').origin;

// As many files as tonk 0.5 asked for. Each is a wait on a slow link.
const MOST = 9;

test('A first visit draws the hub with no more files of the library than tonk 0.5 took', async (t) => {
  const browser = await launch();
  t.after(() => browser.close());
  const { page, context } = browser;
  const asked = new Set();
  let last = Date.now();
  context.on('request', (request) => {
    const { origin: at, pathname } = new URL(request.url());
    if (at !== origin || !pathname.startsWith('/library/')) return;
    asked.add(pathname);
    last = Date.now();
  });
  await page.goto(origin);
  const hub = page.frameLocator('tonk-site > iframe');
  await hub.locator('[data-account-trigger]').filter({ hasText: 'add an account' }).waitFor({ timeout: 90_000 });
  while (Date.now() - last < 3_000) await page.waitForTimeout(500);
  const files = [...asked].sort();
  assert.deepEqual(files.filter((path) => path.endsWith('.clj')), [], 'the build has read the documents');
  assert.ok(files.length > 0, 'the requests are seen');
  assert.ok(files.length <= MOST, `${files.length} files: ${files.join(' ')}`);
});

// How long a drawn page is watched for while the second file is held back. The
// worker looks for something to sync within a few seconds of the last request.
const WATCH_MS = 8_000;

// A first visit starts on the first of the worker's two files, and each build
// finds out by itself which code that needs (`split-worker.mjs`). Code it did
// not find costs the visitor a second load of the page, which nothing else shows.
test('A first visit draws the hub without the worker\'s second file, and loads once', async (t) => {
  const { page, context, close } = await launch();
  let release;
  const released = new Promise((resolve) => { release = resolve; });
  t.after(() => {
    release();
    return close();
  });
  let held = 0;
  await context.route(`${origin}/worker_rest.wasm`, async (route) => {
    held += 1;
    await released;
    await route.continue();
  });
  let loads = 0;
  page.on('framenavigated', (frame) => { if (frame === page.mainFrame()) loads += 1; });
  const health = () => page.evaluate(async () => (await fetch('/api/health')).json());

  await page.goto(origin);
  const hub = page.frameLocator('tonk-site > iframe');
  await hub.locator('[data-account-trigger]').filter({ hasText: 'add an account' }).waitFor({ timeout: 90_000 });
  await page.waitForTimeout(WATCH_MS);
  const { rest, missing } = await health();
  assert.equal(rest, 'waiting', 'the second file is held back');
  assert.ok(held > 0, 'the worker asked for its second file');
  assert.deepEqual(missing, [], 'functions the first file lacks, by their place in the table');

  release();
  const deadline = Date.now() + 60_000;
  while ((await health()).rest !== 'here') {
    assert.ok(Date.now() < deadline, 'the second file arrives once it is let through');
    await page.waitForTimeout(250);
  }
  assert.equal(loads, 1, 'the page was loaded again');
});
