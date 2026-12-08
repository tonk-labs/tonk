// The left sidebar: workspace, search, favorites, the page tree, trash.

import { h, icon, pageIcon, titleOf, MOD, PAGE_DRAG } from './util.js';
import { state, navigate, refreshSidebar, persistSets, act, onSidebar, remember } from './state.js';
import { menu, popover, prompt, toast } from './menus.js';
import { emojiPicker } from './emoji.js';
import { openSearch, openSettings, openTrash, movePicker, copyLink } from './dialogs.js';
import { signOut } from './members.js';

const el = () => document.getElementById('sidebar');

export function initSidebar() {
  onSidebar(render);
  initResizer();
  document.addEventListener('keydown', (e) => {
    if ((e.metaKey || e.ctrlKey) && e.key === '\\') {
      e.preventDefault();
      toggleSidebar();
    }
  });
  try {
    const w = Number(localStorage.getItem('sidebar-width'));
    if (w) document.documentElement.style.setProperty('--sidebar-width', `${w}px`);
    if (localStorage.getItem('sidebar-collapsed') === '1') document.getElementById('app').classList.add('sidebar-collapsed');
  } catch {}
}

export function toggleSidebar() {
  const app = document.getElementById('app');
  app.classList.toggle('sidebar-collapsed');
  try { localStorage.setItem('sidebar-collapsed', app.classList.contains('sidebar-collapsed') ? '1' : '0'); } catch {}
  document.dispatchEvent(new CustomEvent('sidebar-toggled'));
}

function initResizer() {
  const r = document.getElementById('sidebar-resizer');
  r.addEventListener('mousedown', (e) => {
    e.preventDefault();
    r.classList.add('dragging');
    const left = document.getElementById('sidebar').getBoundingClientRect().left;
    const width = (ev) => Math.max(200, Math.min(480, ev.clientX - left));
    const move = (ev) => {
      const w = width(ev);
      document.documentElement.style.setProperty('--sidebar-width', `${w}px`);
    };
    const up = (ev) => {
      r.classList.remove('dragging');
      window.removeEventListener('mousemove', move);
      window.removeEventListener('mouseup', up);
      try { localStorage.setItem('sidebar-width', String(width(ev))); } catch {}
    };
    window.addEventListener('mousemove', move);
    window.addEventListener('mouseup', up);
  });
}

export async function createPage(parent = null, { open = true, after = null, layout = null } = {}) {
  const args = { title: '' };
  if (parent) args.parent = parent;
  if (after) args.after = after;
  if (layout) args.layout = layout;
  const res = await act('create_page', args);
  if (parent) { state.expanded.add(parent); persistSets(); }
  remember({ id: res.id, title: '', type: 'page', layout });
  await refreshSidebar();
  if (open) await navigate(res.id);
  return res.id;
}

function render(data) {
  const root = el();
  const scrollTop = root.querySelector('.sb-scroll')?.scrollTop || 0;
  root.textContent = '';
  const ws = data.workspace;
  root.append(
    h('div', { class: 'sb-header' },
      h('button', { class: 'sb-workspace', onclick: (e) => workspaceMenu(e.currentTarget) },
        h('span', { class: 'ws-icon' }, ws.icon || ws.name.slice(0, 1).toUpperCase()),
        h('span', { class: 'ws-name' }, ws.name),
        icon('chevronDown', 12)),
      h('button', { class: 'sb-icon-btn sb-collapse', title: `Close sidebar (${MOD}\\)`, onclick: toggleSidebar }, icon('doubleLeft')),
      h('button', { class: 'sb-icon-btn', title: 'New page', onclick: () => createPage() }, icon('compose'))),
    h('div', { class: 'sb-nav' },
      h('button', { class: 'sb-item', onclick: openSearch }, icon('search'), 'Search', h('span', { class: 'kbd' }, `${MOD}K`)),
      h('button', { class: 'sb-item', onclick: () => openSettings('general') }, icon('gear'), 'Settings'),
      h('button', { class: 'sb-item', onclick: () => openSettings('members') }, icon('people'), 'Members'),
      h('button', { class: 'sb-item', onclick: () => openSettings('agents') }, icon('bot'), 'Connect an agent')),
  );
  const scroll = h('div', { class: 'sb-scroll' });
  if (data.favorites.length) {
    scroll.append(section('Favorites', data.favorites, { fav: true }));
  }
  // Drafting tables get their own section wherever they live, so starting
  // one is a click from anywhere; the page tree keeps to documents.
  const tables = [];
  const boards = [];
  const documents = (nodes) => nodes.filter((n) => {
    if (n.layout === 'table') { tables.push(n); return false; }
    if (n.layout === 'board') { boards.push(n); return false; }
    return true;
  }).map((n) => ({ ...n, children: documents(n.children || []) }));
  const pages = documents(data.pages);
  scroll.append(section('Boards', boards, { add: () => createPage(null, { layout: 'board' }), addTitle: 'New board', empty: 'No boards yet' }));
  scroll.append(section('Drafting tables', tables, { add: () => createPage(null, { layout: 'table' }), addTitle: 'New drafting table', empty: 'No drafting tables yet' }));
  scroll.append(section('Private', pages, { add: () => createPage() }));
  root.append(scroll,
    h('div', { class: 'sb-footer' },
      h('button', { class: 'sb-item', onclick: (e) => openTrash(e.currentTarget) }, icon('trash'), 'Trash'),
      h('button', { class: 'sb-item', onclick: () => createPage() }, icon('plus'), 'New page')));
  scroll.scrollTop = scrollTop;
}

