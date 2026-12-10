// A board: notes, text, cards, stamps, sections and HTML frames on a
// pan-and-zoom surface. Every item is HTML laid out by the browser, so text
// fits its box. Items placed relative to another (below it, right of it) are
// positioned here, after measuring; items placed by hand have x and y.
// Frames can be designed in place (frame-editor.js).
//
// mountBoard(el, host) where host provides:
//   call(command, args)   get_board / add_to_board / update_board -> result
//   subscribe(fn)         fn({put, remove} | {resync}) on every change; returns unsubscribe
//   card(id)              -> {title, icon, meta} for a card's target
// and optionally:
//   md: {toHtml(md), fromEl(el)}   inline markdown (default: plain text)
//   frame(item)           -> element rendering a frame's HTML (default: sandboxed iframe)
//   pickCard()            -> id of a corpus item to add as a card, or null
//   open(id)              open a card's target
//   me                    the current member, to tell their stamps apart
//   storageKey            where to remember the view
//   readOnly              a preview: pan and zoom only; show(items, {changed}) sets
//                         what it shows and animates the difference from before

import { icon, el, MOD } from './icons.js';
import { openDesigner, frameSrcdoc } from './frame-editor.js';

const GAP = 24;
const SECTION_INSET = 24;
const SECTION_HEAD = 40;
const MIN_W = 80;
const STAMPS = ['👍', '❤️', '✅', '❓', '⭐', '🔥', '👀', '🎉', '💡', '⚠️', '👏', '🙌'];
const COLORS = ['yellow', 'orange', 'red', 'pink', 'purple', 'blue', 'teal', 'green', 'gray', 'white'];
const DEVICES = { phone: [390, 844], tablet: [834, 1194], desktop: [1280, 800] };
const BLANK = '<!doctype html><html><head><style>*,*::before,*::after{box-sizing:border-box}body{margin:0;min-height:100vh;font:16px/1.5 -apple-system,BlinkMacSystemFont,"Inter",system-ui,sans-serif;color:#1d1d1f;background:#fff;padding:32px}</style></head><body><h1 style="margin:0 0 8px;font-size:28px">Untitled</h1><p style="margin:0;color:#6e6e73">Double-click to edit. Select elements to style them.</p></body></html>';

const plain = {
  toHtml: (md) => (md || '').replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]).replace(/\n/g, '<br>'),
  fromEl: (e) => e.innerText.replace(/\n$/, ''),
};

/** A frame's HTML in an iframe with no scripts and no network. */
function sandboxedFrame(item) {
  return el('iframe', { sandbox: '', srcdoc: frameSrcdoc(item.html), title: item.text || 'Frame', loading: 'lazy' });
}

const newId = () => 'b' + Math.random().toString(36).slice(2, 10);

const deviceOf = (it) => {
  const w = it.w || 1280;
  return w <= 500 ? 'phone' : w <= 1000 ? 'tablet' : 'desktop';
};

