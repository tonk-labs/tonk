import { call } from './api.js';
import { navigate, remember } from './state.js';
import { h, slug } from './util.js';

export function passageContext(page, editor) {
  const rail = h('div', { class: 'passage-map-rail' });
  const card = h('section', { class: 'passage-map-card', hidden: true, 'aria-label': 'Related passages' });
  const panel = h('aside', { class: 'passage-map', 'aria-label': 'Passage map' }, rail, card);
  const mode = new URLSearchParams(location.search).get('semantic');
  const semantic = mode === null ? undefined : mode === '1';
  const entries = new Map();
  let selected;
  let timer;
  let busy = false;
  let destroyed = false;

  function close(restoreFocus = false) {
    if (selected) {
      selected.marker.setAttribute('aria-expanded', 'false');
      if (restoreFocus) selected.marker.focus();
    }
    selected = null;
    card.hidden = true;
  }

  function position() {
    if (!panel.isConnected) return;
    const bounds = panel.getBoundingClientRect();
    for (const entry of entries.values()) {
      const text = editor.txtEl(entry.id);
      const visible = text && text.getClientRects().length > 0;
      entry.marker.hidden = !visible;
      if (!visible) continue;
      const rect = text.getBoundingClientRect();
      const line = parseFloat(getComputedStyle(text).lineHeight) || 24;
      const top = rect.top - bounds.top;
      entry.marker.style.top = (top + Math.min(rect.height, line) / 2) + 'px';
      if (selected === entry) {
        const beside = editor.host.closest('.page').clientWidth >= 740;
        card.style.right = beside ? (bounds.right - rect.right - 224) + 'px' : '0px';
        card.style.top = (beside ? top : top + rect.height + 4) + 'px';
      }
    }
  }

  function open(entry, fromMarker = false) {
    if (selected === entry) {
      if (fromMarker) close(true);
      return;
    }
    close();
    selected = entry;
    entry.marker.setAttribute('aria-expanded', 'true');
    for (const parent of editor.ancestors(entry.id).reverse()) {
      const block = editor.get(parent);
      if (block?.type === 'toggle' && !editor.isOpen(block)) editor.toggleOpen(block);
    }
    const origin = editor.blockEl(entry.id);
    if (fromMarker) origin?.scrollIntoView({ block: 'nearest' });
    card.replaceChildren(h('h3', {}, 'Related to this passage'));
    for (const hit of entry.hits) {
      const block = hit.block === hit.id ? null : hit.block;
      card.append(h('a', {
        href: '/' + slug(hit) + (block ? '#' + encodeURIComponent(block) : ''),
        onclick: event => {
          if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey || event.button !== 0) return;
          event.preventDefault();
          remember(hit);
          navigate(hit.id, { block, caret: { id: entry.id } });
        },
      }, h('small', {}, hit.reason), h('strong', {}, hit.title || 'Untitled'),
      block ? h('span', {}, hit.excerpt) : null));
    }
    card.hidden = false;
    position();
    if (fromMarker) card.querySelector('a')?.focus({ preventScroll: true });
  }

  function label(entry) {
    const name = 'Passage ' + entry.number + ': ' + (entry.text.slice(0, 72) || 'Empty paragraph');
    const status = entry.failed ? 'Lookup unavailable' : entry.hits?.length
      ? entry.hits.length + ' related' : entry.hits ? 'No matches' : 'Checking';
    entry.marker.title = name + ' · ' + status;
    entry.marker.setAttribute('aria-label', entry.marker.title);
    entry.marker.disabled = !entry.hits?.length;
  }

  // One request at a time. Reuse results while typing and discard replies for edited blocks.
  async function scan() {
    if (busy) return;
    busy = true;
    try {
      while (!destroyed) {
        const entry = [...entries.values()].find(e => !e.hits && !e.failed);
        if (!entry) break;
        try {
          entry.hits = entry.text.trim()
            ? await call('related_passages', { id: page.id, text: entry.text, semantic })
            : [];
        } catch {
          entry.failed = true;
        }
        if (entries.get(entry.id) === entry) {
          label(entry);
          if (selected?.id === entry.id && selected !== entry) close();
          if (focusedId() === entry.id && dismissed !== entry.id && entry.hits?.length) open(entry);
        }
      }
    } finally { busy = false; }
  }

  function sync(invalidate = false) {
    const ordered = [];
    function visit(blocks) {
      for (const b of blocks) {
        if (editor.isText(b)) ordered.push(b);
        if (b.children) visit(b.children);
      }
    }
    visit(editor.page.blocks);
    const present = new Set();
    ordered.forEach((block, i) => {
      present.add(block.id);
      let entry = entries.get(block.id);
      if (!entry || entry.text !== block.text || invalidate) {
        entry = { id: block.id, text: block.text || '', marker: h('button', { type: 'button', 'aria-expanded': 'false' }) };
        entry.marker.onclick = () => open(entry, true);
        entries.set(block.id, entry);
      }
      entry.number = i + 1;
      label(entry);
      if (rail.children[i] !== entry.marker) rail.insertBefore(entry.marker, rail.children[i] || null);
    });
    while (rail.children.length > ordered.length) rail.lastChild.remove();
    for (const [id, entry] of entries) if (!present.has(id)) {
      if (selected === entry) close();
      entries.delete(id);
    }
    position();
    scan();
  }

  function schedule() {
    clearTimeout(timer);
    timer = setTimeout(sync, 450);
  }
  let dismissed;
  function focusedId() {
    const edit = document.activeElement;
    return editor.el.contains(edit) && edit.matches('.txt') ? edit.closest('.block').dataset.id : null;
  }
  function focusChanged(event) {
    if (panel.contains(event.target)) return;
    const entry = entries.get(focusedId());
    dismissed = null;
    if (entry?.hits?.length) open(entry);
    else close();
  }
  function outside(e) {
    if (panel.contains(e.target)) return;
    const passage = e.target.closest('.txt');
    if (passage && editor.el.contains(passage)) {
      dismissed = null;
      const entry = entries.get(passage.closest('.block').dataset.id);
      if (entry?.hits?.length) open(entry);
      else close();
    } else {
      dismissed = focusedId();
      close();
    }
  }
  function escape(e) {
    if (selected && e.key === 'Escape') {
      dismissed = selected.id;
      e.preventDefault();
      close(panel.contains(document.activeElement));
    }
  }
  const observer = new MutationObserver(schedule);
  observer.observe(editor.el, { childList: true, subtree: true, characterData: true });
  document.addEventListener('pointerdown', outside);
  document.addEventListener('focusin', focusChanged);
  document.addEventListener('keydown', escape);
  const resize = new ResizeObserver(position);
  resize.observe(editor.el);
  resize.observe(editor.host.closest('.page'));
  resize.observe(editor.host.previousElementSibling);
  sync();
  return { panel, update: () => sync(true), destroy() {
    destroyed = true;
    clearTimeout(timer);
    observer.disconnect();
    resize.disconnect();
    document.removeEventListener('focusin', focusChanged);
    document.removeEventListener('keydown', escape);
    document.removeEventListener('pointerdown', outside);
    panel.remove();
  } };
}
