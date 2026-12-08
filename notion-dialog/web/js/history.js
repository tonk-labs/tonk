// A read-only document surface. Align blocks by their stable IDs before comparing words.
import { call, flush, write } from './api.js';
import { h, icon, fmtDateTime, loadTableModule } from './util.js';
import { toast } from './menus.js';
import { mdToHtml } from './inline.js';

function align(before, after) {
  let start = 0;
  let a = before.length, b = after.length;
  const edits = [];
  while (start < a && start < b && before[start] === after[start]) {
    edits.push(['keep', before[start++]]);
  }
  while (a > start && b > start && before[a - 1] === after[b - 1]) { a--; b--; }
  // Trim common edges first. Bound work for pastes of large, unrelated passages.
  const rows = a - start, cols = b - start;
  const width = cols + 1;
  const scores = rows * cols <= 250000 && rows && cols ? new Uint32Array((rows + 1) * width) : null;
  if (scores) {
    for (let i = rows - 1; i >= 0; i--) for (let j = cols - 1; j >= 0; j--) {
      const n = i * width + j;
      scores[n] = before[start + i] === after[start + j]
        ? scores[n + width + 1] + 1 : Math.max(scores[n + width], scores[n + 1]);
    }
  }
  let i = start, j = start;
  while (i < a || j < b) {
    const n = (i - start) * width + j - start;
    if (i < a && j < b && before[i] === after[j]) {
      edits.push(['keep', before[i++]]); j++;
    } else if (i < a && (j === b || !scores || scores[n + width] >= scores[n + 1])) {
      edits.push(['del', before[i++]]);
    } else {
      edits.push(['ins', after[j++]]);
    }
  }
  for (let k = b; k < after.length; k++) edits.push(['keep', after[k]]);
  return edits;
}

function wordChanges(before, after) {
  const tokens = text => text.match(/\s+|[\p{L}\p{N}_]+|[^\s]/gu) || [];
  const parts = [];
  for (const [kind, word] of align(tokens(before), tokens(after))) {
    if (parts.at(-1)?.kind === kind) parts.at(-1).text += word;
    else parts.push({ kind, text: word });
  }
  return parts.map(({ kind, text }) => kind === 'keep' ? text : h(kind, {}, text));
}