export function mountBoard(root, host) {
  const md = host.md || plain;
  const storageKey = host.storageKey || 'board-view';
  const items = new Map();
  const cards = new Map();
  const selected = new Set();
  let view = JSON.parse(localStorage.getItem(storageKey) || 'null') || { x: 80, y: 80, z: 1 };
  let viewBeforeDesign = null; // set while a frame is being designed
  let editing = null;
  let pendingEdit = null;
  let dirty = false;
  let space = false;
  let tool = 'select';
  let designer = null;
  let loaded = false;

  const world = el('div', { class: 'bd-world' });
  // While the view animates, keep the designer's selection box on its element.
  world.addEventListener('transitionend', () => designer?.reposition());
  const marquee = el('div', { class: 'bd-marquee', hidden: true });
  const empty = el('div', { class: 'bd-empty', hidden: true },
    el('div', { class: 'bd-empty-title' }, 'An empty board'),
    el('div', {}, 'Double-click anywhere for a note, or pick a tool below.'));
  const viewport = el('div', { class: 'bd-viewport', tabindex: '0' }, world, marquee);
  const selbar = el('div', { class: 'bd-selbar', hidden: true });
  const dock = el('div', { class: 'bd-dock' });
  const zoomBar = el('div', { class: 'bd-zoombar' });
  const zoomLabel = el('button', { class: 'bd-zoom-label', 'data-tip': 'Zoom to 100% (⇧0)', onclick: () => zoomTo(1) });
  const helpBtn = el('button', { class: 'bd-tool icon bd-help-btn', 'data-tip': 'Keyboard shortcuts (?)', 'aria-label': 'Keyboard shortcuts', onclick: () => toggleHelp() }, icon('help', 18));
  const toast = el('div', { class: 'bd-toast', hidden: true });
  root.classList.add('bd');
  root.classList.toggle('bd-readonly', !!host.readOnly);
  root.replaceChildren(viewport, empty, selbar, dock, zoomBar, helpBtn, toast);

  // ---------------------------------------------------------------- data

  let toastTimer = null;
  function notify(text, kind = 'error') {
    toast.textContent = text;
    toast.className = `bd-toast ${kind}`;
    toast.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => (toast.hidden = true), 4000);
  }

  const call = async (command, args) => {
    try {
      return await host.call(command, args);
    } catch (e) {
      notify(e.message || String(e));
      throw e;
    }
  };
  const update = (updates, remove = []) => call('update_board', { updates, remove });
  const addItems = (specs) => call('add_to_board', { items: specs });

  async function load() {
    const { items: list } = await call('get_board', {});
    items.clear();
    for (const it of list) items.set(it.id, it);
    for (const id of [...selected]) if (!items.has(id)) selected.delete(id);
    loaded = true;
  }

  // A change is {put, remove} items, or {resync} to read the board again
  // (with {cards} to refresh the corpus items cards show as well). The
  // item being edited or designed is left alone until that ends.
  async function apply(change) {
    if (change.resync) {
      await load();
      if (change.cards) cards.clear();
    }
    for (const it of change.put || []) items.set(it.id, it);
    for (const id of change.remove || []) { items.delete(id); selected.delete(id); }
    if (editing || designer) dirty = true;
    else render();
    if (pendingEdit && items.has(pendingEdit)) {
      const id = pendingEdit;
      pendingEdit = null;
      startEdit(id);
    }
  }

  const kids = (parent) => [...items.values()]
    .filter((i) => (i.parent || null) === parent && i.kind !== 'stamp' && (parent === null || items.get(parent)?.kind === 'section'))
    .sort((a, b) => a.order - b.order);
  const stampsOn = (id) => [...items.values()].filter((i) => i.kind === 'stamp' && i.parent === id).sort((a, b) => a.order - b.order);

  // ---------------------------------------------------------------- render

  const nodes = new Map();
  // Text, cards and frames change size as they load or are edited; re-place
  // whatever is placed against them.
  const resized = new ResizeObserver(() => { if (!gesture) { layout(); paintSelection(); } });

  function render() {
    dirty = false;
    resized.disconnect();
    nodes.clear();
    world.replaceChildren(...kids(null).map(renderItem));
    empty.hidden = !loaded || items.size > 0 || !!host.readOnly;
    layout();
    paintSelection();
    for (const n of nodes.values()) resized.observe(n);
  }

  // Where each rendered item is, in board coordinates, with its node.
  function snapshot() {
    const wr = world.getBoundingClientRect();
    const out = new Map();
    for (const [id, n] of nodes) {
      const b = n.getBoundingClientRect();
      out.set(id, {
        x: (b.left - wr.left) / view.z, y: (b.top - wr.top) / view.z,
        // Measured now: a node taken off the page measures nothing.
        w: n.offsetWidth, h: n.offsetHeight,
        node: n, parent: items.get(id)?.parent || null,
      });
    }
    return out;
  }

  // Show `list` in place of what is shown, animating the difference:
  // items that moved glide from where they were, new ones grow in, removed
  // ones fade out where they stood, and `changed` ones pulse.
  function show(list, { changed = [], animate = true } = {}) {
    const before = animate ? snapshot() : new Map();
    const hadAny = before.size > 0;
    items.clear();
    for (const it of list) items.set(it.id, it);
    loaded = true;
    render();
    if (!animate || !hadAny) return;
    const after = snapshot();
    const shift = (id) => {
      const a = before.get(id), b = after.get(id);
      return a && b ? { x: a.x - b.x, y: a.y - b.y } : { x: 0, y: 0 };
    };
    const changedSet = new Set(changed);
    for (const [id, b] of after) {
      const a = before.get(id);
      const n = b.node;
      if (!a) {
        n.animate([{ opacity: 0, transform: 'scale(0.92)' }, { opacity: 1, transform: 'none' }], { duration: 320, easing: 'cubic-bezier(0.2, 0.8, 0.2, 1)' });
        n.classList.add('bd-added');
        continue;
      }
      // Move relative to the new parent, which may itself be moving.
      const own = shift(id), carried = b.parent && before.has(b.parent) ? shift(b.parent) : { x: 0, y: 0 };
      const dx = own.x - carried.x, dy = own.y - carried.y;
      if (Math.abs(dx) > 0.5 || Math.abs(dy) > 0.5) {
        n.animate([{ transform: `translate(${dx}px, ${dy}px)` }, { transform: 'none' }], { duration: 420, easing: 'cubic-bezier(0.2, 0.8, 0.2, 1)' });
      }
      if (changedSet.has(id)) n.classList.add('bd-changed');
    }
    for (const [id, a] of before) {
      if (after.has(id)) continue;
      // What was inside a removed section leaves inside its ghost.
      if (a.parent && before.has(a.parent) && !after.has(a.parent)) continue;
      const ghost = a.node.cloneNode(true);
      ghost.classList.remove('selected', 'editing');
      ghost.classList.add('bd-ghost');
      Object.assign(ghost.style, { left: `${a.x}px`, top: `${a.y}px`, width: `${a.w}px`, height: `${a.h}px` });
      world.append(ghost);
      ghost.animate([{ opacity: 1, transform: 'none' }, { opacity: 0, transform: 'scale(0.9)' }], { duration: 300, easing: 'ease-in', fill: 'forwards' })
        .finished.then(() => ghost.remove());
    }
  }

  function renderItem(it) {
    const node = el('div', {
      class: `bd-item bd-${it.kind}${it.kind === 'note' ? ` bd-c-${it.color || 'yellow'}` : ''}`,
      dataset: { id: it.id },
      style: { width: `${widthOf(it)}px`, zIndex: String(Math.round(it.order)) },
    });
    nodes.set(it.id, node);
    switch (it.kind) {
      case 'note':
      case 'text': {
        const body = el('div', { class: 'bd-body' });
        body.innerHTML = md.toHtml(it.text || '');
        if (!it.text) body.dataset.placeholder = it.kind === 'note' ? 'Write a note' : 'Type something';
        node.append(body);
        if (it.kind === 'note' && it.author_name) node.append(el('div', { class: 'bd-note-author' }, it.author_name));
        break;
      }
      case 'card': {
        const c = cards.get(it.target);
        node.append(el('div', { class: 'bd-card-body' },
          el('span', { class: 'bd-card-icon' }, c?.icon || icon('card', 18)),
          el('div', { class: 'bd-card-main' },
            el('div', { class: 'bd-card-title' }, c ? c.title : c === null ? 'Not found' : el('span', { class: 'bd-skeleton' })),
            c?.meta ? el('div', { class: 'bd-card-meta' }, ...c.meta.split(' · ').map((m) => el('span', { class: 'bd-chip' }, m))) : null),
          host.open ? el('button', { class: 'bd-card-open', 'data-tip': 'Open', 'aria-label': 'Open', onclick: (e) => { e.stopPropagation(); host.open(it.target); } }, icon('open', 15)) : null));
        if (!cards.has(it.target)) loadCard(it.target);
        break;
      }
      case 'section': {
        const head = el('div', { class: 'bd-section-head' });
        head.innerHTML = md.toHtml(it.text || 'Section');
        const count = kids(it.id).length;
        const body = el('div', { class: 'bd-section-body' }, ...kids(it.id).map(renderItem));
        node.append(el('div', { class: 'bd-section-bar' }, head, count ? el('span', { class: 'bd-section-count' }, String(count)) : null), body);
        break;
      }
      case 'frame': {
        const head = el('div', { class: 'bd-frame-head' });
        head.innerHTML = md.toHtml(it.text || 'Frame');
        const frame = (host.frame || sandboxedFrame)(it);
        frame.classList.add('bd-frame-doc');
        Object.assign(frame.style, { width: `${widthOf(it)}px`, height: `${it.h || 800}px` });
        node.append(el('div', { class: 'bd-frame-bar' }, icon(deviceOf(it), 14), head,
          el('button', { class: 'bd-frame-edit', onclick: (e) => { e.stopPropagation(); design(it.id); } }, icon('pen', 13), 'Design')), frame);
        break;
      }
    }
    const stamps = stampsOn(it.id);
    if (stamps.length) {
      const groups = new Map();
      for (const s of stamps) {
        if (!groups.has(s.emoji)) groups.set(s.emoji, []);
        groups.get(s.emoji).push(s);
      }
      node.append(el('div', { class: 'bd-stamps' }, ...[...groups].map(([emoji, list]) => {
        const mine = list.find((s) => s.author && s.author === host.me);
        const names = list.map((s) => (s.author === host.me ? 'you' : s.author_name || 'someone'));
        return el('button', {
          class: `bd-stamp${mine ? ' mine' : ''}`,
          'data-tip': `${names.join(', ')}${mine ? ' · click to remove yours' : ' · click to add yours'}`,
          onpointerdown: (e) => e.stopPropagation(),
          onclick: (e) => { e.stopPropagation(); if (mine) update([], [mine.id]); else addItems([{ stamp: emoji, on: it.id }]); },
        }, el('span', { class: 'bd-stamp-emoji' }, emoji), list.length > 1 ? el('span', { class: 'bd-stamp-n' }, String(list.length)) : null);
      })));
    }
    if (it.kind !== 'stamp') {
      node.append(el('div', { class: 'bd-rs bd-rs-e', dataset: { resize: 'e' } }));
      if (it.kind === 'frame' || it.kind === 'section') node.append(el('div', { class: 'bd-rs bd-rs-se', dataset: { resize: 'se' } }));
    }
    return node;
  }

  const widthOf = (it) => it.w || { note: 240, text: 320, card: 300, section: 640, frame: 1280 }[it.kind] || 240;

  async function loadCard(id) {
    cards.set(id, undefined);
    try {
      cards.set(id, await host.card(id));
    } catch {
      cards.set(id, null);
    }
    if (editing || designer) dirty = true;
    else render();
  }

  // Place every item: sections' contents first (a section grows to hold
  // them), then each container's items, resolving anchors after measuring.
  function layout() {
    layoutIn(null);
    applyView();
  }

  function layoutIn(parent) {
    const list = kids(parent);
    for (const it of list) if (it.kind === 'section') layoutIn(it.id);
    const pos = new Map();
    const size = (id) => {
      const n = nodes.get(id);
      return { w: n.offsetWidth, h: n.offsetHeight };
    };
    // Items anchored to one side of one item stack in order, so each is
    // placed against the one before it.
    const groups = new Map();
    for (const it of list) {
      if (!it.anchor) continue;
      const key = `${it.anchor.to}|${it.anchor.side}`;
      if (!groups.has(key)) groups.set(key, []);
      groups.get(key).push(it);
    }
    // Items placed by hand are where they were put, and nothing moves for
    // them. An item placed against another is pushed down past any other
    // such item it would overlap, so relative placement never stacks one
    // item on another.
    const placed = [];
    const overlaps = (a, b) => a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
    const settle = (it, p) => {
      const s = size(it.id);
      const box = { x: p.x, y: p.y, w: s.w, h: s.h };
      if (it.anchor) {
        for (let moved = true; moved;) {
          moved = false;
          for (const other of placed) {
            if (overlaps(box, other)) { box.y = other.y + other.h + GAP; moved = true; }
          }
        }
      }
      if (it.anchor) placed.push(box);
      pos.set(it.id, { x: box.x, y: box.y });
      return pos.get(it.id);
    };
    const resolving = new Set();
    const place = (it) => {
      if (pos.has(it.id)) return pos.get(it.id);
      let p = { x: it.x ?? 0, y: it.y ?? 0 };
      const target = it.anchor && items.get(it.anchor.to);
      if (target && nodes.has(target.id) && (target.parent || null) === parent && !resolving.has(it.id)) {
        resolving.add(it.id);
        const group = groups.get(`${it.anchor.to}|${it.anchor.side}`);
        const prev = group[group.indexOf(it) - 1] || target;
        const at = place(prev);
        const s = size(prev.id);
        p = it.anchor.side === 'right' ? { x: at.x + s.w + GAP, y: at.y } : { x: at.x, y: at.y + s.h + GAP };
        resolving.delete(it.id);
      }
      return settle(it, p);
    };
    let right = 0, bottom = 0;
    const ordered = [...list.filter((it) => !it.anchor), ...list.filter((it) => it.anchor)];
    for (const it of ordered) place(it);
    for (const it of list) {
      const p = pos.get(it.id);
      const n = nodes.get(it.id);
      n.style.left = `${p.x}px`;
      n.style.top = `${p.y}px`;
      right = Math.max(right, p.x + n.offsetWidth);
      bottom = Math.max(bottom, p.y + n.offsetHeight);
    }
    if (parent) {
      const section = items.get(parent);
      const body = nodes.get(parent).querySelector(':scope > .bd-section-body');
      body.style.width = `${Math.max(widthOf(section), right + SECTION_INSET)}px`;
      body.style.height = `${Math.max((section.h || 280) - SECTION_HEAD, bottom + SECTION_INSET)}px`;
      nodes.get(parent).style.width = '';
    }
  }

  // ---------------------------------------------------------------- view

  function applyView() {
    world.style.transform = `translate(${view.x}px, ${view.y}px) scale(${view.z})`;
    const g = 24 * view.z;
    viewport.style.backgroundSize = `${g}px ${g}px`;
    viewport.style.backgroundPosition = `${view.x}px ${view.y}px`;
    viewport.classList.toggle('far', view.z < 0.4);
    zoomLabel.textContent = `${Math.round(view.z * 100)}%`;
    // The zoomed-in view of a design session is not the board's view.
    if (!viewBeforeDesign) localStorage.setItem(storageKey, JSON.stringify(view));
    placeSelbar();
    designer?.reposition();
  }

  function zoomAt(z, cx, cy) {
    z = Math.min(4, Math.max(0.1, z));
    const r = viewport.getBoundingClientRect();
    const px = cx - r.left, py = cy - r.top;
    view = { x: px - ((px - view.x) / view.z) * z, y: py - ((py - view.y) / view.z) * z, z };
    applyView();
  }

  function zoomTo(z) {
    const r = viewport.getBoundingClientRect();
    zoomAt(z, r.left + r.width / 2, r.top + r.height / 2);
  }

  /** Fit a box in board coordinates into the viewport, leaving `pad` around it. */
  function fitBox(x0, y0, x1, y1, pad = { l: 40, r: 40, t: 40, b: 40 }, max = 1.5) {
    const r = viewport.getBoundingClientRect();
    const w = r.width - pad.l - pad.r, h = r.height - pad.t - pad.b;
    const z = Math.min(max, Math.max(0.1, Math.min(w / (x1 - x0), h / (y1 - y0))));
    view = { z, x: pad.l + (w - (x1 - x0) * z) / 2 - x0 * z, y: pad.t + (h - (y1 - y0) * z) / 2 - y0 * z };
    world.classList.add('animate');
    applyView();
    setTimeout(() => { world.classList.remove('animate'); designer?.reposition(); }, 260);
  }

  /** The bounds of `ns` in board coordinates. */
  function boundsOf(ns) {
    const wr = world.getBoundingClientRect();
    let x0 = Infinity, y0 = Infinity, x1 = -Infinity, y1 = -Infinity;
    for (const n of ns) {
      const b = n.getBoundingClientRect();
      x0 = Math.min(x0, (b.left - wr.left) / view.z); y0 = Math.min(y0, (b.top - wr.top) / view.z);
      x1 = Math.max(x1, (b.right - wr.left) / view.z); y1 = Math.max(y1, (b.bottom - wr.top) / view.z);
    }
    return [x0, y0, x1, y1];
  }

  function fit() {
    const ns = selected.size ? [...selected].map((id) => nodes.get(id)).filter(Boolean) : kids(null).map((it) => nodes.get(it.id)).filter(Boolean);
    if (!ns.length) return;
    fitBox(...boundsOf(ns), { l: 60, r: 60, t: 70, b: 90 });
  }

  /** A point on screen, in board coordinates. */
  function toBoard(cx, cy) {
    const r = viewport.getBoundingClientRect();
    return { x: Math.round((cx - r.left - view.x) / view.z), y: Math.round((cy - r.top - view.y) / view.z) };
  }

  /** The centre of the viewport, in board coordinates. */
  function centre() {
    const r = viewport.getBoundingClientRect();
    return toBoard(r.left + r.width / 2, r.top + r.height / 2);
  }

  // ---------------------------------------------------------------- popovers

  let popover = null;
  function openPopover(anchor, content) {
    closePopover();
    popover = el('div', { class: 'bd-popover' }, content);
    root.append(popover);
    const a = anchor.getBoundingClientRect(), rr = root.getBoundingClientRect();
    const p = popover.getBoundingClientRect();
    const left = Math.min(Math.max(8, a.left - rr.left + a.width / 2 - p.width / 2), rr.width - p.width - 8);
    const below = a.bottom - rr.top + 8;
    // Keep clear of the dock and zoom bar along the bottom.
    const floor = rr.height - (dock.getBoundingClientRect().height + 24);
    const top = below + p.height > floor ? Math.max(8, a.top - rr.top - p.height - 8) : below;
    Object.assign(popover.style, { left: `${left}px`, top: `${top}px` });
    setTimeout(() => document.addEventListener('pointerdown', outside, true));
  }
  function outside(e) {
    if (popover && !popover.contains(e.target)) closePopover();
  }
  function closePopover() {
    popover?.remove();
    popover = null;
    document.removeEventListener('pointerdown', outside, true);
  }

  // ---------------------------------------------------------------- selection

  /** Your stamp `emoji` on item `id`, if you have put one there. */
  function myStamp(id, emoji) {
    if (!host.me) return null;
    for (const it of items.values()) {
      if (it.kind === 'stamp' && it.parent === id && it.emoji === emoji && it.author === host.me) return it;
    }
    return null;
  }

  function paintSelection() {
    for (const [id, n] of nodes) n.classList.toggle('selected', selected.has(id));
    const sel = [...selected].map((id) => items.get(id)).filter(Boolean);
    selbar.hidden = !sel.length || !!designer || !!host.readOnly;
    if (selbar.hidden) { closePopover(); return; }
    const notes = sel.filter((i) => i.kind === 'note');
    const one = sel.length === 1 ? sel[0] : null;
    const btn = (name, tip, onclick, extra = '') => el('button', { class: `bd-tool icon ${extra}`, 'data-tip': tip, 'aria-label': tip, onclick }, icon(name, 17));
    const sep = () => el('span', { class: 'bd-sep' });
    const parts = [];
    if (one?.kind === 'frame') parts.push(el('button', { class: 'bd-btn primary small', onclick: () => design(one.id) }, icon('pen', 14), 'Design'), sep());
    if (one?.kind === 'card' && host.open) parts.push(el('button', { class: 'bd-btn small', onclick: () => host.open(one.target) }, icon('open', 14), 'Open'), sep());
    if (notes.length) {
      const current = notes[0].color || 'yellow';
      parts.push(el('button', {
        class: 'bd-tool icon', 'data-tip': 'Colour', 'aria-label': 'Colour',
        onclick: (e) => openPopover(e.currentTarget, el('div', { class: 'bd-swatches' }, ...COLORS.map((c) => el('button', {
          class: `bd-swatch bd-c-${c}${c === current ? ' on' : ''}`, 'data-tip': c, 'aria-label': c,
          onclick: () => { closePopover(); update(notes.map((n) => ({ id: n.id, color: c }))); },
        })))),
      }, el('span', { class: `bd-swatch-dot bd-c-${current}` })));
    }
    parts.push(el('button', {
      class: 'bd-tool icon', 'data-tip': 'Stamp', 'aria-label': 'Stamp',
      onclick: (e) => openPopover(e.currentTarget, el('div', { class: 'bd-stamp-grid' }, ...STAMPS.map((s) => el('button', {
        class: `bd-stamp-pick ${sel.every((i) => myStamp(i.id, s)) ? 'on' : ''}`, 'aria-label': `Stamp ${s}`,
        onclick: () => {
          closePopover();
          // Like the stamp on an item: yours toggles, and nobody stamps twice.
          const have = sel.map((i) => myStamp(i.id, s));
          if (have.every(Boolean)) update([], have.map((m) => m.id));
          else addItems(sel.filter((_, k) => !have[k]).map((i) => ({ stamp: s, on: i.id })));
        },
      }, s)))),
    }, icon('smile', 17)));
    parts.push(sep(),
      btn('copy', `Duplicate (${MOD}D)`, duplicateSelected),
      btn('front', 'Bring to front', () => update(sel.map((i) => ({ id: i.id, front: true })))),
      btn('trash', 'Delete (⌫)', removeSelected, 'danger'));
    selbar.replaceChildren(...parts);
    placeSelbar();
  }

  // The selection bar floats above what is selected.
  function placeSelbar() {
    if (selbar.hidden) return;
    const ns = [...selected].map((id) => nodes.get(id)).filter(Boolean);
    if (!ns.length) return;
    const rr = root.getBoundingClientRect();
    let x0 = Infinity, y0 = Infinity, x1 = -Infinity, y1 = -Infinity;
    for (const n of ns) {
      const b = n.getBoundingClientRect();
      x0 = Math.min(x0, b.left); y0 = Math.min(y0, b.top); x1 = Math.max(x1, b.right); y1 = Math.max(y1, b.bottom);
    }
    const w = selbar.offsetWidth, h = selbar.offsetHeight;
    const left = Math.min(Math.max(8, (x0 + x1) / 2 - rr.left - w / 2), rr.width - w - 8);
    let top = y0 - rr.top - h - 14;
    if (top < 8) top = Math.min(y1 - rr.top + 14, rr.height - h - 80);
    selbar.style.left = `${left}px`;
    selbar.style.top = `${Math.max(8, top)}px`;
  }

  function select(ids, { toggle = false } = {}) {
    if (!toggle) selected.clear();
    for (const id of ids) {
      if (toggle && selected.has(id)) selected.delete(id);
      else selected.add(id);
    }
    paintSelection();
  }

  function removeSelected() {
    if (!selected.size) return;
    const ids = [...selected];
    selected.clear();
    update([], ids);
  }

  async function duplicateSelected() {
    const specs = [];
    const ids = [];
    for (const id of selected) {
      const it = items.get(id);
      const n = nodes.get(id);
      if (!it || !n) continue;
      const nid = newId();
      ids.push(nid);
      const at = { x: n.offsetLeft + 24, y: n.offsetTop + 24, inside: it.parent || undefined };
      if (it.kind === 'note') specs.push({ id: nid, text: it.text || '', color: it.color, w: it.w, ...at });
      else if (it.kind === 'text') specs.push({ id: nid, kind: 'text', text: it.text || '', w: it.w, ...at });
      else if (it.kind === 'card') specs.push({ id: nid, target: it.target, w: it.w, ...at });
      else if (it.kind === 'frame') specs.push({ id: nid, kind: 'frame', html: it.html || '', text: `${it.text || 'Frame'} copy`, w: it.w, h: it.h, ...at });
      else if (it.kind === 'section') specs.push({ id: nid, section: it.text || 'Section', w: it.w, h: it.h, ...at });
    }
    if (!specs.length) return;
    await addItems(specs);
    select(ids);
  }

  // Arrow keys move what is selected; the move is saved once keys settle.
  let nudgeTimer = null;
  function nudge(dx, dy) {
    for (const id of selected) {
      const n = nodes.get(id);
      if (!n) continue;
      n.style.left = `${n.offsetLeft + dx}px`;
      n.style.top = `${n.offsetTop + dy}px`;
    }
    placeSelbar();
    clearTimeout(nudgeTimer);
    nudgeTimer = setTimeout(() => {
      update([...selected].filter((id) => nodes.has(id)).map((id) => {
        const n = nodes.get(id);
        return { id, x: n.offsetLeft, y: n.offsetTop };
      }));
    }, 350);
  }

  // ---------------------------------------------------------------- editing

  function startEdit(id) {
    const it = items.get(id);
    const n = nodes.get(id);
    if (!it || !n) return;
    const target = n.querySelector('.bd-body, .bd-section-head, .bd-frame-head');
    if (!target) return;
    editing = { id, target, before: it.text || '' };
    n.classList.add('editing');
    target.contentEditable = 'true';
    target.innerText = it.text || '';
    target.focus();
    const range = document.createRange();
    range.selectNodeContents(target);
    range.collapse(false);
    getSelection().removeAllRanges();
    getSelection().addRange(range);
    target.addEventListener('blur', endEdit, { once: true });
  }

  function endEdit(e) {
    if (!editing) return;
    // Esc ends an edit without focusing anything; keep the board's keys working.
    if (!e?.relatedTarget && root.isConnected) setTimeout(() => {
      if (document.activeElement === document.body) viewport.focus({ preventScroll: true });
    });
    const { id, target, before } = editing;
    editing = null;
    target.contentEditable = 'false';
    const text = plain.fromEl(target);
    if (text !== before && items.has(id)) {
      items.get(id).text = text;
      update([{ id, text }]);
    }
    render();
  }

  // ---------------------------------------------------------------- design

  function design(id) {
    const it = items.get(id);
    const n = nodes.get(id);
    if (!it || it.kind !== 'frame' || !n || designer) return;
    if (editing) editing.target.blur();
    closePopover();
    select([]);
    viewBeforeDesign = { ...view };
    const [x0, y0, x1, y1] = boundsOf([n.querySelector('.bd-frame-doc')]);
    fitBox(x0, y0, x1, y1, { l: 280, r: 320, t: 72, b: 32 }, 1);
    designer = openDesigner(root, n, it, {
      save: (html) => update([{ id, html }]),
      wheel: (e, cx, cy) => onWheel(e, cx, cy),
      close: () => {
        designer = null;
        render();
        if (viewBeforeDesign) {
          view = viewBeforeDesign;
          viewBeforeDesign = null;
          world.classList.add('animate');
          applyView();
          setTimeout(() => world.classList.remove('animate'), 260);
        }
        select([id]);
        viewport.focus({ preventScroll: true });
      },
    });
  }

  // ---------------------------------------------------------------- pointer

  let gesture = null;

  function setTool(t) {
    tool = t;
    viewport.dataset.tool = t;
    for (const b of dock.querySelectorAll('[data-tool]')) b.classList.toggle('on', b.dataset.tool === t);
  }

  // The viewport captures the pointer on pointerdown, so the click and
  // double-click that follow are aimed at it, not at what is under the
  // pointer. These find the element by position instead.
  const hitAt = (e) => document.elementFromPoint(e.clientX, e.clientY) || e.target;

  viewport.addEventListener('pointerdown', (e) => {
    if (e.target.closest('[contenteditable="true"]')) return;
    // Buttons on items (Design, Open, stamps) take their own clicks.
    if (e.target.closest('.bd-world button') && !designer && !host.readOnly) return;
    if (!designer && !space && tool === 'select' && e.target.closest('.bd-body a[href]')) return;
    if (editing) editing.target.blur();
    closePopover();
    if (designer) {
      if (e.button === 1 || space) {
        gesture = { kind: 'pan', sx: e.clientX, sy: e.clientY, vx: view.x, vy: view.y };
        try { viewport.setPointerCapture(e.pointerId); } catch { /* synthetic */ }
      } else designer.close();
      e.preventDefault();
      return;
    }
    viewport.focus({ preventScroll: true });
    if (host.readOnly) {
      if (e.button === 0 || e.button === 1) {
        gesture = { kind: 'pan', sx: e.clientX, sy: e.clientY, vx: view.x, vy: view.y };
        viewport.classList.add('grabbing');
        try { viewport.setPointerCapture(e.pointerId); } catch { /* synthetic */ }
      }
      e.preventDefault();
      return;
    }
    const handle = e.target.closest('.bd-rs');
    const node = e.target.closest('.bd-item');
    if (['note', 'text', 'section'].includes(tool) && e.button === 0) {
      const p = toBoard(e.clientX, e.clientY);
      const section = node ? sectionAt(e.clientX, e.clientY, []) : null;
      const at = section ? relativeTo(section, e.clientX, e.clientY) : p;
      const spec = tool === 'note' ? { text: '' } : tool === 'text' ? { kind: 'text', text: '' } : { section: 'Section', w: 640, h: 400 };
      const off = tool === 'section' ? { x: 0, y: 0 } : { x: 20, y: 20 };
      create({ ...spec, x: at.x - off.x, y: at.y - off.y, inside: section || undefined }, tool !== 'section');
      setTool('select');
      e.preventDefault();
      return;
    }
    if (e.button === 1 || space || tool === 'hand') {
      gesture = { kind: 'pan', sx: e.clientX, sy: e.clientY, vx: view.x, vy: view.y };
      viewport.classList.add('grabbing');
    } else if (handle && node) {
      const it = items.get(node.dataset.id);
      gesture = { kind: 'resize', id: it.id, dir: handle.dataset.resize, sx: e.clientX, sy: e.clientY, w: node.offsetWidth, h: it.kind === 'frame' ? it.h || 800 : node.querySelector('.bd-section-body')?.offsetHeight + SECTION_HEAD, node };
    } else if (node) {
      const id = node.dataset.id;
      if (!selected.has(id)) select([id], { toggle: e.shiftKey });
      else if (e.shiftKey) { select([id], { toggle: true }); return; }
      // Drag what is selected, but not an item whose section is also dragged.
      const moving = [...selected].filter((sid) => {
        let p = items.get(sid)?.parent;
        while (p) { if (selected.has(p)) return false; p = items.get(p)?.parent; }
        return nodes.has(sid);
      });
      gesture = {
        kind: 'move', sx: e.clientX, sy: e.clientY, moved: false,
        start: moving.map((sid) => ({ id: sid, node: nodes.get(sid), x: nodes.get(sid).offsetLeft, y: nodes.get(sid).offsetTop })),
      };
    } else {
      if (!e.shiftKey) select([]);
      gesture = { kind: 'marquee', sx: e.clientX, sy: e.clientY };
    }
    try { viewport.setPointerCapture(e.pointerId); } catch { /* a synthetic pointer */ }
    e.preventDefault();
  });

  viewport.addEventListener('pointermove', (e) => {
    if (!gesture) return;
    const dx = e.clientX - gesture.sx, dy = e.clientY - gesture.sy;
    if (gesture.kind === 'pan') {
      view.x = gesture.vx + dx; view.y = gesture.vy + dy;
      applyView();
    } else if (gesture.kind === 'move') {
      if (!gesture.moved && Math.hypot(dx, dy) < 3) return;
      gesture.moved = true;
      selbar.classList.add('away');
      for (const s of gesture.start) {
        s.node.style.left = `${s.x + dx / view.z}px`;
        s.node.style.top = `${s.y + dy / view.z}px`;
        s.node.classList.add('dragging');
      }
      const drop = sectionAt(e.clientX, e.clientY, gesture.start.map((s) => s.id));
      for (const n of world.querySelectorAll('.bd-section.drop')) n.classList.remove('drop');
      if (drop) nodes.get(drop).classList.add('drop');
    } else if (gesture.kind === 'resize') {
      selbar.classList.add('away');
      const w = Math.max(MIN_W, Math.round(gesture.w + dx / view.z));
      gesture.node.style.width = `${w}px`;
      gesture.w1 = w;
      if (gesture.dir === 'se') gesture.h1 = Math.max(120, Math.round(gesture.h + dy / view.z));
      const frame = gesture.node.querySelector('.bd-frame-doc');
      if (frame) { frame.style.width = `${w}px`; if (gesture.h1) frame.style.height = `${gesture.h1}px`; }
      const body = gesture.node.querySelector(':scope > .bd-section-body');
      if (body) { body.style.width = `${w}px`; if (gesture.h1) body.style.height = `${gesture.h1 - SECTION_HEAD}px`; }
    } else if (gesture.kind === 'marquee') {
      const r = viewport.getBoundingClientRect();
      Object.assign(marquee.style, {
        left: `${Math.min(e.clientX, gesture.sx) - r.left}px`, top: `${Math.min(e.clientY, gesture.sy) - r.top}px`,
        width: `${Math.abs(dx)}px`, height: `${Math.abs(dy)}px`,
      });
      marquee.hidden = false;
      const box = marquee.getBoundingClientRect();
      const hit = [...nodes].filter(([, n]) => {
        const b = n.getBoundingClientRect();
        return b.left >= box.left && b.right <= box.right && b.top >= box.top && b.bottom <= box.bottom;
      }).map(([id]) => id);
      select(hit, { toggle: false });
    }
  });

  viewport.addEventListener('pointerup', (e) => {
    const g = gesture;
    gesture = null;
    marquee.hidden = true;
    viewport.classList.remove('grabbing');
    selbar.classList.remove('away');
    if (!g) return;
    if (g.kind === 'move' && g.moved) {
      for (const n of world.querySelectorAll('.bd-section.drop')) n.classList.remove('drop');
      const drop = sectionAt(e.clientX, e.clientY, g.start.map((s) => s.id));
      const into = drop ? nodes.get(drop).querySelector(':scope > .bd-section-body') : world;
      const base = into.getBoundingClientRect();
      update(g.start.map((s) => {
        const b = s.node.getBoundingClientRect();
        return { id: s.id, parent: drop || null, x: Math.round((b.left - base.left) / view.z), y: Math.round((b.top - base.top) / view.z) };
      }));
    } else if (g.kind === 'resize' && g.w1) {
      const up = { id: g.id, w: g.w1 };
      if (g.h1) up.h = g.h1;
      update([up]);
    }
    placeSelbar();
  });

  /** The innermost section under the pointer that is not being dragged. */
  function sectionAt(cx, cy, dragged) {
    for (const hit of document.elementsFromPoint(cx, cy)) {
      if (dragged.some((id) => nodes.get(id)?.contains(hit))) continue;
      const s = hit.closest?.('.bd-section');
      if (!s || !world.contains(s)) continue;
      const id = s.dataset.id;
      let p = id, inside = false;
      while (p) { if (dragged.includes(p)) { inside = true; break; } p = items.get(p)?.parent; }
      if (!inside) return id;
    }
    return null;
  }

  /** A screen point in the coordinates of section `id`'s contents. */
  function relativeTo(id, cx, cy) {
    const b = nodes.get(id).querySelector(':scope > .bd-section-body').getBoundingClientRect();
    return { x: Math.round((cx - b.left) / view.z), y: Math.round((cy - b.top) / view.z) };
  }

  viewport.addEventListener('click', (e) => {
    const mention = e.target.closest('.bd-body a[data-page][href]');
    if (mention && host.open && !e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey) {
      e.preventDefault();
      host.open(mention.dataset.page);
    }
  });

  viewport.addEventListener('dblclick', (e) => {
    if (designer || host.readOnly) return;
    const hit = hitAt(e);
    if (hit.closest('button, .bd-body a[href]')) return;
    const node = hit.closest('.bd-item');
    if (!node) {
      const p = toBoard(e.clientX, e.clientY);
      create({ text: '', x: p.x - 20, y: p.y - 20 });
      return;
    }
    const it = items.get(node.dataset.id);
    if (it.kind === 'card') host.open?.(it.target);
    else if (it.kind === 'frame' && !hit.closest('.bd-frame-bar')) design(it.id);
    else if (it.kind === 'section' && !hit.closest('.bd-section-head')) {
      const at = relativeTo(it.id, e.clientX, e.clientY);
      create({ text: '', x: at.x - 20, y: at.y - 20, inside: it.id });
    } else if (it.kind === 'note' || it.kind === 'text' || hit.closest('.bd-section-head, .bd-frame-head')) startEdit(it.id);
  });

  function onWheel(e, cx, cy) {
    if (e.ctrlKey || e.metaKey) zoomAt(view.z * Math.exp(-e.deltaY * 0.01), cx, cy);
    else { view.x -= e.deltaX; view.y -= e.deltaY; applyView(); }
  }
  viewport.addEventListener('wheel', (e) => {
    if (e.target.closest('[contenteditable="true"]')) return;
    e.preventDefault();
    onWheel(e, e.clientX, e.clientY);
  }, { passive: false });

  viewport.addEventListener('keydown', (e) => {
    if (designer || (e.key === 'Enter' && e.target.closest('.bd-body a[href]'))) return;
    if (host.readOnly) {
      const mod = e.metaKey || e.ctrlKey;
      if (mod && (e.key === '=' || e.key === '+')) { e.preventDefault(); zoomTo(view.z * 1.25); }
      else if (mod && e.key === '-') { e.preventDefault(); zoomTo(view.z / 1.25); }
      else if (e.shiftKey && e.code === 'Digit1') { e.preventDefault(); fit(); }
      return;
    }
    if (editing) {
      if (e.key === 'Escape') editing.target.blur();
      return;
    }
    const mod = e.metaKey || e.ctrlKey;
    const k = e.key;
    if (k === ' ') { space = true; viewport.classList.add('panning'); e.preventDefault(); }
    else if (k === 'Backspace' || k === 'Delete') { e.preventDefault(); removeSelected(); }
    else if (k === 'Escape') { if (tool !== 'select') setTool('select'); else select([]); closePopover(); helpPanel.hidden = true; }
    else if (k === 'Enter' && selected.size === 1) {
      e.preventDefault();
      const id = [...selected][0];
      if (items.get(id)?.kind === 'frame') design(id); else startEdit(id);
    }
    else if (mod && k.toLowerCase() === 'a') { e.preventDefault(); select([...nodes.keys()]); }
    else if (mod && k.toLowerCase() === 'd') { e.preventDefault(); duplicateSelected(); }
    else if (mod && (k === '=' || k === '+')) { e.preventDefault(); zoomTo(view.z * 1.25); }
    else if (mod && k === '-') { e.preventDefault(); zoomTo(view.z / 1.25); }
    else if (e.shiftKey && (k === '!' || e.code === 'Digit1')) { e.preventDefault(); fit(); }
    else if (e.shiftKey && (k === ')' || e.code === 'Digit0')) { e.preventDefault(); zoomTo(1); }
    else if (k.startsWith('Arrow') && selected.size) {
      e.preventDefault();
      const d = e.shiftKey ? 10 : 1;
      nudge(k === 'ArrowLeft' ? -d : k === 'ArrowRight' ? d : 0, k === 'ArrowUp' ? -d : k === 'ArrowDown' ? d : 0);
    }
    else if (!mod && !e.altKey) {
      const t = { v: 'select', h: 'hand', n: 'note', t: 'text', s: 'section' }[k.toLowerCase()];
      if (t) setTool(t);
      else if (k.toLowerCase() === 'c' && host.pickCard) addCard();
      else if (k.toLowerCase() === 'f') framePicker(dock.querySelector('[data-frame]'));
      else if (k === '?') toggleHelp();
    }
  });
  // Buttons around the board (selection bar, popovers, dock) take focus,
  // or drop it to the page when they close; give it back to the board so
  // its keys keep working, unless the click started something with its
  // own focus (an edit, the designer, a dialog).
  root.addEventListener('click', (e) => {
    if (!e.target.closest('.bd-selbar, .bd-popover, .bd-dock, .bd-zoombar, .bd-help-btn')) return;
    setTimeout(() => {
      const ae = document.activeElement;
      if (editing || designer || host.readOnly) return;
      if (ae === document.body || (root.contains(ae) && !ae.matches('input, textarea, select, [contenteditable="true"]'))) {
        viewport.focus({ preventScroll: true });
      }
    });
  });
    viewport.addEventListener('keyup', (e) => {
    if (e.key === ' ') { space = false; viewport.classList.remove('panning'); }
  });

  // ---------------------------------------------------------------- toolbar

  async function create(spec, edit = true) {
    const id = newId();
    if (spec.x === undefined) {
      const c = centre();
      Object.assign(spec, { x: c.x - 120, y: c.y - 40 });
    }
    if (edit) pendingEdit = id;
    await addItems([{ id, ...spec }]);
    select([id]);
  }

  async function addCard() {
    const id = await host.pickCard();
    if (id) create({ target: id }, false);
  }

  function framePicker(anchor) {
    openPopover(anchor, el('div', { class: 'bd-menu' },
      el('div', { class: 'bd-menu-title' }, 'New frame'),
      ...Object.entries(DEVICES).map(([name, [w, h]]) => el('button', {
        class: 'bd-menu-item',
        onclick: async () => {
          closePopover();
          const id = newId();
          const c = centre();
          await addItems([{ id, kind: 'frame', html: BLANK, text: name[0].toUpperCase() + name.slice(1), w, h, x: Math.round(c.x - w / 2), y: Math.round(c.y - h / 2) }]);
          // The board shows the new frame once it has read it back.
          await apply({ resync: true });
          design(id);
        },
      }, icon(name, 16), el('span', {}, name[0].toUpperCase() + name.slice(1)), el('span', { class: 'bd-menu-hint' }, `${w} × ${h}`)))));
  }

  const toolBtn = (t, name, label, key) => el('button', {
    class: 'bd-tool icon', dataset: { tool: t }, 'data-tip': `${label} (${key})`, 'aria-label': label,
    onclick: () => setTool(tool === t && t !== 'select' ? 'select' : t),
  }, icon(name, 19));

  dock.append(
    toolBtn('select', 'pointer', 'Select', 'V'),
    toolBtn('hand', 'hand', 'Hand', 'H'),
    el('span', { class: 'bd-sep' }),
    toolBtn('note', 'note', 'Note', 'N'),
    toolBtn('text', 'text', 'Text', 'T'),
    toolBtn('section', 'section', 'Section', 'S'),
    host.pickCard ? el('button', { class: 'bd-tool icon', 'data-tip': 'Card from the workspace (C)', 'aria-label': 'Card', onclick: addCard }, icon('card', 19)) : null,
    el('button', { class: 'bd-tool icon', dataset: { frame: '' }, 'data-tip': 'Frame to design (F)', 'aria-label': 'Frame', onclick: (e) => framePicker(e.currentTarget) }, icon('frame', 19)),
  );
  zoomBar.append(
    el('button', { class: 'bd-tool icon', 'data-tip': `Zoom out (${MOD}−)`, 'aria-label': 'Zoom out', onclick: () => zoomTo(view.z / 1.25) }, icon('minus', 16)),
    zoomLabel,
    el('button', { class: 'bd-tool icon', 'data-tip': `Zoom in (${MOD}+)`, 'aria-label': 'Zoom in', onclick: () => zoomTo(view.z * 1.25) }, icon('plus', 16)),
    el('span', { class: 'bd-sep' }),
    el('button', { class: 'bd-tool icon', 'data-tip': 'Fit (⇧1)', 'aria-label': 'Fit', onclick: fit }, icon('fit', 16)),
  );
  setTool('select');

  const SHORTCUTS = [
    ['Select / Hand', 'V / H'], ['Note, Text, Section', 'N  T  S'], ['Card / Frame', 'C / F'],
    ['New note', 'Double-click'], ['Edit / Design', 'Enter'], ['Duplicate', `${MOD}D`], ['Select all', `${MOD}A`],
    ['Nudge', '← ↑ → ↓  (⇧ ×10)'], ['Delete', '⌫'], ['Pan', 'Space + drag, scroll'], ['Zoom', `${MOD} + scroll`],
    ['Fit / 100%', '⇧1 / ⇧0'],
    ['In a frame: select parent', 'Esc'], ['Edit text', 'Double-click, Enter'], ['Next / previous', 'Tab / ⇧Tab'],
    ['Reorder', '⌥↑ / ⌥↓'], ['Copy, cut, paste', `${MOD}C ${MOD}X ${MOD}V`], ['Undo / redo', `${MOD}Z / ${MOD}⇧Z`],
  ];
  const helpPanel = el('div', { class: 'bd-help', hidden: true },
    el('div', { class: 'bd-help-head' }, 'Shortcuts', el('button', { class: 'bd-tool icon', 'aria-label': 'Close', onclick: () => toggleHelp(false) }, icon('x', 16))),
    ...SHORTCUTS.map(([what, keys]) => el('div', { class: 'bd-help-row' }, el('span', {}, what), el('kbd', {}, keys))));
  root.append(helpPanel);
  function toggleHelp(show = helpPanel.hidden) { helpPanel.hidden = !show; }

  // Put a card for corpus item `target` where it was dropped.
  async function dropCard(target, clientX, clientY) {
    const p = toBoard(clientX, clientY);
    await addItems([{ target, x: p.x - 150, y: p.y - 30 }]);
  }

  const unsubscribe = host.subscribe?.(apply);
  const firstVisit = !localStorage.getItem(storageKey);
  if (!host.readOnly) apply({ resync: true }).then(() => { if (firstVisit) requestAnimationFrame(fit); });
  return {
    destroy() { designer?.close(); unsubscribe?.(); resized.disconnect(); closePopover(); root.replaceChildren(); },
    fit, reload: () => apply({ resync: true }), dropCard, show,
  };
}
