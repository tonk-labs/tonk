import assert from 'node:assert/strict';
import { test } from 'node:test';
import { form, method, views } from './library.mjs';

function attributes(object = {}) {
  const values = new Map();
  return Object.assign(object, {
    setAttribute: (key, value) => values.set(key, value),
    getAttribute: key => values.get(key),
    hasAttribute: key => values.has(key),
    removeAttribute: key => values.delete(key),
  });
}
function fixture(kind) {
  // `dataset.was` is the saved name, as focusing the field records it.
  const name = attributes({ value: 'Ada', defaultValue: 'Ada', dataset: { was: 'Ada' }, focus() {} });
  const error = { textContent: '', hidden: true };
  const submit = { disabled: false };
  const form = attributes({
    elements: { name, description: { value: 'Notes' }, open: { value: 'true' } },
    matches: () => true,
    closest: () => form,
    querySelector: selector => selector.includes('error') ? error : submit,
  });
  const self = attributes({
    isConnected: true,
    querySelector: selector => selector.includes('error') ? error : selector.includes('dialog') ? { close() {} } : form,
    querySelectorAll: () => [submit],
    receipts: [],
    receipt(words) { this.receipts.push(words); },
  });
  let pending;
  self.create = form => { pending = method('space-create', 'create')(self, form); };
  self.profileNameSave = (form, name, was) => { pending = method('account-settings', 'profile-name-save')(self, form, name, was); };
  const event = { target: form, prevented: false, stopped: false,
    preventDefault() { this.prevented = true; }, stopImmediatePropagation() { this.stopped = true; } };
  return { self, form, name, error, submit, event, pending: () => pending,
    run: () => method(kind === 'create' ? 'space-create' : 'account-settings', kind === 'create' ? 'validate' : 'profile-name-submit')(self, event) };
}
function bridge(outcome, { reject = false, ended = false } = {}) {
  let id;
  let calls = 0;
  let cancelled = 0;
  let sent;
  globalThis.window = { tonk: {
    ready: Promise.resolve(),
    subscribe(query) {
      id = query.terms.this;
      let reads = 0;
      return { getReader: () => ({
        read: async () => ended ? { done: true } : { value: reads++ === 0
          ? [{ this: 'urn:uuid:another-request', fields: { status: 'failed', detail: 'Unrelated failure' } }]
          : [{ this: id, fields: outcome }] },
        cancel: async () => { cancelled++; },
      }) };
    },
    invoke: async (command, record, options) => {
      calls++;
      sent = record;
      assert.ok([':space/create', ':profile/rename'].includes(command), command);
      assert.equal(options.this, id, 'subscribe before dispatch with the same request ID');
      if (reject) throw new Error('Transport failed');
    },
    navigate() {},
  } };
  return { calls: () => calls, cancelled: () => cancelled, sent: () => sent };
}

test('Discover submits a remote catalog reference and preserves retry after refusal', async () => {
  const { self, form, error, submit, run, pending } = fixture('create');
  form.elements.template = { value: 'https://example.com/catalog.json#demo' };
  const failed = bridge({ status: 'failed', detail: 'Template could not be read' });
  window.tonk.context = { origin: 'https://tonk.example' };
  run();
  await pending();
  assert.equal(failed.sent().template, 'https://example.com/catalog.json#demo');
  assert.equal(error.textContent, 'Template could not be read');
  assert.equal(form.elements.name.value, 'Ada');
  assert.equal(submit.disabled, false);
  assert.equal(self.hasAttribute('busy'), false);
  const success = bridge({ status: 'created', detail: '/space/new-copy' });
  window.tonk.context = { origin: 'https://tonk.example' };
  let destination;
  window.tonk.navigate = path => { destination = path; };
  run();
  run();
  await pending();
  assert.equal(success.calls(), 1, 'a pending copy ignores a second submit');
  assert.equal(destination, '/space/new-copy');
});

