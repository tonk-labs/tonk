// The side peek: a database row (or any page) beside the current page.

import { h, icon, MOD } from './util.js';
import { navigate, setPeek, state } from './state.js';
import { toast } from './menus.js';
import { mountPage } from './page.js';

let view = null;
let shownId = null;

export function openPeek(id) {
  setPeek(id);
}

export function closePeek() {
  if (state.peekId) setPeek(null);
}

export function peekView() { return view; }

// Show or hide the peek to match the URL.
export async function syncPeek(id) {
  const el = document.getElementById('peek');
  if (!id) {
    view?.destroy();
    view = null;
    shownId = null;
    el.hidden = true;
    el.textContent = '';
    return;
  }
  if (id === shownId) return;
  shownId = id;
  view?.destroy();
  el.textContent = '';
  const scroll = h('div', { class: 'peek-scroll' });
  el.append(
    h('div', { class: 'peek-bar' },
      h('button', { class: 'tb-btn icon-only', title: 'Close (Esc)', onclick: closePeek }, icon('doubleRight')),
      h('button', { class: 'tb-btn icon-only', title: 'Open as full page', onclick: () => navigate(id) }, icon('expand')),
      h('span', { style: { flex: 1 } }),
      h('button', { class: 'tb-btn icon-only', title: 'Copy link', onclick: () => { navigator.clipboard?.writeText(`${location.origin}/${id}`); toast('Copied link'); } }, icon('link'))),
    scroll);
  el.hidden = false;
  view = await mountPage(scroll, id, { peek: true });
}

document.addEventListener('keydown', (e) => {
  if (e.key !== 'Escape' || !state.peekId || e.defaultPrevented) return;
  const ae = document.activeElement;
  if (ae && (ae.isContentEditable || /INPUT|TEXTAREA/.test(ae.tagName))) { ae.blur(); return; }
  if (document.getElementById('layer').children.length) return;
  closePeek();
});

document.addEventListener('mousedown', (e) => {
  const el = document.getElementById('peek');
  if (el.hidden || el.contains(e.target)) return;
  if (e.target.closest('#layer, .t-row, .board-card, .g-card, .list-row, .cal-item, .relation-chip')) return;
  if (document.getElementById('main').contains(e.target)) closePeek();
});

void MOD;
