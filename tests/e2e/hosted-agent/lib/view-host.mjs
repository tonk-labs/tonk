// A stand-in MCP Apps host for a shown view: what Claude or ChatGPT does
// with `tonk_open_space`, driven by the test's own MCP client.
//
// Its shape follows the hosts': the chat page (on one origin) frames a
// sandbox page on another origin, which renders the view's HTML in a
// `srcdoc` frame under a Content-Security-Policy built from the
// resource's `_meta.ui.csp`. The sandbox answers the view's JSON-RPC
// (`ui/initialize`, then the tool result, then the view's own
// `tools/call`s, which go to the MCP server through `client`).
//
// It also answers what a card asks of the agent app: `ui/open-link`
// (recorded, never followed), `ui/request-display-mode` (granted when the
// mode is in `availableDisplayModes`, then told back as a host context
// change, as the hosts do), and the host's theme in its context.
//
// What it cannot stand in for: the real hosts' policies beyond the
// declared domains, ChatGPT's `window.openai`, whether a host honours
// `frameDomains` for a custom connector at all, and how a host lays out
// full screen or docked.

import { createServer } from 'node:http';
import { chromium } from 'playwright';

const CHAT = (sandbox) => `<!doctype html><meta charset="utf-8"><title>chat</title>
<iframe id="view" src="${sandbox}" sandbox="allow-scripts allow-same-origin allow-forms"
  style="width:960px;height:720px;border:0"></iframe>`;

const SANDBOX = `<!doctype html><meta charset="utf-8"><title>sandbox</title>
<style>html,body,iframe{margin:0;width:100%;height:100%;border:0}</style>
<iframe id="app" sandbox="allow-scripts allow-same-origin allow-forms"></iframe>
<script>
  const app = document.getElementById('app');
  let shown;
  // What the card asked the agent app for, in order.
  window.asked = [];
  const changed = (patch) => {
    Object.assign(shown.context, patch);
    send({ method: 'ui/notifications/host-context-changed', params: patch });
  };
  window.changeContext = changed;
  const send = (message) => app.contentWindow.postMessage({ jsonrpc: '2.0', ...message }, '*');
  addEventListener('message', async (event) => {
    const m = event.data;
    if (event.source !== app.contentWindow || m?.jsonrpc !== '2.0' || !m.method) return;
    const reply = (result) => send({ id: m.id, result });
    if (m.method === 'ui/initialize') {
      reply({
        protocolVersion: '2026-01-26',
        hostInfo: { name: 'tonk-e2e-host', version: '0' },
        hostCapabilities: { sandbox: { csp: shown.csp }, openLinks: {} },
        hostContext: shown.context,
      });
    } else if (m.method === 'ui/open-link') {
      window.asked.push({ method: m.method, url: m.params?.url });
      reply({});
    } else if (m.method === 'ui/request-display-mode') {
      const mode = m.params?.mode;
      window.asked.push({ method: m.method, mode });
      const granted = (shown.context.availableDisplayModes ?? []).includes(mode)
        ? mode
        : shown.context.displayMode;
      reply({ mode: granted });
      if (granted !== shown.context.displayMode) {
        // As the hosts do: a full-screen card takes the viewport.
        app.style.height = granted === 'inline' ? (window.sized ?? 0) + 'px' : '100%';
        changed({ displayMode: granted });
      }
    } else if (m.method === 'ui/notifications/size-changed') {
      // As the hosts do: the view's frame takes the height it reports.
      window.sized = m.params?.height;
      if (shown.context.displayMode === 'inline') app.style.height = window.sized + 'px';
    } else if (m.method === 'ui/notifications/initialized') {
      send({ method: 'ui/notifications/tool-result', params: shown.result });
    } else if (m.method === 'tools/call') {
      try {
        reply(await window.hostCall(m.params.name, m.params.arguments ?? {}));
      } catch (error) {
        send({ id: m.id, error: { code: -32603, message: String(error.message ?? error) } });
      }
    } else if (m.id !== undefined) {
      window.asked.push({ method: m.method, params: m.params });
      reply({});
    }
  });
  window.show = (view) => {
    shown = view;
    app.srcdoc = view.html;
  };
</script>`;

// The policy a host builds from `_meta.ui.csp`, after Claude's sandbox
// (`claudemcpcontent.com/mcp_apps`, see sw-probe/FINDINGS.md): scripts
// inline, `eval`, `blob:` and `data:`, nothing else reachable but the
// declared domains, and frames only `blob:`/`data:` unless the host
// grants `frameDomains`.
function policy(csp, frames) {
  const resources = (csp.resourceDomains ?? []).join(' ');
  return [
    "default-src 'none'",
    `script-src 'self' 'unsafe-inline' 'unsafe-eval' blob: data: ${resources}`,
    `style-src 'self' 'unsafe-inline' ${resources}`,
    `img-src 'self' data: blob: ${resources}`,
    `font-src 'self' data: ${resources}`,
    `connect-src 'self' ${(csp.connectDomains ?? []).join(' ')}`,
    `worker-src 'self' blob: data: ${resources}`,
    `frame-src 'self' blob: data: ${frames ? (csp.frameDomains ?? []).join(' ') : ''}`,
  ].join('; ');
}

/**
 * Show `structuredContent` of a `tonk_open_space` result, with the
 * relay resource `resource` (from `resources/read`), in a fresh
 * browser. With `frames`, the host declares the resource's
 * `frameDomains` to the view and lets its policy frame them (route A);
 * without, it declares none and frames nothing (route B). Without
 * `shared`, the browser offers no SharedWorker, as some hosts' do not.
 */
