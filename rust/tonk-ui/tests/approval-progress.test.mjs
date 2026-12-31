// WEB-10: approval progress belongs to one audience/callback, including remounts.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const library = readFileSync(new URL('../../tonk-core/assets/library/profile.yaml', import.meta.url), 'utf8');
function method(name) {
  const section = library.split('element!: &account-settings\n')[1];
  const source = section.split(`    ${name}: |\n`)[1].split(/\n    [^ ]|\n[^ ]/)[0];
  return Function(`return (${source.trim()})`)();
}
function attributes(object = {}) {
  const values = new Map();
  return Object.assign(object, {
    setAttribute: (key, value) => values.set(key, value),
    getAttribute: key => values.get(key),
    hasAttribute: key => values.has(key),
    removeAttribute: key => values.delete(key),
  });
}
const request = { audience: 'did:key:test', callback: 'https://example.test/callback?request=1' };
function fixture() {
  const progress = attributes();
  progress.setAttribute('entity', 'state:ceremony');
  const line = { textContent: '', hidden: true };
  const row = { dataset: { of: 'state:ceremony', ceremony: 'authorize-device', ceremonyState: 'done' } };
  // The device task page's own parts, recorded rather than drawn.
  const task = { waiting: false, step: 'ask', error: '' };
  const self = attributes({
    task,
    wait: () => { task.waiting = true; },
    settle: () => { task.waiting = false; },
    linkStep: step => { task.step = step; },
    linkError: text => { task.error = text; },
    request: { ...request },
    linkRequest() { return this.request; },
    querySelector: selector => selector === '[data-ceremony-row]' ? row
      : selector === '[data-ceremony-status]' ? line
      : selector.startsWith('tonk-display') ? progress : null,
    localLinkShow: () => false, viaShow: () => false, agentShow: () => false, text() {}, pane() {}, seat() {},
    context: () => ({ hash: '', path: '/settings/link', search: '' }), connectionsRefresh() {},
  });
  for (const name of ['base58', 'approval-entity', 'ceremony-target', 'link-outcome', 'refresh', 'describe', 'status']) {
    self[name.replace(/-([a-z])/g, (_, letter) => letter.toUpperCase())] = (...args) => method(name)(self, ...args);
  }
  return { self, row, progress, line };
}

test('fresh approval hides an earlier completed or failed ceremony', () => {
  for (const state of ['done', 'failed', 'working', 'pending-ceremony']) {
    const { self, row, line, progress } = fixture();
    row.dataset.ceremonyState = state;
    self.refresh(); self.describe();
    assert.equal(line.hidden, true);
    assert.equal(self.hasAttribute('data-passkey-requested'), false);
    assert.equal(progress.getAttribute('entity'), self.approvalEntity(request));
  }
});

// The device task page answers for its own request; the status line under
// the hub stays quiet.
test('current request reports progress and a fast terminal result without observing pending', () => {
  for (const [state, detail, waiting, step, error] of [
    ['pending-ceremony', '', true, 'ask', ''],
    ['working', '', true, 'ask', ''],
    ['done', '', false, 'ask', ''],
    ['refused', 'refused callback', false, 'ask', /passkey prompt was cancelled/],
    // The mock's #device-failed words; the worker's detail goes to the console.
    ['failed', 'refused callback', false, 'ask', /^Tonk couldn’t reach the device, so nothing was connected\. Check that it’s still waiting, then try again\.$/],
    ['failed', 'request expired', false, 'expired', ''],
    ['failed', 'this handoff requires account did:key:a; the unlocked passkey belongs to did:key:b', false, 'ask', /requires account did:key:a/],
  ]) {
    const { self, row, line } = fixture();
    self.refresh();
    row.dataset = { of: self.ceremonyTarget(), ceremony: 'authorize-device', ceremonyState: state, ceremonyDetail: detail };
    self.describe();
    assert.equal(self.task.waiting, waiting, state);
    assert.equal(self.task.step, step, state);
    if (error) assert.match(self.task.error, error); else assert.equal(self.task.error, '');
    assert.equal(self.getAttribute('data-ceremony-state'), state);
    assert.equal(line.hidden, true);
  }
});

