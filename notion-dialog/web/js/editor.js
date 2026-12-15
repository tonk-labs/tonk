// The block editor: a page's content as contenteditable blocks.
//
// Edits are applied to the local tree at once and sent to the server as
// commands (the same ones MCP exposes); text is debounced per block.

import { call, queueUpdate, flush, flushSync, newId, isBusy, noteVersions, onMerged, adoptVersion, writeAll, reportError } from './api.js';
import { h, icon, COLORS, COLOR_NAMES, MOD, mod, titleOf, pageIcon, escapeHtml } from './util.js';
import { canvasBinding, canvasView } from './canvas.js';
import { mdToHtml, htmlToMd, escapeMd, getCaret, setCaret, splitAt, caretOnEdgeLine, textLength, caretText, moveOffset } from './inline.js';
import { menu, popover, prompt, toast, topPopover } from './menus.js';
import { emojiPicker } from './emoji.js';
import { state, navigate, refreshSidebar, remember, persistSets } from './state.js';

export const TYPES = {
  paragraph: { label: 'Text', thumb: 'Aa', desc: 'Just start writing with plain text.', keys: 'text plain paragraph' },
  heading_1: { label: 'Heading 1', thumb: 'H1', desc: 'Big section heading.', ph: 'Heading 1', keys: 'h1 title' },
  heading_2: { label: 'Heading 2', thumb: 'H2', desc: 'Medium section heading.', ph: 'Heading 2', keys: 'h2 subtitle' },
  heading_3: { label: 'Heading 3', thumb: 'H3', desc: 'Small section heading.', ph: 'Heading 3', keys: 'h3' },
  bulleted_list: { label: 'Bulleted list', thumb: '•', desc: 'Create a simple bulleted list.', ph: 'List', keys: 'bullet ul unordered' },
  numbered_list: { label: 'Numbered list', thumb: '1.', desc: 'Create a list with numbering.', ph: 'List', keys: 'number ol ordered' },
  to_do: { label: 'To-do list', thumb: 'ck', desc: 'Track tasks with a to-do list.', ph: 'To-do', keys: 'todo checkbox task' },
  toggle: { label: 'Toggle list', thumb: '▸', desc: 'Toggles can hide and show content inside.', ph: 'Toggle', keys: 'collapse details' },
  quote: { label: 'Quote', thumb: '“', desc: 'Capture a quote.', ph: 'Empty quote', keys: 'blockquote citation' },
  callout: { label: 'Callout', thumb: '!', desc: 'Make writing stand out.', ph: 'Type something…', keys: 'note info warning' },
  code: { label: 'Code', thumb: '</>', desc: 'Capture a code snippet.', keys: 'snippet program' },
  page: { label: 'Page', thumb: 'pg', desc: 'Embed a sub-page inside this page.', keys: 'subpage child' },
  divider: { label: 'Divider', thumb: '—', desc: 'Visually divide blocks.', keys: 'hr line separator' },
  image: { label: 'Image', thumb: 'img', desc: 'Embed an image from a link.', keys: 'picture photo' },
  bookmark: { label: 'Web bookmark', thumb: 'url', desc: 'Save a link as a visual bookmark.', keys: 'link embed' },
  equation: { label: 'Block equation', thumb: 'TeX', desc: 'Display a standalone math equation.', keys: 'math latex formula' },
  table_of_contents: { label: 'Table of contents', thumb: 'toc', desc: 'Show an outline of your page.', keys: 'outline headings' },
};

