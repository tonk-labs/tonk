// The actual guest CSS injection and local components; Wasm/data are stand-ins.
import assert from 'node:assert/strict';
import { test } from 'node:test';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
const root = fileURLToPath(new URL('../../../', import.meta.url));
const read = path => readFileSync(root + path, 'utf8');
const runtime = read('rust/tonk-portal/src/runtime_bootstrap.js');
const spaceCss = read('rust/tonk-core/assets/library/gooey/default/default.css');
const css = read('rust/tonk-ui/assets/webawesome/styles/webawesome-flat.css') + '\n' +
  read('rust/tonk-ui/styles.css').replace(/url\("(\/fonts\/[^"\s]+)"\)/g, (_, path) => {
    const font = readFileSync(root + 'rust/tonk-ui/assets' + path).toString('base64');
    return `url("data:font/${path.endsWith('.otf') ? 'otf' : 'woff2'};base64,${font}")`;
  });
const content = `<main style="padding:24px;max-width:640px;box-sizing:border-box">
  <h1>Shared notes</h1><p>Bring the next idea here.</p>
  <label>Name <input value="Family trip"></label>
  <wa-button variant="brand">Save</wa-button><wa-button>Cancel</wa-button>
  <wa-card><h2>A quiet panel</h2><p>Data and views belong to this space.</p></wa-card>
  <div class="wa-prose"><h2>Reading</h2><p>A longer note uses the reading face.</p></div>
  <tonk-prose readonly># Notes\n\nThe editor uses the same reading face.</tonk-prose>
</main>`;
async function fixture(browser, { space = true, skin = '', colorScheme = 'light', width = 1000, appCss = css } = {}) {
  const page = await browser.newPage({ colorScheme, viewport: { width, height: 900 } });
  await page.route('https://theme.test/**', route => {
    const path = new URL(route.request().url()).pathname;
    if (path.startsWith('/webawesome/') || path.startsWith('/prose/')) {
      const asset = path.startsWith('/webawesome/')
        ? 'rust/tonk-ui/assets' + path : 'rust/tonk-prose/assets/' + path.slice('/prose/'.length);
      return route.fulfill({ contentType: 'text/javascript', body: read(asset) });
    }
    return route.fulfill({ contentType: 'text/html', body: `<!doctype html><html><head>
      ${space ? '<base href="https://theme.test/" data-tonk-space>' : ''}
      ${skin ? `<style data-author-skin>${skin}</style>` : ''}
      </head><body>${content}</body></html>` });
  });
  await page.goto('https://theme.test/');
  await page.evaluate(source => { (0, eval)(source); }, runtime);
  await page.evaluate(({ css, spaceCss }) => window.postMessage({
    __tonkRuntime: 'inject', rootClass: 'wa-theme-default', css, spaceCss,
    snippets: [], glue: 'export default async function(){};export function start(){window.fixtureReady=true}',
  }, '*'), { css: appCss, spaceCss });
  await page.waitForFunction(() => window.fixtureReady);
  await page.evaluate(async () => {
    await Promise.all(['button', 'card'].map(name => import(`/webawesome/components/${name}/${name}.js`)));
    window.__tonkProseEditor = 'https://theme.test/prose/tonk-prose-editor.js';
    await import('/prose/tonk-prose.js');
    await document.fonts.ready;
  });
  await page.waitForFunction(() => document.querySelector('tonk-prose')?.editor);
  return page;
}
async function appearance(page) {
  // Injection changes form-control colors; inspect after their CSS transitions.
  await page.evaluate(() => Promise.all(document.getAnimations()
    .filter(animation => animation.effect?.getTiming().iterations !== Infinity)
    .map(animation => animation.finished.catch(() => {}))));
  return page.evaluate(() => {
    const style = selector => getComputedStyle(document.querySelector(selector));
    const button = document.querySelector('wa-button').shadowRoot.querySelector('[part~="base"]');
    const prose = document.querySelector('tonk-prose').shadowRoot.querySelector('.md-doc');
    return { background: style('body').backgroundColor, text: style('body').color,
      field: style('input').backgroundColor, panel: style('wa-card').backgroundColor, heading: style('h1').fontFamily, prose: getComputedStyle(prose).fontFamily,
      button: getComputedStyle(button).backgroundColor, radius: getComputedStyle(button).borderRadius,
      overflow: document.documentElement.scrollWidth > innerWidth,
      theme: !!document.querySelector('[data-tonk-space-css]') };
  });
}
test('space defaults render native, Web Awesome and prose in both modes without changing profile chrome', async () => {
  const browser = await chromium.launch({ channel: process.env.TONK_E2E_CHANNEL || undefined });
  try {
    for (const colorScheme of ['light', 'dark']) {
      const page = await fixture(browser, { colorScheme, width: 375 });
      const actual = await appearance(page);
      assert.equal(actual.background, colorScheme === 'light' ? 'rgb(224, 224, 224)' : 'rgb(19, 19, 19)');
      assert.equal(actual.text, colorScheme === 'light' ? 'rgb(19, 19, 19)' : 'rgb(240, 240, 240)');
      assert.equal(actual.button, colorScheme === 'light' ? 'rgb(19, 19, 19)' : 'rgb(240, 240, 240)');
      assert.match(actual.heading, /Gestalte/); assert.match(actual.prose, /Charter/);
      assert.equal(actual.field, colorScheme === 'light' ? 'rgb(255, 255, 255)' : 'rgb(38, 38, 38)');
      assert.equal(actual.panel, colorScheme === 'light' ? 'rgb(240, 240, 240)' : 'rgb(28, 28, 28)');
      assert.equal(actual.radius, '0px'); assert.equal(actual.overflow, false);
      if (process.env.TONK_THEME_CAPTURE) await page.screenshot({ path: `${process.env.TONK_THEME_CAPTURE}-${colorScheme}.png`, fullPage: true });
      await page.close();
    }
    const profile = await fixture(browser, { space: false });
    const actual = await appearance(profile);
    assert.equal(actual.theme, false); assert.equal(actual.background, 'rgb(232, 230, 228)');
    assert.match(actual.heading, /IBM Plex Sans Condensed/); await profile.close();
  } finally { await browser.close(); }
});
test('author skins win and nested guests receive a fresh default without a parent skin', async () => {
  const browser = await chromium.launch({ channel: process.env.TONK_E2E_CHANNEL || undefined });
  try {
    const page = await fixture(browser, { skin: ':root { --wa-color-brand-fill-loud: rgb(20, 60, 120); --wa-font-family-heading: serif; --wa-border-radius-scale: 1; --wa-form-control-border-radius: var(--wa-border-radius-m); }' });
    const actual = await appearance(page);
    assert.equal(actual.button, 'rgb(20, 60, 120)'); assert.equal(actual.heading, 'serif');
    assert.notEqual(actual.radius, '0px');
    const propagated = await page.locator('[data-tonk-app-css]').textContent();
    assert.ok(!propagated.includes('Injected only into per-space guest documents'));
    const nested = await fixture(browser, { appCss: propagated });
    const fresh = await appearance(nested);
    assert.equal(fresh.button, 'rgb(19, 19, 19)'); assert.match(fresh.prose, /Charter/);
    await nested.emulateMedia({ colorScheme: 'dark' });
    await nested.waitForFunction(() => getComputedStyle(document.body).backgroundColor === 'rgb(19, 19, 19)');
    await page.close(); await nested.close();
  } finally { await browser.close(); }
});