test('switching requests clears old status and ignores delayed results from another tab', () => {
  const { self, row, line } = fixture();
  self.refresh();
  row.dataset.of = self.ceremonyTarget();
  self.describe();
  assert.equal(self.getAttribute('data-ceremony-state'), 'done');
  self.request.callback += '2';
  self.refresh(); self.describe();
  assert.equal(line.hidden, true);
  assert.equal(self.hasAttribute('data-ceremony-state'), false);
});

test('a remounted panel resumes its own approval without another click', () => {
  const first = fixture();
  first.self.refresh();
  const second = fixture();
  second.self.refresh();
  second.row.dataset = { of: first.self.ceremonyTarget(), ceremony: 'authorize-device', ceremonyState: 'working' };
  second.self.describe();
  assert.equal(second.self.task.waiting, true);
  assert.equal(second.self.hasAttribute('data-passkey-requested'), true);
});

test('non-approval ceremonies retain their normal progress row', () => {
  const { self, row, line } = fixture();
  self.request = null;
  self.refresh();
  row.dataset = { of: 'state:ceremony', ceremony: 'delete-account', ceremonyState: 'done' };
  self.describe();
  assert.equal(line.textContent, 'Account deleted.');
});

test('approval entity uses the worker encoding and changes with either request field', () => {
  const { self } = fixture();
  // Shared vector in router/ceremony.rs; UTF-8 JSON array encoded as base58.
  assert.equal(self.approvalEntity(request), 'urn:tonk:approval:q5ieDH7i7UxzSkRNRGzuyDmYp5EvkdFMK3Xbzs7kzj2N354oyxRSb5xCqx2pBRNmmPRTa3UCjAE5Byv');
  assert.notEqual(self.approvalEntity(request), self.approvalEntity({ ...request, audience: 'did:key:other' }));
  assert.notEqual(self.approvalEntity(request), self.approvalEntity({ ...request, callback: request.callback + '2' }));
});

// Before approval there is no request-specific row. That is an expected
// absence, not a malformed ceremony that should expose schema diagnostics.
test('an approval without a ceremony row has a quiet absence fallback', () => {
  const display = library.match(/<tonk-display model="state:ceremony"[^>]*>([\s\S]*?)<\/tonk-display>/);
  assert.ok(display, 'settings contains its ceremony display');
  assert.match(display[1], /<span slot="no-entity" hidden><\/span>/);
});

// The rows observer re-runs describe on every write under the element, so a
// repeated answer must not write the error line again.
test('the device error line is written once for a repeated answer', () => {
  let writes = 0;
  let text = '';
  const error = { hidden: true, focus() {} };
  Object.defineProperty(error, 'textContent', { get: () => text, set: value => { writes += 1; text = value; } });
  const self = { querySelector: selector => selector === '[data-link-error]' ? error : null };
  const linkError = method('link-error');
  linkError(self, 'Tonk couldn’t finish.');
  linkError(self, 'Tonk couldn’t finish.');
  assert.equal(writes, 1);
  assert.equal(error.hidden, false);
  linkError(self, '');
  linkError(self, '');
  assert.equal(writes, 2);
  assert.equal(error.hidden, true);
});

test('agent approval opens the passkey once, and a cancellation permits a retry', (t) => {
  const steps = [], requests = [];
  const cancelled = {hidden: true};
  globalThis.window = {};
  t.after(() => { delete globalThis.window; });
  const self = {
    agentRequest: () => 'one', agentChosen: () => null, agentKeep() {},
    querySelector: selector => selector === '[data-agent-name]' ? {value: 'Test agent'} : cancelled,
    querySelectorAll: () => [{dataset: {key: 'space'}, querySelector: () => ({dataset: {access: 'read'}})}],
    agentStep: step => steps.push(step), agentPhase() {},
    api: (path, body) => { requests.push({path, body}); return Promise.resolve(); },
  };
  method('agent-approve')(self);
  method('agent-approve')(self);
  assert.deepEqual(steps, ['working']);
  assert.deepEqual(requests, [{path: '/api/agent/session', body: {
    name: 'Test agent', request: 'one', spaces: [{key: 'space', access: 'read'}],
  }}]);
  method('agent-ceremony')(self, 'refused', '');
  assert.equal(cancelled.hidden, false);
  method('agent-approve')(self);
  assert.deepEqual(steps, ['working', 'spaces', 'working']);
  assert.equal(requests.length, 2);
});

