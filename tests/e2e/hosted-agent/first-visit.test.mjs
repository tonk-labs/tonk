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