function section(title, nodes, { fav = false, add = null, addTitle = 'Add a page', empty = 'No pages yet' } = {}) {
  const box = h('div', { class: 'sb-section' });
  const head = h('div', { class: 'sb-section-title' }, title,
    h('span', { class: 'actions' },
      add ? h('button', { class: 'sb-mini', title: addTitle, onclick: add }, icon('plus', 14)) : null));
  box.append(head);
  const list = h('div', { class: 'tree' });
  if (!nodes.length && !fav) list.append(h('div', { class: 'tree-empty', style: { paddingLeft: '10px' } }, empty));
  for (const n of nodes) list.append(treeNode(n, 0, fav ? 'fav' : 'tree'));
  box.append(list);
  return box;
}

function treeNode(node, depth, scope) {
  const key = `${scope}:${node.id}`;
  const open = state.expanded.has(key);
  const hasKids = node.type !== 'database' && !node.layout;
  const wrap = h('div', { class: 'tree-node' });
  const row = h('div', {
    class: `tree-row ${open ? 'open' : ''} ${state.pageId === node.id ? 'active' : ''}`,
    style: { paddingLeft: `${depth * 12 + 2}px` },
    draggable: 'true',
    dataset: { id: node.id },
    onclick: () => navigate(node.id),
  });
  const chev = h('span', {
    class: 'chev',
    onclick: (e) => {
      e.stopPropagation();
      if (state.expanded.has(key)) state.expanded.delete(key);
      else state.expanded.add(key);
      persistSets();
      refreshFromCache();
    },
  }, icon('chevronRight', 12));
  row.append(
    h('span', { class: 'toggle-slot' }, h('span', { class: 'page-ico' }, pageIcon(node, 16)), hasKids || node.type === 'database' ? chev : null),
    h('span', { class: 'title' }, titleOf(node)),
    h('span', { class: 'row-actions' },
      h('button', { title: 'Delete, duplicate, and more…', onclick: (e) => { e.stopPropagation(); pageMenu(e.currentTarget, node, row); } }, icon('dots', 14)),
      node.type === 'page' && !node.layout
        ? h('button', { title: 'Add a page inside', onclick: (e) => { e.stopPropagation(); createPage(node.id); } }, icon('plus', 14))
        : null),
  );
  row.addEventListener('contextmenu', (e) => { e.preventDefault(); pageMenu({ x: e.clientX, y: e.clientY }, node, row); });
  attachDnD(row, node);
  wrap.append(row);
  if (open) {
    const kids = h('div', { class: 'tree-children' });
    if (node.type === 'database') {
      // Rows are not listed; a database opens to its views.
      kids.append(h('div', { class: 'tree-empty', style: { paddingLeft: `${(depth + 1) * 12 + 30}px` } }, 'Open to see rows'));
    } else if (!node.children?.length) {
      kids.append(h('div', { class: 'tree-empty', style: { paddingLeft: `${(depth + 1) * 12 + 30}px` } }, 'No pages inside'));
    } else {
      for (const c of node.children) kids.append(treeNode(c, depth + 1, scope));
    }
    wrap.append(kids);
  }
  return wrap;
}

function refreshFromCache() {
  if (state.sidebar) render(state.sidebar);
}

export function highlightActive() {
  for (const row of el().querySelectorAll('.tree-row')) {
    row.classList.toggle('active', row.dataset.id === state.pageId);
  }
}

// Expand the tree down to `id` so the active page is visible.
export function revealInTree(breadcrumbs) {
  let changed = false;
  for (const c of breadcrumbs.slice(0, -1)) {
    const key = `tree:${c.id}`;
    if (!state.expanded.has(key)) { state.expanded.add(key); changed = true; }
  }
  if (changed) { persistSets(); refreshFromCache(); }
}

