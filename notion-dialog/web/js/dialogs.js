// Search, settings, trash and the move-to picker.

import { call } from './api.js';
import { h, icon, pageIcon, titleOf, relTime, escapeHtml, MOD } from './util.js';
import { state, navigate, refreshSidebar, act, remember } from './state.js';
import { modal, popover, menu, toast, confirmDialog } from './menus.js';

// Search ----------------------------------------------------------------

// With `onPick`, choosing a result hands it over instead of opening it.
export function openSearch(options) {
  const { onPick = null, placeholder = null } = options instanceof Event ? {} : options || {};
  let results = [];
  let active = 0;
  let seq = 0;
  const input = h('input', { placeholder: placeholder || `Search ${state.sidebar?.workspace?.name || 'workspace'}…`, type: 'text' });
  const list = h('div', { class: 'search-results' });
  const m = modal(h('div', { style: { display: 'flex', flexDirection: 'column', height: '100%' } },
    h('div', { class: 'search-input-row' }, icon('search', 18), input),
    list,
    h('div', { class: 'search-foot' },
      h('span', {}, '↑↓ Select'), h('span', {}, '↵ Open'), h('span', {}, `${MOD}↵ Open in side peek`), h('span', {}, 'esc Close'))),
  { class: 'search-modal' });

  const render = () => {
    list.textContent = '';
    if (!results.length) {
      list.append(h('div', { class: 'menu-empty', style: { padding: '24px' } }, input.value ? 'No results' : 'No pages yet'));
      return;
    }
    if (!input.value) list.append(h('div', { class: 'menu-section' }, 'Recent'));
    results.forEach((r, i) => {
      const row = h('div', {
        class: `search-result ${i === active ? 'active' : ''}`,
        onmouseenter: () => { active = i; mark(); },
        onclick: (e) => open(r, e.metaKey || e.ctrlKey),
      },
      h('span', { class: 'sr-icon' }, pageIcon(r, 18)),
      h('div', { class: 'sr-main' },
        h('div', { class: 'sr-title' }, titleOf(r)),
        r.match ? h('div', { class: 'sr-match', html: highlight(r.match, input.value) }) : null,
        r.path ? h('div', { class: 'sr-sub' }, r.path) : null),
      h('span', { class: 'sr-time' }, relTime(r.edited)));
      list.append(row);
    });
  };
  const mark = () => {
    [...list.querySelectorAll('.search-result')].forEach((el, i) => el.classList.toggle('active', i === active));
    list.querySelectorAll('.search-result')[active]?.scrollIntoView({ block: 'nearest' });
  };
  const run = async () => {
    const mine = ++seq;
    const res = await call('search', { query: input.value, limit: 30 }).catch(() => []);
    if (mine !== seq) return;
    results = res;
    results.forEach(remember);
    active = 0;
    render();
  };
  const open = (r, peek) => {
    m.close();
    if (onPick) {
      onPick(r);
      return;
    }
    if (peek) {
      import('./peek.js').then((p) => p.openPeek(r.id));
    } else {
      navigate(r.id);
      if (r.block) setTimeout(() => document.dispatchEvent(new CustomEvent('focus-block', { detail: r.block })), 300);
    }
  };
  input.addEventListener('input', run);
  input.addEventListener('keydown', (e) => {
    if (e.key === 'ArrowDown') { e.preventDefault(); active = Math.min(results.length - 1, active + 1); mark(); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); active = Math.max(0, active - 1); mark(); }
    else if (e.key === 'Enter') { e.preventDefault(); if (results[active]) open(results[active], e.metaKey || e.ctrlKey); }
  });
  setTimeout(() => input.focus(), 0);
  run();
}

function highlight(text, q) {
  const safe = escapeHtml(text);
  if (!q.trim()) return safe;
  const re = new RegExp(escapeHtml(q.trim()).replace(/[.*+?^${}()|[\]\\]/g, '\\$&'), 'ig');
  return safe.replace(re, (m) => `<mark>${m}</mark>`);
}

// Settings --------------------------------------------------------------

