// A page: cover, icon, title, row properties, comments, backlinks and the
// block editor. Also the topbar for the main view.

import { call, write, queueUpdate, flush, newId, isBusy, noteVersion, adoptVersion, onMerged, titleKey } from './api.js';
import { h, icon, pageIcon, titleOf, relTime, fmtDateTime, coverStyle, MOD, PROP_ICONS, PAGE_DRAG } from './util.js';
import { state, navigate, refreshSidebar, act, remember, findInTree, canGoBack, canGoForward } from './state.js';
import { menu, popover, prompt, toast, confirmDialog, modal } from './menus.js';
import { emojiPicker, randomEmoji } from './emoji.js';
import { passageContext } from './context.js';
import { showPageHistory } from './history.js';
import { Editor } from './editor.js';
import { mdToHtml, getCaret, setCaret, moveOffset } from './inline.js';
import { movePicker, copyLink } from './dialogs.js';
import { trashPage } from './sidebar.js';

const GRADIENTS = ['gradient_1', 'gradient_2', 'gradient_3', 'gradient_4', 'gradient_5', 'gradient_6', 'gradient_7', 'gradient_8',
  'solid_red', 'solid_yellow', 'solid_blue', 'solid_beige', 'solid_green', 'solid_pink', 'solid_purple', 'solid_gray'];

// Render page `id` into `host`. Answers a controller.
export async function mountPage(host, id, { peek = false, onLoad } = {}) {
  const ctl = new PageView(host, id, { peek, onLoad });
  await ctl.load();
  return ctl;
}

class PageView {
  constructor(host, id, opts) {
    this.host = host;
    this.id = id;
    this.opts = opts;
    this.editor = null;
    this.db = null;
    this.offMerged = onMerged((m) => {
      // A rename of this tab's came back merged with others' renames.
      if (m.key === titleKey(this.id) && this.titleEl?.textContent === m.sent) this.showTitle(m.text, m.heads);
    });
  }

  async fetch() {
    const page = await call('get_page', { id: this.id });
    remember(page);
    for (const c of page.breadcrumbs || []) remember(c);
    return page;
  }

  async load() {
    try {
      this.page = await this.fetch();
    } catch (e) {
      this.host.textContent = '';
      this.host.append(h('div', { class: 'empty-state', style: { padding: '120px 40px', textAlign: 'center', color: 'var(--text-2)' } },
        h('div', { style: { fontSize: '18px', marginBottom: '8px', color: 'var(--text)' } }, 'This page could not be found'),
        h('div', {}, String(e.message || e)),
        h('button', { class: 'btn', style: { marginTop: '16px' }, onclick: () => { const first = state.sidebar?.pages?.[0]; if (first) navigate(first.id); } }, 'Go to the first page')));
      this.opts.onLoad?.(null, this);
      return;
    }
    // A block id: open its page and point at the block.
    if (this.page.type !== 'page' && this.page.type !== 'database') {
      const block = this.page.id;
      if (this.page.container) {
        navigate(this.page.container, { replace: true });
        setTimeout(() => document.dispatchEvent(new CustomEvent('focus-block', { detail: block })), 300);
      }
      return;
    }
    this.render();
    this.opts.onLoad?.(this.page, this);
  }

  // Re-read the page after a change made elsewhere (another tab, MCP).
  async refresh() {
    let page;
    try { page = await this.fetch(); } catch { return; }
    this.page = page;
    this.renderHead();
    if (this.editor) this.editor.update(page);
    this.board?.changed({ resync: true, cards: true });
    if (this.handoffBar) this.renderHandoffs();
    this.context?.update();
    this.db?.refresh?.();
    this.opts.onLoad?.(page, this);
  }

  destroy() {
    this.offMerged?.();
    this.context?.destroy();
    this.editor?.destroy();
    this.board?.destroy();
    this.board = null;
    this.db?.destroy?.();
  }

