import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

// Every `element!:` method in the profile library is a JavaScript function
// the guest compiles when it defines the element. One that does not parse
// leaves the whole element undefined, and everything inside it inert, with
// nothing said; so each must at least compile.
const library = readFileSync(new URL('../../tonk-core/assets/library/profile.yaml', import.meta.url), 'utf8');

test('every element method in the profile library compiles', () => {
  const names = [...library.matchAll(/^element!: &([a-z-]+)$/gm)].map((match) => match[1]);
  assert.ok(names.length > 0, 'the profile library defines elements');
  const broken = [];
  let methods = 0;
  for (const name of names) {
    const section = library.split(`element!: &${name}\n`)[1].split(/\n(?=[a-z][a-z/-]*!:)/)[0];
    for (const [, method, source] of section.matchAll(/^    ([a-z-]+): \|\n((?:      .*\n|[ \t]*\n)+)/gm)) {
      methods++;
      try { Function(`return (${source})`); } catch (error) { broken.push(`${name}.${method}: ${error.message}`); }
    }
  }
  assert.ok(methods > 0, 'the elements have methods');
  assert.deepEqual(broken, []);
});

// The element runtime refuses a method whose camelCased name an HTMLElement
// already has, so a call to it reaches the DOM's own member instead: a
// `remove` method left `self.remove(...)` detaching the element. Node has no
// DOM, so these are the members a method name is likely to reach for.
const DOM_MEMBERS = new Set([
  'after', 'animate', 'append', 'attachShadow', 'before', 'blur', 'click', 'closest',
  'contains', 'dir', 'focus', 'hidden', 'id', 'inert', 'lang', 'matches', 'normalize',
  'prepend', 'remove', 'replaceChildren', 'replaceWith', 'scroll', 'slot', 'style',
  'title', 'toggleAttribute', 'translate',
]);

test('no element method in the profile library shadows a DOM member', () => {
  const camel = (key) => key.replace(/-([a-z])/g, (_, c) => c.toUpperCase());
  const shadowing = [];
  for (const [, name, body] of library.matchAll(/^element!: &([a-z-]+)\n([\s\S]*?)(?=\n[a-z][a-z/-]*!:|$(?![\s\S]))/gm)) {
    const methods = body.split(/\n  method:\n/)[1]?.split(/\n  [a-z]/)[0] ?? '';
    for (const [, key] of methods.matchAll(/\n    ([a-z-]+): /g)) {
      if (DOM_MEMBERS.has(camel(key))) shadowing.push(`${name}.${key}`);
    }
  }
  assert.deepEqual(shadowing, []);
});

// The source of one element's method, as the guest compiles it.
const methodSource = (element, method) => {
  const section = library.split(`element!: &${element}\n`)[1].split(/\n(?=[a-z][a-z/-]*!:)/)[0];
  const match = section.match(new RegExp(`\\n    ${method}: \\|\\n((?:      .*\\n|[ \\t]*\\n)+)`));
  assert.ok(match, `${element} has a ${method} method`);
  return match[1];
};

test("the hub menu's copy link copies the space's address at once, waiting on nothing", async () => {
  const written = [];
  const window = {
    tonk: { context: { origin: 'https://tonk.example' } },
    location: { origin: 'null' },
    fetch: () => { throw new Error('copy link must not fetch'); },
  };
  const navigator = { clipboard: { writeText: async (text) => { written.push(text); } } };
  const timers = [];
  const copyLink = Function('window', 'navigator', 'setTimeout', 'clearTimeout',
    `return (${methodSource('space-actions', 'copy-link')})`)(
    window, navigator, (run, ms) => { timers.push(ms); return 1; }, () => {});
  const attrs = new Map();
  const button = {
    dataset: { space: 'did:key:z6Mkspace' },
    setAttribute: (name, value) => attrs.set(name, value),
    removeAttribute: (name) => attrs.delete(name),
  };
  const self = { close: () => {} };
  const result = await copyLink(self, button);
  assert.deepEqual(written, ['https://tonk.example/space/did:key:z6Mkspace']);
  assert.deepEqual(result, { url: 'https://tonk.example/space/did:key:z6Mkspace', copied: true });
  assert.equal(attrs.get('data-copy'), 'copied');
  assert.deepEqual(timers, [900]);

  navigator.clipboard.writeText = async () => { throw new Error('denied'); };
  const refused = await copyLink(self, button);
  assert.equal(refused.copied, false);
  assert.equal(attrs.get('data-copy'), 'failed');
});

