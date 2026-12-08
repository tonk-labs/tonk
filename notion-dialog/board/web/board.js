// A board: notes, text, cards, stamps, sections and HTML frames on a
// pan-and-zoom surface. Every item is HTML laid out by the browser, so text
// fits its box. Items placed relative to another (below it, right of it) are
// positioned here, after measuring; items placed by hand have x and y.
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

const GAP = 24;
const SECTION_INSET = 24;
const SECTION_HEAD = 36;
const MIN_W = 80;
const STAMPS = ['👍', '❤️', '✅', '❓', '⭐', '🔥', '👀', '➕'];
const COLORS = ['yellow', 'orange', 'red', 'pink', 'purple', 'blue', 'teal', 'green', 'gray', 'white'];

const el = (tag, attrs = {}, ...kids) => {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v === undefined || v === null || v === false) continue;
    if (k === 'class') e.className = v;
    else if (k === 'style') Object.assign(e.style, v);
    else if (k === 'dataset') Object.assign(e.dataset, v);
    else if (k.startsWith('on')) e.addEventListener(k.slice(2), v);
    else e.setAttribute(k, v === true ? '' : v);
  }
  for (const kid of kids.flat()) if (kid !== null && kid !== undefined) e.append(kid);
  return e;
};

const plain = {
  toHtml: (md) => (md || '').replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]).replace(/\n/g, '<br>'),
  fromEl: (e) => e.innerText.replace(/\n$/, ''),
};

/** A frame's HTML in an iframe with no scripts and no network. */
function sandboxedFrame(item) {
  const csp = "default-src 'none'; style-src 'unsafe-inline' data:; img-src data:; font-src data:";
  const html = item.html || '';
  const doc = /<head[^>]*>/i.test(html)
    ? html.replace(/<head([^>]*)>/i, `<head$1><meta http-equiv="Content-Security-Policy" content="${csp}">`)
    : `<!doctype html><html><head><meta http-equiv="Content-Security-Policy" content="${csp}"></head><body>${html}</body></html>`;
  return el('iframe', { sandbox: '', srcdoc: doc, title: item.text || 'Frame', loading: 'lazy' });
}

const newId = () => 'b' + Math.random().toString(36).slice(2, 10);

