// Entry point: routing, live updates and global shortcuts.

import { connectEvents, onChange, setErrorHandler, flush, write } from './api.js';
import { mod } from './util.js';
import { state, onRoute, emitRoute, navigate, refreshSidebar, parseLocation, save, canGoBack, canGoForward } from './state.js';
import { toast, anyOpen, closeAll } from './menus.js';
import { initSidebar, highlightActive, revealInTree, createPage } from './sidebar.js';
import { openSearch } from './dialogs.js';
import { mountPage, renderTopbar } from './page.js';
import { syncPeek, peekView } from './peek.js';
import { joinFromLink, whoami, showSignedOut } from './members.js';

let main = null;
let mainId = null;

setErrorHandler((e) => {
  console.error(e);
  toast(String(e?.message || e));
});

async function showPage(id) {
  if (id === mainId && main) return;
  mainId = id;
  main?.destroy();
  main = null;
  const host = document.getElementById('page');
  host.textContent = '';
  document.getElementById('scroller').scrollTop = 0;
  const view = await mountPage(host, id, {
    onLoad: (page, v) => {
      if (mainId !== id) return;
      main = v;
      renderTopbar(page, v);
      if (page) {
        revealInTree(page.breadcrumbs || []);
        save('last-page', page.id);
      }
      highlightActive();
    },
  });
  main = view;
  const entry = history.state;
  if (entry?.caret) view.editor?.focus(entry.caret.id, entry.caret.start, entry.caret.end);
  else if (location.hash.length > 1) view.focusBlock(location.hash.slice(1));
  if (entry?.scroll != null) document.getElementById('scroller').scrollTop = entry.scroll;
}

onRoute(async (loc) => {
  if (!loc.id) {
    const last = (() => { try { return JSON.parse(localStorage.getItem('last-page')); } catch { return null; } })();
    const known = (id) => id && JSON.stringify(state.sidebar?.pages || []).includes(`"${id}"`);
    const target = known(last) ? last : state.sidebar?.pages?.[0]?.id;
    if (target) navigate(target, { replace: true });
    else {
      renderTopbar(null);
      document.getElementById('page').textContent = '';
    }
    return;
  }
  await showPage(loc.id);
  syncPeek(loc.peek);
});

// Live updates from other tabs and from agents over MCP.
let refreshTimer = null;
let agentTimer = null;
onChange((ev) => {
  if (ev.mine) return;
  if (ev.origin === 'mcp') {
    const el = document.getElementById('agent-status');
    if (el) {
      el.hidden = false;
      clearTimeout(agentTimer);
      agentTimer = setTimeout(() => { el.hidden = true; }, 2500);
    }
  }
  // An event names the pages it reached and whether the sidebar could
  // change; one without them could have changed anything.
  if (!pending) pending = { pages: new Set(), tree: false };
  if (Array.isArray(ev.pages) && pending.pages) ev.pages.forEach(id => pending.pages.add(id));
  else pending.pages = null;
  pending.tree ||= ev.tree !== false;
  clearTimeout(refreshTimer);
  refreshTimer = setTimeout(refreshPending, 120);
});

// One refresh at a time: events that arrive during one are gathered and
// refreshed after it, so a burst of edits from others cannot pile up reads.
let pending = null;
let refreshing = false;
async function refreshPending() {
  if (refreshing || !pending) return;
  const { pages, tree } = pending;
  pending = null;
  refreshing = true;
  const shows = (id) => id && (!pages || pages.has(id));
  try {
    await Promise.all([
      tree && refreshSidebar(),
      shows(mainId) && main?.refresh(),
      shows(state.peekId) && peekView()?.refresh(),
    ]);
  } finally {
    refreshing = false;
    if (pending) refreshPending();
  }
}

// The sidebar reads the whole workspace, which is slow on a big one; the
// page does not wait for it.
async function refreshAll() {
  await Promise.all([refreshSidebar(), main?.refresh(), peekView()?.refresh()]);
}

async function undoRedo(kind) {
  await flush();
  try {
    const r = await write(kind);
    if (!(r.undone || r.redone)) toast(kind === 'undo' ? 'Nothing to undo' : 'Nothing to redo');
  } catch (e) {
    toast(String(e.message || e));
  }
  await refreshAll();
}

document.addEventListener('app-undo', () => undoRedo('undo'));
document.addEventListener('focus-block', (e) => main?.focusBlock(e.detail));
document.addEventListener('sidebar-toggled', () => main?.page && renderTopbar(main.page, main));

document.addEventListener('keydown', (e) => {
    if (e.target.closest?.('.revision-view')) return;
  const m = mod(e);
  const k = e.key.toLowerCase();
  // A drafting table has its own undo, shortcuts and text editing. Keys
  // reach it from the canvas or from the page body (tldraw listens there),
  // so leave those to it, apart from opening search.
  const table = document.querySelector('.drafting-table');
  if (table && (table.contains(e.target) || e.target === document.body) && !(m && (k === 'k' || k === 'p'))) return;
  const ae = document.activeElement;
  const nativeField = ae && /INPUT|TEXTAREA|SELECT/.test(ae.tagName);
  if (m && (k === 'k' || k === 'p') && !e.shiftKey) {
    if (k === 'k' && ae?.isContentEditable && !window.getSelection().isCollapsed) return;
    e.preventDefault();
    closeAll();
    openSearch();
    return;
  }
  if (m && k === 'z' && !nativeField && !anyOpen()) {
    e.preventDefault();
    undoRedo(e.shiftKey ? 'redo' : 'undo');
    return;
  }
  if (m && k === 'y' && !nativeField && !anyOpen()) {
    e.preventDefault();
    undoRedo('redo');
    return;
  }
  if (m && e.altKey && k === 'n') { e.preventDefault(); createPage(); return; }
  if (m && e.shiftKey && k === 'l') {
    e.preventDefault();
    const dark = document.documentElement.dataset.theme === 'dark' || (!document.documentElement.dataset.theme && matchMedia('(prefers-color-scheme: dark)').matches);
    document.documentElement.dataset.theme = dark ? 'light' : 'dark';
    localStorage.setItem('theme', dark ? 'light' : 'dark');
    return;
  }
  if (m && e.key === '[') { e.preventDefault(); if (canGoBack()) history.back(); return; }
  if (m && e.key === ']') { e.preventDefault(); if (canGoForward()) history.forward(); }
}, true);

let signedOut = false;
document.addEventListener('signed-out', () => {
  if (signedOut) return;
  signedOut = true;
  showSignedOut('You were signed out. Open a new invite link to continue.');
});

async function start() {
  const joinError = await joinFromLink();
  let me;
  try {
    me = await whoami();
  } catch (e) {
    signedOut = true;
    showSignedOut(null, { title: 'Cannot sign in', help: e.message });
    return;
  }
  if (!me) {
    signedOut = true;
    showSignedOut(joinError);
    return;
  }
  state.me = me;
  if (joinError) toast(joinError);
  initSidebar();
  connectEvents((ok) => document.body.classList.toggle('offline', !ok));
  await refreshSidebar();
  emitRoute();
}

start();
void parseLocation;
