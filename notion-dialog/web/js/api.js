// The UI talks to the server only through the command set that MCP
// exposes too: POST /api/<command> with the same arguments.

export const clientId = 'web-' + Math.random().toString(36).slice(2, 10);

export class ApiError extends Error {}

export async function call(command, args = {}) {
  const res = await fetch(`/api/${command}`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', 'x-client': clientId },
    body: JSON.stringify(args),
  });
  if (res.status === 401) document.dispatchEvent(new CustomEvent('signed-out'));
  let body;
  try {
    body = await res.json();
  } catch {
    throw new ApiError(`${command}: ${res.status} ${res.statusText}`);
  }
  if (!res.ok) throw new ApiError(body.error || `${command} failed`);
  return body.result;
}

// The version of each block's text that this tab's edits to it start
// from: heads from get_page, or the version an earlier save answered. ''
// names text written before the server kept versions. A text save names
// it as its base, so the server keeps what others saved since.
const versions = new Map();
// Blocks with text saves sent and not yet answered, and how many.
const inFlight = new Map();

// Whether the block has text not yet sent or not yet answered: a copy of
// it read from the server may lack that text.
export function isBusy(id) {
  return pending.has(id) || inFlight.has(id);
}

// Take the versions of a fresh read of these blocks, unless the block has
// edits of this tab the read may not show.
export function noteVersions(blocks) {
  for (const b of blocks || []) {
    if (typeof b.text === 'string' && !isBusy(b.id)) versions.set(b.id, b.heads ?? '');
    noteVersions(b.children);
  }
}

// Blocks this tab creates with ids of its own: their text starts the
// block's document, so its first version is the one '' names.
function noteCreated(command, args) {
  if (command === 'batch') return args.commands.forEach((c) => noteCreated(c.command, c.args));
  if (command !== 'insert_blocks') return;
  const walk = (blocks) => {
    for (const b of blocks || []) {
      if (b.id && typeof b.text === 'string' && !versions.has(b.id)) versions.set(b.id, '');
      walk(b.children);
    }
  };
  walk(args.blocks);
}

const textSaves = (command, args) =>
  command === 'batch' ? args.commands.flatMap((c) => textSaves(c.command, c.args))
    : command === 'update_block' && typeof args.text === 'string' ? [args] : [];

// The arguments with each text save naming the version it was typed on.
function withBase(command, args) {
  if (command === 'batch') return { ...args, commands: args.commands.map((c) => ({ ...c, args: withBase(c.command, c.args) })) };
  if (command === 'update_block' && typeof args.text === 'string' && versions.has(args.id)) return { ...args, base: versions.get(args.id) };
  return args;
}

// Listeners told when a text save came back merged with others' edits:
// { id, sent, text, heads }, heads being the version of the merged text.
const mergedListeners = new Set();
export function onMerged(fn) {
  mergedListeners.add(fn);
  return () => mergedListeners.delete(fn);
}

// The block now shows the text of `heads`; its next save is typed on that.
export function adoptVersion(id, heads) {
  versions.set(id, heads);
}

// Note the version each text save answered: the text this tab sent. When
// the server merged others' edits into it and this tab has nothing newer
// for the block, offer the merged text.
function settle(command, args, result) {
  if (command === 'batch') return args.commands.forEach((c, i) => settle(c.command, c.args, result?.results?.[i]));
  if (command !== 'update_block' || typeof args.text !== 'string' || !result?.heads) return;
  versions.set(args.id, result.heads);
  const newer = pending.has(args.id) || inFlight.get(args.id) > 1;
  if (typeof result.text === 'string' && result.text !== args.text && result.merged_heads && !newer) {
    for (const fn of mergedListeners) fn({ id: args.id, sent: args.text, text: result.text, heads: result.merged_heads });
  }
}

// Writes go through one queue so they reach the server in the order the
// UI made them (insert a block, then type into it). A text save takes its
// base when it is sent, after the saves before it have answered.
let chain = Promise.resolve();
export function write(command, args = {}) {
  noteCreated(command, args);
  const ids = textSaves(command, args).map((a) => a.id);
  for (const id of ids) inFlight.set(id, (inFlight.get(id) || 0) + 1);
  const p = chain.then(async () => {
    const result = await call(command, withBase(command, args));
    settle(command, args, result);
    return result;
  }).finally(() => {
    for (const id of ids) {
      const n = inFlight.get(id) - 1;
      if (n) inFlight.set(id, n); else inFlight.delete(id);
    }
  });
  chain = p.catch(() => {});
  return p;
}

// Several writes as one undo step.
export function writeAll(cmds) {
  if (cmds.length === 1) return write(cmds[0][0], cmds[0][1]).then((r) => [r]);
  return write('batch', { commands: cmds.map(([command, args]) => ({ command, args })) }).then((r) => r.results);
}

export function newId() {
  const a = 'abcdefghijklmnopqrstuvwxyz';
  const an = a + '0123456789';
  let id = a[Math.floor(Math.random() * a.length)];
  for (let i = 0; i < 11; i++) id += an[Math.floor(Math.random() * an.length)];
  return id;
}

// Change events: { command, origin }. Listeners get every event; most
// ignore ones whose origin is this tab.
const listeners = new Set();
export function onChange(fn) {
  listeners.add(fn);
  return () => listeners.delete(fn);
}

let source;
export function connectEvents(onStatus) {
  if (source) source.close();
  source = new EventSource('/api/events');
  let opened = false;
  source.onopen = () => {
    onStatus?.(true);
    if (opened) for (const fn of listeners) fn({ command: 'reconnect' });
    opened = true;
  };
  source.onerror = () => onStatus?.(false);
  source.onmessage = (e) => {
    let msg;
    try { msg = JSON.parse(e.data); } catch { return; }
    msg.mine = msg.origin === clientId;
    for (const fn of listeners) fn(msg);
  };
}

// Text edits are debounced per block so typing makes one write every few
// hundred milliseconds; flush() sends what is pending (before undo,
// navigation and structural edits).
const pending = new Map();
let timer = null;

export function queueUpdate(command, key, args, delay = 350) {
  const prev = pending.get(key);
  pending.set(key, { command, args: prev && prev.command === command ? { ...prev.args, ...args } : args });
  clearTimeout(timer);
  timer = setTimeout(flush, delay);
}

// Put pending text edits on the write queue now, so a write queued right
// after this lands after them.
export function flushSync() {
  clearTimeout(timer);
  const jobs = [...pending.values()];
  pending.clear();
  return Promise.all(jobs.map((j) => write(j.command, j.args).catch((e) => reportError(e))));
}

export async function flush() {
  await flushSync();
  await chain;
}

let errorHandler = (e) => console.error(e);
export function setErrorHandler(fn) { errorHandler = fn; }
export function reportError(e) { errorHandler(e); }

window.addEventListener('beforeunload', () => {
  for (const j of pending.values()) {
    navigator.sendBeacon?.(`/api/${j.command}`, new Blob([JSON.stringify(withBase(j.command, j.args))], { type: 'application/json' }));
  }
});