let dragId = null;
function attachDnD(row, node) {
  row.addEventListener('dragstart', (e) => {
    dragId = node.id;
    e.dataTransfer.effectAllowed = 'copyMove';
    e.dataTransfer.setData('text/plain', node.id);
    e.dataTransfer.setData(PAGE_DRAG, node.id);
  });
  row.addEventListener('dragend', () => { dragId = null; clearDrop(); });
  row.addEventListener('dragover', (e) => {
    if (!dragId || dragId === node.id) return;
    e.preventDefault();
    clearDrop();
    const r = row.getBoundingClientRect();
    const y = e.clientY - r.top;
    const zone = y < r.height * 0.25 ? 'before' : y > r.height * 0.75 ? 'after' : 'inside';
    if (zone === 'inside' && node.type === 'database') row.classList.add('drop-after');
    else row.classList.add(`drop-${zone}`);
  });
  row.addEventListener('dragleave', () => row.classList.remove('drop-before', 'drop-after', 'drop-inside'));
  row.addEventListener('drop', async (e) => {
    e.preventDefault();
    const zone = row.classList.contains('drop-before') ? 'before' : row.classList.contains('drop-inside') ? 'inside' : 'after';
    clearDrop();
    const moving = dragId;
    dragId = null;
    if (!moving || moving === node.id) return;
    const parent = zone === 'inside' ? node.id : parentOf(node.id);
    const args = { ids: [moving], parent };
    if (zone === 'before') args.before = node.id;
    if (zone === 'after') args.after = node.id;
    try {
      await act('move_blocks', args);
      if (zone === 'inside') { state.expanded.add(`tree:${node.id}`); persistSets(); }
      await refreshSidebar();
    } catch {}
  });
}

function clearDrop() {
  for (const r of el().querySelectorAll('.drop-before,.drop-after,.drop-inside')) r.classList.remove('drop-before', 'drop-after', 'drop-inside');
}

function parentOf(id, nodes = state.sidebar.pages, parent = 'workspace') {
  for (const n of nodes) {
    if (n.id === id) return parent;
    const p = parentOf(id, n.children || [], n.id);
    if (p) return p;
  }
  return null;
}

export function pageMenu(anchor, node, row) {
  row?.classList.add('menu-open');
  const fav = state.sidebar.favorites.some((f) => f.id === node.id);
  menu(anchor, [
    { label: fav ? 'Remove from Favorites' : 'Add to Favorites', icon: fav ? 'starFill' : 'star', action: async () => { await act('update_page', { id: node.id, favorite: !fav }); refreshSidebar(); } },
    { separator: true },
    { label: 'Copy link', icon: 'link', action: () => copyLink(node) },
    { label: 'Duplicate', icon: 'duplicate', hint: `${MOD}D`, action: async () => { const r = await act('duplicate', { id: node.id }); await refreshSidebar(); navigate(r.id); } },
    { label: 'Rename', icon: 'compose', action: () => rename(row || anchor, node) },
    { label: 'Move to', icon: 'move', hint: `${MOD}⇧P`, action: () => movePicker(row || anchor, node) },
    { label: 'Change icon', icon: 'smile', action: () => emojiPicker(row || anchor, async (e) => { await act('update_page', { id: node.id, icon: e }); refreshSidebar(); }) },
    { separator: true },
    { label: 'Move to Trash', icon: 'trash', danger: true, action: () => trashPage(node) },
  ], { onClose: () => row?.classList.remove('menu-open'), width: 240 });
}

async function rename(anchor, node) {
  const value = await prompt(anchor, { value: titleOf(node) === 'Untitled' ? '' : titleOf(node), placeholder: 'Untitled', button: 'Rename' });
  if (value == null) return;
  await act('update_page', { id: node.id, title: value });
  refreshSidebar();
}

export async function trashPage(node) {
  await act('trash_page', { id: node.id });
  await refreshSidebar();
  toast(`Moved “${titleOf(node)}” to Trash`, { label: 'Undo', run: async () => { await act('restore_page', { id: node.id }); refreshSidebar(); } });
  if (state.pageId === node.id || (state.currentPath || []).some((c) => c.id === node.id)) {
    const first = state.sidebar.pages[0];
    if (first) navigate(first.id);
  }
}

function workspaceMenu(anchor) {
  const ws = state.sidebar.workspace;
  menu(anchor, [
    { section: ws.name },
    { label: 'Rename workspace', icon: 'compose', action: async () => {
      const v = await prompt(anchor, { value: ws.name, button: 'Rename' });
      if (v) { await act('update_workspace', { name: v }); refreshSidebar(); }
    } },
    { label: 'Change workspace icon', icon: 'smile', action: () => emojiPicker(anchor, async (e) => { await act('update_workspace', { icon: e }); refreshSidebar(); }) },
    { separator: true },
    { label: 'Settings', icon: 'gear', action: () => openSettings('general') },
    { label: 'Members', icon: 'people', action: () => openSettings('members') },
    { label: 'Connect an agent', icon: 'bot', action: () => openSettings('agents') },
    { separator: true },
    { label: `Sign out ${state.me?.name || ''}`.trim(), icon: 'x', action: () => signOut() },
  ], { width: 260 });
}

export { popover };