  render() {
    const p = this.page;
    this.editor?.destroy();
    this.editor = null;
    this.db?.destroy?.();
    this.db = null;
    this.host.textContent = '';
    this.root = h('div', { class: 'page' });
    this.headHost = h('div');
    this.body = h('div', { class: 'page-body' });
    this.root.append(this.headHost);
    this.host.append(this.root);
    this.renderHead();
    if (p.layout === 'board') {
      this.inner.append(this.body);
      this.mountBoard();
    } else if (p.type === 'database') {
      this.inner.append(this.body);
      import('./database.js').then(async (m) => { this.db = await m.mountDatabase(this.body, p.id, { full: true, page: p }); });
    } else {
      this.inner.append(this.body);
      this.editor = new Editor(this.body, p, {
        scope: this.root,
        reload: () => this.refresh(),
        onTitleFocus: (end) => this.focusTitle(end),
        onComments: () => this.refresh(),
        onBlockComments: (id, anchor) => this.openBlockThread(id, anchor),
        onEdit: () => this.markEdited(),
      });
      if (!this.opts.peek && !p.trashed) {
        this.context = passageContext(p, this.editor);
        this.root.append(this.context.panel);
      }
      if (!p.title && !(p.blocks || []).length && !p.locked) setTimeout(() => this.focusTitle(), 0);
    }
  }

  // A board: notes, cards, stamps, sections and mocks (notion-board).
  // Changes made elsewhere arrive through refresh(); the board reloads
  // after its own writes too, since the app skips this client's events.
  async mountBoard() {
    const p = this.page;
    const surface = h('div', { class: 'board-surface' });
    this.handoffBar = h('div', { class: 'handoff-bar' });
    this.body.append(this.handoffBar, surface);
    this.renderHandoffs();
    if (!document.querySelector('link[data-board]')) {
      document.head.append(h('link', { rel: 'stylesheet', href: '/board/board.css', 'data-board': '' }));
    }
    const { mountBoard } = await import('/board/board.js');
    if (this.page !== p) return;
    let listener = null;
    const changed = (change) => listener?.(change);
    const board = mountBoard(surface, {
      async call(command, args) {
        if (command === 'get_board') return call(command, { id: p.id, ...args });
        const result = await write(command, { id: p.id, ...args });
        changed({ resync: true });
        return result;
      },
      subscribe(fn) { listener = fn; return () => { listener = null; }; },
      card: (id) => boardCard(id),
      md: { toHtml: (text) => mdToHtml(text, { pageLinks: true }) },
      pickCard: () => new Promise((resolve) => import('./dialogs.js').then((d) => d.openSearch({
        placeholder: 'Put a page or passage on the board…',
        onPick: (r) => resolve(r.block || r.id),
      }))),
      open: (id) => navigate(id),
      me: state.me?.id,
      storageKey: `board-view:${p.id}`,
    });
    this.board = { ...board, changed };
    surface.addEventListener('dragover', (e) => {
      if (!e.dataTransfer.types.includes(PAGE_DRAG)) return;
      e.preventDefault();
      e.dataTransfer.dropEffect = 'copy';
    });
    surface.addEventListener('drop', (e) => {
      const target = e.dataTransfer.getData(PAGE_DRAG);
      if (!target) return;
      e.preventDefault();
      board.dropCard?.(target, e.clientX, e.clientY);
    });
  }

  // A board's handoffs: ship a section to an agent, see what came back.
  renderHandoffs() {
    const p = this.page;
    const bar = this.handoffBar;
    const ship = h('button', { class: 'btn small', onclick: (e) => this.pickSpec(e.currentTarget) }, icon('bot', 14), 'Ship a section');
    const rows = (p.handoffs || []).filter((x) => x.status !== 'closed').map((x) => {
      const who = x.shipped_by?.name ? ` by ${x.shipped_by.name}` : '';
      const label = x.status === 'returned'
        ? `Returned by ${x.returned_by?.name || 'the agent'} ${relTime(x.returned_at)}`
        : `Shipped${who} ${relTime(x.shipped_at)}, waiting for the agent`;
      return h('div', { class: `handoff handoff-${x.status}` },
        h('span', { class: 'handoff-status' }, label),
        x.status === 'shipped'
          ? h('button', { class: 'btn small', onclick: () => this.showShipped(x.prompt) }, 'Copy line')
          : h('button', { class: 'btn small', onclick: async () => {
            await write('close_handoff', { id: x.id });
            await this.refresh();
          } }, 'Close'));
    });
    bar.replaceChildren(ship, ...rows);
  }

  async pickSpec(anchor) {
    const p = this.page;
    const { items } = await call('get_board', { id: p.id });
    const sections = items.filter((i) => i.kind === 'section');
    if (!sections.length) { toast('Put the spec in a section first'); return; }
    menu(anchor, sections.map((s) => ({
      label: s.text || 'Untitled section',
      icon: 'bot',
      action: async () => {
        try {
          const res = await write('ship', { board: p.id, spec: s.id });
          await this.refresh();
          this.showShipped(res.prompt);
        } catch (e) {
          toast(String(e.message || e));
        }
      },
    })), { width: 280 });
  }

