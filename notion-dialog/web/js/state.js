// Shared app state and navigation.

import { call, write, flush, flushSync, reportError } from './api.js';
import { slug } from './util.js';

export const state = {
  sidebar: null,
  pageId: null,
  peekId: null,
  info: new Map(), // id -> { id, title, icon, type }
  expanded: new Set(load('expanded', [])),
  openToggles: new Set(load('toggles', [])),
};

function load(key, fallback) {
  try { return JSON.parse(localStorage.getItem(key)) ?? fallback; } catch { return fallback; }
}

export function save(key, value) {
  try { localStorage.setItem(key, JSON.stringify(value)); } catch {}
}

export function persistSets() {
  save('expanded', [...state.expanded]);
  save('toggles', [...state.openToggles]);
}

export function remember(item) {
  if (!item?.id) return;
  const prev = state.info.get(item.id) || {};
  state.info.set(item.id, { ...prev, ...Object.fromEntries(Object.entries({ id: item.id, title: item.title ?? item.text, icon: item.icon, type: item.type }).filter(([, v]) => v !== undefined)) });
}

export function rememberTree(nodes) {
  for (const n of nodes || []) {
    remember(n);
    rememberTree(n.children);
  }
}

// Navigation -----------------------------------------------------------

const routeListeners = new Set();
export function onRoute(fn) { routeListeners.add(fn); }

export function parseLocation() {
  const seg = decodeURIComponent(location.pathname.replace(/^\/+/, '').split('/')[0] || '');
  const id = seg ? seg.slice(seg.lastIndexOf('-') + 1) : null;
  const peek = new URLSearchParams(location.search).get('p');
  return { id, peek };
}

// Each history entry records its position, so the topbar can tell whether
// Back or Forward stays inside the app. `histMax` is the furthest entry
// reachable with Forward; it lives in sessionStorage to survive a reload.
let histPos = Number.isInteger(history.state?.pos) ? history.state.pos : 0;
let histMax = Math.max(histPos, Number(sessionStorage.getItem('hist-max')) || 0);
if (!Number.isInteger(history.state?.pos)) history.replaceState({ ...history.state, pos: histPos }, '');

function push(url, caret = null) {
  history.replaceState({ ...history.state, scroll: document.getElementById('scroller').scrollTop, caret }, '');
  histPos += 1;
  histMax = histPos;
  try { sessionStorage.setItem('hist-max', String(histMax)); } catch {}
  history.pushState({ pos: histPos }, '', url);
}

export function canGoBack() { return histPos > 0; }
export function canGoForward() { return histPos < histMax; }

export async function navigate(id, { replace = false, peek = null, block = null, caret = null } = {}) {
  await flush();
  const info = state.info.get(id) || { id };
  const url = `/${slug(info)}${peek ? `?p=${peek}` : ''}${block ? '#' + encodeURIComponent(block) : ''}`;
  if (replace) history.replaceState({ pos: histPos }, '', url);
  else push(url, caret);
  if (id) save('last-page', id);
  emitRoute();
}

export function setPeek(id) {
  const { id: page } = parseLocation();
  const info = state.info.get(page) || { id: page };
  const url = `/${slug(info)}${id ? `?p=${id}` : ''}`;
  push(url);
  emitRoute();
}

export function emitRoute() {
  const loc = parseLocation();
  state.pageId = loc.id;
  state.peekId = loc.peek;
  for (const fn of routeListeners) fn(loc);
  document.dispatchEvent(new CustomEvent('history-changed'));
}

window.addEventListener('popstate', (e) => {
  if (Number.isInteger(e.state?.pos)) histPos = e.state.pos;
  emitRoute();
});

// Sidebar data ------------------------------------------------------------

const sidebarListeners = new Set();
export function onSidebar(fn) { sidebarListeners.add(fn); }

export async function refreshSidebar() {
  try {
    state.sidebar = await call('get_workspace');
    rememberTree(state.sidebar.pages);
    rememberTree(state.sidebar.favorites);
    for (const fn of sidebarListeners) fn(state.sidebar);
  } catch (e) {
    reportError(e);
  }
}

// Find a node in the sidebar tree.
export function findInTree(id, nodes = state.sidebar?.pages || []) {
  for (const n of nodes) {
    if (n.id === id) return n;
    const f = findInTree(id, n.children);
    if (f) return f;
  }
  return null;
}

// Commands that change things, with a toast on failure.
export async function act(command, args) {
  try {
    flushSync();
    return await write(command, args);
  } catch (e) {
    reportError(e);
    throw e;
  }
}
