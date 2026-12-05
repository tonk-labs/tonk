// Popovers, menus, modals and toasts.

import { h, icon, hasIcon } from './util.js';

const layer = () => document.getElementById('layer');
const stack = [];

export function closeAll() {
  while (stack.length) stack[stack.length - 1].close();
}

export function topPopover() {
  return stack[stack.length - 1];
}

export function anyOpen() {
  return stack.length > 0;
}

// Place `el` next to `anchor` (an element, a DOMRect, or {x, y}).
function place(el, anchor, opts) {
  const r = anchor instanceof Element ? anchor.getBoundingClientRect() : anchor;
  const rect = {
    left: r.left ?? r.x, top: r.top ?? r.y,
    right: r.right ?? (r.x + (r.width || 0)), bottom: r.bottom ?? (r.y + (r.height || 0)),
  };
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  const w = el.offsetWidth;
  const hgt = el.offsetHeight;
  let left;
  let top;
  if (opts.side === 'right') {
    left = rect.right + 4;
    top = rect.top - 4;
    if (left + w > vw - 8) left = rect.left - w - 4;
  } else {
    left = opts.align === 'end' ? rect.right - w : rect.left;
    top = opts.above ? rect.top - hgt - 6 : rect.bottom + 6;
    if (!opts.above && top + hgt > vh - 8 && rect.top - hgt - 6 > 8) top = rect.top - hgt - 6;
  }
  left = Math.max(8, Math.min(left, vw - w - 8));
  top = Math.max(8, Math.min(top, vh - hgt - 8));
  el.style.left = `${left}px`;
  el.style.top = `${top}px`;
}

// Open a popover holding `content`. Answers { el, close, reposition }.
export function popover(anchor, content, opts = {}) {
  const backdrop = opts.modal !== false ? h('div', { class: `backdrop ${opts.dim ? 'dim' : ''}` }) : null;
  const el = h('div', { class: `pop ${opts.class || ''}` }, content);
  if (opts.width) el.style.width = `${opts.width}px`;
  // `anchor` is an element, a rect, or a function answering either (looked
  // up again on every reposition, for anchors that get re-rendered).
  const resolve = () => (typeof anchor === 'function' ? anchor() : anchor);
  let lastRect = resolve() instanceof Element ? resolve().getBoundingClientRect() : null;
  const entry = {
    el,
    closed: false,
    close() {
      if (entry.closed) return;
      entry.closed = true;
      const i = stack.indexOf(entry);
      if (i >= 0) stack.splice(i, 1);
      el.remove();
      backdrop?.remove();
      document.removeEventListener('keydown', onKey, true);
      opts.onClose?.();
    },
    // An element anchor can be re-rendered away while the popover is open;
    // fall back to where it last was.
    reposition() {
      const a = resolve();
      if (!a) return;
      if (a instanceof Element && a.isConnected) lastRect = a.getBoundingClientRect();
      place(el, a instanceof Element ? lastRect : a, opts);
    },
  };
  const onKey = (e) => {
    if (stack[stack.length - 1] !== entry) return;
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      entry.close();
    }
  };
  if (backdrop) {
    backdrop.addEventListener('mousedown', (e) => { e.preventDefault(); entry.close(); });
    backdrop.addEventListener('contextmenu', (e) => { e.preventDefault(); entry.close(); });
    layer().append(backdrop);
  }
  layer().append(el);
  stack.push(entry);
  document.addEventListener('keydown', onKey, true);
  entry.reposition();
  return entry;
}