function content(block, number) {
  const el = h('span', {});
  if (block.type === 'code' || block.type === 'equation') el.textContent = block.text;
  else el.innerHTML = mdToHtml(block.text);
  // Historical links are part of the displayed record. Avoid navigating out of the preview.
  for (const link of el.querySelectorAll('a')) link.removeAttribute('href');
  switch (block.type) {
    case 'image': {
      const image = h('figure', {});
      if (/^https?:\/\//i.test(block.url || '')) image.append(h('img', { src: block.url, alt: block.caption || 'Image', loading: 'lazy' }));
      image.append(h('figcaption', {}, block.caption || block.url));
      return image;
    }
    case 'bookmark': return h('span', {}, block.url);
    case 'divider': return h('hr');
    case 'to_do': el.prepend(block.checked ? '☑ ' : '☐ '); break;
    case 'bulleted_list': el.prepend('• '); break;
    case 'numbered_list': el.prepend(number + '. '); break;
    case 'toggle': el.prepend('▾ '); break;
    case 'table_of_contents': el.textContent = 'Table of contents'; break;
  }
  return el;
}

function passage(block, prior, kind, number, oldNumber) {
  const tag = ({ heading_1: 'h2', heading_2: 'h3', heading_3: 'h4', quote: 'blockquote', code: 'pre' })[block.type] || 'div';
  const line = h(tag, { class: 'revision-line' });
  const current = content(block, number);
  if (kind !== 'keep') line.append(h(kind, {}, current));
  else if (prior) {
    const old = content(prior, oldNumber);
    if (old.outerHTML === current.outerHTML && prior.type === block.type) line.append(current);
    else if (!old.children.length && !current.children.length && prior.type === block.type && old.textContent !== current.textContent) {
      line.append(...wordChanges(old.textContent, current.textContent));
    } else {
      line.append(h('del', {}, old), ' ', h('ins', {}, current));
    }
  } else line.append(current);
  return line;
}

function renderBlocks(parent, before, after, compare) {
  const indexed = list => {
    let n = 0;
    return new Map(list.map(block => {
      n = block.type === 'numbered_list' ? n + 1 : 0;
      return [block.id, { block, number: n }];
    }));
  };
  const prev = indexed(before), next = indexed(after);
  const changes = compare ? align([...prev.keys()], [...next.keys()]) : after.map(b => ['keep', b.id]);
  for (const [kind, id] of changes) {
    const { block, number } = (kind === 'del' ? prev : next).get(id);
    const old = compare && kind === 'keep' ? prev.get(id) : null;
    const section = h('div', {}, passage(block, old?.block, kind, number, old?.number));
    const children = h('div', { class: 'revision-children' });
    if (kind === 'del') renderBlocks(children, block.children || [], [], true);
    else renderBlocks(children, old?.block.children || [], block.children || [], compare);
    if (children.childElementCount) section.append(children);
    parent.append(section);
  }
}

export async function showPageHistory(page, onRestored) {
  const isTable = page.layout === 'table';
  const isBoard = page.layout === 'board';
  const dialog = h('dialog', { class: `revision-view ${isTable || isBoard ? 'table-history' : ''}`, 'aria-label': 'Version history' });
  const back = h('button', { class: 'tb-btn', onclick: () => dialog.close() }, icon('chevronLeft'), 'Back to editor');
  const step = (label, glyph, delta) => h('button', {
    class: 'tb-btn icon-only', title: label, 'aria-label': label, disabled: true,
    onclick: () => select(index + delta),
  }, icon(glyph));
  const older = step('Previous version', 'chevronLeft', 1);
  const newer = step('Next version', 'chevronRight', -1);
  const position = h('span', { class: 'revision-position', 'aria-live': 'polite' });
  const list = h('nav', { class: 'revision-list', 'aria-label': 'Saved versions' });
  const check = h('input', { type: 'checkbox', checked: true, disabled: true, onchange: () => select(index) });
  const restore = h('button', { class: 'btn small', hidden: true, disabled: true, onclick: async () => {
    if (restore.disabled) return;
    const revision = versions[index].revision;
    restore.disabled = true;
    // Restoring replays history, which takes a few seconds on a big page.
    restore.textContent = 'Restoring…';
    controls.inert = true;
    rail.inert = true;
    try {
      await write('restore_page_version', { id: page.id, revision, expected_revision: versions[0].revision });
      dialog.close();
      await onRestored();
      toast('Version restored');
    } catch (error) {
      notice.textContent = error.message;
      restore.disabled = false;
      restore.textContent = 'Restore this version';
    } finally {
      controls.inert = false;
      rail.inert = false;
    }
  } }, 'Restore this version');
  const notice = h('div', { role: 'alert' });
  const controls = h('div', {}, restore, older, position, newer);
  const paper = h('article', { class: 'revision-paper' }, h('div', { class: 'loading' }, 'Loading versions…'));
  const rail = h('aside', { class: 'revision-rail' }, h('h2', {}, 'Version history'),
    h('label', { class: 'revision-toggle' }, check, 'Show changes'), notice, list);
  dialog.append(h('header', { class: 'revision-bar' }, back, controls),
    h('div', { class: 'revision-layout' }, h('main', { class: 'revision-canvas' }, paper), rail));
  document.body.append(dialog);
  dialog.showModal();
  back.focus();
  const closeOnRoute = () => dialog.close();
  window.addEventListener('popstate', closeOnRoute);
  dialog.addEventListener('close', () => {
    preview?.destroy();
    boardPreview?.destroy();
    window.removeEventListener('popstate', closeOnRoute);
    dialog.remove();
    document.querySelector('.topbar-right button:last-child')?.focus();
  }, { once: true });

  let versions = [], index = 0, request = 0;
  // A drafting table's versions show on a read-only canvas.
  let preview = null;
  async function showTable(current, previous, compare) {
    if (!preview) {
      const canvas = h('div', { class: 'table-preview' });
      const head = h('div', { class: 'table-history-head' });
      paper.replaceChildren(head, canvas);
      const mod = await loadTableModule();
      preview = mod.mountPreview(canvas, { call, onOpen: () => {} });
    }
    const before = new Map((previous?.records || []).map((r) => [r.id, JSON.stringify(r)]));
    const changed = compare ? current.records.filter((r) => before.get(r.id) !== JSON.stringify(r)).map((r) => r.id) : [];
    const added = changed.filter((id) => !before.has(id)).length;
    const ids = new Set(current.records.map((r) => r.id));
    const removed = compare ? [...before.keys()].filter((id) => !ids.has(id)).length : 0;
    const summary = compare
      ? [previous && previous.title !== current.title && 'Title changed', added && `${added} added`, changed.length - added && `${changed.length - added} changed`, removed && `${removed} removed`].filter(Boolean).join(' · ') || 'No changes'
      : `${current.records.filter((r) => r.typeName === 'shape').length} shapes`;
    paper.querySelector('.table-history-head').replaceChildren(
      h('h1', { class: 'page-title' }, current.title || 'Untitled'), h('span', { class: 'table-history-summary' }, summary));
    await preview.show(current.records, changed);
  }
  // A board's versions show on a read-only board, which animates what
  // changed between the version shown and the one picked next.
  let boardPreview = null;
  async function showBoard(current, previous, compare) {
    if (!boardPreview) {
      const surface = h('div', { class: 'board-surface table-preview' });
      const head = h('div', { class: 'table-history-head' });
      paper.replaceChildren(head, surface);
      if (!document.querySelector('link[data-board]')) {
        document.head.append(h('link', { rel: 'stylesheet', href: '/board/board.css', 'data-board': '' }));
      }
      const [{ mountBoard }, { boardCard }, { mdToHtml }] = await Promise.all([
        import('/board/board.js'), import('./page.js'), import('./inline.js')]);
      boardPreview = mountBoard(surface, {
        readOnly: true, call: async () => ({ items: [] }), card: boardCard,
        md: { toHtml: (text) => mdToHtml(text) }, storageKey: `board-history:${page.id}`,
      });
      boardPreview.show(current.items, { animate: false });
      requestAnimationFrame(() => boardPreview.fit());
    } else {
      const before = new Map((previous?.items || []).map((i) => [i.id, JSON.stringify(i)]));
      boardPreview.show(current.items, {
        changed: compare ? current.items.filter((i) => before.has(i.id) && before.get(i.id) !== JSON.stringify(i)).map((i) => i.id) : [],
      });
    }
    const before = new Map((previous?.items || []).map((i) => [i.id, JSON.stringify(i)]));
    const ids = new Set(current.items.map((i) => i.id));
    const added = compare ? current.items.filter((i) => !before.has(i.id)).length : 0;
    const edited = compare ? current.items.filter((i) => before.has(i.id) && before.get(i.id) !== JSON.stringify(i)).length : 0;
    const removed = compare ? [...before.keys()].filter((id) => !ids.has(id)).length : 0;
    const summary = compare
      ? [previous && previous.title !== current.title && 'Title changed', added && `${added} added`, edited && `${edited} changed`, removed && `${removed} removed`].filter(Boolean).join(' · ') || 'No changes'
      : `${current.items.filter((i) => i.kind !== 'stamp').length} items`;
    paper.querySelector('.table-history-head').replaceChildren(
      h('h1', { class: 'page-title' }, current.title || 'Untitled'), h('span', { class: 'table-history-summary' }, summary));
  }

  const cache = new Map();
  function read(v) {
    if (!cache.has(v.revision)) cache.set(v.revision, call('page_history', {
      id: page.id, revision: v.revision, format: 'blocks',
    }).catch(error => { cache.delete(v.revision); throw error; }));
    return cache.get(v.revision);
  }
  async function select(i) {
    if (!versions[i]) return;
    const ticket = ++request;
    index = i;
    notice.textContent = '';
    restore.hidden = i === 0 || page.locked;
    restore.disabled = true;
    older.disabled = i + 1 === versions.length;
    newer.disabled = i === 0;
    check.disabled = older.disabled;
    position.textContent = `Version ${versions.length - i} of ${versions.length}`;
    for (const [n, btn] of [...list.querySelectorAll('button')].entries()) btn.setAttribute('aria-current', String(i === n));
    const compare = check.checked && !!versions[i + 1];
    paper.setAttribute('aria-busy', 'true');
    try {
      const [current, previous] = await Promise.all([read(versions[i]), compare ? read(versions[i + 1]) : null]);
      if (ticket !== request || !dialog.open) return;
      if (isBoard) {
        await showBoard(current, previous, compare);
        restore.disabled = restore.hidden;
        return;
      }
      if (isTable) {
        await showTable(current, previous, compare);
        restore.disabled = restore.hidden;
        return;
      }
      const heading = h('h1', { class: 'page-title' });
      if (previous && previous.title !== current.title) heading.append(...wordChanges(previous.title || 'Untitled', current.title || 'Untitled'));
      else heading.textContent = current.title || 'Untitled';
      const body = h('div', { class: 'revision-body' });
      renderBlocks(body, previous?.blocks || [], current.blocks, compare);
      paper.replaceChildren(heading, body);
      restore.disabled = restore.hidden;
    } catch (error) {
      if (ticket === request) paper.textContent = error.message;
    } finally {
      if (ticket === request) paper.removeAttribute('aria-busy');
    }
  }

  try {
    await flush();
    ({ versions } = await call('page_history', { id: page.id }));
    if (!dialog.open) return;
    if (!versions.length) { paper.textContent = 'No saved versions.'; return; }
    let lastDay;
    versions.forEach((v, i) => {
      const time = v.edited ? new Date(v.edited) : null;
      const day = time?.toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' }) || 'Date unavailable';
      if (day !== lastDay) list.append(h('h3', {}, day));
      lastDay = day;
      list.append(h('button', { title: time ? fmtDateTime(v.edited) : '', onclick: () => select(i) },
        h('span', {}, time?.toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit', second: '2-digit' }) || 'Saved version'),
        h('small', {}, [i === 0 ? 'Current version' : `Version ${versions.length - i}`, v.author?.name].filter(Boolean).join(' · '))));
    });
    await select(0);
  } catch (error) { paper.textContent = error.message; }
}