export async function showView({
  client,
  result,
  resource,
  frames,
  shared = true,
  headed = false,
  context = {},
}) {
  const hostContext = {
    theme: 'light',
    displayMode: 'inline',
    availableDisplayModes: ['inline', 'fullscreen'],
    ...context,
  };
  const [content] = resource.contents;
  const csp = { ...(content._meta?.ui?.csp ?? {}) };
  if (!frames) delete csp.frameDomains;
  const server = createServer((request, response) => {
    const { pathname } = new URL(request.url, 'http://host');
    if (pathname === '/sandbox') {
      response.writeHead(200, {
        'content-type': 'text/html',
        'content-security-policy': policy(csp, frames),
      });
      return response.end(SANDBOX);
    }
    response.writeHead(200, { 'content-type': 'text/html' });
    response.end(CHAT(`http://localhost:${server.address().port}/sandbox`));
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  // TONK_E2E_CHANNEL=chrome runs an installed Chrome rather than
  // Playwright's own download.
  const browser = await chromium.launch({
    headless: !headed,
    channel: process.env.TONK_E2E_CHANNEL || undefined,
  });
  const page = await browser.newPage();
  if (!shared) await page.addInitScript(() => delete window.SharedWorker);
  const calls = [];
  await page.exposeFunction('hostCall', async (name, args) => {
    calls.push(name);
    return client.callTool({ name, arguments: args });
  });
  const violations = [];
  const log = [];
  page.on('console', (message) => {
    const text = message.text();
    if (/Content Security Policy/.test(text)) violations.push(text);
    log.push(`${message.type()}: ${text.slice(0, 500)}`);
  });
  page.on('pageerror', (error) => log.push(`pageerror: ${error.message}`));
  // The route B peer runs in a Web Worker, whose console is its own.
  page.on('worker', (worker) =>
    worker.on('console', (message) =>
      log.push(`worker ${message.type()}: ${message.text().slice(0, 500)}`),
    ),
  );
  // What the view logged, for a failure to show.
  const tail = () => log.slice(-40).join('\n');
  await page.goto(`http://127.0.0.1:${server.address().port}/`);
  const sandbox = await sandboxFrame(page);
  const show = () =>
    sandbox.evaluate((view) => window.show(view), {
      html: content.text,
      csp,
      context: { ...hostContext },
      result: { content: result.content, structuredContent: result.structuredContent },
    });
  await show();
  return {
    page,
    calls,
    violations,
    /** Show the view again in the same browser, as a host does when the
     * chat is reopened: a new view document over the same storage. */
    again: show,
    /** The lines the view logged that contain `text`. */
    logged: (text) => log.filter((line) => line.includes(text)),
    /** What the card asked the agent app for: open-link, display modes. */
    asked: () => sandbox.evaluate(() => window.asked),
    waitForRequest: (method) => sandbox.waitForFunction(
      (name) => window.asked.some((request) => request.method === name), method,
    ),
    /** Change the host context, as a host does when its theme changes. */
    changeContext: (patch) => sandbox.evaluate((p) => window.changeContext(p), patch),
    /** The view's own document: the relay, where Tonk's line is. */
    relay: () => page.frames().find((frame) => frame.parentFrame()?.url().endsWith('/sandbox')),
    /** The height the view last reported to the host, if it did. */
    height: () =>
      page
        .frames()
        .find((frame) => new URL(frame.url()).pathname === '/sandbox')
        ?.evaluate(() => window.sized),
    /** The frames below the view's own, where the space renders. */
    frames: () => page.frames().filter((frame) => frame !== page.mainFrame()),
    /** Resolve once some frame of the view shows every one of `texts`. */
    async shows(texts, timeout = 90_000) {
      const deadline = Date.now() + timeout;
      let seen = '';
      while (Date.now() < deadline) {
        seen = await visibleText(page);
        if (texts.every((text) => seen.includes(text))) return seen;
        const error = await relayError(page);
        if (error) throw new Error(`the view failed: ${error}\n${tail()}`);
        await new Promise((resolve) => setTimeout(resolve, 500));
      }
      throw new Error(
        `the view never showed ${JSON.stringify(texts.filter((t) => !seen.includes(t)))}; ` +
          `it showed: ${seen.slice(0, 2000)}\n${tail()}`,
      );
    },
    async close() {
      await browser.close();
      await new Promise((resolve) => server.close(resolve));
    },
  };
}

async function sandboxFrame(page) {
  for (let tries = 0; tries < 100; tries++) {
    const frame = page.frames().find((f) => new URL(f.url()).pathname === '/sandbox');
    if (frame) {
      await frame.waitForFunction(() => typeof window.show === 'function');
      return frame;
    }
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  throw new Error('the sandbox frame never loaded');
}

// What the relay (or the provider's page) says went wrong, if it says.
async function relayError(page) {
  for (const frame of page.frames()) {
    const error = await frame
      .evaluate(() => document.querySelector('#error')?.textContent?.trim())
      .catch(() => '');
    if (error) return error;
  }
  return '';
}

// Every frame's rendered text, joined: the space renders in frames the
// view makes (a `srcdoc` guest, or the provider's page and its guest).
async function visibleText(page) {
  const texts = await Promise.all(
    page.frames().map((frame) => frame.evaluate(shadowText).catch(() => '')),
  );
  return texts.join('\n');
}

// A document's text, shadow roots included: the space's page renders in
// custom elements, whose text `innerText` does not reach.
function shadowText() {
  const parts = [];
  const walk = (node) => {
    if (node.nodeType === Node.TEXT_NODE) {
      const text = node.textContent.trim();
      if (text) parts.push(text);
      return;
    }
    if (node.nodeName === 'SCRIPT' || node.nodeName === 'STYLE') return;
    if (node.shadowRoot) walk(node.shadowRoot);
    for (const child of node.childNodes) walk(child);
  };
  if (document.body) walk(document.body);
  return parts.join('\n');
}
