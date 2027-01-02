import assert from 'node:assert/strict';
import { test } from 'node:test';
import { form, methods, methodSource, read, views } from './library.mjs';

// Every element's method in the profile library is a JavaScript function
// the guest compiles when it defines the element. One that does not parse
// leaves the whole element undefined, and everything inside it inert, with
// nothing said; so each must at least compile.

test('every element method in the profile library compiles', () => {
  assert.ok(methods.length > 0, 'the profile library defines elements');
  const broken = [];
  for (const { element, name, source } of methods) {
    try { Function(`return (${source})`); } catch (error) { broken.push(`${element}.${name}: ${error.message}`); }
  }
  assert.deepEqual(broken, []);
});

// `:on<name>` waits for the event of that name. One that is no event of the
// browser's own is sent by a script, or its control does nothing, silently.
test('every event the pages wait for is one that something sends', () => {
  const browser = ['change', 'click', 'input', 'keydown', 'submit'];
  const waited = new Set([...`${views}\n${read('views.clj')}`.matchAll(/^[^;\n]*? ?:on([a-z-]+) [({]/gm)]
    .map(([, name]) => name).filter((name) => !browser.includes(name)));
  assert.ok(waited.has('authorize-device'), 'the events are found');
  const scripts = methods.map(({ source }) => source).join('\n');
  const unsent = [...waited].filter((name) => !scripts.includes(`Event('${name}'`));
  assert.deepEqual(unsent, []);
});

// A command of another name is refused, and the control looks as if it waits.
test('every command a script names is one the library has', () => {
  const library = ['core.clj', 'profile.clj', 'notebook.clj', 'table.clj', 'version-control.clj', 'tree-inspector.clj']
    .map(read).join('\n');
  const named = methods.flatMap(({ source }) => [...source.matchAll(/'(:[a-z.-]+\/[a-z-]+)'/g)].map(([, name]) => name));
  assert.ok(named.includes(':tonk/new-agent-invite'), 'the names are found');
  assert.deepEqual([...new Set(named)].filter((name) => !library.includes(`(concept ${name} `)), []);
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
  const shadowing = methods
    .filter(({ name }) => DOM_MEMBERS.has(camel(name)))
    .map(({ element, name }) => `${element}.${name}`);
  assert.deepEqual(shadowing, []);
});

test('space settings omit the address action and sharing keeps personal and legacy links separate', () => {
  const row = form('[:div {:class "hub-body"');
  assert.doesNotMatch(row, /:data-space-address|:data-copy-link/);
  assert.match(row, /:data-section "sharing"/);
  assert.match(row, /\[:personal-link \{:hidden true\}\]/);
  assert.match(row, /\[:space-links \{[^}]*:hidden true\}\]/);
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

test('the copy note explains legacy passlinks unavailable in this tab', () => {
  const note = (made) => {
    const self = linksSelf({ made: () => made, _rows: [{ kind: 'open', target: 'bafy-a', default: true, used: [] }, { kind: 'open', target: 'bafy-b', used: [] }] });
    self.esc = (text) => method('space-links', 'esc')(self, text);
    self.names = (list) => method('space-links', 'names')(self, list);
    self.roleLabel = (role) => method('space-links', 'role-label')(self, role);
    self.shown = (url) => method('space-links', 'shown')(self, url);
    self.askHtml = () => '';
    self.querySelector = () => null;
    self.afterPress = (draw) => draw();
    method('space-links', 'render', { Intl })(self);
    return /Only legacy passlinks made in this tab can be copied/.test(self.innerHTML);
  };
  assert.equal(note(new Map()), true);
  assert.equal(note(new Map([['bafy-b', 'https://tonk.example/space/x#key']])), true);
  assert.equal(note(new Map([['bafy-a', 'https://tonk.example/space/x#a'], ['bafy-b', 'https://tonk.example/space/x#b']])), false);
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
  const headings = [...views.matchAll(/\[:tonk-dialog \{:appearance "hub"[^}]*:heading "([^"]+)"/g)].map((match) => match[1]);
  assert.ok(headings.length > 0, 'the library has hub dialogs');
  assert.deepEqual(headings.filter((heading) => heading !== heading.toLowerCase()), []);
});

test('the seed page is a hub page, so its dialog wears the hub look', () => {
  const view = form('(view/html (?this :seed-route-view/ui');
  assert.match(view, /:class "hub-page tonk-hub seed-page"/);
  assert.match(view, /:class "hub-sheet"/);
});

test('space actions and confirmations live inside the expanded row', () => {
  const body = form('[:div {:class "hub-body"');
  assert.match(body, /\[:space-actions \{:class "hub-own" :hidden true\}/);
  for (const action of ['rename', 'create', 'remove']) {
    assert.match(body, new RegExp(`\\[:hub-row-task \\{:hidden true[^}]*:data-space-${action}-dialog`));
  }
});

test("the mobile nav's button rules stop at its own controls, not its dialog's", () => {
  const styles = read('profile-views.css');
  assert.doesNotMatch(styles, /\.mobile-nav button\b/);
  assert.match(styles, /\.mobile-nav > a, \.mobile-nav \.mobile-create \{ display:flex; width:100%;/);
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
  assert.match(read('profile-views.css'), /space-links \.hub-link \{ margin:0; \}/);
});

test('New link lists concrete space routes and directory views without placeholder URLs', () => {
  const views = method('space-links', 'views');
  const self = { addressOf: path => method('space-links', 'address-of')({}, path) };
  const variable = ['/text', '/?model'];
  const routes = [[], ['Board notes'], ['notebook:', variable], ['..:', 'other:'], ['/elsewhere'], ['%2e%2e']]
    .map(path => ({ this: 'garden/page:', fields: { path } }));
  routes.push({ this: 'directory/route:', fields: { path: [variable] } });
  const rules = ['on:xyz.tonk.table.view/directory', 'on:com.example.garden.bed.view/directory', 'on:xyz.tonk.table.view/ui']
    .map(derives => ({ fields: { derives } }));
  assert.deepEqual(views(self, routes, rules), [
    { name: 'Home', path: '/' }, { name: 'Board notes', path: '/Board%20notes' },
    { name: 'table', path: '/xyz.tonk/table' },
    { name: 'com.example.garden/bed', path: '/com.example.garden/bed' },
  ]);
});

test('New link lists a page once under its name, and none of the move from 0.5', () => {
  const self = { addressOf: path => method('space-links', 'address-of')({}, path) };
  const routes = [
    { this: 'notebook/index-route:', fields: { path: ['notebook:'] } },
    { this: 'directory/route:', fields: { path: [['/text', '/?model']] } },
  ];
  const rules = ['xyz.tonk.notebook', 'xyz.tonk.migration.kept', 'xyz.tonk.migration.without', 'app.work.notebook']
    .map(name => ({ fields: { derives: `on:${name}.view/directory` } }));
  assert.deepEqual(method('space-links', 'views')(self, routes, rules), [
    { name: 'Home', path: '/' }, { name: 'notebook', path: '/notebook' },
    { name: 'app.work/notebook', path: '/app.work/notebook' },
  ]);
});

test('a path that needs no variable is one address, written as the router reads it', () => {
  const addressOf = method('space-line', 'address-of');
  const at = (...items) => addressOf({}, items);
  assert.equal(at(), '/');
  assert.equal(at('console:', 'tasks:'), '/console/tasks');
  assert.equal(at('notes:', '/'), '/notes/');
  assert.equal(at('v', '1:'), '/v1');
  assert.equal(at('notes:', ['/entity', '/?note']), null);
  assert.equal(at('console:', 'tree:', ['/option', ['/entity', '/?at']]), '/console/tree');
  assert.equal(addressOf({}, undefined), null);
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
  self._rows = [{ default: true }];
  self._linkRole = 'admin';
  self._linkDays = 0;
  await make(self, null);
  assert.deepEqual(calls, [{ isDefault: true, role: 'read', expiresAt: now / 1000 + 7 * 86400 }, { isDefault: false, role: 'admin' }]);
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

test('the palette only mounts beside the space line and respects handled shortcuts', () => {
  assert.equal(views.match(/\[:command-palette /g)?.length, 1);
  assert.match(form('[:command-palette '), /:space \?space-repo\s+:branch \?space-branch\s+:data-profile \[\?profile-branch "@profile:tonk"\]/);
  let listener, opened = 0;
  const document = { addEventListener: (_, fn) => { listener = fn; }, removeEventListener: (_, fn) => {
    assert.equal(fn, listener); listener = null;
  } };
  const self = { build() {}, summon() { opened++; }, clear() {} };
  method('command-palette', 'connected', { document })(self);
  for (const event of [{ key: 'K', metaKey: true }, { key: 'p', ctrlKey: true, shiftKey: true },
    { key: 'k', ctrlKey: true, defaultPrevented: true }, { key: 'p', ctrlKey: true }]) {
    listener({ ...event, preventDefault() {} });
  }
  assert.equal(opened, 2);
  method('command-palette', 'disconnected', { document })(self);
  assert.equal(listener, null);
});

test('access questions are inert until confirmed, and publication waits for the space', async () => {
  const calls = [];
  const window = { tonk: { invoke: async (command, record) => calls.push({ command, record }) } };
  const session = { subject: 'did:key:chosen', admin: true, ready: true, links: {load() {}},
    published: async () => true };
  const self = { _session: session, gate: () => '', draw() {}, setAttribute() {}, removeAttribute() {},
    dispatch: (...args) => method('space-access', 'dispatch', {window})(self, ...args) };
  const act = method('space-access', 'act');
  await act(self, 'public');
  assert.equal(session.panel, 'public');
  await act(self, 'close');
  assert.equal(calls.length, 0);
  await act(self, 'public');
  await act(self, 'publish');
  assert.equal(session.public, true);
  assert.equal(calls[0].command, ':space/publish');
  assert.equal(calls[0].record.space, session.subject);
  session.admin = false;
  await act(self, 'unpublish');
  assert.equal(calls.length, 1);
});

test('tool prompts accept scoped links only and never interpolate shell syntax', () => {
  const origin = 'https://tonk.foundation';
  const prompt = method('space-access', 'tool-prompt', {window:{tonk:{context:{origin}}}});
  const link = origin + '/agent?agent=abc#tonk-agent-v2=xyz';
  assert.ok(prompt({}, link).includes(`join --via "${origin}" '${link}'`));
  const short = origin + '/@/abc#tonk-agent-v2=xyz';
  assert.ok(prompt({}, short).includes(short));
  for (const bad of [link.replace(origin,'https://elsewhere.test'), link.split('#')[0], link.replace('abc', "a'bc")]) {
    assert.equal(prompt({}, bad), null);
  }
});

test('a late invitation cannot be copied from a closed row or committed after a space switch', async () => {
  const session = { invitation: async () => { self._session = null; } };
  const self = { _session: session };
  await method('space-access','dispatch')(self, session, 'agent-handoff');
  assert.equal(session.invite, undefined);
});

test('member removal escapes names and lists only downstream members, including indirect invites', () => {
  const directory = method('space-access', 'directory');
  const members = [
    { id: 'a', name: '<Alice>' },
    { id: 'b', name: 'Bob', parent: 'a' },
    { id: 'c', name: '<Carol>', parent: 'b' },
    { id: 'd', name: 'Unrelated', parent: 'd' },
  ];
  const state = { members, agents: [], search: '', links: { esc: value => method('space-links', 'esc')({}, value) } };
  const render = () => directory({ dataset: { name: 'Garden' } }, state, (_, label) => label, text => text);
  const list = render();
  assert.match(list, /data-member-search/);
  assert.match(list, /Unrelated/);
  assert.doesNotMatch(list, /<Alice>|<Carol>/);
  Object.assign(state, { panel: 'remove', target: 'a' });
  const review = render();
  assert.match(review, /&lt;Alice&gt;/);
  assert.match(review, /Bob, &lt;Carol&gt;/);
  assert.doesNotMatch(review, /Unrelated/);
});

test('the account receipt only names visible transfers and dismissal survives rerender', async () => {
  const window = {};
  const document = {querySelector: selector => selector === 'account-settings' ? {dataset:{linked:'true'}} : null};
  const button = {}, text = {};
  const notice = {querySelector: selector => selector === 'p' ? text : button};
  const rows = ['existing','joined','hidden'].map(spaceSubject => ({
    dataset:{spaceSubject},
    querySelector: selector => selector === '.hub-name' ? {textContent:spaceSubject} :
      {api: async () => ({transferred:['joined','hidden','gone']})}
  }));
  const self = {isConnected:true, closest: () => ({querySelector: () => notice}), querySelectorAll: () => rows};
  const transfers = method('hub-collection','transfers',{window, document,
    getComputedStyle: row => ({display: row === rows[2] ? 'none' : 'block'})});
  await transfers(self);
  assert.equal(text.textContent, 'Added to your account · joined');
  assert.equal(notice.hidden,false);
  button.onclick();
  await transfers({...self, _transferKey:null});
  assert.equal(notice.hidden,true);
});

test('a write member may ask for a tool, but a contained validation failure exposes neither copy', async () => {
  let issued = false;
  const window = {tonk: {invoke: async () => { issued = true; }}};
  const session = {subject:'did:key:writer', admin:false, canInvite:true, ready:true,
    invitation: async () => issued ? {status:'ready',link:'unexpected'} : undefined};
  const self = { _session:session, gate: () => '', draw() {}, setAttribute() {}, removeAttribute() {},
    toolPrompt: () => undefined, dispatch: (...args) => method('space-access','dispatch',{window})(self,...args) };
  const act = method('space-access','act');
  await act(self,'tool');
  assert.equal(session.panel,'tool');
  await act(self,'agent-handoff');
  assert.ok(issued);
  assert.equal(session.invite,null);
  assert.equal(session.panel,'tool');
  assert.match(session.message,/try again/);
});

test('only a live receipt for this copied invitation announces a connection', async () => {
  const follow = method('space-access','follow-invite', {window:{tonk:{
    subscribe(_, options) {
      assert.equal(options.with, 'main@chosen');
      return new ReadableStream({start(controller) {
        for (const frame of frames) controller.enqueue(frame);
        controller.close();
      }});
    }
  }}});
  let frames = [[{this:'new'}]];
  const messages = [];
  const session = {subject:'chosen', links:{hub: () => ({receipt: message => messages.push(message)}), load() {}}};
  const self = {_session:session, dataset:{name:'Chosen'}, stopWatching() { self._watch = null; }};
  const watch = async () => {
    const watching = follow(self,session.subject,session.links);
    self._watch.pending.add('new');
    self._watch.pending.add('another');
    self._session = null;
    await watching;
  };
  await watch();
  assert.equal(messages.length,0);
  frames = [[], [{this:'old'}], [{this:'new'}], [{this:'new'}, {this:'another'}]];
  await watch();
  assert.deepEqual(messages,[['agent connected to','Chosen'],['agent connected to','Chosen']]);
});

test('an identical tool refusal is tied to the new command on retry', async () => {
  let run;
  const window = {tonk:{
    invoke: async (_command, _record, options) => { run = options.this; },
    query: async query => {
      assert.ok(run && query.terms.this === run);
      return [{fields:{failed:'check your permissions'}}];
    },
  }};
  const session = {subject:'chosen', invitation:async () => ({mode:'retry',status:'check your permissions'})};
  const dispatch = method('space-access','dispatch',{window,crypto:{randomUUID: () => 'retry'}});
  await assert.rejects(dispatch({_session:session},session,'agent-handoff'),/refused/);
  assert.equal(session.refusal,'check your permissions');
});

test('a public visitor retries a missing repository and reads the confirmed role in place', async () => {
  const timers = [];
  let joined = false;
  const load = method('space-line','load',{setTimeout: cb => timers.push(cb)});
  const self = {
    getAttribute: key => key === 'repo' ? 'chosen' : 'main', isConnected:true,
    api: async path => {
      if (!joined) throw new Error('not mounted yet');
      return path.endsWith('/invite') ? null : [];
    },
    load: () => load(self), upstream() {}, pages() {}, paint() {},
  };
  await load(self);
  assert.equal(method('space-line','role-words')(self),'');
  joined = true;
  await timers.shift()();
  assert.equal(method('space-line','role-words')(self),'read');
  assert.equal(timers.length,0);
});

test('Members retries a delayed scoped join while idle and stops after it appears', async () => {
  const timers = [];
  let pulls = 0;
  const roster = method('space-access', 'roster', {
    document: { activeElement: null },
    window: { tonk: { context: { origin: 'https://tonk.test' } } },
    setTimeout: (run, ms) => timers.push({ run, ms }),
    fetch: async () => ({ ok: ++pulls !== 2 }),
  });
  const session = {
    subject: 'garden', panel: 'people', admin: true,
    query: async fields => !fields.member ? [] : [
      { fields: { member: 'owner', name: 'Owner' } },
      ...(pulls < 5 ? [] : [{ fields: { member: 'guest', name: 'Guest', invitation: 'i' } }]),
    ],
    api: async path => path.endsWith('/invites')
      ? [{ kind: 'scoped', status: 'active', invitation: 'i' }] : [],
  };
  let draws = 0;
  const self = {
    _session: session, dataset: { section: 'members' }, contains: () => false,
    roster: (...args) => roster(self, ...args), draw: () => draws++,
  };
  await self.roster(session);
  assert.equal(session.members.length, 1);
  for (const delay of [3000, 6000, 12000, 24000]) {
    const timer = timers.shift();
    assert.equal(timer?.ms, delay);
    await timer.run();
  }
  assert.equal(session.members.length, 2);
  assert.equal(session.stale, false);
  assert.equal(draws, 1);
  assert.equal(timers.length, 0);

  pulls = 0;
  await self.roster(session);
  session.search = 'owner';
  await timers.shift().run();
  assert.equal(pulls, 1);
  assert.equal(timers.length, 0);
});

// While a request waits, the personal link row reads its status again every
// 100 ms or so. A press that lands during such a read used to do nothing.
test('a press during a personal link status read runs once the read is done', async () => {
  const method = (name) => Function(`return (${methodSource('personal-link', name)})`)();
  const data = { state: 'ready', scope: 'Write', pending: 1, issued: 0, generation: 1, url: 'https://tonk.example/join#x' };
  let answer;
  const reading = new Promise((resolve) => { answer = resolve; });
  const api = async (path) => {
    if (path === '/api/profiles') return { active: 'main' };
    if (path.endsWith('/transact')) return null;
    await reading;
    return [{ fields: { answer: JSON.stringify(data) } }];
  };
  let press;
  const button = (personal) => {
    const element = { dataset: { personal }, click: () => press({ target: element }), focus() {} };
    element.closest = () => element;
    return element;
  };
  const state = { session: { api, account: 'did:key:account', subject: 'did:key:space' }, data };
  const self = {
    addEventListener: (_, handler) => { press = handler; },
    refreshLink() {},
    schedule() {},
    paint() {},
    notice() {},
    querySelector: (selector) => {
      const name = selector.match(/^\[data-personal="(\w+)"\]$/)?.[1];
      return name ? button(name) : button('cancel');
    },
    querySelectorAll: () => [],
    _state: state,
  };
  const before = globalThis.document;
  globalThis.document = { hidden: false };
  try {
    method('connected')(self);
    const read = method('update-link')(self, 'sync');
    button('rotate').click();
    assert.ok(!state.panel, 'the counts being read may change, so nothing is asked yet');
    answer();
    await read;
    assert.equal(state.panel, 'rotate', 'the row asks to confirm the replacement');
  } finally {
    globalThis.document = before;
  }
});
