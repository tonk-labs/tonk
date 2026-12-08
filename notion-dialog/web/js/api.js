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

// Writes go through one queue so they reach the server in the order the
// UI made them (insert a block, then type into it).
let chain = Promise.resolve();
export function write(command, args = {}) {
  const p = chain.then(() => call(command, args));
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

export function hasPending(key) {
  return pending.has(key);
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
    navigator.sendBeacon?.(`/api/${j.command}`, new Blob([JSON.stringify(j.args)], { type: 'application/json' }));
  }
});