const TEXT_TYPES = new Set(['paragraph', 'heading_1', 'heading_2', 'heading_3', 'bulleted_list', 'numbered_list', 'to_do', 'toggle', 'quote', 'callout', 'code']);
const TURN_INTO = ['paragraph', 'heading_1', 'heading_2', 'heading_3', 'bulleted_list', 'numbered_list', 'to_do', 'toggle', 'quote', 'callout', 'code'];
const CONTINUES = new Set(['bulleted_list', 'numbered_list', 'to_do', 'toggle']);
const NESTS = new Set(['paragraph', 'bulleted_list', 'numbered_list', 'to_do', 'toggle', 'quote', 'callout']);
const LANGS = ['plain text', 'bash', 'c', 'c++', 'css', 'diff', 'dialog-canvas', 'go', 'html', 'java', 'javascript', 'json', 'kotlin', 'markdown', 'nix', 'python', 'ruby', 'rust', 'shell', 'sql', 'swift', 'toml', 'typescript', 'yaml'];
const SHORTCUTS = [
  [/^#\s/, 'heading_1'], [/^##\s/, 'heading_2'], [/^###\s/, 'heading_3'],
  [/^[-*+]\s/, 'bulleted_list'], [/^1[.)]\s/, 'numbered_list'], [/^\[\s?\]\s/, 'to_do'], [/^\[x\]\s/i, 'to_do', { checked: true }],
  [/^>\s/, 'toggle'], [/^["|]\s/, 'quote'], [/^```$/, 'code'],
];

export function typeThumb(type) {
  const t = TYPES[type] || TYPES.paragraph;
  if (t.thumb === 'ck') return h('div', { class: 'mi-thumb' }, icon('checkbox', 20));
  if (t.thumb === 'pg') return h('div', { class: 'mi-thumb' }, icon('page', 20));
  if (t.thumb === 'img') return h('div', { class: 'mi-thumb' }, icon('image', 20));
  if (t.thumb === 'url') return h('div', { class: 'mi-thumb' }, icon('link', 20));
  if (t.thumb === 'toc') return h('div', { class: 'mi-thumb' }, icon('list', 20));
  return h('div', { class: 'mi-thumb', style: { fontWeight: 600 } }, t.thumb);
}

function colorClass(color) {
  if (!color || color === 'default') return '';
  return color.endsWith('_background') ? `bg-${color.replace('_background', '')}` : `col-${color}`;
}

const ctx = { pages: (id) => state.info.get(id) };

// A small, language-agnostic highlighter for code blocks.
const KW = new Set('as async await break case catch class const continue def default defer do else elif enum export extends false fn for from func function go if impl import in interface let loop match mod mut new nil none null package pub return self static struct super switch then this throw trait true try type typeof use var void while with yield'.split(' '));
function highlight(code) {
  const re = /(\/\/[^\n]*|#[^\n]*|\/\*[\s\S]*?\*\/)|("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`)|(\b\d[\d_.]*\b)|([A-Za-z_][\w]*)(?=\s*\()|([A-Za-z_][\w]*)/g;
  let out = '';
  let last = 0;
  let m;
  while ((m = re.exec(code))) {
    out += escapeHtml(code.slice(last, m.index));
    const [all, com, str, num, fn, word] = m;
    if (com) out += `<span class="tok-com">${escapeHtml(com)}</span>`;
    else if (str) out += `<span class="tok-str">${escapeHtml(str)}</span>`;
    else if (num) out += `<span class="tok-num">${escapeHtml(num)}</span>`;
    else if (fn) out += KW.has(fn) ? `<span class="tok-kw">${fn}</span>` : `<span class="tok-fn">${fn}</span>`;
    else if (word) out += KW.has(word) ? `<span class="tok-kw">${word}</span>` : /^[A-Z]/.test(word) ? `<span class="tok-type">${word}</span>` : word;
    last = m.index + all.length;
  }
  return out + escapeHtml(code.slice(last));
}

export class Editor {
  // host: element to render into. page: get_page result.
  // opts: { scope (element for box selection), reload(), onTitleFocus() }
  constructor(host, page, opts = {}) {
    this.host = host;
    this.opts = opts;
    this.selected = new Set();
    this.dbEls = new Map();
    this.wrap = h('div', { style: { position: 'relative' } });
    this.el = h('div', { class: 'editor-root' });
    this.gutter = h('div', { class: 'gutter' },
      h('button', { title: 'Click to add below\nAlt-click to add above', onclick: (e) => this.gutterAdd(e) }, icon('plus')),
      h('button', { class: 'drag', title: 'Drag to move\nClick to open menu', onmousedown: (e) => this.dragStart(e) }, icon('drag')));
    this.wrap.append(this.el, this.gutter);
    host.append(this.wrap, h('div', { class: 'editor-click-area', onclick: () => this.clickBelow() }));
    this.setPage(page);
    this.bind();
    this.offMerged = onMerged((m) => this.applyMerged(m));
  }

  setPage(page) {
    this.page = page;
    this.readOnly = !!(page.locked || page.trashed || this.opts.readOnly);
    this.nodes = new Map();
    const walk = (list, parent) => {
      for (const b of list) {
        if (b.type !== 'page' && b.type !== 'database') b.children = b.children || [];
        this.nodes.set(b.id, { b, parent });
        remember(b.type === 'page' || b.type === 'database' ? { id: b.id, title: b.text, icon: b.icon, type: b.type } : null);
        if (b.children) walk(b.children, b.id);
      }
    };
    walk(page.blocks || [], page.id);
    noteVersions(page.blocks);
    this.render();
  }

  // Apply a fresh copy of the page from the server, keeping the caret and
  // any text not yet sent or not yet answered.
  update(page) {
    // Keep a running canvas and its local UI state when only its data changed.
    if (this.el.querySelector('dialog-canvas') &&
        this.readOnly === !!(page.locked || page.trashed || this.opts.readOnly) &&
        JSON.stringify(page.blocks) === JSON.stringify(this.page.blocks) &&
        JSON.stringify(page.comments) === JSON.stringify(this.page.comments)) return;
    const keep = new Map();
    for (const [id, { b }] of this.nodes) if (isBusy(id)) keep.set(id, b.text);
    const walk = (list) => { for (const b of list) { if (keep.has(b.id)) b.text = keep.get(b.id); if (b.children) walk(b.children); } };
    walk(page.blocks || []);
    this.withCaret(() => this.setPage(page));
  }

  // A save of this tab's came back merged with others' edits: show them,
  // unless the block changed here since.
  applyMerged({ key, sent, text, heads }) {
    const b = this.get(key);
    if (!b || b.text !== sent) return;
    b.text = text;
    adoptVersion(key, heads);
    this.withCaret(() => this.rerender(key));
  }

  // Run `render`, which may redraw the block holding the caret, and put
  // the caret back beside the same characters.
  withCaret(render) {
    const focus = this.caretState();
    const before = focus && caretText(this.txtEl(focus.id));
    render();
    if (!focus) return;
    const t = this.txtEl(focus.id);
    if (!t) return;
    const after = caretText(t);
    if (t === document.activeElement && after === before) return;
    this.focus(focus.id, moveOffset(before, after, focus.start), moveOffset(before, after, focus.end));
  }

  caretState() {
    const t = document.activeElement;
    if (!t || !this.el.contains(t) || !t.classList.contains('txt')) return null;
    const c = getCaret(t);
    return { id: t.closest('.block').dataset.id, start: c?.start ?? 0, end: c?.end ?? 0 };
  }

  destroy() {
    this.offMerged?.();
    document.removeEventListener('keydown', this.docKey, true);
    document.removeEventListener('mousedown', this.docDown);
    document.removeEventListener('selectionchange', this.selChange);
    this.toolbar?.close();
  }

  // ------------------------------------------------------------------
  // Tree helpers

  get(id) { return this.nodes.get(id)?.b; }
  listOf(parent) { return parent === this.page.id ? this.page.blocks : this.get(parent)?.children; }
  locate(id) {
    const n = this.nodes.get(id);
    if (!n) return null;
    const list = this.listOf(n.parent);
    return { parent: n.parent, list, index: list.indexOf(n.b) };
  }
  isOpen(b) { return state.openToggles.has(b.id); }

  // Blocks in document order, skipping the insides of closed toggles.
  flat() {
    const out = [];
    const walk = (list) => {
      for (const b of list) {
        out.push(b);
        if (b.children && (b.type !== 'toggle' || this.isOpen(b))) walk(b.children);
      }
    };
    walk(this.page.blocks);
    return out;
  }
  prevOf(id, pred = () => true) {
    const f = this.flat();
    for (let i = f.findIndex((b) => b.id === id) - 1; i >= 0; i--) if (pred(f[i])) return f[i];
    return null;
  }
  nextOf(id, pred = () => true) {
    const f = this.flat();
    const i0 = f.findIndex((b) => b.id === id);
    for (let i = i0 + 1; i < f.length; i++) if (pred(f[i])) return f[i];
    return null;
  }
  isText(b) { return b && TEXT_TYPES.has(b.type); }
  ancestors(id) {
    const out = [];
    let p = this.nodes.get(id)?.parent;
    while (p && p !== this.page.id) { out.push(p); p = this.nodes.get(p)?.parent; }
    return out;
  }
  // Selected ids with no selected ancestor, in document order.
  topSelected() {
    return this.flat().filter((b) => this.selected.has(b.id) && !this.ancestors(b.id).some((a) => this.selected.has(a))).map((b) => b.id);
  }

  insertLocal(b, parent, index) {
    if (b.type !== 'page' && b.type !== 'database') b.children = b.children || [];
    this.listOf(parent).splice(index, 0, b);
    this.nodes.set(b.id, { b, parent });
    const walk = (kids) => { for (const c of kids || []) { this.nodes.set(c.id, { b: c, parent: b.id }); walk(c.children); } };
    walk(b.children);
  }
  removeLocal(id) {
    const loc = this.locate(id);
    if (!loc) return;
    loc.list.splice(loc.index, 1);
    const drop = (b) => { this.nodes.delete(b.id); for (const c of b.children || []) drop(c); };
    drop(this.get(id) || { id });
  }
  moveLocal(id, parent, index) {
    const b = this.get(id);
    const loc = this.locate(id);
    loc.list.splice(loc.index, 1);
    const list = this.listOf(parent);
    list.splice(Math.min(index, list.length), 0, b);
    this.nodes.get(id).parent = parent;
  }

  async send(cmds) {
    if (!cmds.length) return null;
    try {
      flushSync();
      const out = await writeAll(cmds);
      this.opts.onEdit?.();
      return out;
    } catch (e) {
      reportError(e);
      this.opts.reload?.();
      return null;
    }
  }

  // ------------------------------------------------------------------
  // Rendering

  updateCanvasLayout() {
    // Child-page links and empty editing lines are common on app pages.
    // A second canvas, inline database, or authored document block is content.
    const content = this.page.blocks.filter(b =>
      b.type !== 'page' && !(b.type === 'database' && !b.inline) &&
      !(b.type === 'paragraph' && !b.text?.trim() && !b.children?.length));
    this.el.classList.toggle('canvas-page', content.length === 1 &&
      content[0].type === 'code' && !!canvasBinding(content[0].language));
  }

  render() {
    this.updateCanvasLayout();
    const scroll = this.host.closest('.scroller, .peek-scroll');
    const top = scroll?.scrollTop;
    this.el.textContent = '';
    this.renderList(this.page.blocks, this.el, 0);
    if (scroll) scroll.scrollTop = top;
    this.hideGutter();
  }

  renderList(list, into, depth) {
    let num = 0;
    for (const b of list) {
      num = b.type === 'numbered_list' ? num + 1 : 0;
      into.append(this.renderBlock(b, depth, num));
    }
  }

  blockEl(id) { return this.el.querySelector(`.block[data-id="${CSS.escape(id)}"]`); }
  txtEl(id) { return this.blockEl(id)?.querySelector(':scope > .bc .txt'); }

  rerender(id) {
    const old = this.blockEl(id);
    const b = this.get(id);
    if (!old || !b) return this.render();
    const depth = Number(old.dataset.depth || 0);
    const loc = this.locate(id);
    let num = 0;
    for (let i = 0; i <= loc.index; i++) num = loc.list[i].type === 'numbered_list' ? num + 1 : 0;
    old.replaceWith(this.renderBlock(b, depth, num));
    this.updateCanvasLayout();
  }

  // A table's rows are its children; each row holds its cells. The first
  // row is the header.
  renderTable(b) {
    const ro = this.readOnly;
    const rows = b.children || [];
    const cols = Math.max(1, ...rows.map((r) => (r.cells || []).length));
    const table = h('table', { class: 'tbl' });
    rows.forEach((r, i) => {
      const tr = h('tr', { dataset: { row: r.id } });
      for (let c = 0; c < cols; c++) {
        const cell = h(i === 0 ? 'th' : 'td', { class: 'cell', contenteditable: ro ? 'false' : 'true', spellcheck: 'true' });
        cell.innerHTML = mdToHtml((r.cells || [])[c] || '', ctx);
        tr.append(cell);
      }
      table.append(tr);
    });
    const wrap = h('div', { class: 'tbl-wrap' }, table);
    if (ro) return wrap;
    const add = h('button', { class: 'tbl-add', onclick: () => this.addTableRow(b, cols) }, icon('plus', 12), 'New row');
    return h('div', {}, wrap, add);
  }

  addTableRow(b, cols) {
    const row = this.insertAt(b.id, b.children.length, { type: 'table_row', cells: Array(cols).fill('') }, { focus: false });
    row.text = tableRow(row.cells);
    this.blockEl(b.id)?.querySelector(`tr[data-row="${CSS.escape(row.id)}"] .cell`)?.focus();
  }

  onCellInput(cell) {
    const tr = cell.closest('tr');
    const row = this.get(tr.dataset.row);
    if (!row) return;
    row.cells = [...tr.children].map((td) => htmlToMd(td));
    row.text = tableRow(row.cells);
    this.queue('update_block', `${row.id}:cells`, { id: row.id, cells: row.cells });
  }

  // Tab and Shift-Tab move between cells; Enter moves down a row.
  onCellKey(e, cell) {
    const cells = [...cell.closest('table').querySelectorAll('.cell')];
    const at = cells.indexOf(cell);
    const width = cell.parentElement.children.length;
    let to = null;
    if (e.key === 'Tab') to = cells[at + (e.shiftKey ? -1 : 1)];
    else if (e.key === 'Enter' && !e.shiftKey) to = cells[at + width] || cell;
    else return;
    e.preventDefault();
    if (to && to !== cell) {
      to.focus();
      setCaret(to, textLength(to));
    }
  }

  makeTxt(b, extraClass = '') {
    const t = h('div', {
      class: `txt ${extraClass}`,
      contenteditable: this.readOnly ? 'false' : 'true',
      spellcheck: 'true',
      dataset: { placeholder: (TYPES[b.type] || {}).ph || "Type '/' for commands" },
    });
    if (b.type !== 'paragraph') t.classList.add('ph');
    t.innerHTML = mdToHtml(b.text, ctx);
    return t;
  }

  renderBlock(b, depth, num) {
    const el = h('div', { class: `block t-${b.type} ${colorClass(b.color)} depth-${depth}`, dataset: { id: b.id, depth } });
    if (this.selected.has(b.id)) el.classList.add('selected');
    const bc = h('div', { class: 'bc' });
    el.append(bc);
    const ro = this.readOnly;
    switch (b.type) {
      case 'bulleted_list':
        bc.append(h('div', { class: 'marker bullet' }), this.makeTxt(b));
        break;
      case 'numbered_list': {
        const style = depth % 3;
        const label = style === 1 ? String.fromCharCode(96 + ((num - 1) % 26) + 1) : style === 2 ? roman(num) : String(num);
        bc.append(h('div', { class: 'marker number' }, `${label}.`), this.makeTxt(b));
        break;
      }
      case 'to_do': {
        const box = h('div', { class: `checkbox ${b.checked ? 'on' : ''}`, role: 'checkbox', 'aria-checked': String(!!b.checked) }, b.checked ? icon('check', 12) : null);
        box.addEventListener('mousedown', (e) => e.preventDefault());
        box.addEventListener('click', () => { if (!ro) this.setChecked(b, !b.checked); });
        bc.append(h('div', { class: 'marker check' }, box), this.makeTxt(b));
        if (b.checked) el.classList.add('checked');
        break;
      }
      case 'toggle': {
        if (this.isOpen(b)) el.classList.add('open');
        bc.append(h('div', { class: 'marker tog' },
          h('button', { onmousedown: (e) => e.preventDefault(), onclick: () => this.toggleOpen(b) }, icon('chevronRight', 12))), this.makeTxt(b));
        break;
      }
      case 'callout': {
        if (b.children?.length) el.classList.add('has-children');
        bc.append(h('div', { class: 'callout-icon', onclick: (e) => !ro && emojiPicker(e.currentTarget, (em) => this.updateBlock(b, { icon: em || '💡' }), { removable: false }) }, b.icon || '💡'),
          this.makeTxt(b));
        break;
      }
      case 'code': {
        const code = h('code', {
          class: 'txt', contenteditable: ro ? 'false' : 'true', spellcheck: 'false',
          dataset: { placeholder: '' }, html: highlight(b.text || ''),
        });
        const pre = h('pre', {}, code);
        const bar = h('div', { class: 'code-bar' },
          h('button', { onclick: (e) => !ro && this.languageMenu(e.currentTarget, b) }, b.language || 'plain text', icon('chevronDown', 10)),
          h('button', { onclick: () => { navigator.clipboard?.writeText(b.text || ''); toast('Copied code'); } }, 'Copy'));
        const binding = canvasBinding(b.language);
        if (binding) {
          el.classList.add('canvas-block');
          const preview = canvasView(b, binding, ro);
          const source = h('details', {}, h('summary', {}, 'Canvas source'), bar, pre);
          source.addEventListener('toggle', () => {
            if (!source.open && preview.source !== b.text) this.rerender(b.id);
          });
          bc.append(preview, source);
        } else {
          bc.append(bar, pre);
        }
        break;
      }
      case 'divider':
        bc.append(h('hr', {}));
        bc.tabIndex = -1;
        break;
      case 'image': {
        if (b.url) {
          const cap = h('figcaption', { contenteditable: ro ? 'false' : 'true', class: 'cap' }, b.caption || '');
          cap.dataset.placeholder = 'Write a caption…';
          bc.append(h('figure', {}, h('img', { src: b.url, alt: b.caption || '', draggable: 'false', loading: 'lazy' }), cap));
        } else {
          bc.append(h('button', { class: 'embed-empty', onclick: (e) => !ro && this.askUrl(e.currentTarget, b, 'Paste an image link…', 'Embed image') }, icon('image'), 'Add an image'));
        }
        break;
      }
      case 'bookmark': {
        if (b.url) {
          let host = b.url;
          try { host = new URL(b.url).hostname; } catch {}
          bc.append(h('a', { class: 'bookmark', href: b.url, target: '_blank', rel: 'noopener' },
            h('div', { class: 'bm-body' },
              h('div', { class: 'bm-title' }, b.caption || host),
              h('div', { class: 'bm-url' }, b.url))));
        } else {
          bc.append(h('button', { class: 'embed-empty', onclick: (e) => !ro && this.askUrl(e.currentTarget, b, 'Paste in https://…', 'Create bookmark') }, icon('link'), 'Add a web bookmark'));
        }
        break;
      }
      case 'equation':
        bc.append(h('div', { class: 'equation', onclick: (e) => !ro && this.editEquation(e.currentTarget, b) },
          b.text ? b.text : h('span', { class: 'ph' }, 'Add a TeX equation')));
        break;
      case 'table_of_contents':
        bc.append(this.renderToc());
        break;
      case 'table':
        bc.append(this.renderTable(b));
        break;
      case 'page':
        bc.append(h('div', { class: 'page-link', onclick: () => navigate(b.id) },
          h('span', { class: 'pl-icon' }, pageIcon({ icon: b.icon, type: 'page' }, 18)),
          h('span', { class: `pl-title ${b.text ? '' : 'untitled'}` }, titleOf({ title: b.text }))));
        break;
      case 'database': {
        if (b.inline) {
          bc.append(this.inlineDatabase(b));
        } else {
          bc.append(h('div', { class: 'page-link', onclick: () => navigate(b.id) },
            h('span', { class: 'pl-icon' }, pageIcon({ icon: b.icon, type: 'database' }, 18)),
            h('span', { class: `pl-title ${b.text ? '' : 'untitled'}` }, titleOf({ title: b.text }))));
        }
        break;
      }
      default:
        bc.append(this.makeTxt(b));
    }
    if (b.children && b.type !== 'table') {
      const kids = h('div', { class: 'children' });
      if (b.type === 'toggle' && this.isOpen(b) && !b.children.length && !ro) {
        kids.append(h('div', { class: 'toggle-empty', onclick: () => this.addChild(b) }, 'Empty toggle. Click or drop blocks inside.'));
      }
      this.renderList(b.children, kids, depth + 1);
      if (b.children.length || kids.childNodes.length) el.append(kids);
    }
    const open = (this.page.comments || []).filter((c) => c.target === b.id && !c.resolved).length;
    if (open && this.opts.onBlockComments) {
      const bubble = h('button', {
        class: 'block-comments', title: 'Open comments',
        onmousedown: (e) => e.preventDefault(),
        onclick: (e) => { e.stopPropagation(); this.opts.onBlockComments(b.id, bubble); },
      }, icon('comment', 14), String(open));
      el.append(bubble);
    }
    return el;
  }

  inlineDatabase(b) {
    let host = this.dbEls.get(b.id);
    if (!host) {
      host = h('div', { class: 'db-host', style: { width: '100%' } });
      this.dbEls.set(b.id, host);
      import('./database.js').then((m) => m.mountDatabase(host, b.id, { inline: true }));
    }
    return host;
  }

  renderToc() {
    const heads = this.flat().filter((x) => /^heading_/.test(x.type) && x.text);
    const box = h('div', { class: 'toc' });
    if (!heads.length) box.append(h('div', { class: 'empty' }, 'Add headings to create a table of contents.'));
    for (const x of heads) {
      box.append(h('a', { class: `l${x.type.slice(-1)}`, onclick: () => this.blockEl(x.id)?.scrollIntoView({ behavior: 'smooth', block: 'center' }) }, titleOf({ title: x.text })));
    }
    return box;
  }

  refreshTocs() {
    for (const el of this.el.querySelectorAll('.block.t-table_of_contents > .bc')) {
      el.textContent = '';
      el.append(this.renderToc());
    }
  }

  // ------------------------------------------------------------------
  // Focus

  focus(id, start = null, end = start) {
    const t = this.txtEl(id);
    if (!t) {
      const el = this.blockEl(id);
      if (el) this.select([id]);
      return;
    }
    t.focus({ preventScroll: true });
    const len = textLength(t);
    const s = start == null ? len : Math.min(start, len);
    const e = end == null ? s : Math.min(end, len);
    try { setCaret(t, s, e); } catch {}
    const r = t.getBoundingClientRect();
    if (r.bottom > window.innerHeight - 40 || r.top < 60) t.scrollIntoView({ block: 'nearest' });
  }

  focusAtX(b, x, edge) {
    const t = this.txtEl(b.id);
    if (!t) return this.select([b.id]);
    t.focus({ preventScroll: true });
    const r = t.getBoundingClientRect();
    const y = edge === 'top' ? r.top + 8 : r.bottom - 8;
    let pos = null;
    if (document.caretPositionFromPoint) {
      const p = document.caretPositionFromPoint(Math.max(r.left + 1, Math.min(x, r.right - 1)), y);
      if (p && t.contains(p.offsetNode)) pos = { node: p.offsetNode, offset: p.offset };
    } else if (document.caretRangeFromPoint) {
      const p = document.caretRangeFromPoint(Math.max(r.left + 1, Math.min(x, r.right - 1)), y);
      if (p && t.contains(p.startContainer)) pos = { node: p.startContainer, offset: p.startOffset };
    }
    if (pos) {
      const range = document.createRange();
      range.setStart(pos.node, pos.offset);
      range.collapse(true);
      const sel = window.getSelection();
      sel.removeAllRanges();
      sel.addRange(range);
    } else {
      setCaret(t, edge === 'top' ? 0 : textLength(t));
    }
    t.scrollIntoView({ block: 'nearest' });
  }

  focusFirst() {
    const first = this.flat().find((b) => this.isText(b));
    if (first) this.focus(first.id, 0);
    else this.insertAt(this.page.id, 0, { type: 'paragraph', text: '' });
  }

  clickBelow() {
    if (this.readOnly) return;
    const list = this.page.blocks;
    const last = list[list.length - 1];
    if (last && last.type === 'paragraph' && !last.text && !last.children?.length) return this.focus(last.id, 0);
    this.insertAt(this.page.id, list.length, { type: 'paragraph', text: '' });
  }

  // Insert one block locally and on the server, then focus it.
  insertAt(parent, index, spec, { focus = true, extra = [] } = {}) {
    const list = this.listOf(parent);
    const b = { id: newId(), checked: spec.type === 'to_do' ? false : undefined, ...spec };
    if (b.checked === undefined) delete b.checked;
    const neighbour = list[index - 1];
    const after = neighbour ? neighbour.id : null;
    const before = !neighbour && list[index] ? list[index].id : null;
    this.insertLocal(b, parent, index);
    this.render();
    if (focus) this.focus(b.id, 0);
    const args = { parent, blocks: [specOf(b)] };
    if (after) args.after = after;
    else if (before) args.before = before;
    this.send([...extra, ['insert_blocks', args]]);
    return b;
  }

  addChild(b) {
    if (b.type === 'toggle' && !this.isOpen(b)) this.toggleOpen(b);
    this.insertAt(b.id, b.children.length, { type: 'paragraph', text: '' });
  }

  // ------------------------------------------------------------------
  // Block updates

  updateBlock(b, fields, { render = true } = {}) {
    Object.assign(b, fields);
    for (const [k, v] of Object.entries(fields)) if (v === null) delete b[k];
    if (render) this.rerender(b.id);
    return this.send([['update_block', { id: b.id, ...fields }]]);
  }

  setChecked(b, checked) {
    b.checked = checked;
    const el = this.blockEl(b.id);
    el?.classList.toggle('checked', checked);
    const box = el?.querySelector(':scope > .bc .checkbox');
    if (box) {
      box.classList.toggle('on', checked);
      box.textContent = '';
      if (checked) box.append(icon('check', 12));
    }
    this.send([['update_block', { id: b.id, checked }]]);
  }

  toggleOpen(b) {
    if (state.openToggles.has(b.id)) state.openToggles.delete(b.id);
    else state.openToggles.add(b.id);
    persistSets();
    this.rerender(b.id);
  }

  turnInto(ids, type) {
    const cmds = [];
    let focusId = null;
    for (const id of ids) {
      const b = this.get(id);
      if (!b || !this.isText(b) || b.type === type) continue;
      if (type === 'code') b.text = plainOf(b.text);
      b.type = type;
      const args = { id, type };
      if (type === 'code') args.text = b.text;
      if (type === 'to_do' && b.checked === undefined) { b.checked = false; }
      cmds.push(['update_block', args]);
      focusId = id;
    }
    const caret = this.caretState();
    this.render();
    if (caret) this.focus(caret.id, caret.start, caret.end);
    else if (this.selected.size) this.paintSelection();
    else if (focusId) this.focus(focusId);
    this.send(cmds);
  }

  setColor(ids, color) {
    const cmds = [];
    for (const id of ids) {
      const b = this.get(id);
      if (!b) continue;
      b.color = color === 'default' ? undefined : color;
      cmds.push(['update_block', { id, color: color === 'default' ? null : color }]);
    }
    this.render();
    this.paintSelection();
    this.send(cmds);
  }

  async duplicate(ids) {
    await flush();
    let last = null;
    for (const id of ids) {
      const res = await this.send([['duplicate', { id }]]);
      last = res?.[0]?.id || last;
    }
    await this.opts.reload?.();
    if (ids.some((id) => ['page', 'database'].includes(this.get(id)?.type))) refreshSidebar();
    if (last) this.select([last]);
  }

  deleteBlocks(ids) {
    if (!ids.length) return;
    const pages = ids.filter((id) => ['page', 'database'].includes(this.get(id)?.type));
    const blocks = ids.filter((id) => !pages.includes(id));
    const focusTarget = this.prevOf(ids[0], (b) => this.isText(b) && !ids.includes(b.id) && !this.ancestors(b.id).some((a) => ids.includes(a)));
    for (const id of ids) this.removeLocal(id);
    this.selected.clear();
    this.render();
    if (focusTarget) this.focus(focusTarget.id);
    const cmds = [];
    if (blocks.length) cmds.push(['delete_blocks', { ids: blocks }]);
    for (const id of pages) cmds.push(['trash_page', { id }]);
    this.send(cmds).then(() => { if (pages.length) refreshSidebar(); });
  }

  // Move ids (in order) under parent at index.
  moveBlocks(ids, parent, index) {
    const list = this.listOf(parent);
    const anchorAfter = list.slice(0, index).reverse().find((x) => !ids.includes(x.id));
    const anchorBefore = list.slice(index).find((x) => !ids.includes(x.id));
    let at = anchorAfter ? list.indexOf(anchorAfter) + 1 : 0;
    for (const id of ids) {
      const loc = this.locate(id);
      if (loc.parent === parent && loc.index < at) at--;
      this.moveLocal(id, parent, at);
      at++;
    }
    const args = { ids, parent };
    if (anchorAfter) args.after = anchorAfter.id;
    else if (anchorBefore) args.before = anchorBefore.id;
    this.render();
    this.paintSelection();
    return this.send([['move_blocks', args]]);
  }

  moveUpDown(ids, dir) {
    const first = this.locate(ids[0]);
    if (!first || ids.some((id) => this.locate(id).parent !== first.parent)) return;
    const idx = ids.map((id) => this.locate(id).index);
    const lo = Math.min(...idx);
    const hi = Math.max(...idx);
    if (dir < 0 && lo === 0) return;
    if (dir > 0 && hi >= first.list.length - 1) return;
    const target = dir < 0 ? lo - 1 : hi + 2;
    const caret = this.caretState();
    this.moveBlocks(ids, first.parent, target);
    if (caret) this.focus(caret.id, caret.start, caret.end);
  }

  indent(ids) {
    const caret = this.caretState();
    const loc = this.locate(ids[0]);
    if (!loc || loc.index === 0) return;
    const prev = loc.list[loc.index - 1];
    if (!NESTS.has(prev.type)) return;
    if (prev.type === 'toggle' && !this.isOpen(prev)) { state.openToggles.add(prev.id); persistSets(); }
    for (const id of ids) this.moveLocal(id, prev.id, prev.children.length);
    this.render();
    if (caret) this.focus(caret.id, caret.start, caret.end);
    this.paintSelection();
    this.send([['move_blocks', { ids, parent: prev.id }]]);
  }

  outdent(ids) {
    const caret = this.caretState();
    const loc = this.locate(ids[0]);
    if (!loc || loc.parent === this.page.id) return;
    const parent = this.get(loc.parent);
    if (!parent || parent.type === 'page') return;
    const ploc = this.locate(parent.id);
    const lastIdx = Math.max(...ids.map((id) => this.locate(id).index));
    const following = loc.list.slice(lastIdx + 1).map((x) => x.id);
    ids.forEach((id, i) => this.moveLocal(id, ploc.parent, ploc.index + 1 + i));
    const host = this.get(ids[ids.length - 1]);
    const cmds = [['move_blocks', { ids, parent: ploc.parent, after: parent.id }]];
    if (following.length && NESTS.has(host.type)) {
      for (const f of following) this.moveLocal(f, host.id, host.children.length);
      cmds.push(['move_blocks', { ids: following, parent: host.id }]);
    }
    this.render();
    if (caret) this.focus(caret.id, caret.start, caret.end);
    this.paintSelection();
    this.send(cmds);
  }

  // ------------------------------------------------------------------
  // Events

  bind() {
    this.el.addEventListener('input', (e) => this.onInput(e));
    this.el.addEventListener('keydown', (e) => this.onKey(e));
    this.el.addEventListener('paste', (e) => this.onPaste(e));
    this.el.addEventListener('copy', (e) => this.onCopy(e));
    this.el.addEventListener('focusin', (e) => {
      const t = e.target.closest?.('.txt');
      if (t && t.closest('.t-paragraph')) t.classList.add('ph');
      if (this.selected.size) this.clearSelection();
    });
    this.el.addEventListener('focusout', (e) => {
      const t = e.target.closest?.('.txt');
      if (!t) return;
      if (t.closest('.t-paragraph')) t.classList.remove('ph');
      if (t.tagName === 'CODE') {
        const b = this.get(t.closest('.block').dataset.id);
        if (b) t.innerHTML = highlight(b.text || '');
      }
      setTimeout(() => { if (!this.el.contains(document.activeElement)) this.closeSlash(); }, 0);
    });
    this.el.addEventListener('click', (e) => {
      const m = e.target.closest('a.mention');
      if (m) { e.preventDefault(); navigate(m.dataset.page); return; }
      const a = e.target.closest('.txt a[href]');
      if (a && (e.metaKey || e.ctrlKey || this.readOnly)) { e.preventDefault(); window.open(a.href, '_blank', 'noopener'); }
      const cm = e.target.closest('.comment-mark');
      if (cm) document.dispatchEvent(new CustomEvent('show-comment', { detail: cm.dataset.comment }));
    });
    this.wrap.addEventListener('mousemove', (e) => this.onHover(e));
    this.wrap.addEventListener('mouseleave', () => { if (!this.dragging) this.hideGutter(); });
    this.el.addEventListener('mousedown', (e) => this.onTextMouseDown(e));
    const scope = this.opts.scope || this.host;
    scope.addEventListener('mousedown', (e) => this.onScopeMouseDown(e));
    this.docKey = (e) => this.onDocKey(e);
    this.docDown = (e) => {
      if (!this.selected.size) return;
      if (e.target.closest?.('.gutter, .pop, .layer')) return;
      if (this.el.contains(e.target) && e.shiftKey) return;
      this.clearSelection();
    };
    this.selChange = () => this.onSelectionChange();
    document.addEventListener('keydown', this.docKey, true);
    document.addEventListener('mousedown', this.docDown);
    document.addEventListener('selectionchange', this.selChange);
  }

  ctxOf(target) {
    const t = target.closest?.('.txt');
    if (!t || !this.el.contains(t)) return null;
    const el = t.closest('.block');
    const b = this.get(el.dataset.id);
    return b ? { t, el, b } : null;
  }

  onInput(e) {
    const cell = e.target.closest?.('.tbl .cell');
    if (cell && this.el.contains(cell)) return this.onCellInput(cell);
    const cap = e.target.closest?.('figcaption.cap');
    if (cap) {
      const b = this.get(cap.closest('.block').dataset.id);
      b.caption = cap.textContent;
      this.queue('update_block', `${b.id}:caption`, { id: b.id, caption: b.caption });
      return;
    }
    const c = this.ctxOf(e.target);
    if (!c) return;
    const { t, b } = c;
    if (b.type === 'code') {
      b.text = t.textContent.replace(/​/g, '');
      this.queue('update_block', b.id, { id: b.id, text: b.text });
      return;
    }
    if (e.inputType === 'insertText' && e.data?.endsWith(' ') && this.markdownShortcut(b, t)) return;
    if (e.inputType === 'insertText' && /[*`~]/.test(e.data || '')) this.inlineShortcut(t);
    if (b.type === 'paragraph' && t.textContent === '---') return this.makeDivider(b);
    if (b.type !== 'code' && t.textContent === '```') return this.applyShortcut(b, t, 'code', 3);
    b.text = htmlToMd(t);
    this.queue('update_block', b.id, { id: b.id, text: b.text });
    if (/^heading_/.test(b.type)) this.refreshTocs();
    if (e.inputType === 'insertText' && e.data === '/') this.openSlash(b, t);
    else if (e.inputType === 'insertText' && e.data === '@') this.openMention(b, t);
    else if (this.slash) this.updateSlash();
  }

  markdownShortcut(b, t) {
    const plain = t.textContent;
    const caret = getCaret(t)?.start;
    for (const [re, type, extra] of SHORTCUTS) {
      const m = plain.match(re);
      if (m && caret === m[0].length && (b.type === 'paragraph' || type !== b.type)) {
        if (type === 'to_do' && b.type === 'to_do') continue;
        this.applyShortcut(b, t, type, m[0].length, extra);
        return true;
      }
    }
    return false;
  }

  applyShortcut(b, t, type, strip, extra = {}) {
    const rest = splitAt(t, strip)[1];
    b.text = type === 'code' ? plainOf(rest) : rest;
    b.type = type;
    Object.assign(b, extra);
    if (type === 'to_do' && b.checked === undefined) b.checked = false;
    this.rerender(b.id);
    this.focus(b.id, 0);
    const args = { id: b.id, type, text: b.text, ...extra };
    this.send([['update_block', args]]);
  }

  makeDivider(b) {
    b.type = 'divider';
    b.text = '';
    const loc = this.locate(b.id);
    this.insertAt(loc.parent, loc.index + 1, { type: 'paragraph', text: '' }, { extra: [['update_block', { id: b.id, type: 'divider', text: '' }]] });
  }

  // **bold**, *italic*, `code`, ~~strike~~ typed inline.
  inlineShortcut(t) {
    const sel = window.getSelection();
    if (!sel.rangeCount || !sel.isCollapsed) return;
    const node = sel.anchorNode;
    if (!node || node.nodeType !== Node.TEXT_NODE || node.parentNode.closest('code, a')) return;
    const before = node.nodeValue.slice(0, sel.anchorOffset);
    const rules = [[/\*\*([^*]+)\*\*$/, 'b'], [/(?:^|[^*])\*([^*]+)\*$/, 'i'], [/`([^`]+)`$/, 'code'], [/~~([^~]+)~~$/, 's'], [/(?:^|[^~])~([^~]+)~$/, 's']];
    for (const [re, tag] of rules) {
      const m = before.match(re);
      if (!m) continue;
      const full = m[0].startsWith('*') || m[0].startsWith('`') || m[0].startsWith('~') ? m[0] : m[0].slice(1);
      const start = before.length - full.length;
      const range = document.createRange();
      range.setStart(node, start);
      range.setEnd(node, sel.anchorOffset);
      range.deleteContents();
      const el = document.createElement(tag);
      el.textContent = m[1];
      range.insertNode(el);
      const space = document.createTextNode('​');
      el.after(space);
      const r2 = document.createRange();
      r2.setStart(space, 1);
      r2.collapse(true);
      sel.removeAllRanges();
      sel.addRange(r2);
      return;
    }
  }

  onKey(e) {
    if (e.defaultPrevented || e.isComposing) return;
    const cell = e.target.closest?.('.tbl .cell');
    if (cell) return this.onCellKey(e, cell);
    const c = this.ctxOf(e.target);
    if (!c) return;
    const { t, b } = c;
    this.hideGutter();
    const k = e.key;
    const m = mod(e);
    if (k === 'Enter' && !m && !e.altKey) {
      if (b.type === 'code' || e.shiftKey) { e.preventDefault(); insertNewline(t); return; }
      e.preventDefault();
      this.enter(b, t);
      return;
    }
    if (k === 'Enter' && m) {
      e.preventDefault();
      if (b.type === 'to_do') this.setChecked(b, !b.checked);
      else if (b.type === 'toggle') this.toggleOpen(b), this.focus(b.id);
      else if (b.type === 'code') { const loc = this.locate(b.id); this.insertAt(loc.parent, loc.index + 1, { type: 'paragraph', text: '' }); }
      return;
    }
    if (k === 'Backspace' && !m) {
      const cs = getCaret(t);
      if (cs && cs.collapsed && cs.start === 0) { e.preventDefault(); this.backspace(b, t); }
      return;
    }
    if (k === 'Delete') {
      const cs = getCaret(t);
      if (cs && cs.collapsed && cs.end >= textLength(t)) { e.preventDefault(); this.mergeNext(b); }
      return;
    }
    if (k === 'Tab' && !m) {
      e.preventDefault();
      if (b.type === 'code' && !e.shiftKey) { document.execCommand('insertText', false, '  '); return; }
      if (e.shiftKey) this.outdent([b.id]); else this.indent([b.id]);
      return;
    }
    if ((k === 'ArrowUp' || k === 'ArrowDown') && !e.shiftKey && !m && !e.altKey) {
      const up = k === 'ArrowUp';
      if (!caretOnEdgeLine(t, up ? 'top' : 'bottom')) return;
      const target = up ? this.prevOf(b.id, (x) => this.isText(x) || x.type !== 'database') : this.nextOf(b.id, (x) => this.isText(x) || x.type !== 'database');
      if (!target) {
        if (up && this.opts.onTitleFocus) { e.preventDefault(); this.opts.onTitleFocus(); }
        return;
      }
      e.preventDefault();
      const sel = window.getSelection();
      const rect = sel.rangeCount ? sel.getRangeAt(0).getBoundingClientRect() : null;
      const x = rect && rect.left ? rect.left : t.getBoundingClientRect().left;
      if (this.isText(target)) this.focusAtX(target, x, up ? 'bottom' : 'top');
      else { t.blur(); this.select([target.id]); }
      return;
    }
    if ((k === 'ArrowUp' || k === 'ArrowDown') && e.shiftKey && !m) {
      const cs = getCaret(t);
      const atEdge = k === 'ArrowUp' ? cs?.start === 0 : cs?.end >= textLength(t);
      if (atEdge) { e.preventDefault(); t.blur(); window.getSelection().removeAllRanges(); this.select([b.id]); }
      return;
    }
    if (k === 'ArrowLeft' && !e.shiftKey && !m) {
      const cs = getCaret(t);
      if (cs?.collapsed && cs.start === 0) {
        const p = this.prevOf(b.id, (x) => this.isText(x));
        if (p) { e.preventDefault(); this.focus(p.id); }
      }
      return;
    }
    if (k === 'ArrowRight' && !e.shiftKey && !m) {
      const cs = getCaret(t);
      if (cs?.collapsed && cs.end >= textLength(t)) {
        const n = this.nextOf(b.id, (x) => this.isText(x));
        if (n) { e.preventDefault(); this.focus(n.id, 0); }
      }
      return;
    }
    if (k === 'Escape') {
      if (topPopover()) return;
      e.preventDefault();
      t.blur();
      window.getSelection().removeAllRanges();
      this.select([b.id]);
      return;
    }
    if ((k === 'ArrowUp' || k === 'ArrowDown') && m && e.shiftKey) { e.preventDefault(); this.moveUpDown([b.id], k === 'ArrowUp' ? -1 : 1); return; }
    if (m && !e.altKey) {
      const lower = k.toLowerCase();
      if (b.type !== 'code') {
        if (lower === 'b') { e.preventDefault(); document.execCommand('bold'); return; }
        if (lower === 'i') { e.preventDefault(); document.execCommand('italic'); return; }
        if (lower === 'u') { e.preventDefault(); document.execCommand('underline'); return; }
        if (lower === 's' && e.shiftKey) { e.preventDefault(); document.execCommand('strikeThrough'); return; }
        if (lower === 'e') { e.preventDefault(); this.wrapCode(t); return; }
        if (lower === 'k') { e.preventDefault(); this.linkSelection(t); return; }
        if (lower === 'h' && e.shiftKey) { e.preventDefault(); this.colorSelection(t, this.lastColor || 'red'); return; }
      }
      if (lower === 'd') { e.preventDefault(); this.duplicate([b.id]); return; }
      if (lower === 'a') {
        const cs = getCaret(t);
        if (cs && cs.start === 0 && cs.end >= textLength(t)) {
          e.preventDefault();
          t.blur();
          this.select(this.flat().map((x) => x.id));
        }
        return;
      }
      if (k === '/') { e.preventDefault(); this.blockMenu(this.blockEl(b.id).querySelector('.bc'), [b.id]); return; }
    }
    if (m && e.altKey && /^Digit[0-9]$/.test(e.code)) {
      e.preventDefault();
      const map = { 0: 'paragraph', 1: 'heading_1', 2: 'heading_2', 3: 'heading_3', 4: 'to_do', 5: 'bulleted_list', 6: 'numbered_list', 7: 'toggle', 8: 'code' };
      const n = e.code.slice(-1);
      if (n === '9') this.turnIntoPage(b);
      else this.turnInto([b.id], map[n]);
    }
  }

  enter(b, t) {
    const sel = window.getSelection();
    if (sel.rangeCount && !sel.isCollapsed) document.execCommand('delete');
    const caret = getCaret(t);
    const loc = this.locate(b.id);
    const text = htmlToMd(t);
    // An empty list item ends the list: outdent, or turn into text.
    if (!text && b.type !== 'paragraph' && !/^heading_/.test(b.type)) {
      if (loc.parent !== this.page.id && CONTINUES.has(b.type)) return this.outdent([b.id]);
      return this.turnInto([b.id], 'paragraph');
    }
    const nextType = CONTINUES.has(b.type) ? b.type : 'paragraph';
    if (caret.start === 0 && text) {
      // New empty block above; the caret stays with the text.
      this.insertAt(loc.parent, loc.index, { type: nextType, text: '' }, { focus: false });
      this.focus(b.id, 0);
      return;
    }
    const [before, after] = splitAt(t, caret.start);
    b.text = before;
    const extra = [['update_block', { id: b.id, text: before }]];
    if ((b.type === 'toggle' && this.isOpen(b)) || (b.children?.length && b.type !== 'toggle')) {
      this.insertAt(b.id, 0, { type: b.type === 'toggle' ? 'paragraph' : nextType, text: after }, { extra });
    } else {
      this.insertAt(loc.parent, loc.index + 1, { type: nextType, text: after }, { extra });
    }
  }

  backspace(b, t) {
    if (b.type !== 'paragraph') return this.turnInto([b.id], 'paragraph');
    const loc = this.locate(b.id);
    const parent = this.get(loc.parent);
    if (parent && NESTS.has(parent.type) && loc.index === loc.list.length - 1) return this.outdent([b.id]);
    const prev = this.prevOf(b.id);
    if (!prev) {
      if (!b.text && this.page.blocks.length > 1) this.deleteBlocks([b.id]);
      else this.opts.onTitleFocus?.(true);
      return;
    }
    if (!this.isText(prev)) {
      if (!b.text && !b.children.length) { this.removeLocal(b.id); this.render(); this.select([prev.id]); this.send([['delete_blocks', { ids: [b.id] }]]); }
      else { t.blur(); this.select([prev.id]); }
      return;
    }
    this.mergeInto(prev, b);
  }

  mergeNext(b) {
    const next = this.nextOf(b.id);
    if (!next) return;
    if (!this.isText(next)) { this.select([next.id]); return; }
    this.mergeInto(b, next);
  }

  // Append `from`'s text to `into`, lift `from`'s children, delete `from`.
  mergeInto(into, from) {
    const intoT = this.txtEl(into.id);
    const offset = intoT ? textLength(intoT) : 0;
    const code = into.type === 'code';
    into.text = code ? (into.text || '') + plainOf(from.text) : (into.text || '') + (from.text || '');
    const loc = this.locate(from.id);
    const kids = [...(from.children || [])];
    // Naming the joined text lets the server keep what others typed in it
    // that this tab has not seen yet.
    const join = code ? {} : { join: { id: from.id, text: from.text || '' } };
    const cmds = [['update_block', { id: into.id, text: into.text, ...join }]];
    kids.forEach((k, i) => this.moveLocal(k.id, loc.parent, loc.index + 1 + i));
    if (kids.length) cmds.push(['move_blocks', { ids: kids.map((k) => k.id), parent: loc.parent, after: from.id }]);
    this.removeLocal(from.id);
    cmds.push(['delete_blocks', { ids: [from.id] }]);
    this.render();
    this.focus(into.id, offset);
    this.send(cmds);
  }

  async turnIntoPage(b) {
    const title = b.text;
    const loc = this.locate(b.id);
    const children = (b.children || []).map(specOf);
    await this.send([['create_page', { parent: this.page.id, title, blocks: children, after: b.id }], ['delete_blocks', { ids: [b.id] }]]);
    await this.opts.reload?.();
    refreshSidebar();
    void loc;
  }

  // ------------------------------------------------------------------
  // Inline formatting

  wrapCode(t) {
    const sel = window.getSelection();
    if (!sel.rangeCount || sel.isCollapsed) return;
    const range = sel.getRangeAt(0);
    const inCode = range.commonAncestorContainer.parentElement?.closest('code');
    if (inCode && t.contains(inCode)) {
      inCode.replaceWith(document.createTextNode(inCode.textContent));
    } else {
      const code = document.createElement('code');
      code.textContent = range.toString();
      range.deleteContents();
      range.insertNode(code);
    }
    this.syncText(t);
  }

  async linkSelection(t) {
    const sel = window.getSelection();
    if (!sel.rangeCount || sel.isCollapsed) return;
    const range = sel.getRangeAt(0).cloneRange();
    const rect = range.getBoundingClientRect();
    const url = await prompt({ x: rect.left, y: rect.bottom, width: rect.width, height: 0 }, { placeholder: 'Paste link or search pages', button: 'Link' });
    if (!url) return;
    t.focus();
    sel.removeAllRanges();
    sel.addRange(range);
    const href = /^[a-z]+:/i.test(url) ? url : `https://${url}`;
    document.execCommand('createLink', false, href);
    this.syncText(t);
  }

  colorSelection(t, color) {
    const sel = window.getSelection();
    if (!sel.rangeCount || sel.isCollapsed) return;
    this.lastColor = color;
    const range = sel.getRangeAt(0);
    const frag = range.extractContents();
    for (const s of frag.querySelectorAll?.('span[data-color]') || []) s.replaceWith(...s.childNodes);
    if (color === 'default') range.insertNode(frag);
    else {
      const span = document.createElement('span');
      span.dataset.color = color;
      span.className = color.endsWith('_background') ? `bg-${color.replace('_background', '')}` : `c-${color}`;
      span.append(frag);
      range.insertNode(span);
    }
    this.syncText(t);
  }

  syncText(t) {
    const b = this.get(t.closest('.block').dataset.id);
    if (!b) return;
    b.text = htmlToMd(t);
    this.queue('update_block', b.id, { id: b.id, text: b.text });
  }

  // A debounced block update; the page shows it as edited at once.
  queue(command, key, args) {
    if (this.nodes.get(args.id)?.parent === this.page.id && this.get(args.id)?.type === 'paragraph') {
      this.updateCanvasLayout();
    }
    queueUpdate(command, key, args);
    this.opts.onEdit?.();
  }

  onSelectionChange() {
    clearTimeout(this.selTimer);
    this.selTimer = setTimeout(() => {
      const sel = window.getSelection();
      if (!sel.rangeCount || sel.isCollapsed || this.readOnly) return this.closeToolbar();
      const node = sel.anchorNode?.nodeType === 1 ? sel.anchorNode : sel.anchorNode?.parentElement;
      const t = node?.closest?.('.txt');
      if (!t || !this.el.contains(t) || t.tagName === 'CODE' || !t.contains(sel.focusNode)) return this.closeToolbar();
      this.showToolbar(t, sel.getRangeAt(0));
    }, 120);
  }

  closeToolbar() {
    this.toolbar?.close();
    this.toolbar = null;
  }

  showToolbar(t, range) {
    this.closeToolbar();
    const b = this.get(t.closest('.block').dataset.id);
    const rect = range.getBoundingClientRect();
    const keep = (fn) => (e) => { e.preventDefault(); fn(e); };
    const bar = h('div', { class: 'toolbar' },
      h('button', { onmousedown: keep((e) => this.turnIntoMenu(e.currentTarget, [b.id])) }, (TYPES[b.type] || TYPES.paragraph).label, icon('chevronDown', 10)),
      h('div', { class: 'tb-sep' }),
      h('button', { title: `Link (${MOD}K)`, onmousedown: keep(() => this.linkSelection(t)) }, icon('link'), 'Link'),
      h('div', { class: 'tb-sep' }),
      h('button', { class: 'tb-b', title: `Bold (${MOD}B)`, onmousedown: keep(() => document.execCommand('bold')) }, 'B'),
      h('button', { class: 'tb-i', title: `Italic (${MOD}I)`, onmousedown: keep(() => document.execCommand('italic')) }, 'i'),
      h('button', { class: 'tb-u', title: `Underline (${MOD}U)`, onmousedown: keep(() => document.execCommand('underline')) }, 'U'),
      h('button', { class: 'tb-s', title: `Strikethrough (${MOD}⇧S)`, onmousedown: keep(() => document.execCommand('strikeThrough')) }, 'S'),
      h('button', { title: `Code (${MOD}E)`, onmousedown: keep(() => this.wrapCode(t)) }, h('span', { style: { fontFamily: 'var(--mono)', fontSize: '13px' } }, '<>')),
      h('button', { title: 'Text color', onmousedown: keep((e) => this.colorMenu(e.currentTarget, (c) => this.colorSelection(t, c), true)) }, h('span', { style: { textDecoration: 'underline' } }, 'A'), icon('chevronDown', 10)),
      h('div', { class: 'tb-sep' }),
      h('button', { title: 'Comment', onmousedown: keep(() => this.commentSelection(t, range)) }, icon('comment'), 'Comment'));
    this.toolbar = popover({ x: rect.left, y: rect.top, width: rect.width, height: rect.height }, bar, { modal: false, above: true });
  }

  async commentSelection(t, range) {
    const saved = range.cloneRange();
    const rect = saved.getBoundingClientRect();
    this.closeToolbar();
    const text = await prompt({ x: rect.left, y: rect.bottom, width: rect.width, height: 0 }, { placeholder: 'Add a comment…', button: 'Comment', width: 340 });
    if (!text) return;
    const b = this.get(t.closest('.block').dataset.id);
    const res = await this.send([['add_comment', { target: b.id, text }]]);
    const cid = res?.[0]?.id;
    if (cid) {
      const span = document.createElement('span');
      span.className = 'comment-mark';
      span.dataset.comment = cid;
      try { span.append(saved.extractContents()); saved.insertNode(span); } catch {}
      this.syncText(t);
      await flush();
    }
    this.opts.onComments?.();
  }

  colorMenu(anchor, pick, inline = false) {
    const items = [{ section: 'Text color' }];
    for (const c of COLORS) {
      items.push({ label: c === 'default' ? 'Default text' : `${COLOR_NAMES[c]} text`, thumb: h('span', { class: `swatch ${c === 'default' ? '' : `c-${c}`}` }, 'A'), action: () => pick(c), keywords: c });
    }
    items.push({ section: 'Background color' });
    for (const c of COLORS) {
      items.push({ label: c === 'default' ? 'Default background' : `${COLOR_NAMES[c]} background`, thumb: h('span', { class: `swatch ${c === 'default' ? '' : `bg-${c}`}` }, ''), action: () => pick(c === 'default' ? 'default' : `${c}_background`), keywords: c });
    }
    return menu(anchor, items, { width: 220, modal: !inline, side: inline ? undefined : 'right' });
  }

  // ------------------------------------------------------------------
  // Slash and @ menus

  caretRect() {
    const sel = window.getSelection();
    if (!sel.rangeCount) return null;
    const r = sel.getRangeAt(0).cloneRange();
    r.collapse(true);
    let rect = r.getClientRects()[0];
    if (!rect) {
      const t = (sel.anchorNode.nodeType === 1 ? sel.anchorNode : sel.anchorNode.parentElement).closest('.txt');
      rect = t.getBoundingClientRect();
    }
    return { x: rect.left, y: rect.top, width: 1, height: rect.height };
  }

  openSlash(b, t) {
    this.closeSlash();
    const caret = getCaret(t);
    const start = caret.start - 1;
    const items = (q) => this.slashItems(b, q);
    const pop = menu(this.caretRect(), items, { modal: false, width: 324, class: 'slash-menu', empty: 'No results' });
    pop.el.style.maxHeight = '380px';
    pop.el.style.overflowY = 'auto';
    this.slash = { b, t, start, pop, misses: 0 };
  }

  updateSlash() {
    const s = this.slash;
    if (!s) return;
    const caret = getCaret(s.t);
    const text = s.t.textContent;
    if (!caret || caret.start <= s.start || text[s.start] !== (s.mention ? '@' : '/')) return this.closeSlash();
    const q = text.slice(s.start + 1, caret.start);
    if (q.includes('  ') || q.length > 40) return this.closeSlash();
    s.pop.setQuery(s.mention ? '' : q);
    if (s.mention) s.query = q, s.refresh();
    if (!s.mention && s.pop.count() === 0) { if (++s.misses > 3) this.closeSlash(); } else s.misses = 0;
  }

  closeSlash() {
    if (!this.slash) return;
    this.slash.pop.close();
    this.slash = null;
  }

  // Delete the "/query" text, then run fn on the block.
  consumeSlash(fn) {
    const s = this.slash;
    if (!s) return;
    const caret = getCaret(s.t) || { start: s.start + 1 };
    s.t.focus();
    setCaret(s.t, s.start, Math.max(caret.start, s.start + 1));
    document.execCommand('delete');
    s.b.text = htmlToMd(s.t);
    this.slash = null;
    fn(s.b, s.t);
  }

  slashItems(b, q) {
    const items = [{ section: 'Basic blocks' }];
    const blockItem = (type) => ({
      label: TYPES[type].label, desc: TYPES[type].desc, thumb: typeThumb(type), rowClass: 'slash-item', keywords: `${type} ${TYPES[type].keys}`,
      action: () => this.consumeSlash((blk) => this.slashInsert(blk, type)),
    });
    for (const type of ['paragraph', 'page', 'to_do', 'heading_1', 'heading_2', 'heading_3', 'bulleted_list', 'numbered_list', 'toggle', 'quote', 'divider', 'callout', 'code']) items.push(blockItem(type));
    items.push({ section: 'Media' });
    for (const type of ['image', 'bookmark']) items.push(blockItem(type));
    items.push({ section: 'Database' });
    for (const [view, label] of [['table', 'Table'], ['board', 'Board'], ['list', 'List'], ['gallery', 'Gallery'], ['calendar', 'Calendar']]) {
      items.push({
        label: `${label} view`, desc: `Add an inline ${label.toLowerCase()} database.`, rowClass: 'slash-item', keywords: `database inline ${view}`,
        thumb: h('div', { class: 'mi-thumb' }, icon(view, 20)),
        action: () => this.consumeSlash((blk) => this.insertDatabase(blk, view, true)),
      });
    }
    items.push({
      label: 'Database - Full page', desc: 'Add a database as a sub-page.', rowClass: 'slash-item', keywords: 'database page table',
      thumb: h('div', { class: 'mi-thumb' }, icon('database', 20)),
      action: () => this.consumeSlash((blk) => this.insertDatabase(blk, 'table', false)),
    });
    items.push({ section: 'Advanced blocks' });
    for (const type of ['table_of_contents', 'equation']) items.push(blockItem(type));
    items.push({
      label: 'Link to page', desc: 'Mention a page in this text.', rowClass: 'slash-item', keywords: 'mention link page',
      thumb: h('div', { class: 'mi-thumb' }, '@'),
      action: () => this.consumeSlash((blk, t) => { document.execCommand('insertText', false, '@'); blk.text = htmlToMd(t); this.openMention(blk, t); }),
    });
    if (q) {
      items.push({ section: 'Colors' });
      for (const c of COLORS.filter((x) => x !== 'default')) {
        items.push({ label: COLOR_NAMES[c], keywords: `color ${c}`, thumb: h('span', { class: `swatch c-${c}` }, 'A'), action: () => this.consumeSlash((blk) => this.setColor([blk.id], c)) });
        items.push({ label: `${COLOR_NAMES[c]} background`, keywords: `background color ${c}`, thumb: h('span', { class: `swatch bg-${c}` }, ''), action: () => this.consumeSlash((blk) => this.setColor([blk.id], `${c}_background`)) });
      }
      items.push({ section: 'Actions' });
      items.push({ label: 'Delete', icon: 'trash', keywords: 'delete remove', action: () => this.consumeSlash((blk) => this.deleteBlocks([blk.id])) });
      items.push({ label: 'Duplicate', icon: 'duplicate', keywords: 'duplicate copy', action: () => this.consumeSlash((blk) => this.duplicate([blk.id])) });
    }
    return items;
  }

  // Apply a block type chosen from the slash menu: turn an empty block
  // into it, or insert a new one after.
  async slashInsert(b, type) {
    const empty = !b.text;
    const loc = this.locate(b.id);
    if (type === 'page') {
      const id = newId();
      const cmds = [['create_page', { id, parent: loc.parent === this.page.id ? this.page.id : loc.parent, title: '', after: b.id }]];
      if (empty) cmds.push(['delete_blocks', { ids: [b.id] }]);
      await this.send(cmds);
      remember({ id, title: '', type: 'page' });
      refreshSidebar();
      navigate(id);
      return;
    }
    if (this.isText({ type }) && empty) {
      this.turnInto([b.id], type);
      this.focus(b.id, 0);
      return;
    }
    if (empty && !this.isText({ type })) {
      // Replace the empty block, keeping a paragraph after for typing.
      b.type = type;
      this.rerender(b.id);
      const cmds = [['update_block', { id: b.id, type, text: '' }]];
      const next = loc.list[loc.index + 1];
      if (type === 'divider' || type === 'table_of_contents') {
        if (!next || !this.isText(next)) this.insertAt(loc.parent, loc.index + 1, { type: 'paragraph', text: '' }, { extra: cmds });
        else { this.send(cmds); this.focus(next.id, 0); }
      } else {
        await this.send(cmds);
        if (type === 'image' || type === 'bookmark') this.blockEl(b.id)?.querySelector('.embed-empty')?.click();
        if (type === 'equation') this.blockEl(b.id)?.querySelector('.equation')?.click();
      }
      return;
    }
    this.insertAt(loc.parent, loc.index + 1, { type, text: '' });
    if (type === 'image' || type === 'bookmark') setTimeout(() => this.blockEl(this.locate(b.id) && loc.list[loc.index + 1].id)?.querySelector('.embed-empty')?.click(), 0);
  }

  async insertDatabase(b, view, inline) {
    const empty = !b.text;
    const id = newId();
    const loc = this.locate(b.id);
    const cmds = [['create_database', { id, parent: this.page.id, title: '', inline, view, after: loc.parent === this.page.id ? b.id : undefined }]];
    if (empty) cmds.push(['delete_blocks', { ids: [b.id] }]);
    await this.send(cmds);
    remember({ id, title: '', type: 'database' });
    refreshSidebar();
    if (inline) await this.opts.reload?.();
    else navigate(id);
  }

  openMention(b, t) {
    this.closeSlash();
    const caret = getCaret(t);
    const start = caret.start - 1;
    const s = { b, t, start, mention: true, query: '', results: [], misses: 0 };
    const items = () => {
      const out = [{ section: 'Link to page' }];
      for (const r of s.results.slice(0, 8)) {
        out.push({ label: titleOf(r), desc: r.path || undefined, thumb: h('span', { class: 'mi-icon' }, pageIcon(r, 18)), action: () => this.insertMention(s, r.id, titleOf(r)) });
      }
      if (s.query) {
        out.push({ section: 'New page' });
        out.push({ label: `New “${s.query}” sub-page`, icon: 'plus', action: async () => {
          const id = newId();
          await this.send([['create_page', { id, parent: this.page.id, title: s.query }]]);
          remember({ id, title: s.query, type: 'page' });
          refreshSidebar();
          this.insertMention(s, id, s.query);
        } });
      }
      return out;
    };
    s.pop = menu(this.caretRect(), items, { modal: false, width: 320 });
    let seq = 0;
    s.refresh = async () => {
      const mine = ++seq;
      const res = await call('search', { query: s.query, limit: 10 }).catch(() => []);
      if (mine !== seq || this.slash !== s) return;
      s.results = res.filter((r) => r.id !== this.page.id || true);
      res.forEach(remember);
      s.pop.rerender();
      if (!res.length && s.query) { if (++s.misses > 4) this.closeSlash(); } else s.misses = 0;
    };
    this.slash = s;
    s.refresh();
  }

  insertMention(s, id, title) {
    const caret = getCaret(s.t) || { start: s.start + 1 };
    const [before] = splitAt(s.t, s.start);
    const [, after] = splitAt(s.t, Math.max(caret.start, s.start + 1));
    const mention = `[${escapeMd(title)}](page:${id})`;
    s.b.text = `${before}${mention} ${after}`;
    s.t.innerHTML = mdToHtml(s.b.text, ctx);
    const tmp = h('div', { html: mdToHtml(before + mention + ' ', ctx) });
    this.slash = null;
    s.pop.close();
    s.t.focus();
    setCaret(s.t, tmp.textContent.length);
    this.queue('update_block', s.b.id, { id: s.b.id, text: s.b.text });
  }

  // ------------------------------------------------------------------
  // Block menus

  languageMenu(anchor, b) {
    this.blockEl(b.id)?.classList.add('menu-open');
    menu(anchor, LANGS.map((l) => ({ label: l, check: (b.language || 'plain text') === l, action: () => this.updateBlock(b, { language: l }) })),
      { search: true, placeholder: 'Search for a language…', width: 220, onClose: () => this.blockEl(b.id)?.classList.remove('menu-open') });
  }

  turnIntoMenu(anchor, ids) {
    const cur = this.get(ids[0])?.type;
    return menu(anchor, [
      { section: 'Turn into' },
      ...TURN_INTO.map((type) => ({ label: TYPES[type].label, thumb: h('span', { class: 'mi-icon' }, typeThumb(type).textContent || icon('checkbox')), check: type === cur, action: () => this.turnInto(ids, type) })),
      { label: 'Page', thumb: h('span', { class: 'mi-icon' }, icon('page')), action: () => this.turnIntoPage(this.get(ids[0])) },
    ], { width: 240, modal: false });
  }

  blockMenu(anchor, ids) {
    const blocks = ids.map((id) => this.get(id)).filter(Boolean);
    if (!blocks.length) return;
    const allText = blocks.every((b) => this.isText(b));
    const isPage = blocks.length === 1 && ['page', 'database'].includes(blocks[0].type);
    const items = [];
    if (allText) {
      items.push({ label: 'Turn into', icon: 'turn', submenu: () => [
        ...TURN_INTO.map((type) => ({ label: TYPES[type].label, check: blocks.every((b) => b.type === type), action: () => this.turnInto(ids, type) })),
        ...(blocks.length === 1 ? [{ label: 'Page', action: () => this.turnIntoPage(blocks[0]) }] : []),
      ] });
    }
    if (!isPage) {
      items.push({ label: 'Color', icon: 'color', submenu: () => {
        const out = [{ section: 'Text color' }];
        for (const c of COLORS) out.push({ label: c === 'default' ? 'Default' : COLOR_NAMES[c], thumb: h('span', { class: `swatch ${c === 'default' ? '' : `c-${c}`}` }, 'A'), action: () => this.setColor(ids, c) });
        out.push({ section: 'Background color' });
        for (const c of COLORS) out.push({ label: c === 'default' ? 'Default background' : `${COLOR_NAMES[c]} background`, thumb: h('span', { class: `swatch ${c === 'default' ? '' : `bg-${c}`}` }, ''), action: () => this.setColor(ids, c === 'default' ? 'default' : `${c}_background`) });
        return out;
      }, subWidth: 220 });
    }
    items.push({ separator: true });
    items.push({ label: 'Copy link to block', icon: 'link', action: () => { navigator.clipboard?.writeText(`${location.origin}${location.pathname}#${ids[0]}`); toast('Copied link to block'); } });
    items.push({ label: 'Duplicate', icon: 'duplicate', hint: `${MOD}D`, action: () => this.duplicate(ids) });
    items.push({ label: 'Move to', icon: 'move', hint: `${MOD}⇧P`, action: () => this.moveToPage(anchor, ids) });
    if (blocks.length === 1 && !isPage) {
      items.push({ label: 'Comment', icon: 'comment', action: async () => {
        const text = await prompt(anchor, { placeholder: 'Add a comment…', button: 'Comment', width: 340 });
        if (text) { await this.send([['add_comment', { target: ids[0], text }]]); this.opts.onComments?.(); }
      } });
    }
    items.push({ label: isPage ? 'Move to Trash' : 'Delete', icon: 'trash', hint: 'Del', danger: true, action: () => this.deleteBlocks(ids) });
    if (isPage) items.unshift({ label: 'Open', icon: 'expand', action: () => navigate(blocks[0].id) }, { label: 'Open in side peek', icon: 'doubleRight', action: () => import('./peek.js').then((p) => p.openPeek(blocks[0].id)) });
    const el = this.blockEl(ids[0]);
    el?.classList.add('menu-open');
    menu(anchor, items, { search: true, placeholder: 'Search actions…', width: 265, onClose: () => el?.classList.remove('menu-open') });
  }

  moveToPage(anchor, ids) {
    const flat = [];
    const walk = (nodes, path) => {
      for (const n of nodes) {
        if (!ids.includes(n.id) && n.type === 'page') flat.push({ ...n, path });
        walk(n.children || [], path ? `${path} / ${titleOf(n)}` : titleOf(n));
      }
    };
    walk(state.sidebar?.pages || [], '');
    menu(anchor, flat.map((n) => ({
      label: titleOf(n), keywords: n.path, thumb: h('span', { class: 'mi-icon' }, pageIcon(n, 16)),
      action: async () => {
        for (const id of ids) this.removeLocal(id);
        this.selected.clear();
        this.render();
        await this.send([['move_blocks', { ids, parent: n.id }]]);
        refreshSidebar();
        toast(`Moved to ${titleOf(n)}`, { label: 'Open', run: () => navigate(n.id) });
      },
    })), { search: true, placeholder: 'Move blocks to…', width: 320 });
  }

  async askUrl(anchor, b, placeholder, button) {
    const url = await prompt(anchor, { placeholder, button, width: 400 });
    if (!url) return;
    this.updateBlock(b, { url: /^[a-z]+:/i.test(url) ? url : `https://${url}` });
  }

  editEquation(anchor, b) {
    const ta = h('textarea', { class: 'text-input', rows: 3, style: { width: '100%', fontFamily: 'var(--mono)', resize: 'vertical' } }, b.text || '');
    const done = () => { pop.close(); };
    const pop = popover(anchor, h('div', { style: { padding: '10px', display: 'flex', flexDirection: 'column', gap: '8px' } },
      ta, h('div', { style: { display: 'flex', justifyContent: 'flex-end' } }, h('button', { class: 'btn primary small', onclick: done }, 'Done'))),
    { width: 420, onClose: () => { if (ta.value !== (b.text || '')) this.updateBlock(b, { text: ta.value }); } });
    ta.addEventListener('keydown', (e) => { if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); done(); } });
    setTimeout(() => ta.focus(), 0);
  }

  // ------------------------------------------------------------------
  // Paste and copy

  async onPaste(e) {
    const c = this.ctxOf(e.target);
    if (!c) return;
    const { t, b } = c;
    const text = (e.clipboardData.getData('text/plain') || '').replace(/\r\n?/g, '\n');
    e.preventDefault();
    if (!text) return;
    if (b.type === 'code') { document.execCommand('insertText', false, text); return; }
    const sel = window.getSelection();
    const url = /^https?:\/\/\S+$/.test(text.trim()) ? text.trim() : null;
    if (url && sel.rangeCount && !sel.isCollapsed) {
      document.execCommand('createLink', false, url);
      this.syncText(t);
      return;
    }
    if (!text.includes('\n')) {
      if (url) {
        const range = sel.getRangeAt(0);
        const a = h('a', { href: url, target: '_blank', rel: 'noopener' }, url);
        range.deleteContents();
        range.insertNode(a);
        const r2 = document.createRange();
        r2.setStartAfter(a);
        r2.collapse(true);
        sel.removeAllRanges();
        sel.addRange(r2);
        this.syncText(t);
        if (b.type === 'paragraph' && b.text === `[${url}](${url})`) this.pasteUrlMenu(b, url);
        return;
      }
      document.execCommand('insertText', false, text);
      return;
    }
    // Several lines: parse as markdown into blocks after this one.
    if (sel.rangeCount && !sel.isCollapsed) document.execCommand('delete');
    const caret = getCaret(t);
    const [before, after] = splitAt(t, caret.start);
    const loc = this.locate(b.id);
    const md = after.trim() ? `${text}\n\n${after}` : text;
    const cmds = [];
    if (before !== b.text) cmds.push(['update_block', { id: b.id, text: before }]);
    cmds.push(['append_markdown', { parent: loc.parent, markdown: md, after: b.id }]);
    if (!before && b.type === 'paragraph' && !b.children.length) cmds.push(['delete_blocks', { ids: [b.id] }]);
    const res = await this.send(cmds);
    await this.opts.reload?.();
    const ins = res?.find((r) => r && r.ids);
    const last = ins?.ids?.[ins.ids.length - 1];
    if (last) this.focus(last);
  }

  pasteUrlMenu(b, url) {
    const el = this.blockEl(b.id);
    const isImage = /\.(png|jpe?g|gif|webp|svg|avif)(\?.*)?$/i.test(url);
    menu(el.querySelector('.txt'), [
      { label: 'Dismiss', action: () => {} },
      { label: 'Create bookmark', icon: 'link', action: () => { b.type = 'bookmark'; b.url = url; b.text = ''; this.rerender(b.id); this.send([['update_block', { id: b.id, type: 'bookmark', url, text: '' }]]); } },
      ...(isImage ? [{ label: 'Embed image', icon: 'image', action: () => { b.type = 'image'; b.url = url; b.text = ''; this.rerender(b.id); this.send([['update_block', { id: b.id, type: 'image', url, text: '' }]]); } }] : []),
    ], { width: 200, modal: false });
  }

  onCopy(e) {
    if (!this.selected.size) return;
    e.preventDefault();
    e.clipboardData.setData('text/plain', this.selectionMarkdown());
  }

  selectionMarkdown() {
    const lines = [];
    const walk = (b, depth) => {
      const pad = '    '.repeat(depth);
      const prefix = { heading_1: '# ', heading_2: '## ', heading_3: '### ', bulleted_list: '- ', numbered_list: '1. ', to_do: b.checked ? '- [x] ' : '- [ ] ', quote: '> ', toggle: '> [!toggle] ' }[b.type] || '';
      if (b.type === 'code') lines.push(`${pad}\`\`\`${b.language || ''}\n${b.text || ''}\n${pad}\`\`\``);
      else if (b.type === 'divider') lines.push(`${pad}---`);
      else if (b.type === 'page' || b.type === 'database') lines.push(`${pad}[${b.text || 'Untitled'}](page:${b.id})`);
      else if (b.type === 'image') lines.push(`${pad}![${b.caption || ''}](${b.url || ''})`);
      else if (b.type === 'bookmark') lines.push(`${pad}${b.url || ''}`);
      else if (b.type === 'table') {
        const rows = (b.children || []).map((r) => r.text || tableRow(r.cells || []));
        const sep = tableRow(Array((b.children?.[0]?.cells || ['']).length).fill('---'));
        lines.push(...[rows[0] || '|  |', sep, ...rows.slice(1)].map((l) => pad + l));
        return;
      }
      else lines.push(`${pad}${prefix}${b.text || ''}`);
      for (const c of b.children || []) walk(c, depth + 1);
    };
    for (const id of this.topSelected()) walk(this.get(id), 0);
    return lines.join('\n');
  }

  // ------------------------------------------------------------------
  // Block selection

  select(ids) {
    this.selected = new Set(ids);
    this.paintSelection();
    if (ids.length) {
      document.activeElement?.blur?.();
      this.blockEl(ids[ids.length - 1])?.scrollIntoView({ block: 'nearest' });
    }
  }

  clearSelection() {
    this.selected.clear();
    this.paintSelection();
  }

  paintSelection() {
    for (const el of this.el.querySelectorAll('.block')) el.classList.toggle('selected', this.selected.has(el.dataset.id));
  }

  onDocKey(e) {
    if (e.target.closest?.('.revision-view')) return;
    if (!this.selected.size || e.defaultPrevented) return;
    if (topPopover()) return;
    const ae = document.activeElement;
    if (ae && (ae.isContentEditable || /INPUT|TEXTAREA|SELECT/.test(ae.tagName))) return;
    const m = mod(e);
    const ids = this.topSelected();
    const flat = this.flat();
    const k = e.key;
    if (k === 'Escape') { e.preventDefault(); this.clearSelection(); return; }
    if (this.readOnly) return;
    if (k === 'Backspace' || k === 'Delete') { e.preventDefault(); this.deleteBlocks(ids); return; }
    if (k === 'Enter') {
      e.preventDefault();
      const b = this.get(ids[ids.length - 1]);
      this.clearSelection();
      if (this.isText(b)) this.focus(b.id);
      else if (b.type === 'page' || b.type === 'database') navigate(b.id);
      return;
    }
    if ((k === 'ArrowUp' || k === 'ArrowDown') && m && e.shiftKey) { e.preventDefault(); this.moveUpDown(ids, k === 'ArrowUp' ? -1 : 1); return; }
    if (k === 'ArrowUp' || k === 'ArrowDown') {
      e.preventDefault();
      const all = flat.map((b) => b.id).filter((id) => this.selected.has(id));
      const edge = k === 'ArrowUp' ? all[0] : all[all.length - 1];
      const i = flat.findIndex((b) => b.id === edge);
      const target = flat[i + (k === 'ArrowUp' ? -1 : 1)];
      if (!target) return;
      if (e.shiftKey) { this.selected.add(target.id); this.paintSelection(); }
      else this.select([target.id]);
      return;
    }
    if (k === 'Tab') { e.preventDefault(); if (e.shiftKey) this.outdent(ids); else this.indent(ids); return; }
    if (m && k.toLowerCase() === 'd') { e.preventDefault(); this.duplicate(ids); return; }
    if (m && k.toLowerCase() === 'c') { e.preventDefault(); navigator.clipboard?.writeText(this.selectionMarkdown()); toast(`Copied ${ids.length} block${ids.length === 1 ? '' : 's'}`); return; }
    if (m && k.toLowerCase() === 'x') { e.preventDefault(); navigator.clipboard?.writeText(this.selectionMarkdown()); this.deleteBlocks(ids); return; }
    if (m && k.toLowerCase() === 'a') { e.preventDefault(); this.select(flat.map((b) => b.id)); return; }
    if (k === '/' || (m && k === '/')) { e.preventDefault(); this.blockMenu(this.blockEl(ids[0]).querySelector('.bc'), ids); return; }
    if (m && e.altKey && /^Digit[0-8]$/.test(e.code)) {
      e.preventDefault();
      const map = { 0: 'paragraph', 1: 'heading_1', 2: 'heading_2', 3: 'heading_3', 4: 'to_do', 5: 'bulleted_list', 6: 'numbered_list', 7: 'toggle', 8: 'code' };
      this.turnInto(ids, map[e.code.slice(-1)]);
    }
  }

  // Dragging from one block's text into another switches to selecting
  // whole blocks, as text selection cannot span editable blocks.
  onTextMouseDown(e) {
    if (e.button !== 0) return;
    const start = e.target.closest('.block');
    if (!start || !e.target.closest('.txt')) return;
    if (e.shiftKey && this.selected.size) {
      e.preventDefault();
      const flat = this.flat().map((b) => b.id);
      const anchor = flat.find((id) => this.selected.has(id));
      const a = flat.indexOf(anchor);
      const z = flat.indexOf(start.dataset.id);
      this.select(flat.slice(Math.min(a, z), Math.max(a, z) + 1));
      return;
    }
    const startId = start.dataset.id;
    let blockMode = false;
    const move = (ev) => {
      const over = document.elementFromPoint(ev.clientX, ev.clientY)?.closest('.block');
      if (!over || !this.el.contains(over)) return;
      const overId = over.dataset.id;
      if (overId === startId && !blockMode) return;
      if (!blockMode && (over.contains(start) || start.contains(over))) return;
      blockMode = true;
      window.getSelection().removeAllRanges();
      document.activeElement?.blur?.();
      const flat = this.flat().map((b) => b.id);
      const a = flat.indexOf(startId);
      const z = flat.indexOf(overId);
      this.selected = new Set(flat.slice(Math.min(a, z), Math.max(a, z) + 1));
      this.paintSelection();
    };
    const up = () => {
      window.removeEventListener('mousemove', move);
      window.removeEventListener('mouseup', up);
    };
    window.addEventListener('mousemove', move);
    window.addEventListener('mouseup', up);
  }

  // Box selection from the page margins.
  onScopeMouseDown(e) {
    if (e.button !== 0 || this.readOnly) return;
    if (e.target.closest('.txt, button, a, input, textarea, [contenteditable="true"], .gutter, .db, .page-head, .props, .comments, .cover, .db-host, .equation, .page-link, figure, .bookmark, .checkbox')) return;
    const x0 = e.clientX;
    const y0 = e.clientY;
    let box = null;
    const move = (ev) => {
      if (!box && Math.hypot(ev.clientX - x0, ev.clientY - y0) < 5) return;
      if (!box) {
        box = h('div', { class: 'select-box' });
        document.body.append(box);
        document.activeElement?.blur?.();
        window.getSelection().removeAllRanges();
      }
      const l = Math.min(x0, ev.clientX);
      const t = Math.min(y0, ev.clientY);
      const r = Math.max(x0, ev.clientX);
      const b = Math.max(y0, ev.clientY);
      Object.assign(box.style, { left: `${l}px`, top: `${t}px`, width: `${r - l}px`, height: `${b - t}px` });
      const ids = [];
      for (const el of this.el.querySelectorAll('.block')) {
        const rc = el.querySelector(':scope > .bc').getBoundingClientRect();
        if (rc.bottom > t && rc.top < b && rc.right > l && rc.left < r) ids.push(el.dataset.id);
      }
      this.selected = new Set(ids);
      this.paintSelection();
    };
    const up = () => {
      box?.remove();
      window.removeEventListener('mousemove', move);
      window.removeEventListener('mouseup', up);
    };
    window.addEventListener('mousemove', move);
    window.addEventListener('mouseup', up);
  }

  // ------------------------------------------------------------------
  // Gutter and drag

  onHover(e) {
    if (this.dragging || this.readOnly || this.gutter.contains(e.target)) return;
    let el = e.target.closest?.('.block');
    if (!el || !this.el.contains(el)) {
      const r = this.el.getBoundingClientRect();
      const probe = document.elementFromPoint(r.left + 30, e.clientY);
      el = probe?.closest?.('.block');
      if (!el || !this.el.contains(el)) return;
    }
    if (el.closest('.db-host') && el.closest('.db-host') !== el) return;
    this.hoverId = el.dataset.id;
    const bc = el.querySelector(':scope > .bc');
    const wr = this.wrap.getBoundingClientRect();
    const r = bc.getBoundingClientRect();
    const b = this.get(el.dataset.id);
    const txt = bc.querySelector('.txt');
    const lh = txt ? Math.min(parseFloat(getComputedStyle(txt).lineHeight) || 24, r.height) : 24;
    let top = r.top - wr.top + (txt ? txt.offsetTop + (lh - 24) / 2 + 3 : Math.min(4, r.height / 2 - 12));
    if (b?.type === 'database') top = r.top - wr.top + 4;
    this.gutter.style.top = `${top}px`;
    this.gutter.style.left = `${r.left - wr.left}px`;
    this.gutter.classList.add('show');
  }

  hideGutter() { this.gutter.classList.remove('show'); }

  gutterAdd(e) {
    const b = this.get(this.hoverId);
    if (!b) return;
    const loc = this.locate(b.id);
    if (b.type === 'paragraph' && !b.text && !e.altKey) {
      this.focus(b.id, 0);
    } else {
      this.insertAt(loc.parent, loc.index + (e.altKey ? 0 : 1), { type: 'paragraph', text: '' });
    }
    document.execCommand('insertText', false, '/');
  }

  dragStart(e) {
    if (e.button !== 0) return;
    e.preventDefault();
    const id = this.hoverId;
    if (!id) return;
    const ids = this.selected.has(id) ? this.topSelected() : [id];
    const x0 = e.clientX;
    const y0 = e.clientY;
    let ghost = null;
    let line = null;
    let drop = null;
    const handle = e.currentTarget;
    const clear = () => {
      line?.remove();
      line = null;
      document.querySelectorAll('.tree-row.drop-inside').forEach((r) => r.classList.remove('drop-inside'));
      this.el.querySelectorAll('.page-link.drop-into').forEach((r) => { r.classList.remove('drop-into'); r.style.background = ''; });
    };
    const move = (ev) => {
      if (!ghost && Math.hypot(ev.clientX - x0, ev.clientY - y0) < 4) return;
      if (!ghost) {
        this.dragging = true;
        ghost = h('div', { class: 'drag-ghost' });
        for (const gid of ids) ghost.append(this.blockEl(gid).cloneNode(true));
        document.body.append(ghost);
        if (!this.selected.has(id)) this.select(ids);
      }
      ghost.style.left = `${ev.clientX + 8}px`;
      ghost.style.top = `${ev.clientY + 8}px`;
      clear();
      drop = null;
      const under = document.elementFromPoint(ev.clientX, ev.clientY);
      const row = under?.closest?.('.tree-row');
      if (row && row.dataset.id !== this.page.id) {
        row.classList.add('drop-inside');
        drop = { into: row.dataset.id };
        return;
      }
      let target = under?.closest?.('.block');
      if (!target || !this.el.contains(target)) {
        const r = this.el.getBoundingClientRect();
        target = document.elementFromPoint(r.left + 30, ev.clientY)?.closest?.('.block');
      }
      if (!target || !this.el.contains(target)) return;
      if (ids.some((d) => d === target.dataset.id || this.ancestors(target.dataset.id).includes(d))) return;
      const tb = this.get(target.dataset.id);
      const bc = target.querySelector(':scope > .bc');
      const r = bc.getBoundingClientRect();
      const wr = this.wrap.getBoundingClientRect();
      if (tb.type === 'page' && ev.clientY > r.top + r.height * 0.25 && ev.clientY < r.bottom - r.height * 0.25) {
        const pl = bc.querySelector('.page-link');
        pl.classList.add('drop-into');
        pl.style.background = 'var(--accent-soft)';
        drop = { into: tb.id };
        return;
      }
      const after = ev.clientY > r.top + r.height / 2;
      const nest = after && NESTS.has(tb.type) && ev.clientX > r.left + 60 && !(tb.type === 'toggle' && !this.isOpen(tb));
      line = h('div', { class: 'drop-line' });
      line.style.left = `${r.left - wr.left + (nest ? 26 : 0)}px`;
      line.style.width = `${r.width - (nest ? 26 : 0)}px`;
      line.style.top = `${(after ? target.getBoundingClientRect().bottom : r.top) - wr.top - 2}px`;
      this.wrap.append(line);
      const loc = this.locate(tb.id);
      if (nest) drop = { parent: tb.id, index: 0 };
      else drop = { parent: loc.parent, index: loc.index + (after ? 1 : 0) };
    };
    const up = async () => {
      window.removeEventListener('mousemove', move);
      window.removeEventListener('mouseup', up);
      clear();
      ghost?.remove();
      this.dragging = false;
      if (!ghost) { this.select(ids); this.blockMenu(handle, ids); return; }
      if (!drop) return;
      if (drop.into) {
        for (const d of ids) this.removeLocal(d);
        this.selected.clear();
        this.render();
        await this.send([['move_blocks', { ids, parent: drop.into }]]);
        refreshSidebar();
        toast(`Moved to ${titleOf(state.info.get(drop.into))}`, { label: 'Open', run: () => navigate(drop.into) });
        return;
      }
      await this.moveBlocks(ids, drop.parent, drop.index);
      if (ids.some((d) => ['page', 'database'].includes(this.get(d)?.type))) refreshSidebar();
    };
    window.addEventListener('mousemove', move);
    window.addEventListener('mouseup', up);
  }
}

function roman(n) {
  const map = [['m', 1000], ['cm', 900], ['d', 500], ['cd', 400], ['c', 100], ['xc', 90], ['l', 50], ['xl', 40], ['x', 10], ['ix', 9], ['v', 5], ['iv', 4], ['i', 1]];
  let out = '';
  for (const [s, v] of map) while (n >= v) { out += s; n -= v; }
  return out;
}

function plainOf(md) {
  const d = document.createElement('div');
  d.innerHTML = mdToHtml(md || '', ctx);
  return d.textContent;
}

function insertNewline(t) {
  const sel = window.getSelection();
  if (!sel.rangeCount) return;
  const range = sel.getRangeAt(0);
  range.deleteContents();
  const atEnd = getCaret(t)?.end >= textLength(t);
  const node = document.createTextNode(atEnd ? '\n​' : '\n');
  range.insertNode(node);
  const r = document.createRange();
  r.setStart(node, 1);
  r.collapse(true);
  sel.removeAllRanges();
  sel.addRange(r);
  t.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertLineBreak' }));
}

/** A markdown table row for `cells`, as the server writes it. */
export function tableRow(cells) {
  return `| ${cells.map((c) => String(c).replace(/\n/g, ' ').replace(/\|/g, '\\|')).join(' | ')} |`;
}

export function specOf(b) {
  const s = { id: b.id, type: b.type, text: b.text || '' };
  for (const k of ['checked', 'language', 'icon', 'url', 'caption', 'color', 'cells']) if (b[k] !== undefined && b[k] !== null) s[k] = b[k];
  if (b.children?.length) s.children = b.children.map(specOf);
  return s;
}