  showShipped(prompt) {
    const text = h('textarea', { class: 'handoff-prompt', readonly: true, rows: 4 }, prompt);
    let m;
    const copy = h('button', { class: 'btn primary', onclick: async () => {
      await navigator.clipboard?.writeText(prompt).catch(() => {});
      text.select();
      toast('Copied');
    } }, 'Copy');
    m = modal(h('div', { class: 'ship-dialog' },
      h('h2', {}, 'Shipped'),
      h('p', {}, 'Paste this into your agent. It reads the live board from the handoff and returns to it when done.'),
      text,
      h('div', { class: 'handoff-actions' }, h('button', { class: 'btn', onclick: () => m.close() }, 'Done'), copy)));
    text.focus();
    text.select();
  }

  // Everything above the editor; re-rendered on refresh without touching
  // the editor (unless the title is focused).
  renderHead() {
    const p = this.page;
    const titleFocused = this.titleEl && document.activeElement === this.titleEl;
    // Moving the focused title into the new head blurs it: note its caret
    // to put back once the head is in place.
    const caret = titleFocused ? getCaret(this.titleEl) : null;
    const typed = titleFocused ? this.titleEl.textContent : null;
    const readOnly = p.locked || p.trashed;
    this.root.className = `page ${p.layout === 'board' ? 'board-page full-width' : ''} ${p.type === 'database' ? 'db-page' : ''} ${p.full_width ? 'full-width' : ''} ${p.small_text ? 'small-text' : ''} ${p.font && p.font !== 'default' ? `font-${p.font}` : ''}`;
    if (!this.inner) {
      this.inner = h('div', { class: 'page-inner' });
      this.root.append(this.inner);
    }
    this.headHost.textContent = '';
    if (p.trashed) {
      this.headHost.append(h('div', { class: 'trash-banner' }, 'This page is in Trash.',
        h('button', { onclick: async () => { await act('restore_page', { id: p.id }); await refreshSidebar(); this.refresh(); } }, 'Restore page'),
        h('button', { onclick: async () => {
          if (!(await confirmDialog('Delete this page forever? This cannot be undone.'))) return;
          await act('delete_forever', { id: p.id });
          await refreshSidebar();
          const first = state.sidebar.pages[0];
          if (first) navigate(first.id);
        } }, 'Delete from Trash')));
    }
    if (p.cover) this.headHost.append(this.renderCover());
    const headInner = h('div', { class: `page-head ${p.cover ? 'has-cover' : ''} ${p.icon ? '' : 'no-icon'}` });
    if (p.icon) {
      headInner.append(h('div', { class: 'page-icon', title: 'Change icon', onclick: (e) => !readOnly && emojiPicker(e.currentTarget, (em) => this.set({ icon: em })) }, p.icon));
    }
    if (!readOnly) {
      headInner.append(h('div', { class: 'page-head-actions' },
        p.icon ? null : h('button', { onclick: () => this.set({ icon: randomEmoji() }) }, icon('smile'), 'Add icon'),
        p.cover ? null : h('button', { onclick: () => this.set({ cover: GRADIENTS[Math.floor(Math.random() * 8)], cover_position: 50 }) }, icon('image'), 'Add cover'),
        h('button', { onclick: () => this.focusCommentInput() }, icon('comment'), 'Add comment')));
    }
    // The title shows what the server holds, and its version is the one a
    // rename names, unless this tab has a rename of it unsent or unanswered.
    const key = titleKey(p.id);
    const busy = isBusy(key);
    if (titleFocused) {
      if (!busy) this.showTitle(p.title || '', p.heads, false);
      headInner.append(this.titleEl);
    } else {
      const shown = busy && this.titleEl ? this.titleEl.textContent : p.title || '';
      p.title = shown;
      this.titleEl = h('div', {
        class: 'page-title', contenteditable: readOnly ? 'false' : 'true', spellcheck: 'true',
        dataset: { placeholder: p.layout === 'board' ? 'New board' : 'New page' },
      }, shown);
      this.bindTitle(this.titleEl);
      headInner.append(this.titleEl);
      if (!busy) noteVersion(key, p.heads);
    }
    const top = h('div', { class: 'page-top' }, headInner);
    if (p.database && p.properties) top.append(this.renderProps());
    if (p.backlinks?.length) top.append(this.renderBacklinks());
    top.append(this.renderComments());
    if (p.database) top.append(h('div', { class: 'page-divider' }));
    // Keep the editor host in place: swap only the top section.
    const oldTop = this.inner.querySelector(':scope > .page-top');
    if (oldTop) oldTop.replaceWith(top);
    else this.inner.prepend(top);
    if (titleFocused) {
      const t = this.titleEl;
      t.focus({ preventScroll: true });
      if (caret) setCaret(t, moveOffset(typed, t.textContent, caret.start), moveOffset(typed, t.textContent, caret.end));
    }
    document.title = `${titleOf({ ...p, title: this.titleEl?.textContent ?? p.title })}`;
  }