// The settings observer calls describe again on every childList mutation.
// Even writing identical textContent replaces the text node in a browser.
test('agent progress settles after the passkey and can advance to done', () => {
  const { self, row } = fixture();
  let writes = 0;
  const label = (dataset = {}) => {
    let text = '';
    const node = attributes({ dataset });
    return Object.defineProperty(node, 'textContent', {
      get: () => text,
      set: value => { writes++; text = value; },
    });
  };
  const phases = ['access', 'app'].map(agentPhase => label({ agentPhase }));
  const nodes = {
    '[data-agent-counter]': label(),
    '[data-agent-title]': label(),
    '[data-agent-wait]': label(),
  };
  const query = self.querySelector;
  self.querySelector = selector => selector === '[data-agent-approval]' ? self : nodes[selector] ?? query(selector);
  self.querySelectorAll = selector => selector === '[data-agent-phase]' ? phases : [];
  self.dataset = {};
  self.request = null;
  self._agentAsked = 'one';
  self.agentRequest = () => 'one';
  for (const name of ['agent-step', 'agent-phase', 'agent-ceremony', 'text']) {
    self[name.replace(/-([a-z])/g, (_, letter) => letter.toUpperCase())] = (...args) => method(name)(self, ...args);
  }
  try {
    row.dataset.ceremony = 'authorize-agent';
    for (const [state, detail] of [
      ['working', JSON.stringify({ request: 'one', phase: 'access' })],
      ['done', 'one'],
    ]) {
      row.dataset.ceremonyState = state;
      row.dataset.ceremonyDetail = detail;
      self.describe();
      assert.equal(self.dataset.agentStep, state);
      const before = writes;
      self.describe();
      assert.equal(writes, before, 'rendering the same progress must not trigger the observer again');
    }
  } finally {
    clearInterval(self._agentTick);
  }
});

test('Connect stays busy during approval and restores the selected action on refusal', () => {
  const approve = attributes({ textContent: 'connect to 2 spaces' });
  const back = {};
  const actions = { querySelector: selector => selector === '[data-agent-back]' ? back : approve };
  const nodes = {
    '[data-agent-actions]': actions,
    '[data-agent-counter]': {},
    '[data-agent-approve]': approve,
  };
  const self = {
    dataset: { agentStep: 'spaces' },
    querySelector: selector => selector === '[data-agent-approval]' ? self : nodes[selector],
    querySelectorAll: () => [],
    agentPhase() {},
    agentCount() { approve.textContent = 'connect to 2 spaces'; },
    agentStep: step => method('agent-step')(self, step),
    text: (selector, value) => method('text')(self, selector, value),
    _agentAsked: 'test',
    agentRequest: () => 'test',
    agentKeep() {},
  };
  nodes['[data-agent-cancelled]'] = {};
  self.agentStep('working');
  assert.equal(approve.textContent, 'Connecting…');
  assert.equal(approve.disabled, true);
  assert.equal(approve.getAttribute('aria-busy'), 'true');
  assert.equal(actions.hidden, false);
  assert.equal(back.hidden, true);
  method('agent-ceremony')(self, 'refused', '');
  assert.equal(approve.textContent, 'connect to 2 spaces');
  assert.equal(approve.disabled, false);
  assert.equal(approve.hasAttribute('aria-busy'), false);
  assert.equal(back.hidden, false);
});