test('unchanged display name is a no-op and a subsequent edit can submit', async () => {
  const f = fixture('rename');
  const b = bridge({ status: 'renamed' });
  f.run();
  assert.equal(f.pending(), undefined);
  assert.ok(f.event.prevented && f.event.stopped);
  f.name.value = 'Grace';
  f.run();
  assert.equal(f.form.getAttribute('aria-busy'), 'true');
  await f.pending();
  assert.equal(b.calls(), 1);
  assert.equal(f.name.dataset.was, 'Grace');
  assert.deepEqual(f.self.receipts, [['changed your name to', 'Grace']]);
  assert.notEqual(f.form.getAttribute('aria-busy'), 'true');
});

test('an empty display name keeps the name you had and says so', () => {
  const f = fixture('rename');
  bridge({ status: 'renamed' });
  f.name.value = '   ';
  f.run();
  assert.equal(f.pending(), undefined);
  assert.equal(f.name.value, 'Ada');
  assert.equal(f.error.textContent, 'Your name can’t be empty.');
  assert.equal(f.name.getAttribute('aria-invalid'), 'true');
});

for (const kind of ['create', 'rename']) {
  for (const failure of ['receipt', 'transport', 'stream']) {
    test(`${kind} recovers from ${failure} failure, preserves input and allows retry`, async () => {
      const f = fixture(kind);
      f.name.value = 'Grace';
      const b = bridge({ status: 'failed', detail: 'Please try again.' }, {
        reject: failure === 'transport', ended: failure === 'stream',
      });
      f.run();
      f.run();
      if (kind === 'create') assert.equal(f.submit.disabled, true);
      await f.pending();
      assert.equal(b.calls(), 1, 'repeat submits are blocked');
      assert.equal(b.cancelled(), 1);
      assert.equal(f.name.value, 'Grace');
      if (kind === 'create') assert.equal(f.submit.disabled, false);
      assert.notEqual(f.form.getAttribute('aria-busy'), 'true');
      assert.ok(f.error.textContent);
      if (failure === 'receipt') assert.equal(f.error.textContent, 'Please try again.');
      const retry = bridge({ status: kind === 'create' ? 'created' : 'renamed', detail: '/space/example' });
      f.run();
      await f.pending();
      assert.equal(retry.calls(), 1);
      assert.equal(f.error.textContent, '');
      if (kind === 'create') assert.equal(retry.sent().description, 'Notes');
    });
  }
}

function duplicateFixture(names = ['Original', 'copy of Original', 'Copy of Original 2']) {
  const f = fixture('create');
  f.self.setAttribute('data-space-duplicate', '');
  f.form.elements.open.value = 'false';
  f.form.elements.copyFrom = { value: 'did:key:source' };
  f.name.maxLength = 100;
  f.name.select = () => {};
  f.form.reset = () => { f.name.value = f.name.defaultValue; };
  f.events = [];
  const sheet = { querySelectorAll: () => names.map(textContent => ({ textContent })) };
  const row = { querySelector: () => ({ textContent: 'Original' }) };
  const hub = {
    receipt: words => f.events.push(['receipt', words]),
    waiting: (_button, word) => { f.events.push(['waiting', word]); return () => f.events.push(['ready']); },
  };
  f.self.closest = selector => selector === '[data-spaces-sheet]' ? sheet : selector === '.hub-row' ? row : hub;
  f.dialog = { show() {}, close: () => f.events.push(['closed']) };
  f.self.querySelector = selector => selector.includes('error') ? f.error : selector.includes('dialog') ? f.dialog : f.form;
  f.self.made = detail => f.events.push(['made', detail]);
  return f;
}

test('duplicate suggests an unused numbered name and clears old validation', () => {
  const f = duplicateFixture();
  f.name.setAttribute('aria-invalid', 'true');
  globalThis.requestAnimationFrame = callback => callback();
  method('space-create', 'open')(f.self);
  assert.equal(f.name.value, 'Copy of Original 3');
  assert.equal(f.name.hasAttribute('aria-invalid'), false);
  const long = duplicateFixture(['Copy of Or', 'Copy of  2']);
  long.name.maxLength = 10;
  method('space-create', 'open')(long.self);
  assert.equal(long.name.value, 'Copy of  3');
  assert.equal(long.name.value.length, 10);
});