  // Show `title`, the text of version `heads`, in the title with any caret
  // kept beside the same characters (unless the caller puts it back), and
  // wherever else the page is named.
  showTitle(title, heads, keepCaret = true) {
    const t = this.titleEl;
    adoptVersion(titleKey(this.page.id), heads ?? '');
    if (t.textContent === title) return;
    const caret = keepCaret && document.activeElement === t ? getCaret(t) : null;
    const before = t.textContent;
    t.textContent = title;
    if (caret) setCaret(t, moveOffset(before, title, caret.start), moveOffset(before, title, caret.end));
    this.nameEverywhere(title);
  }

  nameEverywhere(title) {
    this.page.title = title;
    remember({ id: this.page.id, title });
    document.title = titleOf({ title });
    for (const el of document.querySelectorAll(`.tree-row[data-id="${this.page.id}"] .title`)) el.textContent = titleOf({ title });
    const crumb = document.querySelector(`.crumb[data-id="${this.page.id}"] .ct`);
    if (crumb) crumb.textContent = titleOf({ title });
    const node = findInTree(this.page.id);
    if (node) node.title = title;
  }

  bindTitle(t) {
    t.addEventListener('input', () => {
      const title = t.textContent.replace(/\n/g, ' ');
      queueUpdate('update_page', titleKey(this.page.id), { id: this.page.id, title });
      this.nameEverywhere(title);
    });
    t.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') {
        e.preventDefault();
        if (this.page.type === 'database' || !this.editor) { t.blur(); return; }
        const sel = window.getSelection();
        const range = sel.rangeCount ? sel.getRangeAt(0) : null;
        let rest = '';
        if (range && t.contains(range.startContainer)) {
          const after = document.createRange();
          after.selectNodeContents(t);
          after.setStart(range.startContainer, range.startOffset);
          rest = after.toString();
          if (rest) {
            after.deleteContents();
            t.dispatchEvent(new Event('input'));
          }
        }
        if (this.editor) {
          const first = this.editor.page.blocks[0];
          if (!rest && first && first.type === 'paragraph' && !first.text) this.editor.focus(first.id, 0);
          else this.editor.insertAt(this.page.id, 0, { type: 'paragraph', text: rest.replace(/[\\*~`[\]<]/g, (c) => '\\' + c) });
        }
      } else if (e.key === 'ArrowDown' || (e.key === 'ArrowRight' && atEnd(t)) || e.key === 'Tab') {
        if (e.key === 'ArrowDown' || e.key === 'Tab' || atEnd(t)) {
          if (!this.editor) return;
          e.preventDefault();
          this.editor.focusFirst();
        }
      }
    });
    t.addEventListener('paste', (e) => {
      e.preventDefault();
      document.execCommand('insertText', false, (e.clipboardData.getData('text/plain') || '').replace(/\s*\n\s*/g, ' '));
    });
  }

  focusTitle(end = true) {
    const t = this.titleEl;
    if (!t) return;
    t.focus();
    const range = document.createRange();
    range.selectNodeContents(t);
    range.collapse(!end);
    const sel = window.getSelection();
    sel.removeAllRanges();
    sel.addRange(range);
  }

  async set(fields) {
    Object.assign(this.page, fields);
    this.renderHead();
    await act('update_page', { id: this.page.id, ...fields });
    if ('icon' in fields || 'favorite' in fields || 'title' in fields) refreshSidebar();
    if (!this.opts.peek) renderTopbar(this.page, this);
  }

  // Cover --------------------------------------------------------------

  renderCover() {
    const p = this.page;
    const style = coverStyle(p.cover, p.cover_position);
    const cover = h('div', { class: `cover ${style.className || ''}` });
    let img = null;
    if (style.image) {
      img = h('img', { src: style.image, draggable: 'false', style: { objectPosition: `center ${style.position}%` } });
      cover.append(img);
    }
    const readOnly = p.locked || p.trashed;
    if (!readOnly) {
      cover.append(h('div', { class: 'cover-controls' },
        h('button', { onclick: (e) => this.coverPicker(e.currentTarget) }, 'Change cover'),
        img ? h('button', { onclick: () => this.reposition(cover, img) }, 'Reposition') : null,
        h('button', { onclick: () => this.set({ cover: null }) }, 'Remove')));
    }
    return cover;
  }

  coverPicker(anchor) {
    const grid = h('div', { class: 'cover-grid' });
    for (const g of GRADIENTS) grid.append(h('button', { class: `g-${g}`, title: g, onclick: () => { pop.close(); this.set({ cover: g, cover_position: 50 }); } }));
    const input = h('input', { class: 'text-input', placeholder: 'Paste an image link…', style: { flex: 1 } });
    const submit = () => { if (input.value.trim()) { pop.close(); this.set({ cover: input.value.trim(), cover_position: 50 }); } };
    input.addEventListener('keydown', (e) => { if (e.key === 'Enter') submit(); });
    const pop = popover(anchor, h('div', {},
      h('div', { class: 'menu-section', style: { padding: '10px 12px 0' } }, 'Color and gradient'),
      grid,
      h('div', { class: 'menu-section', style: { padding: '0 12px' } }, 'Link'),
      h('div', { style: { display: 'flex', gap: '8px', padding: '8px 12px 12px' } }, input, h('button', { class: 'btn primary small', onclick: submit }, 'Submit'))),
    { class: 'cover-pop', align: 'end' });
  }

  reposition(cover, img) {
    cover.classList.add('repositioning');
    const hint = h('div', { class: 'reposition-hint' }, 'Drag image to reposition');
    const done = h('button', {}, 'Save position');
    const controls = cover.querySelector('.cover-controls');
    controls.textContent = '';
    controls.style.opacity = '1';
    controls.append(done);
    cover.append(hint);
    let pos = Number(this.page.cover_position ?? 50);
    const down = (e) => {
      e.preventDefault();
      const y0 = e.clientY;
      const p0 = pos;
      const move = (ev) => {
        pos = Math.max(0, Math.min(100, p0 - ((ev.clientY - y0) / cover.offsetHeight) * 100));
        img.style.objectPosition = `center ${pos}%`;
      };
      const up = () => { window.removeEventListener('mousemove', move); window.removeEventListener('mouseup', up); };
      window.addEventListener('mousemove', move);
      window.addEventListener('mouseup', up);
    };
    img.addEventListener('mousedown', down);
    done.addEventListener('click', () => this.set({ cover_position: Math.round(pos) }));
  }

  // Row properties ----------------------------------------------------------

  renderProps() {
    const p = this.page;
    const box = h('div', { class: 'props' });
    import('./database.js').then((db) => {
      const readOnly = p.locked || p.trashed;
      for (const prop of p.properties) {
        if (prop.type === 'title') continue;
        const value = p.values?.[prop.id];
        const blank = db.isEmpty(value) && prop.type !== 'checkbox';
        const valueEl = h('div', { class: `prop-value ${blank ? 'empty' : ''} ${db.isReadOnly(prop) || readOnly ? 'readonly' : ''}` });
        valueEl.append(blank && !db.isReadOnly(prop) ? 'Empty' : db.renderValue(prop, value, p.refs || {}, { full: true }));
        if (!db.isReadOnly(prop) && !readOnly) {
          valueEl.addEventListener('click', () => db.editValue(valueEl, p.database, { id: p.id, values: p.values }, prop, () => this.refresh()));
        }
        box.append(h('div', { class: 'prop-row' },
          h('div', { class: 'prop-name', onclick: (e) => !readOnly && db.propertyMenu(e.currentTarget, p.database, prop, () => this.refresh()) },
            icon(PROP_ICONS[prop.type] || 'text', 14), h('span', { class: 'pn' }, prop.name)),
          valueEl));
      }
      if (!readOnly) {
        box.append(h('button', { class: 'add-prop', onclick: (e) => db.addPropertyMenu(e.currentTarget, p.database, () => this.refresh()) }, icon('plus', 14), 'Add a property'));
      }
    });
    return box;
  }

  // Backlinks and comments -------------------------------------------------

  renderBacklinks() {
    const p = this.page;
    const d = h('details', { class: 'backlinks' },
      h('summary', {}, icon('link', 14), `${p.backlinks.length} backlink${p.backlinks.length === 1 ? '' : 's'}`));
    for (const b of p.backlinks) d.append(h('a', { onclick: () => navigate(b.id) }, pageIcon(b, 14), titleOf(b)));
    return d;
  }

  // One comment, with resolve / edit / delete. `after` runs once it changed.
  commentRow(c, readOnly, after) {
    const p = this.page;
    const onBlock = c.target !== p.id;
    const done = async (args) => { await act('update_comment', { id: c.id, ...args }); await this.refresh(); after?.(); };
    return h('div', { class: `comment ${c.resolved ? 'resolved' : ''}`, dataset: { comment: c.id } },
      h('div', { class: 'avatar' }, 'Y'),
      h('div', { style: { flex: 1, minWidth: 0 } },
        h('div', {}, h('span', { class: 'who' }, 'You'), h('span', { class: 'meta' }, relTime(c.created)),
          onBlock && c.resolved ? h('span', { class: 'meta', style: { cursor: 'pointer' }, onclick: () => document.dispatchEvent(new CustomEvent('focus-block', { detail: c.target })) }, 'on a block') : null),
        h('div', { class: 'body' }, c.text)),
      readOnly ? null : h('div', { class: 'c-actions' },
        h('button', { onclick: () => done({ resolved: !c.resolved }) }, c.resolved ? 'Re-open' : 'Resolve'),
        h('button', { onclick: async (e) => {
          const text = await prompt(e.currentTarget, { value: c.text, button: 'Save', width: 340 });
          if (text) await done({ text });
        } }, 'Edit'),
        h('button', { onclick: () => done({ delete: true }) }, 'Delete')));
  }

  // An input that adds a comment on `target`.
  commentInput(target, { onAdded, onEscape } = {}) {
    const input = h('input', { placeholder: target === this.page.id ? 'Add a comment…' : 'Reply…' });
    input.addEventListener('keydown', async (e) => {
      if (e.key === 'Enter' && input.value.trim()) {
        const text = input.value.trim();
        input.value = '';
        await act('add_comment', { target, text });
        await onAdded?.();
      } else if (e.key === 'Escape') {
        onEscape?.(e);
      }
    });
    return h('div', { class: 'comment-input' }, h('div', { class: 'avatar' }, 'Y'), input);
  }

  // Page-level comments, plus block comments that were resolved (open
  // block comments live beside their block).
  renderComments() {
    const p = this.page;
    const box = h('div', { class: 'comments' });
    const readOnly = p.locked || p.trashed;
    const all = p.comments || [];
    const resolved = all.filter((c) => c.resolved).length;
    const shown = all.filter((c) => (c.target === p.id && !c.resolved) || (c.resolved && this.showResolved));
    for (const c of shown) box.append(this.commentRow(c, readOnly));
    if (resolved) {
      box.append(h('button', { class: 'show-resolved', onclick: () => { this.showResolved = !this.showResolved; this.renderHead(); } },
        this.showResolved ? 'Hide resolved comments' : `Show ${resolved} resolved comment${resolved === 1 ? '' : 's'}`));
    }
    if (!readOnly && (shown.length || this.showCommentInput)) {
      box.append(this.commentInput(p.id, {
        onAdded: async () => {
          this.showCommentInput = false;
          await this.refresh();
          this.inner.querySelector('.comment-input input')?.focus();
        },
        onEscape: () => { this.showCommentInput = false; this.renderHead(); },
      }));
    }
    return box;
  }

  // The open comments on block `id`, in a popover by its margin bubble.
  openBlockThread(id, anchor) {
    const readOnly = this.page.locked || this.page.trashed;
    const list = h('div', { class: 'thread' });
    const bubble = () => this.body.querySelector(`.block[data-id="${CSS.escape(id)}"] > .block-comments`) || anchor;
    const pop = popover(bubble, list, { class: 'thread-pop', align: 'end', width: 380 });
    const fill = () => {
      const open = (this.page.comments || []).filter((c) => c.target === id && !c.resolved);
      if (!open.length) return pop.close();
      list.textContent = '';
      for (const c of open) list.append(this.commentRow(c, readOnly, fill));
      if (!readOnly) {
        list.append(this.commentInput(id, { onAdded: async () => { await this.refresh(); fill(); list.querySelector('input')?.focus(); } }));
      }
      pop.reposition();
    };
    fill();
    setTimeout(() => list.querySelector('input')?.focus(), 0);
  }

  // Shows "Edited just now" without refetching the page.
  markEdited() {
    if (!this.page) return;
    this.page.edited = Date.now();
    if (this.opts.peek) return;
    const label = document.querySelector('#topbar .edited');
    if (label) { label.textContent = 'Edited just now'; label.title = fmtDateTime(this.page.edited); }
  }

  focusCommentInput() {
    this.showCommentInput = true;
    this.renderHead();
    this.inner.querySelector('.comment-input input')?.focus();
  }

  focusBlock(id) {
    if (!this.editor) return;
    const el = this.editor.blockEl(id);
    if (!el) return;
    el.scrollIntoView({ block: 'center' });
    this.editor.select([id]);
  }
}

function atEnd(t) {
  const sel = window.getSelection();
  if (!sel.rangeCount) return false;
  const r = document.createRange();
  r.selectNodeContents(t);
  r.setStart(sel.getRangeAt(0).endContainer, sel.getRangeAt(0).endOffset);
  return r.toString().length === 0;
}

// Topbar ------------------------------------------------------------------

export function renderTopbar(page, view) {
  const bar = document.getElementById('topbar');
  bar.textContent = '';
  const collapsed = document.getElementById('app').classList.contains('sidebar-collapsed');
  if (collapsed) {
    bar.append(h('button', { class: 'tb-btn icon-only open-sidebar', title: `Open sidebar (${MOD}\\)`, onclick: () => import('./sidebar.js').then((s) => s.toggleSidebar()) }, icon('menu')));
  }
  bar.append(h('div', { class: 'topbar-nav' },
    h('button', { class: 'tb-btn icon-only nav-back', title: `Back (${MOD}[)`, 'aria-label': 'Back', onclick: async () => { await flush(); if (canGoBack()) history.back(); } }, icon('chevronLeft', 18)),
    h('button', { class: 'tb-btn icon-only nav-forward', title: `Forward (${MOD}])`, 'aria-label': 'Forward', onclick: async () => { await flush(); if (canGoForward()) history.forward(); } }, icon('chevronRight', 18))));
  updateNavButtons();
  const crumbs = h('div', { class: 'crumbs' });
  if (page) {
    const list = page.breadcrumbs || [];
    const shown = list.length > 4 ? [list[0], null, ...list.slice(-2)] : list;
    shown.forEach((c, i) => {
      if (i) crumbs.append(h('span', { class: 'crumb-sep' }, '/'));
      if (!c) { crumbs.append(h('span', { class: 'crumb' }, '…')); return; }
      crumbs.append(h('a', { class: 'crumb', dataset: { id: c.id }, onclick: () => navigate(c.id) },
        h('span', { class: 'ci' }, pageIcon(c, 15)), h('span', { class: 'ct' }, titleOf(c))));
    });
    if (page.locked) crumbs.append(h('span', { class: 'crumb', style: { color: 'var(--text-3)' }, title: 'This page is locked' }, icon('lock', 14), 'Locked'));
  }
  const right = h('div', { class: 'topbar-right' },
    h('span', { class: 'agent-status', id: 'agent-status', hidden: true }, h('span', { class: 'agent-dot' }), ' Agent editing'),
    page ? h('span', { class: 'edited', title: fmtDateTime(page.edited) }, `Edited ${relTime(page.edited)}`) : null,
    page ? h('button', { class: 'tb-btn icon-only', title: 'Comments', onclick: () => view?.focusCommentInput() }, icon('comment')) : null,
    page ? h('button', { class: `tb-btn icon-only ${page.favorite ? 'on' : ''}`, title: page.favorite ? 'Remove from Favorites' : 'Add to Favorites', onclick: () => view?.set({ favorite: !page.favorite }) }, icon(page.favorite ? 'starFill' : 'star')) : null,
    page ? h('button', { class: 'tb-btn icon-only', title: 'Style, export, and more…', onclick: (e) => pageMenu(e.currentTarget, page, view) }, icon('dots')) : null);
  bar.append(crumbs, right);
}

function updateNavButtons() {
  const back = document.querySelector('#topbar .nav-back');
  const fwd = document.querySelector('#topbar .nav-forward');
  if (back) back.disabled = !canGoBack();
  if (fwd) fwd.disabled = !canGoForward();
}
document.addEventListener('history-changed', updateNavButtons);

function pageMenu(anchor, page, view) {
  const fontBtn = (font, label, sample) => h('button', {
    class: `font-choice ${page.font === font ? 'on' : ''}`,
    style: { flex: 1, display: 'flex', flexDirection: 'column', alignItems: 'center', gap: '2px', padding: '6px 0', borderRadius: '6px', color: page.font === font ? 'var(--accent)' : 'var(--text-2)' },
    onclick: () => { pop.close(); view.set({ font }); },
  }, h('span', { style: { fontSize: '22px', fontFamily: sample } }, 'Ag'), h('span', { style: { fontSize: '12px' } }, label));
  const toggle = (label, key, ic) => ({
    label, icon: ic, keepOpen: true,
    check: !!page[key],
    action: () => { view.set({ [key]: !page[key] }); },
  });
  const fonts = h('div', { style: { display: 'flex', gap: '4px', padding: '6px 8px' } }, fontBtn('default', 'Default', 'var(--font)'), fontBtn('serif', 'Serif', 'var(--serif)'), fontBtn('mono', 'Mono', 'var(--mono)'));
  const items = () => [
    { element: fonts },
    { separator: true },
    { label: 'Copy link', icon: 'link', hint: `${MOD}⌥L`, action: () => copyLink(page) },
    { label: 'Duplicate', icon: 'duplicate', hint: `${MOD}D`, action: async () => { const r = await act('duplicate', { id: page.id }); await refreshSidebar(); navigate(r.id); } },
    { label: 'Move to', icon: 'move', hint: `${MOD}⇧P`, action: () => movePicker(anchor, page, { onMoved: () => view.refresh() }) },
    { label: 'Move to Trash', icon: 'trash', danger: true, action: () => trashPage(page) },
    { separator: true },
    toggle('Small text', 'small_text', 'text'),
    toggle('Full width', 'full_width', 'expand'),
    toggle('Lock page', 'locked', 'lock'),
    { separator: true },
    { label: 'Undo', icon: 'undo', hint: `${MOD}Z`, action: () => document.dispatchEvent(new CustomEvent('app-undo')) },
    ...(page.type === 'page' ? [{ label: 'Version history', icon: 'clock', action: () => { view.table?.editor?.blur(); showPageHistory(page, async () => { await refreshSidebar(); await view.refresh(); }); } }] : []),
    { label: 'Export as Markdown', icon: 'download', action: () => exportMarkdown(page) },
  ];
  const pop = menu(anchor, items, {
    width: 260, align: 'end',
    footer: h('div', { class: 'menu-foot', style: { padding: '8px 14px', fontSize: '12px', color: 'var(--text-3)', borderTop: '1px solid var(--divider)' } },
      `Created ${fmtDateTime(page.created)}`, h('br'), `Last edited ${fmtDateTime(page.edited)}`),
  });
}

async function exportMarkdown(page) {
  await flush();
  const res = await call('get_page', { id: page.id, format: 'markdown' });
  const md = `# ${res.title || 'Untitled'}\n\n${res.markdown || ''}`;
  const a = document.createElement('a');
  a.href = URL.createObjectURL(new Blob([md], { type: 'text/markdown' }));
  a.download = `${(titleOf(res) || 'page').replace(/[^\w\- ]+/g, '')}.md`;
  a.click();
  setTimeout(() => URL.revokeObjectURL(a.href), 1000);
}

export { newId };

// A corpus item as a board card shows it: its title, and for a database
// row the values that say where it stands.
export async function boardCard(id) {
  const p = await call('get_page', { id });
  const meta = [];
  for (const prop of p.properties || []) {
    const v = p.values?.[prop.id];
    if (v == null || v === '' || prop.type === 'title') continue;
    if (['text', 'status', 'select'].includes(prop.type) && typeof v === 'string') meta.push(v);
    else if (prop.type === 'person' && v?.name) meta.push(v.name);
    if (meta.length === 4) break;
  }
  if (!meta.length && p.breadcrumbs?.length > 1) meta.push(p.breadcrumbs.at(-2).title);
  return { id, icon: p.icon || (p.type === 'database' ? '🗃️' : '📄'), title: p.title || 'Untitled', meta: meta.join(' · ') };
}