export function openSettings(tab = 'general') {
  const nav = h('div', { class: 'settings-nav' });
  const body = h('div', { class: 'settings-body' });
  const tabs = [
    { id: 'general', label: 'General', icon: 'gear' },
    { id: 'appearance', label: 'Appearance', icon: 'eye' },
    { id: 'agents', label: 'Agents and MCP', icon: 'bot' },
  ];
  const show = (id) => {
    nav.textContent = '';
    nav.append(h('div', { class: 'sn-title' }, state.sidebar?.workspace?.name || 'Workspace'));
    for (const t of tabs) nav.append(h('button', { class: t.id === id ? 'on' : '', onclick: () => show(t.id) }, icon(t.icon), t.label));
    body.textContent = '';
    if (id === 'general') general(body);
    if (id === 'appearance') appearance(body);
    if (id === 'agents') agents(body);
  };
  modal(h('div', { style: { display: 'flex', height: '100%', width: '100%' } }, nav, body), { class: 'settings-modal' });
  show(tab);
}

function general(body) {
  const ws = state.sidebar.workspace;
  const name = h('input', { class: 'text-input', value: ws.name });
  name.addEventListener('change', async () => { await act('update_workspace', { name: name.value || 'My Workspace' }); refreshSidebar(); });
  body.append(
    h('h2', {}, 'Workspace'),
    h('div', { class: 'setting' }, h('div', {}, h('div', { class: 's-label' }, 'Name'), h('div', { class: 's-help' }, 'Shown at the top of the sidebar.')), name),
    h('div', { class: 'setting' },
      h('div', {}, h('div', { class: 's-label' }, 'Icon'), h('div', { class: 's-help' }, 'An emoji for the workspace.')),
      h('button', { class: 'btn', onclick: async (e) => {
        const { emojiPicker } = await import('./emoji.js');
        emojiPicker(e.currentTarget, async (em) => { await act('update_workspace', { icon: em }); refreshSidebar(); });
      } }, ws.icon || 'Choose…')),
    h('h2', { style: { marginTop: '32px' } }, 'Storage'),
    h('div', { class: 'setting' }, h('div', {},
      h('div', { class: 's-label' }, 'Dialog database'),
      h('div', { class: 's-help' }, 'Every page, block, property and view is a set of facts in a local dialog-db repository on this machine. The server keeps no other state.'))),
  );
}

function appearance(body) {
  const current = document.documentElement.dataset.theme || 'system';
  const sel = h('select', { class: 'text-input' },
    ...['system', 'light', 'dark'].map((t) => h('option', { value: t, selected: t === current }, t[0].toUpperCase() + t.slice(1))));
  sel.addEventListener('change', () => {
    if (sel.value === 'system') { delete document.documentElement.dataset.theme; localStorage.removeItem('theme'); }
    else { document.documentElement.dataset.theme = sel.value; localStorage.setItem('theme', sel.value); }
  });
  body.append(h('h2', {}, 'Appearance'),
    h('div', { class: 'setting' }, h('div', {}, h('div', { class: 's-label' }, 'Theme'), h('div', { class: 's-help' }, 'Light, dark, or follow the system.')), sel));
}

async function agents(body) {
  const url = `${location.origin}/mcp`;
  const snippet = (text) => h('div', { class: 'code-snippet' },
    h('code', {}, text),
    h('button', { class: 'btn small', onclick: () => { navigator.clipboard?.writeText(text); toast('Copied'); } }, 'Copy'));
  body.append(
    h('h2', {}, 'Agents and MCP'),
    h('p', { style: { fontSize: '14px', color: 'var(--text-2)' } },
      'This workspace is an MCP server. Everything you can do here an agent can do too: the interface calls the same commands, so agents see what you see, and their edits appear here live.'),
    h('div', { class: 'setting', style: { display: 'block' } },
      h('div', { class: 's-label' }, 'Endpoint (streamable HTTP)'), snippet(url)),
    h('div', { class: 'setting', style: { display: 'block' } },
      h('div', { class: 's-label' }, 'Claude Code'), snippet(`claude mcp add --transport http pages ${url}`)),
    h('div', { class: 'setting', style: { display: 'block' } },
      h('div', { class: 's-label' }, 'Other clients (JSON config)'),
      snippet(JSON.stringify({ mcpServers: { pages: { type: 'http', url } } }))),
  );
  try {
    const cmds = await fetch('/api/commands').then((r) => r.json());
    body.append(h('div', { class: 'setting', style: { display: 'block' } },
      h('div', { class: 's-label' }, `Tools (${cmds.length})`),
      h('ul', { class: 'tool-list' }, ...cmds.map((c) => h('li', { title: c.description }, h('code', {}, c.name))))));
  } catch {}
}