export function mountBoard(root, host) {
  const md = host.md || plain;
  const storageKey = host.storageKey || 'board-view';
  const items = new Map();
  const cards = new Map();
  const selected = new Set();
  let view = JSON.parse(localStorage.getItem(storageKey) || 'null') || { x: 80, y: 80, z: 1 };
  let editing = null;
  let pendingEdit = null;
  let dirty = false;
  let space = false;

  const world = el('div', { class: 'bd-world' });
  const marquee = el('div', { class: 'bd-marquee', hidden: true });
  const selbar = el('div', { class: 'bd-selbar', hidden: true });
  const toolbar = el('div', { class: 'bd-toolbar' });
  const zoomLabel = el('span', { class: 'bd-zoom-label' });
  const viewport = el('div', { class: 'bd-viewport', tabindex: '0' }, world, marquee);
  const error = el('div', { class: 'bd-error', hidden: true });
  root.classList.add('bd');
  root.replaceChildren(viewport, selbar, toolbar, error);

  // ---------------------------------------------------------------- data

  const call = async (command, args) => {
    try {
      return await host.call(command, args);
    } catch (e) {
      error.textContent = e.message || String(e);
      error.hidden = false;
      setTimeout(() => (error.hidden = true), 5000);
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
  }

  // A change is {put, remove} items, or {resync} to read the board again
  // (with {cards} to refresh the corpus items cards show as well). The
  // item being edited is left alone until editing ends.
  async function apply(change) {
    if (change.resync) {
      await load();
      if (change.cards) cards.clear();
    }
    for (const it of change.put || []) items.set(it.id, it);
    for (const id of change.remove || []) { items.delete(id); selected.delete(id); }
    if (editing) dirty = true;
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
  const resized = new ResizeObserver(() => { if (!gesture) layout(); });

  function render() {
    dirty = false;
    resized.disconnect();
    nodes.clear();
    world.replaceChildren(...kids(null).map(renderItem));
    layout();
    paintSelection();
    for (const n of nodes.values()) resized.observe(n);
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
        break;
      }
      case 'card': {
        const c = cards.get(it.target);
        node.append(el('div', { class: 'bd-card-body' },
          el('span', { class: 'bd-card-icon' }, c?.icon || '📄'),
          el('div', { class: 'bd-card-main' },
            el('div', { class: 'bd-card-title' }, c ? c.title : c === null ? 'Not found' : 'Loading…'),
            c?.meta ? el('div', { class: 'bd-card-meta' }, c.meta) : null)));
        if (!cards.has(it.target)) loadCard(it.target);
        break;
      }
      case 'section': {
        const head = el('div', { class: 'bd-section-head' });
        head.innerHTML = md.toHtml(it.text || 'Section');
        const body = el('div', { class: 'bd-section-body' }, ...kids(it.id).map(renderItem));
        node.append(head, body);
        break;
      }
      case 'frame': {
        const head = el('div', { class: 'bd-frame-head' });
        head.innerHTML = md.toHtml(it.text || 'Frame');
        const frame = (host.frame || sandboxedFrame)(it);
        frame.classList.add('bd-frame-doc');
        Object.assign(frame.style, { width: `${widthOf(it)}px`, height: `${it.h || 800}px` });
        node.append(head, frame);
        break;
      }
    }
    const stamps = stampsOn(it.id);
    if (stamps.length) {
      node.append(el('div', { class: 'bd-stamps' }, ...stamps.map((s) => el('button', {
        class: `bd-stamp${s.author && s.author === host.me ? ' mine' : ''}`,
        title: `${s.emoji} ${s.author ? `from ${s.author_name || s.author}` : ''}${s.author === host.me ? ' (click to remove)' : ''}`,
        onclick: (e) => { e.stopPropagation(); if (s.author === host.me) update([], [s.id]); },
      }, s.emoji))));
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
    if (editing) dirty = true;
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
    // Items placed by hand are where they were put. An item placed against
    // another is pushed down past anything already placed that it would
    // overlap, so relative placement never stacks one item on another.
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
      placed.push(box);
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
    zoomLabel.textContent = `${Math.round(view.z * 100)}%`;
    localStorage.setItem(storageKey, JSON.stringify(view));
  }

  function zoomAt(z, cx, cy) {
    z = Math.min(4, Math.max(0.1, z));
    const r = viewport.getBoundingClientRect();
    const px = cx - r.left, py = cy - r.top;
    view = { x: px - ((px - view.x) / view.z) * z, y: py - ((py - view.y) / view.z) * z, z };
    applyView();
  }

  function fit() {
    const tops = kids(null).map((it) => nodes.get(it.id)).filter(Boolean);
    if (!tops.length) return;
    let x0 = Infinity, y0 = Infinity, x1 = -Infinity, y1 = -Infinity;
    for (const n of tops) {
      const x = parseFloat(n.style.left), y = parseFloat(n.style.top);
      x0 = Math.min(x0, x); y0 = Math.min(y0, y);
      x1 = Math.max(x1, x + n.offsetWidth); y1 = Math.max(y1, y + n.offsetHeight);
    }
    const r = viewport.getBoundingClientRect();
    const z = Math.min(1.5, Math.max(0.1, Math.min((r.width - 80) / (x1 - x0), (r.height - 80) / (y1 - y0))));
    view = { z, x: (r.width - (x1 - x0) * z) / 2 - x0 * z, y: (r.height - (y1 - y0) * z) / 2 - y0 * z };
    applyView();
  }

  /** The centre of the viewport, in board coordinates. */
  function centre() {
    const r = viewport.getBoundingClientRect();
    return { x: Math.round((r.width / 2 - view.x) / view.z), y: Math.round((r.height / 2 - view.y) / view.z) };
  }

  // ---------------------------------------------------------------- selection

  function paintSelection() {
    for (const [id, n] of nodes) n.classList.toggle('selected', selected.has(id));
    const sel = [...selected].map((id) => items.get(id)).filter(Boolean);
    selbar.hidden = !sel.length;
    if (!sel.length) return;
    const notes = sel.filter((i) => i.kind === 'note');
    selbar.replaceChildren(
      ...(notes.length ? [el('div', { class: 'bd-swatches' }, ...COLORS.map((c) => el('button', {
        class: `bd-swatch bd-c-${c}`, title: c,
        onclick: () => update(notes.map((n) => ({ id: n.id, color: c }))),
      })))] : []),
      el('div', { class: 'bd-stamp-row' }, ...STAMPS.map((s) => el('button', {
        class: 'bd-stamp-pick', title: `Stamp ${s}`,
        onclick: () => addItems(sel.map((i) => ({ stamp: s, on: i.id }))),
      }, s))),
      el('button', { class: 'bd-tool', title: 'Bring to front', onclick: () => update(sel.map((i) => ({ id: i.id, front: true }))) }, 'Front'),
      el('button', { class: 'bd-tool danger', title: 'Delete', onclick: removeSelected }, 'Delete'),
    );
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

  // ---------------------------------------------------------------- editing

  function startEdit(id) {
    const it = items.get(id);
    const n = nodes.get(id);
    if (!it || !n) return;
    const target = n.querySelector(':scope > .bd-body, :scope > .bd-section-head, :scope > .bd-frame-head');
    if (!target) return;
    editing = { id, target, before: it.text || '' };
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

  function endEdit() {
    if (!editing) return;
    const { id, target, before } = editing;
    editing = null;
    target.contentEditable = 'false';
    const text = plain.fromEl(target);
    if (text !== before && items.has(id)) {
      items.get(id).text = text;
      update([{ id, text }]);
    }
    render();
    if (dirty) render();
  }

  // ---------------------------------------------------------------- pointer

  let gesture = null;

  viewport.addEventListener('pointerdown', (e) => {
    if (e.target.closest('[contenteditable="true"]')) return;
    if (editing) editing.target.blur();
    viewport.focus({ preventScroll: true });
    const handle = e.target.closest('.bd-rs');
    const node = e.target.closest('.bd-item');
    if (e.button === 1 || space) {
      gesture = { kind: 'pan', sx: e.clientX, sy: e.clientY, vx: view.x, vy: view.y };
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
      for (const s of gesture.start) {
        s.node.style.left = `${s.x + dx / view.z}px`;
        s.node.style.top = `${s.y + dy / view.z}px`;
        s.node.classList.add('dragging');
      }
      const drop = sectionAt(e.clientX, e.clientY, gesture.start.map((s) => s.id));
      for (const n of world.querySelectorAll('.bd-section.drop')) n.classList.remove('drop');
      if (drop) nodes.get(drop).classList.add('drop');
    } else if (gesture.kind === 'resize') {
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

  viewport.addEventListener('dblclick', (e) => {
    const node = e.target.closest('.bd-item');
    if (!node) return;
    const it = items.get(node.dataset.id);
    if (it.kind === 'card') host.open?.(it.target);
    else if (it.kind === 'note' || it.kind === 'text' || e.target.closest('.bd-section-head, .bd-frame-head')) startEdit(it.id);
  });

  viewport.addEventListener('wheel', (e) => {
    if (e.target.closest('[contenteditable="true"]')) return;
    e.preventDefault();
    if (e.ctrlKey || e.metaKey) zoomAt(view.z * Math.exp(-e.deltaY * 0.01), e.clientX, e.clientY);
    else { view.x -= e.deltaX; view.y -= e.deltaY; applyView(); }
  }, { passive: false });

  viewport.addEventListener('keydown', (e) => {
    if (editing) {
      if (e.key === 'Escape') editing.target.blur();
      return;
    }
    if (e.key === ' ') { space = true; viewport.classList.add('panning'); e.preventDefault(); }
    else if (e.key === 'Backspace' || e.key === 'Delete') { e.preventDefault(); removeSelected(); }
    else if (e.key === 'Escape') select([]);
    else if (e.key === 'Enter' && selected.size === 1) { e.preventDefault(); startEdit([...selected][0]); }
  });
  viewport.addEventListener('keyup', (e) => {
    if (e.key === ' ') { space = false; viewport.classList.remove('panning'); }
  });

  // ---------------------------------------------------------------- toolbar

  async function create(spec, edit = true) {
    const id = newId();
    const c = centre();
    if (edit) pendingEdit = id;
    await addItems([{ id, x: c.x - 120, y: c.y - 40, ...spec }]);
    select([id]);
  }

  toolbar.append(
    el('button', { class: 'bd-tool', title: 'Note', onclick: () => create({ text: '' }) }, '🗒️ Note'),
    el('button', { class: 'bd-tool', title: 'Text', onclick: () => create({ kind: 'text', text: '' }) }, 'T Text'),
    el('button', { class: 'bd-tool', title: 'Section', onclick: () => create({ section: 'Section', w: 640, h: 400 }, false) }, '▭ Section'),
    host.pickCard ? el('button', {
      class: 'bd-tool', title: 'Card from the workspace',
      onclick: async () => { const id = await host.pickCard(); if (id) create({ target: id }, false); },
    }, '📄 Card') : null,
    el('span', { class: 'bd-sep' }),
    el('button', { class: 'bd-tool', title: 'Zoom out', onclick: () => { const r = viewport.getBoundingClientRect(); zoomAt(view.z / 1.25, r.left + r.width / 2, r.top + r.height / 2); } }, '−'),
    zoomLabel,
    el('button', { class: 'bd-tool', title: 'Zoom in', onclick: () => { const r = viewport.getBoundingClientRect(); zoomAt(view.z * 1.25, r.left + r.width / 2, r.top + r.height / 2); } }, '+'),
    el('button', { class: 'bd-tool', title: 'Fit everything', onclick: fit }, 'Fit'),
  );

  // Put a card for corpus item `target` where it was dropped.
  async function dropCard(target, clientX, clientY) {
    const r = viewport.getBoundingClientRect();
    const x = Math.round((clientX - r.left - view.x) / view.z);
    const y = Math.round((clientY - r.top - view.y) / view.z);
    await addItems([{ target, x: x - 150, y: y - 30 }]);
  }

  const unsubscribe = host.subscribe(apply);
  apply({ resync: true });
  return { destroy() { unsubscribe?.(); resized.disconnect(); root.replaceChildren(); }, fit, reload: () => apply({ resync: true }), dropCard };
}