test("only the designated passlink is the default, including after removal or reload", () => {
  const made = new Map([['bafy-new', 'https://tonk.example/space/x#new']]);
  const rows = Function(`return (${methodSource('space-links', 'rows')})`)();
  const self = { made: () => made };
  // The worker lists oldest first; the new link was made in this tab.
  const invites = [
    { kind: 'open', status: 'active', targetCid: 'bafy-old', invitation: 'i1' },
    { kind: 'open', status: 'active', targetCid: 'bafy-new', invitation: 'i2', isDefault: true },
  ];
  const listed = rows(self, 'did:key:space', invites, [], []);
  assert.deepEqual(listed.map((row) => [row.target, !!row.default]), [['bafy-new', true], ['bafy-old', false]]);
  assert.equal(rows(self, 'did:key:space', invites.slice(0, 1), [], [])[0].default, false);
});

test('the default passlink offers reset, others remove, and reset carries the column hook', () => {
  const source = methodSource('space-links', 'render');
  assert.match(source, /data-link-ask="reset" data-ask="reset"/);
  assert.match(source, /data-link-ask="remove"/);
});

// Compile a method with its free names bound to stand-ins.
const method = (element, name, scope = {}) =>
  Function(...Object.keys(scope), `return (${methodSource(element, name)})`)(...Object.values(scope));

const linksSelf = (overrides = {}) => {
  const self = {
    dataset: { space: 'did:key:space', name: 'Field notes' },
    _rows: [{ kind: 'open', target: 'bafy-a', default: true }, { kind: 'open', target: 'bafy-b' }],
    made: () => new Map(),
    act: (button, word, run) => run(),
    api: async () => { throw new Error('raw worker detail 500'); },
    render: () => {},
    load: async () => {},
    ...overrides,
  };
  self.linkName = (row) => method('space-links', 'link-name')(self, row);
  return self;
};

test('a link that could not be removed says so in the line, in the mock words, with try again', async () => {
  const failed = [];
  const self = linksSelf({ hub: () => ({ fail: (text, retry, wait) => failed.push({ text, retry, wait }) }), _ask: { what: 'remove' } });
  await method('space-links', 'unlink')(self, null, 'bafy-b', 'open');
  assert.equal(failed.length, 1);
  assert.equal(failed[0].text, 'Couldn’t remove the passlink, so it still works.');
  assert.equal(failed[0].wait, 'removing');
  assert.equal(typeof failed[0].retry, 'function');
  assert.equal(self._ask, null);
});

test('a reset that did not land takes the question, and its answer becomes try again', async () => {
  const self = linksSelf({ hub: () => ({}), _ask: { what: 'reset', target: 'bafy-a' }, mint: async () => { throw new Error('raw'); } });
  await method('space-links', 'reset')(self, null, 'bafy-a');
  assert.equal(self._ask.failed, 'Couldn’t reset the passlink, so the old one still works.');
  self.esc = (text) => method('space-links', 'esc')(self, text);
  const html = method('space-links', 'ask-html')(self, self._rows[0]);
  assert.match(html, /Couldn’t reset the passlink, so the old one still works\./);
  assert.match(html, />try again<\/button>/);
  assert.doesNotMatch(html, /raw/);
});