// A menu: items are { label, icon, hint, danger, check, action, submenu,
// keepOpen, disabled } or { section } or { separator }. With `search`,
// a filter input sits on top.
export function menu(anchor, items, opts = {}) {
  let active = -1;
  let query = '';
  const list = h('div', { class: 'menu' });
  const input = opts.search
    ? h('input', { placeholder: opts.placeholder || 'Search…', type: 'text' })
    : null;
  const wrap = h('div', {}, input ? h('div', { class: 'menu-input' }, input) : null, opts.header || null, list, opts.footer || null);
  const pop = popover(anchor, wrap, { ...opts, class: `${opts.class || ''}` });
  pop.el.style.minWidth = `${opts.width || 220}px`;
  let visible = [];
  let subOpen = null;

  const render = () => {
    list.textContent = '';
    visible = [];
    const resolved = typeof items === 'function' ? items(query) : items;
    const filtered = resolved.filter((it) => {
      if (!query || it.section || it.separator) return true;
      const hay = `${it.label || ''} ${it.keywords || ''}`.toLowerCase();
      return query.toLowerCase().split(/\s+/).every((w) => hay.includes(w));
    });
    // Drop sections and separators that have nothing under them.
    const cleaned = [];
    for (let i = 0; i < filtered.length; i++) {
      const it = filtered[i];
      if (it.section || it.separator) {
        const next = filtered.slice(i + 1).find((n) => !n.separator);
        if (!next || next.section) continue;
        if (it.separator && (!cleaned.length || cleaned[cleaned.length - 1].separator)) continue;
      }
      cleaned.push(it);
    }
    for (const it of cleaned) {
      if (it.section) { list.append(h('div', { class: 'menu-section' }, it.section)); continue; }
      if (it.separator) { list.append(h('div', { class: 'menu-sep' })); continue; }
      if (it.element) { list.append(it.element); continue; }
      const idx = visible.length;
      const row = h('div', {
        class: `menu-item ${it.danger ? 'danger' : ''} ${it.disabled ? 'disabled' : ''} ${it.rowClass || ''}`,
        onmouseenter: () => setActive(idx, false),
        onmousedown: (e) => e.preventDefault(),
        onclick: (e) => { e.stopPropagation(); choose(idx); },
      },
      it.thumb ? it.thumb : (it.icon != null ? h('span', { class: 'mi-icon' }, typeof it.icon === 'string' ? (hasIcon(it.icon) ? icon(it.icon) : it.icon) : it.icon) : null),
      it.desc
        ? h('div', { class: 'mi-text' }, h('div', { class: 'mi-label' }, it.label), h('div', { class: 'mi-desc' }, it.desc))
        : h('span', { class: 'mi-label' }, it.label),
      it.hint ? h('span', { class: 'mi-hint' }, it.hint) : null,
      it.check ? h('span', { class: 'mi-check' }, icon('check')) : null,
      it.submenu ? h('span', { class: 'mi-hint' }, icon('chevronRight', 12)) : null);
      visible.push({ it, row });
      list.append(row);
    }
    if (!visible.length) list.append(h('div', { class: 'menu-empty' }, opts.empty || 'No results'));
    setActive(visible.length ? (opts.noInitialActive && !query ? -1 : 0) : -1, false);
    pop.reposition();
  };

  const setActive = (idx, scroll = true) => {
    if (active >= 0 && visible[active]) visible[active].row.classList.remove('active');
    active = idx;
    if (active >= 0 && visible[active]) {
      visible[active].row.classList.add('active');
      if (scroll) visible[active].row.scrollIntoView({ block: 'nearest' });
      const it = visible[active].it;
      if (subOpen && subOpen.item !== it) { subOpen.pop.close(); subOpen = null; }
      if (it.submenu && !scroll && !subOpen) openSub(visible[active]);
    }
  };

  const openSub = ({ it, row }) => {
    const sub = menu(row, typeof it.submenu === 'function' ? it.submenu() : it.submenu, {
      side: 'right', modal: false, search: it.subSearch, width: it.subWidth,
      onChosen: () => pop.close(),
    });
    subOpen = { item: it, pop: sub };
  };

  const choose = (idx) => {
    const v = visible[idx];
    if (!v || v.it.disabled) return;
    if (v.it.submenu) {
      if (!subOpen) openSub(v);
      return;
    }
    if (!v.it.keepOpen) {
      pop.close();
      opts.onChosen?.();
    }
    v.it.action?.(v.it);
    if (v.it.keepOpen) render();
  };

  const onKey = (e) => {
    if (topPopover() !== pop && !(subOpen && topPopover() === subOpen.pop)) return;
    if (subOpen && topPopover() === subOpen.pop) return;
    if (e.key === 'ArrowDown') { e.preventDefault(); setActive(Math.min(visible.length - 1, active + 1)); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); setActive(Math.max(0, active - 1)); }
    else if (e.key === 'Enter') { e.preventDefault(); if (active >= 0) choose(active); }
    else if (e.key === 'ArrowRight' && active >= 0 && visible[active]?.it.submenu) { e.preventDefault(); openSub(visible[active]); }
    else if (e.key === 'Tab') { e.preventDefault(); }
  };
  document.addEventListener('keydown', onKey, true);
  const prevClose = pop.close;
  pop.close = () => {
    document.removeEventListener('keydown', onKey, true);
    subOpen?.pop.close();
    prevClose();
  };
  if (input) {
    input.addEventListener('input', () => { query = input.value; render(); });
    setTimeout(() => input.focus(), 0);
  }
  pop.setQuery = (q) => { query = q; render(); };
  pop.rerender = render;
  pop.count = () => visible.length;
  render();
  return pop;
}

