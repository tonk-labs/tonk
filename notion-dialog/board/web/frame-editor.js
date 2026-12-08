// Designing a frame: edit a mock's HTML in place, the way a design tool
// edits a layer. Click to select an element, double-click to edit its text,
// and change its layout, size, spacing, type, fill, border and effects in
// the inspector. Layers lists the document; the top bar inserts text,
// boxes, buttons and images.
//
// The frame keeps its sandbox: it is reloaded with allow-same-origin so
// this page can reach its document, but without allow-scripts, and under a
// content security policy with no network. Nothing the mock contains runs.
// Every edit is a style or DOM change made from here, saved as the frame's
// HTML.

import { icon, el, MOD } from './icons.js';

const CSP = "default-src 'none'; style-src 'unsafe-inline' data:; img-src data: blob:; font-src data:";

/** A frame's HTML as an iframe document, under a policy with no network. */
export function frameSrcdoc(html) {
  const meta = `<meta data-bd-csp http-equiv="Content-Security-Policy" content="${CSP}">`;
  html = html || '';
  return /<head[^>]*>/i.test(html)
    ? html.replace(/<head([^>]*)>/i, `<head$1>${meta}`)
    : `<!doctype html><html><head>${meta}</head><body>${html}</body></html>`;
}

const TEXT_TAGS = new Set(['P', 'H1', 'H2', 'H3', 'H4', 'H5', 'H6', 'SPAN', 'A', 'LABEL', 'STRONG', 'EM', 'B', 'I', 'SMALL', 'LI', 'TD', 'TH', 'BUTTON', 'CODE', 'BLOCKQUOTE', 'FIGCAPTION', 'SUMMARY']);
const VOID = new Set(['IMG', 'INPUT', 'BR', 'HR', 'META', 'LINK', 'SOURCE', 'TEXTAREA', 'SELECT']);
const SKIP = new Set(['SCRIPT', 'STYLE', 'META', 'LINK', 'TITLE', 'HEAD', 'NOSCRIPT', 'TEMPLATE']);

const SHADOWS = {
  none: 'none',
  small: '0 1px 2px rgba(0,0,0,0.08), 0 1px 3px rgba(0,0,0,0.06)',
  medium: '0 4px 12px rgba(0,0,0,0.10), 0 1px 3px rgba(0,0,0,0.06)',
  large: '0 12px 32px rgba(0,0,0,0.14), 0 2px 6px rgba(0,0,0,0.06)',
};
const FONTS = {
  System: '-apple-system, BlinkMacSystemFont, "Inter", system-ui, sans-serif',
  Inter: '"Inter", system-ui, sans-serif',
  Serif: '"New York", Georgia, ui-serif, serif',
  Mono: 'ui-monospace, "SF Mono", Menlo, monospace',
  Rounded: 'ui-rounded, "SF Pro Rounded", system-ui, sans-serif',
};

const kindOf = (e) => {
  if (e.tagName === 'IMG') return 'image';
  if (e.tagName === 'BUTTON') return 'button';
  if (['INPUT', 'TEXTAREA', 'SELECT'].includes(e.tagName)) return 'input';
  if (['UL', 'OL'].includes(e.tagName)) return 'list';
  if (e.tagName === 'A') return 'link';
  if (TEXT_TAGS.has(e.tagName) || isLeafText(e)) return 'text';
  return 'box';
};
const isLeafText = (e) => !VOID.has(e.tagName) && e.children.length === 0 && e.textContent.trim().length > 0;
const hasOwnText = (e) => [...e.childNodes].some((n) => n.nodeType === 3 && n.textContent.trim());
const nameOf = (e) => {
  const tag = e.tagName.toLowerCase();
  const cls = typeof e.className === 'string' && e.className.trim().split(/\s+/)[0];
  return e.id ? `${tag}#${e.id}` : cls ? `${tag}.${cls}` : tag;
};
const snippet = (e) => (e.tagName === 'IMG' ? e.alt || 'image' : e.textContent.replace(/\s+/g, ' ').trim().slice(0, 40));

function toHex(c) {
  const m = c.match(/rgba?\(([^)]+)\)/);
  if (!m) return c;
  const [r, g, b, a = 1] = m[1].split(/[\s,/]+/).filter(Boolean).map(Number);
  if (a === 0) return 'transparent';
  const hex = '#' + [r, g, b].map((v) => Math.round(v).toString(16).padStart(2, '0')).join('');
  return a < 1 ? `${hex}${Math.round(a * 255).toString(16).padStart(2, '0')}` : hex;
}