test('a reset asks the worker to list the new link in the place of the one it replaces', async () => {
  const minted = [];
  const calls = [];
  const self = linksSelf({
    hub: () => ({}),
    _ask: { what: 'reset', target: 'bafy-a' },
    mint: async (replaces) => { minted.push(replaces); return { copied: true }; },
    api: async (path, body) => { calls.push([path, body]); return {}; },
  });
  await method('space-links', 'reset')(self, null, 'bafy-a');
  assert.deepEqual(minted, ['bafy-a']);
  assert.match(calls[0][0], /invites\/bafy-a\/revoke$/);

  const posted = [];
  const addresses = new Map();
  const mintSelf = {
    dataset: { space: 'did:key:space' },
    made: () => addresses,
    api: async (path, body) => {
      assert.ok(path.endsWith('/invite'), 'a successful mint is independent of the listing');
      posted.push([path, body]);
      return { url: 'https://x/#k', targetCid: 'bafy-new' };
    },
  };
  const mint = method('space-links', 'mint', {
    ClipboardItem: class {}, Blob: class {}, navigator: { clipboard: { write: async () => {} } },
  });
  const replacement = await mint(mintSelf, 'bafy-a');
  assert.equal(replacement.target, 'bafy-new');
  assert.equal(addresses.get('bafy-new'), replacement.url);
  await mint(mintSelf);
  const bodies = posted.filter(([path]) => path.endsWith('/invite')).map(([, body]) => body);
  assert.deepEqual(bodies, [{ replaces: 'bafy-a' }, {}]);
});

test('saved passlinks offer Copy after reload and legacy links explain how to replace them', () => {
  const note = (made, recoverable) => {
    const self = linksSelf({ made: () => made, _rows: [{ kind: 'open', target: 'bafy-a', recoverable, default: true, used: [] }, { kind: 'open', target: 'bafy-b', used: [] }] });
    self.esc = (text) => method('space-links', 'esc')(self, text);
    self.names = (list) => method('space-links', 'names')(self, list);
    self.roleLabel = (role) => method('space-links', 'role-label')(self, role);
    self.shown = (url) => method('space-links', 'shown')(self, url);
    self.askHtml = () => '';
    self.querySelector = () => null;
    method('space-links', 'render', { Intl })(self);
    assert.equal(self.innerHTML.includes('data-link-copy="bafy-a"'), !!recoverable);
    return self.innerHTML.includes("has no saved copy");
  };
  assert.equal(note(new Map()), true);
  assert.equal(note(new Map([['bafy-b', 'https://tonk.example/space/x#key']]), true), false);
});

test('a passlink row shows its host and the start of its key, never the key', () => {
  const shown = method('space-links', 'shown')({}, 'https://tonk.example/space/did:key:z6Mk#abcdefSECRET');
  assert.equal(shown, 'tonk.example/…#abc•••');
});

test('a waiting button takes no second press at once and says so only past 400ms', () => {
  const timers = [];
  const waiting = method('hub-discover', 'waiting', { setTimeout: (run, ms) => { timers.push({ run, ms }); return timers.length; }, clearTimeout: () => {} });
  const attrs = new Map();
  const button = {
    innerHTML: 'remove link', textContent: 'remove link', style: {},
    getBoundingClientRect: () => ({ width: 80 }),
    setAttribute: (name, value) => attrs.set(name, value),
    getAttribute: (name) => attrs.get(name),
    removeAttribute: (name) => attrs.delete(name),
  };
  const done = waiting({}, button, 'removing');
  assert.equal(attrs.get('aria-disabled'), 'true');
  assert.equal(button.textContent, 'remove link');
  assert.equal(timers[0].ms, 400);
  timers[0].run();
  assert.equal(button.textContent, 'removing');
  assert.equal(attrs.get('aria-busy'), 'true');
  done();
  assert.equal(attrs.has('aria-busy'), false);
  assert.equal(button.innerHTML, 'remove link');
});

test('a passkey date shows its year only when it is not this year', () => {
  const now = new Date();
  const thisYear = { textContent: String(Math.floor(new Date(now.getFullYear(), 0, 15).getTime() / 1000)) };
  const lastYear = { textContent: String(Math.floor(new Date(now.getFullYear() - 1, 5, 3).getTime() / 1000)) };
  const self = {
    querySelectorAll: (selector) => selector === '[data-settings-passkey-created]' ? [thisYear, lastYear] : [{}, {}],
    querySelector: () => null,
  };
  method('account-settings', 'passkey-dates')(self);
  assert.doesNotMatch(thisYear.textContent, new RegExp(String(now.getFullYear())));
  assert.match(lastYear.textContent, new RegExp(String(now.getFullYear() - 1)));
});