// Trash -----------------------------------------------------------------

export function openTrash(anchor) {
  const list = h('div', { style: { overflowY: 'auto', padding: '4px' } });
  const input = h('input', { placeholder: 'Search pages in Trash', type: 'text' });
  const pop = popover(anchor, h('div', { style: { display: 'flex', flexDirection: 'column', maxHeight: '60vh' } },
    h('div', { class: 'menu-input' }, input), list,
    h('div', { class: 'menu-foot', style: { padding: '8px 12px', fontSize: '12px', color: 'var(--text-3)', borderTop: '1px solid var(--divider)' } },
      'Pages in Trash can be restored or deleted forever.')),
  { class: 'trash-pop', side: 'right' });
  let items = [];
  const render = () => {
    list.textContent = '';
    const q = input.value.toLowerCase();
    const shown = items.filter((t) => titleOf(t).toLowerCase().includes(q));
    if (!shown.length) list.append(h('div', { class: 'menu-empty', style: { padding: '16px' } }, 'No pages in Trash'));
    for (const t of shown) {
      list.append(h('div', { class: 'trash-item', onclick: () => { pop.close(); navigate(t.id); } },
        pageIcon(t, 18),
        h('div', { class: 'ti-main' }, h('div', { class: 'ti-title' }, titleOf(t)), t.path ? h('div', { class: 'ti-path' }, t.path) : null),
        h('button', { class: 'ti-act', title: 'Restore', onclick: async (e) => {
          e.stopPropagation();
          await act('restore_page', { id: t.id });
          await refreshSidebar();
          load();
        } }, icon('restore')),
        h('button', { class: 'ti-act', title: 'Delete forever', onclick: async (e) => {
          e.stopPropagation();
          if (!(await confirmDialog(`Delete “${titleOf(t)}” forever? This cannot be undone.`))) return;
          await act('delete_forever', { id: t.id });
          load();
        } }, icon('trash'))));
    }
    pop.reposition();
  };
  const load = async () => { items = await call('list_trash').catch(() => []); render(); };
  input.addEventListener('input', render);
  setTimeout(() => input.focus(), 0);
  load();
}

// Move to ---------------------------------------------------------------

export function movePicker(anchor, node, { onMoved } = {}) {
  const flat = [];
  const walk = (nodes, path) => {
    for (const n of nodes) {
      if (n.id === node.id) continue;
      flat.push({ ...n, path });
      walk(n.children || [], path ? `${path} / ${titleOf(n)}` : titleOf(n));
    }
  };
  walk(state.sidebar.pages, '');
  const target = async (parent) => {
    await act('move_blocks', { ids: [node.id], parent });
    await refreshSidebar();
    toast(`Moved to ${parent === 'workspace' ? 'Private' : titleOf(state.info.get(parent))}`);
    onMoved?.();
  };
  menu(anchor, (q) => [
    { section: 'Move page to' },
    { label: 'Private (top level)', icon: 'home', action: () => target('workspace'), keywords: 'workspace private' },
    ...flat.filter((n) => n.type === 'page' || n.type === 'database').map((n) => ({
      label: titleOf(n), keywords: n.path, thumb: h('span', { class: 'mi-icon' }, pageIcon(n, 16)), desc: q ? n.path || undefined : undefined,
      action: () => target(n.id),
    })),
  ], { search: true, placeholder: 'Move page to…', width: 320 });
}

export function copyLink(node) {
  const url = `${location.origin}/${node.id}`;
  navigator.clipboard?.writeText(url);
  toast('Copied link to clipboard');
}