/**
 * Open the designer on frame `item`, whose rendered node is `node`, inside
 * board root `root`. `opts`: save(html) -> Promise, close(), wheel(e, clientX, clientY).
 * Returns {close(), reposition()}.
 */
export function openDesigner(root, node, item, opts) {
  const old = node.querySelector('.bd-frame-doc');
  const iframe = el('iframe', { class: 'bd-frame-doc designing', sandbox: 'allow-same-origin', title: item.text || 'Frame' });
  iframe.style.cssText = old.style.cssText;
  iframe.srcdoc = frameSrcdoc(item.html);
  old.replaceWith(iframe);
  node.classList.add('designing');

  let doc = null;
  let sel = null;
  let hover = null;
  let textEl = null;
  let textBefore = '';
  let clipboard = null;
  let saved = '';
  let saveTimer = null;
  let saving = Promise.resolve();
  const undo = [];
  const redo = [];
  let closed = false;

  // ------------------------------------------------------------ chrome

  const status = el('span', { class: 'bd-de-status' });
  const undoBtn = tool('undo', `Undo (${MOD}Z)`, () => history(undo, redo));
  const redoBtn = tool('redo', `Redo (${MOD}⇧Z)`, () => history(redo, undo));
  const imageInput = el('input', { type: 'file', accept: 'image/*', hidden: true, onchange: () => imageInput.files[0] && insertImage(imageInput.files[0]) });
  const topbar = el('div', { class: 'bd-de-top' },
    el('span', { class: 'bd-de-title' }, icon('frame', 16), el('span', {}, item.text || 'Frame')),
    el('span', { class: 'bd-sep' }),
    tool('text', 'Insert text', () => insert('<p>Text</p>', true)),
    tool('box', 'Insert box', () => insert('<div style="padding:16px;border-radius:12px;background:#f2f2f7;min-height:48px"></div>')),
    tool('button', 'Insert button', () => insert('<button style="padding:10px 16px;border-radius:10px;border:0;background:#111;color:#fff;font:inherit;font-weight:600">Button</button>', true)),
    tool('image', 'Insert or replace an image', () => imageInput.click()),
    el('span', { class: 'bd-sep' }),
    undoBtn, redoBtn,
    status,
    el('button', { class: 'bd-btn primary', onclick: () => close() }, icon('check', 16), 'Done'),
    imageInput);
  const layers = el('div', { class: 'bd-de-panel bd-de-layers' });
  const inspector = el('div', { class: 'bd-de-panel bd-de-inspector' });
  const selBox = el('div', { class: 'bd-de-sel', hidden: true }, el('span', { class: 'bd-de-tag' }), el('span', { class: 'bd-de-size' }));
  const hoverBox = el('div', { class: 'bd-de-hover', hidden: true });
  const overlay = el('div', { class: 'bd-de-overlay' }, hoverBox, selBox);
  root.append(overlay, topbar, layers, inspector);
  root.classList.add('bd-designing');

  function tool(name, tip, onclick) {
    return el('button', { class: 'bd-tool icon', 'data-tip': tip, 'aria-label': tip, onclick }, icon(name, 18));
  }

  // ------------------------------------------------------------ document

  iframe.addEventListener('load', () => {
    doc = iframe.contentDocument;
    if (!doc) return;
    injectStyle();
    saved = serialize();
    bindDoc();
    select(doc.body);
    renderLayers();
    paintHistory();
    for (const ms of [50, 300, 600]) setTimeout(reposition, ms);
  }, { once: true });

  function injectStyle() {
    const s = doc.createElement('style');
    s.setAttribute('data-bd-ed', '');
    s.textContent = '*{cursor:default!important}[data-bd-ce]{cursor:text!important;outline:none}a{pointer-events:auto}';
    doc.head.append(s);
  }

  function serialize() {
    const clone = doc.documentElement.cloneNode(true);
    for (const n of clone.querySelectorAll('[data-bd-csp], style[data-bd-ed]')) n.remove();
    for (const n of clone.querySelectorAll('[data-bd-ce]')) { n.removeAttribute('contenteditable'); n.removeAttribute('data-bd-ce'); n.removeAttribute('spellcheck'); }
    for (const n of clone.querySelectorAll('[style=""]')) n.removeAttribute('style');
    return `<!doctype html>\n${clone.outerHTML}`;
  }

  const pathOf = (e) => {
    const path = [];
    while (e && e !== doc.documentElement) { path.unshift([...e.parentElement.children].indexOf(e)); e = e.parentElement; }
    return path;
  };
  const byPath = (path) => path.reduce((e, i) => e?.children[i], doc.documentElement);

  // Undo holds the document before each change, with the selection.
  function checkpoint() {
    undo.push({ html: serialize(), path: sel ? pathOf(sel) : null });
    if (undo.length > 200) undo.shift();
    redo.length = 0;
    paintHistory();
  }

  function history(from, to) {
    endText();
    const step = from.pop();
    if (!step) return;
    to.push({ html: serialize(), path: sel ? pathOf(sel) : null });
    const parsed = new DOMParser().parseFromString(step.html, 'text/html');
    doc.replaceChild(doc.importNode(parsed.documentElement, true), doc.documentElement);
    injectStyle();
    select((step.path && byPath(step.path)) || doc.body);
    changed();
  }

  function paintHistory() {
    undoBtn.disabled = !undo.length;
    redoBtn.disabled = !redo.length;
  }

  // After any change: relist layers, refresh the inspector, save soon.
  function changed({ layersToo = true } = {}) {
    if (layersToo) renderLayers();
    renderInspector();
    reposition();
    paintHistory();
    clearTimeout(saveTimer);
    status.textContent = 'Editing';
    saveTimer = setTimeout(flush, 800);
  }

  function flush() {
    clearTimeout(saveTimer);
    if (!doc) return saving;
    const html = serialize();
    if (html === saved) { status.textContent = 'Saved'; return saving; }
    status.textContent = 'Saving…';
    saving = saving.then(() => opts.save(html)).then(() => {
      saved = html;
      if (!closed) status.textContent = 'Saved';
    }, () => { if (!closed) status.textContent = 'Not saved'; });
    return saving;
  }

  // ------------------------------------------------------------ pointer and keys

  function bindDoc() {
    doc.addEventListener('pointermove', (e) => {
      const t = e.target.nodeType === 1 ? e.target : e.target.parentElement;
      if (t !== hover) { hover = t === doc.documentElement ? null : t; paintHover(); }
    });
    doc.addEventListener('pointerleave', () => { hover = null; paintHover(); });
    doc.addEventListener('mousedown', (e) => {
      if (textEl && textEl.contains(e.target)) return;
      e.preventDefault();
      endText();
      const t = e.target === doc.documentElement ? doc.body : e.target;
      // Shift-click selects the parent of what is under the pointer.
      select(e.altKey && t.parentElement && t !== doc.body ? t.parentElement : t);
    });
    doc.addEventListener('click', (e) => { if (!textEl?.contains(e.target)) e.preventDefault(); });
    doc.addEventListener('dblclick', (e) => {
      const t = e.target.nodeType === 1 ? e.target : e.target.parentElement;
      if (t && t !== doc.body && !VOID.has(t.tagName)) editText(t, e.clientX, e.clientY);
    });
    doc.addEventListener('keydown', onKey);
    doc.addEventListener('input', () => reposition());
    doc.addEventListener('wheel', (e) => {
      e.preventDefault();
      const r = iframe.getBoundingClientRect();
      const z = r.width / iframe.offsetWidth;
      opts.wheel(e, r.left + e.clientX * z, r.top + e.clientY * z);
    }, { passive: false });
    doc.defaultView.addEventListener('scroll', () => reposition());
  }

  const typing = (e) => e.target.closest?.('input, textarea, select, [contenteditable="true"]') && !e.target.closest?.('iframe');

  function onKey(e) {
    const mod = e.metaKey || e.ctrlKey;
    if (textEl) {
      if (e.key === 'Escape') { e.preventDefault(); endText(); }
      return;
    }
    if (typing(e)) {
      if (e.key === 'Escape') e.target.blur();
      return;
    }
    if (mod && e.key.toLowerCase() === 'z') { e.preventDefault(); e.stopPropagation(); history(e.shiftKey ? redo : undo, e.shiftKey ? undo : redo); return; }
    if (mod && e.key.toLowerCase() === 'y') { e.preventDefault(); e.stopPropagation(); history(redo, undo); return; }
    if (!sel) return;
    const k = e.key;
    if (k === 'Escape') {
      e.preventDefault();
      if (sel !== doc.body && sel.parentElement) select(sel.parentElement);
      else close();
    } else if (k === 'Enter') {
      e.preventDefault();
      if (e.shiftKey) { if (sel !== doc.body) select(sel.parentElement); }
      else if (hasOwnText(sel) || isLeafText(sel)) editText(sel);
      else if (sel.firstElementChild) select(sel.firstElementChild);
    } else if (k === 'Tab') {
      e.preventDefault();
      const next = e.shiftKey ? sel.previousElementSibling : sel.nextElementSibling;
      if (next) select(next);
    } else if ((k === 'Backspace' || k === 'Delete') && sel !== doc.body) {
      e.preventDefault();
      remove();
    } else if (mod && k.toLowerCase() === 'd') {
      e.preventDefault();
      duplicate();
    } else if (mod && k.toLowerCase() === 'c' && sel !== doc.body) {
      e.preventDefault();
      clipboard = sel.outerHTML;
    } else if (mod && k.toLowerCase() === 'x' && sel !== doc.body) {
      e.preventDefault();
      clipboard = sel.outerHTML;
      remove();
    } else if (mod && k.toLowerCase() === 'v' && clipboard) {
      e.preventDefault();
      insert(clipboard);
    } else if (e.altKey && (k === 'ArrowUp' || k === 'ArrowDown') && sel !== doc.body) {
      e.preventDefault();
      const sib = k === 'ArrowUp' ? sel.previousElementSibling : sel.nextElementSibling;
      if (!sib) return;
      checkpoint();
      if (k === 'ArrowUp') sib.before(sel); else sib.after(sel);
      changed();
    }
  }
  // Capture, so the designer's undo runs instead of the page's (which
  // listens on the document and would undo something else).
  window.addEventListener('keydown', onKey, true);

  // ------------------------------------------------------------ editing

  function select(e) {
    sel = e;
    renderInspector();
    paintLayers();
    reposition();
  }

  function editText(target, x, y) {
    endText();
    select(target);
    textEl = target;
    textBefore = target.innerHTML;
    target.setAttribute('contenteditable', 'true');
    target.setAttribute('data-bd-ce', '');
    target.setAttribute('spellcheck', 'false');
    target.focus();
    const s = doc.getSelection();
    const at = x !== undefined && doc.caretRangeFromPoint?.(x, y);
    s.removeAllRanges();
    if (at) s.addRange(at);
    else { const r = doc.createRange(); r.selectNodeContents(target); s.addRange(r); }
    target.addEventListener('blur', endText, { once: true });
    selBox.classList.add('typing');
  }

  function endText() {
    if (!textEl) return;
    const t = textEl;
    textEl = null;
    selBox.classList.remove('typing');
    t.removeAttribute('contenteditable');
    t.removeAttribute('data-bd-ce');
    t.removeAttribute('spellcheck');
    doc.getSelection()?.removeAllRanges();
    if (t.innerHTML !== textBefore) {
      const after = t.innerHTML;
      t.innerHTML = textBefore;
      checkpoint();
      t.innerHTML = after;
      changed();
    }
  }

  function remove() {
    const next = sel.nextElementSibling || sel.previousElementSibling || sel.parentElement;
    checkpoint();
    sel.remove();
    select(next || doc.body);
    changed();
  }

  function duplicate() {
    if (sel === doc.body) return;
    checkpoint();
    const copy = sel.cloneNode(true);
    sel.after(copy);
    select(copy);
    changed();
  }

  // Insert HTML into the selected container, or after a selected leaf.
  function insert(html, edit = false) {
    if (!doc) return;
    endText();
    const t = doc.createElement('template');
    t.innerHTML = html.trim();
    const e = t.content.firstElementChild;
    if (!e) return;
    checkpoint();
    const target = sel || doc.body;
    const leaf = VOID.has(target.tagName) || TEXT_TAGS.has(target.tagName) || isLeafText(target);
    if (leaf && target !== doc.body) target.after(e); else target.append(e);
    select(e);
    changed();
    if (edit) editText(e);
  }

  async function insertImage(file) {
    imageInput.value = '';
    const src = await imageData(file);
    if (sel?.tagName === 'IMG') {
      checkpoint();
      sel.src = src;
      changed();
    } else {
      insert(`<img src="${src}" alt="${file.name.replace(/"/g, '')}" style="display:block;max-width:100%;border-radius:12px">`);
    }
  }

  // ------------------------------------------------------------ overlay

  function boxFor(e) {
    const fr = iframe.getBoundingClientRect();
    const rr = root.getBoundingClientRect();
    const z = fr.width / iframe.offsetWidth;
    const b = e.getBoundingClientRect();
    return { left: fr.left - rr.left + b.left * z, top: fr.top - rr.top + b.top * z, width: b.width * z, height: b.height * z, w: b.width, h: b.height };
  }

  function place(box, b) {
    Object.assign(box.style, { left: `${b.left}px`, top: `${b.top}px`, width: `${b.width}px`, height: `${b.height}px` });
  }

  function paintHover() {
    hoverBox.hidden = !hover || hover === sel || !doc;
    if (!hoverBox.hidden) place(hoverBox, boxFor(hover));
    for (const row of layers.querySelectorAll('.bd-layer')) row.classList.toggle('hover', row._el === hover);
  }

  function reposition() {
    if (!doc || !sel || !sel.isConnected) { selBox.hidden = true; return; }
    const b = boxFor(sel);
    selBox.hidden = false;
    place(selBox, b);
    selBox.querySelector('.bd-de-tag').textContent = nameOf(sel);
    selBox.querySelector('.bd-de-size').textContent = `${Math.round(b.w)} × ${Math.round(b.h)}`;
    paintHover();
  }

  // ------------------------------------------------------------ layers

  function renderLayers() {
    if (!doc) return;
    const rows = [];
    const walk = (e, depth) => {
      if (SKIP.has(e.tagName)) return;
      const row = el('div', {
        class: 'bd-layer', style: { paddingLeft: `${8 + depth * 12}px` },
        onclick: () => { endText(); select(e); },
        onpointerenter: () => { hover = e; paintHover(); },
        onpointerleave: () => { hover = null; paintHover(); },
        ondblclick: () => { if (hasOwnText(e) || isLeafText(e)) editText(e); },
      }, icon(e === doc.body ? 'frame' : kindOf(e), 14),
      el('span', { class: 'bd-layer-name' }, e === doc.body ? 'Page' : nameOf(e)),
      isLeafText(e) || e.tagName === 'IMG' ? el('span', { class: 'bd-layer-text' }, snippet(e)) : null);
      row._el = e;
      rows.push(row);
      for (const c of e.children) walk(c, depth + 1);
    };
    walk(doc.body, 0);
    layers.replaceChildren(el('div', { class: 'bd-de-head' }, icon('layers', 15), 'Layers'), el('div', { class: 'bd-layer-list' }, ...rows));
    paintLayers();
  }

  function paintLayers() {
    for (const row of layers.querySelectorAll('.bd-layer')) {
      const on = row._el === sel;
      row.classList.toggle('selected', on);
      if (on) row.scrollIntoView({ block: 'nearest' });
    }
  }

  // ------------------------------------------------------------ inspector

  function renderInspector() {
    if (!doc || !sel) { inspector.replaceChildren(); return; }
    const e = sel;
    const cs = doc.defaultView.getComputedStyle(e);
    const crumbs = [];
    for (let p = e; p && p !== doc.documentElement; p = p.parentElement) crumbs.unshift(p);
    const flex = cs.display.includes('flex');
    const grid = cs.display.includes('grid');
    const positioned = cs.position !== 'static';
    const textual = hasOwnText(e) || isLeafText(e) || TEXT_TAGS.has(e.tagName);
    const valueOf = (prop) => e.style.getPropertyValue(prop) || cs.getPropertyValue(prop);
    // Set a style property live; `commit` makes it one undo step. `before`
    // is the style attribute as it was (null when there was none), or
    // undefined when nothing is pending.
    let before;
    const setLive = (prop, value) => {
      if (before === undefined) before = e.getAttribute('style');
      if (value === '' || value === null) e.style.removeProperty(prop);
      else e.style.setProperty(prop, value);
      reposition();
    };
    const commit = () => {
      if (before === undefined) return;
      const was = before;
      before = undefined;
      const after = e.getAttribute('style');
      if (after === was) return;
      if (was) e.setAttribute('style', was); else e.removeAttribute('style');
      checkpoint();
      if (after) e.setAttribute('style', after); else e.removeAttribute('style');
      changed({ layersToo: false });
    };
    const set = (prop, value) => { setLive(prop, value); commit(); };
    inspector.replaceChildren(...[
      el('div', { class: 'bd-de-head' },
        icon(e === doc.body ? 'frame' : kindOf(e), 15),
        el('span', { class: 'bd-de-name' }, e === doc.body ? 'Page' : nameOf(e)),
        e !== doc.body ? el('span', { class: 'bd-de-actions' },
          tool('copy', `Duplicate (${MOD}D)`, duplicate),
          tool('trash', 'Delete (⌫)', remove)) : null),
      crumbs.length > 1 ? el('div', { class: 'bd-de-crumbs' }, ...crumbs.flatMap((c, i) => [
        i ? icon('chevron', 12) : null,
        el('button', { class: `bd-crumb${c === e ? ' on' : ''}`, onclick: () => select(c) }, c === doc.body ? 'Page' : nameOf(c)),
      ])) : null,
      e.children.length === 0 && !VOID.has(e.tagName) && e !== doc.body ? group('Content',
        el('textarea', {
          class: 'bd-input bd-textarea', rows: 2, value: undefined,
          onfocus: (ev) => { ev.target.dataset.before = e.textContent; },
          oninput: (ev) => { e.textContent = ev.target.value; reposition(); },
          onchange: (ev) => {
            const after = ev.target.value;
            e.textContent = ev.target.dataset.before;
            checkpoint();
            e.textContent = after;
            changed();
          },
        }, e.textContent)) : null,
      e.tagName === 'IMG' ? group('Image',
        el('button', { class: 'bd-btn', onclick: () => imageInput.click() }, icon('image', 15), 'Replace image'),
        row(field('alt', 'Alt', { attr: true }))) : null,
      group('Layout',
        row(select('display', 'Display', ['block', 'flex', 'grid', 'inline', 'inline-block', 'inline-flex', 'none'])),
        flex ? row(segmented('flex-direction', [['row', 'row', 'Row'], ['column', 'column', 'Column']]),
          segmented('flex-wrap', [['nowrap', null, 'No wrap'], ['wrap', null, 'Wrap']])) : null,
        flex || grid ? row(select('align-items', 'Align', ['stretch', 'flex-start', 'center', 'flex-end', 'baseline']),
          select('justify-content', 'Justify', ['flex-start', 'center', 'flex-end', 'space-between', 'space-around', 'space-evenly'])) : null,
        grid ? row(field('grid-template-columns', 'Columns', { wide: true })) : null,
        flex || grid ? row(field('gap', 'Gap', { scrub: true })) : null),
      group('Size',
        row(field('width', 'W', { scrub: true }), field('height', 'H', { scrub: true })),
        row(quick('width', [['Hug', 'fit-content'], ['Fill', '100%'], ['Auto', '']]), quick('height', [['Hug', 'fit-content'], ['Fill', '100%'], ['Auto', '']])),
        row(field('min-width', 'Min W', { scrub: true }), field('max-width', 'Max W', { scrub: true })),
        e !== doc.body ? row(select('position', 'Position', ['static', 'relative', 'absolute', 'sticky'])) : null,
        positioned ? row(field('top', 'Top', { scrub: true }), field('left', 'Left', { scrub: true })) : null,
        positioned ? row(field('right', 'Right', { scrub: true }), field('bottom', 'Bottom', { scrub: true })) : null),
      group('Spacing',
        el('div', { class: 'bd-de-label' }, 'Padding'),
        row(field('padding-top', 'T', { scrub: true }), field('padding-right', 'R', { scrub: true }), field('padding-bottom', 'B', { scrub: true }), field('padding-left', 'L', { scrub: true })),
        el('div', { class: 'bd-de-label' }, 'Margin'),
        row(field('margin-top', 'T', { scrub: true }), field('margin-right', 'R', { scrub: true }), field('margin-bottom', 'B', { scrub: true }), field('margin-left', 'L', { scrub: true }))),
      group('Text',
        row(fontSelect()),
        row(field('font-size', 'Size', { scrub: true }), select('font-weight', 'Weight', ['100', '200', '300', '400', '500', '600', '700', '800', '900'])),
        row(field('line-height', 'Line', { scrub: true, step: textual ? 1 : 1 }), field('letter-spacing', 'Letter', { scrub: true, step: 0.1 })),
        row(segmented('text-align', [['left', 'alignLeft', 'Left'], ['center', 'alignCenter', 'Center'], ['right', 'alignRight', 'Right']]),
          segmented('font-style', [['normal', null, 'Aa'], ['italic', null, 'Italic']])),
        row(color('color', 'Color')),
        row(select('text-transform', 'Case', ['none', 'uppercase', 'lowercase', 'capitalize']), select('text-decoration-line', 'Decoration', ['none', 'underline', 'line-through']))),
      group('Fill',
        row(color('background-color', 'Fill')),
        cs.backgroundImage !== 'none' ? row(field('background-image', 'Image', { wide: true })) : null),
      group('Border',
        row(field('border-radius', 'Radius', { scrub: true }), field('border-width', 'Width', { scrub: true })),
        row(select('border-style', 'Style', ['none', 'solid', 'dashed', 'dotted'])),
        row(color('border-color', 'Color'))),
      group('Effects',
        row(field('opacity', 'Opacity', { scrub: true, step: 0.05, unit: '' }), shadowSelect()),
        row(field('box-shadow', 'CSS', { wide: true }))),
    ].filter(Boolean));

    function group(title, ...kids) {
      return el('section', { class: 'bd-de-group' }, el('h4', {}, title), ...kids);
    }
    function row(...kids) {
      return el('div', { class: 'bd-de-row' }, ...kids);
    }

    function field(prop, label, { scrub = false, step = 1, unit = 'px', wide = false, attr = false } = {}) {
      const read = () => {
        if (attr) return e.getAttribute(prop) || '';
        const v = valueOf(prop).trim();
        return unit && v.endsWith(unit) && /^-?[\d.]+px$/.test(v) ? String(Math.round(parseFloat(v) * 100) / 100) : v;
      };
      const normalise = (v) => {
        v = v.trim();
        if (unit && /^-?[\d.]+$/.test(v)) {
          if (prop === 'line-height' && parseFloat(v) < 4) return v;
          return v + unit;
        }
        return v;
      };
      const input = el('input', {
        class: 'bd-input', value: read(), spellcheck: 'false',
        // Typing replaces the value, as in other design tools.
        onfocus: () => input.select(),
        onchange: () => {
          if (attr) { checkpoint(); e.setAttribute(prop, input.value); changed({ layersToo: false }); return; }
          set(prop, normalise(input.value));
          input.value = read();
        },
        onkeydown: (ev) => {
          if (ev.key !== 'ArrowUp' && ev.key !== 'ArrowDown') return;
          const m = input.value.match(/^(-?[\d.]+)(.*)$/);
          if (!m) return;
          ev.preventDefault();
          const d = (ev.key === 'ArrowUp' ? 1 : -1) * step * (ev.shiftKey ? 10 : ev.altKey ? 0.1 : 1);
          const n = Math.round((parseFloat(m[1]) + d) * 100) / 100;
          input.value = `${n}${m[2]}`;
          set(prop, normalise(input.value));
        },
      });
      const lab = el('span', { class: `bd-de-flabel${scrub ? ' scrub' : ''}` }, label);
      if (scrub) {
        lab.addEventListener('pointerdown', (ev) => {
          ev.preventDefault();
          const m = (input.value || '0').match(/^(-?[\d.]+)(.*)$/) || ['', '0', ''];
          const start = parseFloat(m[1]), suffix = m[2], sx = ev.clientX;
          lab.setPointerCapture(ev.pointerId);
          const move = (mv) => {
            const n = Math.round((start + Math.round((mv.clientX - sx) / 2) * step * (mv.shiftKey ? 10 : 1)) * 100) / 100;
            input.value = `${prop === 'opacity' ? Math.min(1, Math.max(0, n)) : n}${suffix}`;
            setLive(prop, normalise(input.value));
          };
          const up = () => { lab.removeEventListener('pointermove', move); commit(); };
          lab.addEventListener('pointermove', move);
          lab.addEventListener('pointerup', up, { once: true });
        });
      }
      return el('label', { class: `bd-field${wide ? ' wide' : ''}` }, lab, input);
    }

    function select(prop, label, options) {
      const v = valueOf(prop).trim();
      const s = el('select', { class: 'bd-input', onchange: () => { set(prop, s.value); renderInspector(); } },
        ...[...new Set([v, ...options])].map((o) => el('option', { value: o, selected: o === v }, o)));
      return el('label', { class: 'bd-field' }, el('span', { class: 'bd-de-flabel' }, label), s);
    }

    function segmented(prop, options) {
      const v = valueOf(prop).trim();
      return el('div', { class: 'bd-seg' }, ...options.map(([value, ic, tip]) => el('button', {
        class: `bd-seg-btn${v === value || (value === 'left' && v === 'start') ? ' on' : ''}`, 'data-tip': tip, 'aria-label': tip,
        onclick: () => { set(prop, value); renderInspector(); },
      }, ic ? icon(ic, 15) : tip)));
    }

    function quick(prop, options) {
      return el('div', { class: 'bd-seg' }, ...options.map(([label, value]) => el('button', {
        class: `bd-seg-btn${(e.style.getPropertyValue(prop) || '') === value ? ' on' : ''}`, 'data-tip': `${prop === 'width' ? 'Width' : 'Height'}: ${value || 'auto'}`,
        onclick: () => { set(prop, value); renderInspector(); },
      }, label)));
    }

    function color(prop, label) {
      const v = toHex(valueOf(prop).trim());
      const swatch = el('span', { class: 'bd-color-swatch', style: { background: v === 'transparent' ? '' : v } });
      if (v === 'transparent') swatch.classList.add('none');
      const picker = el('input', { type: 'color', value: /^#[0-9a-f]{6}/i.test(v) ? v.slice(0, 7) : '#000000',
        oninput: () => { setLive(prop, picker.value); text.value = picker.value; swatch.style.background = picker.value; swatch.classList.remove('none'); },
        onchange: () => commit() });
      const text = el('input', { class: 'bd-input', value: v, spellcheck: 'false', onfocus: () => text.select(),
        onchange: () => { set(prop, text.value === 'none' ? 'transparent' : text.value); renderInspector(); } });
      return el('label', { class: 'bd-field wide bd-color' }, el('span', { class: 'bd-de-flabel' }, label),
        el('span', { class: 'bd-color-pick' }, swatch, picker), text);
    }

    function fontSelect() {
      const current = valueOf('font-family');
      const named = Object.entries(FONTS).find(([, stack]) => stack === current)?.[0];
      const s = el('select', { class: 'bd-input', onchange: () => { set('font-family', FONTS[s.value] || s.value); renderInspector(); } },
        named ? null : el('option', { value: current, selected: true }, current.split(',')[0].replace(/"/g, '')),
        ...Object.keys(FONTS).map((k) => el('option', { value: k, selected: k === named }, k)));
      return el('label', { class: 'bd-field wide' }, el('span', { class: 'bd-de-flabel' }, 'Font'), s);
    }

    function shadowSelect() {
      const current = e.style.getPropertyValue('box-shadow');
      const named = Object.entries(SHADOWS).find(([, v]) => v === current)?.[0] || (current ? 'custom' : 'none');
      const s = el('select', { class: 'bd-input', onchange: () => { set('box-shadow', SHADOWS[s.value] === 'none' ? '' : SHADOWS[s.value]); renderInspector(); } },
        ...[...Object.keys(SHADOWS), ...(named === 'custom' ? ['custom'] : [])].map((k) => el('option', { value: k, selected: k === named }, k[0].toUpperCase() + k.slice(1))));
      return el('label', { class: 'bd-field' }, el('span', { class: 'bd-de-flabel' }, 'Shadow'), s);
    }
  }

  // ------------------------------------------------------------ close

  async function close() {
    if (closed) return;
    endText();
    await flush();
    closed = true;
    window.removeEventListener('keydown', onKey, true);
    overlay.remove(); topbar.remove(); layers.remove(); inspector.remove();
    root.classList.remove('bd-designing');
    node.classList.remove('designing');
    opts.close();
  }

  return { close, reposition: () => { reposition(); paintHover(); } };
}

/** An image file as a data URL, scaled down when it is large. */
async function imageData(file) {
  const url = await new Promise((resolve, reject) => {
    const r = new FileReader();
    r.onload = () => resolve(r.result);
    r.onerror = reject;
    r.readAsDataURL(file);
  });
  if (file.size < 120 * 1024 || file.type === 'image/svg+xml') return url;
  const img = await new Promise((resolve, reject) => {
    const i = new Image();
    i.onload = () => resolve(i);
    i.onerror = reject;
    i.src = url;
  });
  const scale = Math.min(1, 1200 / Math.max(img.width, img.height));
  const c = document.createElement('canvas');
  c.width = Math.round(img.width * scale);
  c.height = Math.round(img.height * scale);
  c.getContext('2d').drawImage(img, 0, 0, c.width, c.height);
  return c.toDataURL('image/jpeg', 0.85);
}