test("every hub dialog's heading is lower case, as the hub's sheets are", () => {
  const headings = [...library.matchAll(/<tonk-dialog appearance="hub"[^>]*\bheading="([^"]+)"/g)].map((match) => match[1]);
  assert.ok(headings.length > 0, 'the library has hub dialogs');
  assert.deepEqual(headings.filter((heading) => heading !== heading.toLowerCase()), []);
});

test('the seed page is a hub page, so its dialog wears the hub look', () => {
  const view = library.split('this: tonk:seed/route\n  show:')[1].split('\nroute!:')[0];
  assert.match(view, /class="hub-page tonk-hub seed-page"/);
  assert.match(view, /with:src="look@space"/);
  assert.match(view, /with:src="hub@space"/);
  assert.match(view, /class="hub-sheet"/);
});

test('space actions and confirmations live inside the expanded row', () => {
  const body = library.split('id="body-{subject}" inert>')[1].split('</space-actions>')[0];
  assert.match(body, /<space-actions class="hub-own">/);
  for (const action of ['rename', 'create', 'remove']) {
    assert.match(body, new RegExp('<hub-row-task hidden[^>]*data-space-' + action + '-dialog'));
  }
});

test("the mobile nav's button rules stop at its own controls, not its dialog's", () => {
  assert.doesNotMatch(library, /\.mobile-nav button\b/);
  assert.match(library, /\.mobile-nav > a, \.mobile-nav \.mobile-create \{ display:flex; width:100%;/);
});

test('the delete-account note names no spaces when the account owns none', () => {
  const said = (owned, connections) => {
    let text;
    const self = {
      querySelector: () => ({ value: 'Alice Tester' }),
      querySelectorAll: () => ({ length: owned }),
      agentConnections: Array(connections).fill({}),
      text: (_, value) => { text = value; },
    };
    method('account-settings', 'scope')(self);
    return text;
  };
  assert.equal(said(0, 0), 'Deletes Alice Tester.');
  assert.equal(said(0, 1), 'Deletes Alice Tester and your connection’s access.');
  assert.equal(said(2, 0), 'Deletes Alice Tester, the 2 spaces you own.');
});

test('a row question focuses its safe answer and restores the opener on close', () => {
  let focus;
  const opener = { focus() { focus = this; } };
  const cancel = { focus() { focus = this; } };
  const task = { hidden: true, querySelector: s => s.includes('cancel') ? cancel : null };
  const show = Function('document', `return (${methodSource('hub-row-task', 'show')})`)({activeElement: opener});
  show(task);
  assert.equal(task.hidden, false);
  assert.equal(focus, cancel);
  method('hub-row-task', 'close')(task);
  assert.equal(task.hidden, true);
  assert.equal(focus, opener);
});

test("a space's links take no list margin, so they and their note share one edge", () => {
  assert.match(library, /space-links \.hub-link \{ margin:0; \}/);
});

test('New link lists concrete space routes and directory views without placeholder URLs', () => {
  const views = method('space-links', 'views');
  const routes = ['/', '/Board notes', '/notebook/{*entity}', '/../other', '//elsewhere', '/%2e%2e', '/{*model}']
    .map(path => ({ fields: { path, concept: 'tonk:directory/route' } }));
  assert.deepEqual(views({}, routes, [{ this: 'tonk:board' }, { this: 'tonk:_' }]), [
    { name: 'Home', path: '/' }, { name: 'Board notes', path: '/Board%20notes' },
    { name: 'board', path: '/tonk%3Aboard' },
  ]);
});

test('New link submits the chosen role and expiry, preserving the unbounded option', async () => {
  const now = Date.UTC(2026, 10, 19);
  const make = method('space-links', 'make', { Date: { now: () => now } });
  const calls = [];
  const self = {
    _linkRole: 'read', _linkDays: 7, dataset: { name: 'test' }, hub: () => null,
    act: (_button, _label, run) => run(), load: async () => {},
    mint: async (_replacement, body) => { calls.push(body); return { copied: true }; },
  };
  await make(self, null);
  self._linkRole = 'admin';
  self._linkDays = 0;
  await make(self, null);
  assert.deepEqual(calls, [{ role: 'read', expiresAt: now / 1000 + 7 * 86400 }, { role: 'admin' }]);
});

test('passlink sharing shows its full authority and preserves the legacy wire role', () => {
  const self = {
    _linkRole: 'admin', _linkKind: 'pass', _shareRole: 'admin',
    dataset: { space: 'test' }, esc: String,
    roleLabel: role => method('space-links', 'role-label')(null, role),
  };
  const form = method('space-links', 'link-form')(self);
  assert.match(form, /value="admin" checked><span>share<\/span>/);
  assert.match(form, /full space access, including managing members and links/);
  assert.match(form, /make passlink with share/);
  self._shareRole = 'write';
  assert.doesNotMatch(method('space-links', 'link-form')(self), /value="admin"/);
});

test('renaming rejects an empty or already used name and keeps focus in the form', () => {
  const ownRow = {};
  const other = { querySelector: () => ({ textContent: 'Second space' }) };
  const message = {};
  let focused = false;
  const input = { value: '', setAttribute() {}, focus() { focused = true; } };
  const form = { matches: () => true, elements: { name: input } };
  const self = {
    querySelector: () => message,
    closest: selector => selector === '.hub-row' ? ownRow : { querySelectorAll: () => [ownRow, other] },
  };
  const event = { target: form, preventDefault() {}, stopImmediatePropagation() {} };
  const validate = method('space-actions', 'validate');
  validate(self, event);
  assert.equal(message.textContent, 'Give the space a name.');
  input.value = ' second SPACE ';
  validate(self, event);
  assert.equal(message.textContent, 'You already have a space called second SPACE.');
  assert.equal(focused, true);
});

test('the hub indexes literal routes, titled documents and agent-authored directory views', () => {
  const route = (path, concept) => ({ fields: { path, concept } });
  const routes = [
    route('/notes', 'example:index'), route('/notes/{*entity}', 'example:document'),
    route('/unpublished/{id}', 'example:unknown'), route('/{*model}', 'tonk:directory/route'),
    route('/../escape', 'example:bad'),
  ];
  const docs = new Map([['example:document', [
    { this: 'id:notes/one', fields: { title: 'Z draft' } },
    { this: 'id:notes/two', fields: { title: 'A <draft>' } },
  ]]]);
  const views = [
    { this: 'did:key:zModel', fields: { name: 'Agent board' } },
    { this: 'concept:opaque', fields: {} },
    { this: 'concept:unnamed', fields: {} },
  ];
  const names = [{ this: 'id:work-items', fields: { target: 'concept:opaque' } }];
  const self = { dataset: { space: 'space-key', target: '_blank' }, hasAttribute: () => false, esc: value => method('space-directory', 'esc')(null, value) };
  const html = method('space-directory', 'directory-html')(self, routes, views, docs, names);
  assert.match(html, /href="\/space\/space-key\/notes"/);
  assert.match(html, /href="\/space\/space-key\/notes\/id%3Anotes%2Ftwo" target="_blank" rel="noopener">A &lt;draft&gt;/);
  assert.ok(html.indexOf('A &lt;draft&gt;') < html.indexOf('Z draft'));
  assert.match(html, /href="\/space\/space-key\/did%3Akey%3AzModel"[^>]*>Agent board/);
  assert.match(html, /concept%3Aopaque[^>]*>Work items<\/a>/);
  assert.match(html, /\/notes"[^>]*>Notes<\/a>/);
  assert.doesNotMatch(html, /unnamed|unpublished|escape|\{\*?entity\}/);
});

test('copying the setup prompt confirms only in the button and keeps manual fallback feedback', async () => {
  const attributes = new Map();
  const button = {
    setAttribute: (key, value) => attributes.set(key, value),
    removeAttribute: key => attributes.delete(key),
  };
  const prompt = { textContent: 'Connect to Tonk', setAttribute() {} };
  const feedback = { textContent: '' };
  const self = { querySelector: selector => selector === '[data-start-prompt]' ? prompt : feedback };
  let denied = true;
  let restore;
  const copy = method('hub-discover', 'copy-start-prompt', {
    navigator: { clipboard: { async writeText(value) {
      assert.equal(value, prompt.textContent);
      if (denied) throw Error('Clipboard unavailable');
    } } },
    document: { createRange: () => ({ selectNodeContents() {} }) },
    window: { getSelection: () => ({ removeAllRanges() {}, addRange() {} }) },
    clearTimeout() {}, setTimeout(callback) { restore = callback; },
  });
  await copy(self, button);
  assert.match(feedback.textContent, /Copy the selected prompt/);
  denied = false;
  await copy(self, button);
  assert.equal(feedback.textContent, '');
  assert.ok(attributes.has('data-copied'));
  assert.equal(attributes.get('aria-label'), 'copied');
  restore();
  assert.equal(attributes.size, 0);
});

test('preview setup and troubleshooting show the OAuth server on the current deployment', () => {
  const origin = 'https://tonk-access-service-pr-1380.tonk.workers.dev';
  const endpoints = [{}, {}];
  method('hub-discover', 'setup-endpoint', { window: { tonk: { context: { origin } } } })({
    querySelectorAll: () => endpoints,
  });
  assert.deepEqual(endpoints.map(node => node.textContent), [origin + '/mcp', origin + '/mcp']);
});

test('hub rows show the proved role and discard a response for a replaced space', async () => {
  const pending = [];
  const show = Function('window', 'fetch', `return (${methodSource('hub-collection', 'show-space-role')})`)(
    { location: { origin: 'https://tonk.example' } },
    url => new Promise(resolve => pending.push({ url, resolve })),
  );
  const slot = { dataset: {}, textContent: '' };
  const row = { dataset: {}, querySelector: () => slot };
  const display = subject => { row.dataset.spaceSubject = subject; return show({}, row); };
  const respond = (n, role) => pending[n].resolve({ ok: true, json: async () => role });
  const old = display('did:old');
  const current = display('did:current');
  await display('did:current');
  assert.equal(pending.length, 2);
  assert.match(pending[1].url, /did%3Acurrent\/effective-role$/);
  respond(1, 'read');
  await current;
  respond(0, 'admin');
  await old;
  assert.equal(slot.textContent, 'read');
  for (const [i, role, label] of [[2, 'admin', 'share'], [3, 'write', 'write'], [4, null, '']]) {
    const next = display('did:space' + i);
    respond(i, role);
    await next;
    assert.equal(slot.textContent, label);
  }
});

test('hub counts distinct signed-in roster accounts and preserves unknown legacy rows', async () => {
  const show = Function(`return (${methodSource('hub-collection', 'show-roster-count')})`)();
  const subject = 'did:key:space';
  const fields = (member, account, space = subject) => ({ fields: { member, account, subject: space } });
  const slot = { dataset: {}, textContent: '' };
  let roster = [];
  const links = { queryFields: async () => roster };
  const row = { dataset: { spaceSubject: subject, presence: 'case:replicated' }, querySelector: key => key === 'space-links' ? links : slot };
  row.dataset.presence = 'case:remote';
  let queried = false;
  links.queryFields = async () => { queried = true; return []; };
  await show({}, row);
  assert.equal(queried, false);
  row.dataset.presence = 'case:replicated';
  links.queryFields = async () => roster;
  for (const [rows, text] of [
    [[fields('guest', false)], '0 rostered accounts'],
    [[fields('alice', true), fields('alice', true), fields('guest', false), fields('bob', true, 'other')], '1 rostered account'],
    [[fields('alice', true), fields('legacy')], '1+ rostered accounts'],
    [[fields('legacy')], ''],
    [[fields('current')], '1 rostered account'],
    [[], ''],
  ]) {
    roster = rows;
    await show({ closest: () => ({ querySelector: () => ({ dataset: { accountDid: 'current' } }) }) }, row, true);
    assert.equal(slot.textContent, text);
  }
});