// A browser that just signed in swaps its library for the account's, and the
// settings can be drawn anew in the middle of that. The new element used to
// ask from the first step again, with the spaces hidden behind it.
test('the agent approval goes on from its answers when the settings are drawn anew', async () => {
  class Element {
    constructor(tag) { Object.assign(this, { tag, dataset: {}, children: [], parts: {} }); }
    setAttribute(key, value) { this[key] = value; }
    append(...children) { this.children.push(...children.filter(child => child instanceof Element)); }
    replaceChildren() { this.children = []; }
    get all() { return this.children.flatMap(child => [child, ...child.all]); }
    querySelector(selector) {
      assert.equal(selector, 'input:checked');
      return this.all.find(child => child.tag === 'input' && child.checked) ?? null;
    }
    querySelectorAll(selector) {
      if (selector === 'label') return [];
      assert.equal(selector, '[data-key]');
      return this.all.filter(child => child.dataset.key);
    }
  }
  const listed = ['one', 'two'].map(key => ({ key, name: key, synced: true }));
  let spaces = [];
  let agents = [{ key: 'old', name: 'Old' }];
  let request = 'first';
  const draw = async () => {
    const pane = { dataset: { agentStep: 'agent' } };
    const list = new Element('ul');
    const options = Object.assign(new Element('fieldset'), { hidden: true });
    const name = { value: '' };
    const next = { disabled: true };
    const nodes = {
      '[data-agent-approval]': pane, 'ul[data-agent-spaces]': list, '[data-agent-options]': options,
      '[data-agent-name]': name, '[data-agent-next]': next,
    };
    const self = attributes({
      isConnected: true,
      linked: () => true,
      pane() {}, text() {}, agentCount() {}, agentPick() {},
      agentRequest: () => request,
      agentStep: step => { pane.dataset.agentStep = step; },
      api: async () => ({ client_name: 'Claude', agents, spaces }),
      querySelector: selector => nodes[selector] ?? null,
      querySelectorAll: selector => selector === '[data-agent-spaces] [data-key]' ? list.querySelectorAll('[data-key]') : [],
    });
    for (const each of ['agent-show', 'agent-keep', 'agent-kept', 'agent-choices', 'agent-chosen', 'agent-next', 'agent-spaces']) {
      self[each.replace(/-([a-z])/g, (_, letter) => letter.toUpperCase())] = (...args) => method(each)(self, ...args);
    }
    self.agentShow();
    await new Promise(resolve => setImmediate(resolve));
    const pick = (radios, chosen) => { for (const radio of radios) radio.checked = radio === chosen; };
    const inputs = node => node.all.filter(child => child.tag === 'input');
    return {
      self, name,
      step: () => pane.dataset.agentStep,
      agent: () => self.agentChosen(),
      access: key => list.querySelectorAll('[data-key]').find(row => row.dataset.key === key)?.querySelector('input:checked').dataset.access,
      chooseAgent: key => pick(inputs(options), inputs(options).find(input => input.dataset.agentKey === key)),
      chooseAccess: (key, access) => {
        const row = inputs(list.querySelectorAll('[data-key]').find(each => each.dataset.key === key));
        pick(row, row.find(input => input.dataset.access === access));
      },
    };
  };
  const before = [globalThis.document, globalThis.window, globalThis.setTimeout];
  globalThis.document = { createElement: tag => new Element(tag) };
  globalThis.window = {};
  globalThis.setTimeout = () => {};
  try {
    // On to the spaces while the account's list is still empty.
    const first = await draw();
    first.chooseAgent('');
    first.name.value = 'Mine';
    first.self.agentNext();
    assert.equal(first.step(), 'spaces');

    spaces = listed;
    const second = await draw();
    assert.equal(second.step(), 'spaces', 'the step is kept');
    assert.equal(second.agent(), '', 'a new agent stays chosen over the first on offer');
    assert.equal(second.name.value, 'Mine');
    second.chooseAccess('two', 'read');
    second.self.agentKeep();

    // An answer outlives a drawing that lists no spaces.
    spaces = [];
    (await draw()).self.agentKeep();
    spaces = listed;
    const third = await draw();
    assert.equal(third.access('two'), 'read');
    assert.equal(third.access('one'), 'none');

    // An agent no longer on offer is asked for again: going on would give
    // the access to whichever agent is selected in its place.
    third.chooseAgent('old');
    third.self.agentNext();
    for (const [left, selected] of [[[{ key: 'other', name: 'Other' }], 'other'], [[], '']]) {
      agents = left;
      const without = await draw();
      assert.equal(without.agent(), selected);
      assert.equal(without.step(), 'agent');
    }
    agents = [{ key: 'old', name: 'Old' }];
    assert.equal((await draw()).step(), 'spaces', 'and goes on when it is listed again');

    // Another app's request starts from the beginning.
    request = 'second';
    const other = await draw();
    assert.equal(other.step(), 'agent');
    assert.equal(other.agent(), 'old');
    assert.equal(other.name.value, 'Claude');
    assert.equal(other.access('two'), 'none');
  } finally {
    [globalThis.document, globalThis.window, globalThis.setTimeout] = before;
  }
});