test('duplicate rejects empty and existing names before dispatch', () => {
  const f = duplicateFixture();
  for (const name of ['   ', ' COPY OF ORIGINAL 2 ']) {
    f.name.value = name;
    f.run();
    assert.equal(f.pending(), undefined);
    assert.equal(f.name.getAttribute('aria-invalid'), 'true');
    assert.ok(f.error.textContent);
  }
});

test('duplicate preserves a failed name, retries once, and opens the new row without navigation', async () => {
  const f = duplicateFixture();
  f.name.value = ' My copy ';
  const failed = bridge({ status: 'failed', detail: 'Source is still downloading.' });
  f.run();
  f.run();
  await f.pending();
  assert.equal(failed.calls(), 1);
  assert.equal(f.name.value, 'My copy');
  assert.equal(f.error.textContent, 'Source is still downloading.');
  assert.equal(f.self.hasAttribute('busy'), false);
  assert.ok(!f.events.some(event => event[0] === 'closed'));
  const success = bridge({ status: 'created', detail: '/space/did:key:copy' });
  window.tonk.navigate = () => assert.fail('duplicating must keep the hub open');
  f.run();
  f.run();
  await f.pending();
  assert.equal(success.calls(), 1);
  assert.equal(success.sent().open, 'false');
  assert.equal(success.sent()['copy-from'], 'did:key:source');
  assert.equal(success.sent().name, 'My copy');
  assert.equal(success.cancelled(), 1);
  assert.equal(f.error.textContent, '');
  assert.deepEqual(f.events.slice(-4), [
    ['waiting', 'duplicating'], ['closed'],
    ['made', '/space/did:key:copy'], ['ready'],
  ]);
});

test('agent setup keeps focus on its toggle while opening and closing', () => {
  let focus;
  const toggle = attributes({ focus() { focus = 'toggle'; } });
  const controls = { '[data-start-toggle]': toggle };
  const hub = { querySelector: selector => controls[selector] };
  const setup = method('hub-discover', 'start-setup');

  setup(hub, true);
  assert.equal(toggle.getAttribute('aria-expanded'), 'true');
  assert.equal(focus, 'toggle');
  focus = undefined;
  setup(hub, false);
  assert.equal(toggle.getAttribute('aria-expanded'), 'false');
  assert.equal(focus, 'toggle');
  assert.match(views, /:data-start-toggle ""\s+:aria-expanded "false"\s+:aria-controls "agent-setup"/);
  assert.match(form('[:div {:id "agent-setup"'), /^\[:div \{:id "agent-setup" :data-start-sheet ""\}/);
});

test('creation clears the filter and focuses the expanded space without opening Sharing', () => {
  const events = [];
  const search = { value: 'another space' };
  const collection = {
    filter: () => events.push(search.value),
    unfold: (target, open) => events.push(target === row && open),
  };
  const row = {
    closest: () => collection,
    querySelector: selector => ({ focus: () => events.push(selector) }),
    scrollIntoView: () => events.push('visible'),
  };
  const sheet = { querySelector: selector => selector === '[data-space-search]' ? search : row };
  return method('space-create', 'made')({ closest: () => sheet }, '/space/did:key:Library')
    .then(() => assert.deepEqual(events, ['', true, '.hub-toggle', 'visible']));
});

test('the hub counts no space once the last one is gone', () => {
  const count = { textContent: '1' };
  const [sort, search, create] = [{ disabled: false }, { disabled: false }, { disabled: false }];
  const parts = { '[data-space-count]': count, '[data-space-sort]': sort, '[data-space-search]': search };
  const display = attributes({ querySelector: () => null });
  const sheet = attributes({
    dataset: { list: 'ready' },
    querySelector: selector => selector.endsWith('tonk-display') ? display : parts[selector],
    querySelectorAll: () => [create],
  });
  display.setAttribute('data-state', 'empty');
  method('hub-discover', 'list')({ querySelector: () => sheet });
  assert.equal(count.textContent, '0');
  assert.ok(sheet.hasAttribute('data-empty'));
  assert.ok(sort.disabled && search.disabled);
  assert.equal(create.disabled, false, 'a new space can still be made');
});