export function modal(content, opts = {}) {
  const backdrop = h('div', { class: 'backdrop dim' });
  const el = h('div', { class: `modal ${opts.class || ''}` }, content);
  const entry = {
    el,
    close() {
      const i = stack.indexOf(entry);
      if (i >= 0) stack.splice(i, 1);
      el.remove();
      backdrop.remove();
      document.removeEventListener('keydown', onKey, true);
      opts.onClose?.();
    },
    reposition() {},
  };
  const onKey = (e) => {
    if (stack[stack.length - 1] !== entry) return;
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); entry.close(); }
  };
  backdrop.addEventListener('mousedown', () => entry.close());
  layer().append(backdrop, el);
  stack.push(entry);
  document.addEventListener('keydown', onKey, true);
  return entry;
}

let toastTimer;
export function toast(message, action) {
  const el = document.getElementById('toast');
  el.textContent = '';
  el.append(h('span', {}, message));
  if (action) el.append(h('button', { onclick: () => { action.run(); el.hidden = true; } }, action.label));
  el.hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { el.hidden = true; }, action ? 6000 : 3000);
}

// A small text prompt in a popover; resolves to the entered text or null.
export function prompt(anchor, { value = '', placeholder = '', button = 'Done', width = 300 } = {}) {
  return new Promise((resolve) => {
    let done = false;
    const input = h('input', { class: 'text-input', value, placeholder });
    const finish = (v) => { if (done) return; done = true; pop.close(); resolve(v); };
    const content = h('div', { style: { padding: '10px', display: 'flex', gap: '8px' } },
      input,
      h('button', { class: 'btn primary small', onclick: () => finish(input.value) }, button));
    const pop = popover(anchor, content, { width, onClose: () => { if (!done) { done = true; resolve(null); } } });
    input.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') { e.preventDefault(); finish(input.value); }
    });
    setTimeout(() => { input.focus(); input.select(); }, 0);
  });
}

export function confirmDialog(message, { confirm = 'Delete', danger = true } = {}) {
  return new Promise((resolve) => {
    let answered = false;
    const m = modal(h('div', { style: { padding: '24px', display: 'flex', flexDirection: 'column', gap: '16px', alignItems: 'center', textAlign: 'center' } },
      h('div', { style: { fontSize: '14px', maxWidth: '300px' } }, message),
      h('div', { style: { display: 'flex', flexDirection: 'column', gap: '8px', width: '260px' } },
        h('button', { class: `btn ${danger ? 'danger' : 'primary'}`, style: { justifyContent: 'center' }, onclick: () => { answered = true; m.close(); resolve(true); } }, confirm),
        h('button', { class: 'btn', style: { justifyContent: 'center' }, onclick: () => { answered = true; m.close(); resolve(false); } }, 'Cancel'))),
    { class: 'confirm', onClose: () => { if (!answered) resolve(false); } });
    m.el.style.width = '320px';
    m.el.style.top = '30vh';
  });
}
