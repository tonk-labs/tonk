// The drafting table: a tldraw canvas whose shapes and bindings are stored
// as Dialog data through the workspace command set (get_table and
// update_table), plus a reference card shape that shows a live corpus item.

import { createRoot } from 'react-dom/client';
import { useEffect, useState } from 'react';
import { Tldraw, ShapeUtil, HTMLContainer, Rectangle2d, T, resizeBox, createShapeId } from 'tldraw';
import { getAssetUrlsByImport } from '@tldraw/assets/imports';
import 'tldraw/tldraw.css';
import './table.css';

const assetUrls = getAssetUrlsByImport();
const SYNCED = new Set(['shape', 'binding']);
const CARD = { w: 300, h: 168 };

// ---------------------------------------------------------------------
// Live corpus items for reference cards. One fetch per target, shared by
// every card showing it, refetched when the workspace changes.
// ---------------------------------------------------------------------

function plainText(md = '') {
  return md
    .replace(/\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/<[^>]+>/g, '')
    .replace(/[*_~`]+/g, '')
    .replace(/\\(.)/g, '$1');
}

function excerptOf(blocks = []) {
  const out = [];
  const walk = (list) => {
    for (const b of list) {
      if (out.length >= 4) return;
      if (b.type !== 'page' && b.type !== 'database' && b.text) out.push(plainText(b.text));
      if (b.children) walk(b.children);
    }
  };
  walk(blocks);
  return out.join(' · ');
}

function rowSummary(page) {
  const values = page.values || {};
  return (page.properties || [])
    .filter((p) => p.type !== 'title' && values[p.id] != null && values[p.id] !== '' && !(Array.isArray(values[p.id]) && !values[p.id].length))
    .slice(0, 3)
    .map((p) => {
      const v = values[p.id];
      const text = Array.isArray(v) ? v.join(', ') : typeof v === 'object' ? (v.start || JSON.stringify(v)) : String(v);
      return `${p.name}: ${text}`;
    })
    .join(' · ');
}

class Corpus {
  constructor(call) {
    this.call = call;
    this.items = new Map();
  }

  async load(target) {
    const page = await this.call('get_page', { id: target });
    if (page.type === 'page' || page.type === 'database') {
      const path = (page.breadcrumbs || []).slice(0, -1).map((c) => c.title || 'Untitled').join(' / ');
      return {
        kind: page.layout === 'table' ? 'table' : page.database ? 'row' : page.type,
        icon: page.icon,
        title: page.title || 'Untitled',
        path,
        body: page.database ? rowSummary(page) : page.type === 'database' ? await this.databaseSummary(target) : excerptOf(page.blocks),
        trashed: page.trashed,
      };
    }
    // A block: show it as a quoted passage from its page.
    const container = page.container ? await this.call('get_page', { id: page.container }) : null;
    return {
      kind: 'passage',
      icon: container?.icon,
      title: container?.title || 'Untitled',
      path: '',
      body: plainText(page.title),
      trashed: container?.trashed,
    };
  }

  async databaseSummary(id) {
    const { rows = [] } = await this.call('query_database', { id });
    const titles = rows.slice(0, 4).map((r) => plainText(r.title) || 'Untitled').join(' · ');
    return `${rows.length} ${rows.length === 1 ? 'row' : 'rows'}${titles ? `: ${titles}` : ''}`;
  }

  entry(target) {
    let e = this.items.get(target);
    if (!e) {
      e = { value: null, error: null, listeners: new Set() };
      this.items.set(target, e);
      this.fetch(target, e);
    }
    return e;
  }

  async fetch(target, e) {
    try {
      e.value = await this.load(target);
      e.error = null;
    } catch (err) {
      e.error = String(err.message || err);
    }
    for (const fn of e.listeners) fn();
  }

  refreshAll() {
    for (const [target, e] of this.items) this.fetch(target, e);
  }
}

let current = null; // { corpus, onOpen } of the mounted table

function useCorpusItem(target) {
  const [, tick] = useState(0);
  const e = current?.corpus.entry(target);
  useEffect(() => {
    if (!e) return undefined;
    const fn = () => tick((n) => n + 1);
    e.listeners.add(fn);
    return () => e.listeners.delete(fn);
  }, [e]);
  return e || { value: null, error: 'Not mounted' };
}

const KIND_LABEL = { page: 'Page', row: 'Row', database: 'Database', passage: 'Passage', table: 'Drafting table' };

function RefCard({ shape }) {
  const { value, error } = useCorpusItem(shape.props.target);
  const open = (ev) => {
    ev.stopPropagation();
    current?.onOpen(shape.props.target);
  };
  return (
    // The card leaves pointer events to the canvas (select, drag, resize);
    // only its open button takes them.
    <HTMLContainer className="nd-ref" style={{ width: shape.props.w, height: shape.props.h }}>
      {error ? (
        <div className="nd-ref-missing">This item could not be loaded<br /><small>{error}</small></div>
      ) : !value ? (
        <div className="nd-ref-loading">Loading…</div>
      ) : (
        <>
          <div className="nd-ref-head">
            <span className="nd-ref-icon">{value.icon || '📄'}</span>
            <span className="nd-ref-title">{value.title}</span>
            <button className="nd-ref-open" title="Open" style={{ pointerEvents: 'all' }} onPointerDown={(ev) => ev.stopPropagation()} onClick={open}>↗</button>
          </div>
          <div className="nd-ref-meta">{KIND_LABEL[value.kind] || value.kind}{value.path ? ` · ${value.path}` : ''}{value.trashed ? ' · in Trash' : ''}</div>
          <div className={`nd-ref-body ${value.kind === 'passage' ? 'quote' : ''}`}>{value.body || <span className="nd-ref-empty">Empty</span>}</div>
        </>
      )}
    </HTMLContainer>
  );
}

class RefShapeUtil extends ShapeUtil {
  static type = 'ref';
  static props = { w: T.number, h: T.number, target: T.string };

  getDefaultProps() {
    return { ...CARD, target: '' };
  }

  canResize() {
    return true;
  }

  getGeometry(shape) {
    return new Rectangle2d({ width: shape.props.w, height: shape.props.h, isFilled: true });
  }

  onResize(shape, info) {
    return resizeBox(shape, info);
  }

  onDoubleClick(shape) {
    current?.onOpen(shape.props.target);
  }

  component(shape) {
    return <RefCard shape={shape} />;
  }

  getIndicatorPath(shape) {
    const path = new Path2D();
    path.roundRect(0, 0, shape.props.w, shape.props.h, 10);
    return path;
  }
}

// ---------------------------------------------------------------------
// Persistence: local edits go out as update_table; server state comes back
// as remote changes, which tldraw keeps out of its undo history.
// ---------------------------------------------------------------------

function synced(editor) {
  return editor.store.allRecords().filter((r) => SYNCED.has(r.typeName));
}

// Apply server records as remote changes. A record the canvas rejects (an
// agent wrote it without a required prop, say) is skipped and reported, so
// it does not block the others.
function mergeRemote(editor, records, gone, onError) {
  const apply = (put, remove) => editor.store.mergeRemoteChanges(() => {
    if (remove.length) editor.store.remove(remove);
    if (put.length) editor.store.put(put);
  });
  try {
    apply(records, gone);
    return;
  } catch {
    // Fall through to one record at a time.
  }
  if (gone.length) apply([], gone);
  const bad = [];
  for (const r of records) {
    try { apply([r], []); } catch (e) { bad.push(`${r.id}: ${e.message || e}`); }
  }
  if (bad.length) onError(new Error(`Skipped ${bad.length} table record(s) the canvas could not load. ${bad[0]}`));
}

function onCurrentPage(editor, records) {
  const page = editor.getCurrentPageId();
  return records.map((r) => (r.typeName === 'shape' && typeof r.parentId === 'string' && r.parentId.startsWith('page:') && r.parentId !== page ? { ...r, parentId: page } : r));
}

export async function mountTable(host, { id, call, write, onOpen, onError = console.error, dark = false }) {
  const { records } = await call('get_table', { id });
  const corpus = new Corpus(call);
  const put = new Map();
  const remove = new Set();
  let timer = null;
  let editor = null;
  let unlisten = null;

  const flush = async () => {
    clearTimeout(timer);
    timer = null;
    if (!put.size && !remove.size) return;
    const args = { id, put: [...put.values()], remove: [...remove] };
    put.clear();
    remove.clear();
    try {
      await write('update_table', args);
    } catch (e) {
      onError(e);
    }
  };

  const onMount = (ed) => {
    editor = ed;
    host.editor = ed; // for debugging and browser tests
    setTimeout(refocus, 0);
    current = { corpus, onOpen };
    editor.user.updateUserPreferences({ colorScheme: dark ? 'dark' : 'light' });
    mergeRemote(editor, onCurrentPage(editor, records), [], onError);
    if (records.length) {
      // Fit what is there, but never magnify a sparse table past 100%.
      editor.zoomToFit({ animation: { duration: 0 } });
      if (editor.getZoomLevel() > 1) editor.resetZoom(editor.getViewportScreenCenter(), { animation: { duration: 0 } });
    }
    unlisten = editor.store.listen(({ changes }) => {
      for (const r of Object.values(changes.added)) if (SYNCED.has(r.typeName)) { put.set(r.id, r); remove.delete(r.id); }
      for (const [, r] of Object.values(changes.updated)) if (SYNCED.has(r.typeName)) { put.set(r.id, r); remove.delete(r.id); }
      for (const r of Object.values(changes.removed)) if (SYNCED.has(r.typeName)) { put.delete(r.id); remove.add(r.id); }
      clearTimeout(timer);
      timer = setTimeout(flush, 300);
    }, { source: 'user', scope: 'document' });
  };

  // The table is the page's main surface, so it takes trackpad gestures and
  // shortcuts as soon as the pointer is over it, without a click first.
  // Text fields elsewhere keep their keys: tldraw ignores keys typed into
  // editable elements.
  // tldraw hears toolbar shortcuts on the page body but Escape, arrows,
  // Space and Enter only on its container, so move keyboard focus into the
  // canvas too, unless something else (the page title, a dialog) has it.
  const refocus = () => {
    if (!editor) return;
    if (!editor.getInstanceState().isFocused) editor.focus({ focusContainer: false });
    const active = host.ownerDocument.activeElement;
    if (!active || active === host.ownerDocument.body) editor.getContainer().focus({ preventScroll: true });
  };
  host.addEventListener('pointerdown', refocus, true);
  host.addEventListener('pointerenter', refocus);
  host.addEventListener('wheel', refocus, { capture: true, passive: true });

  const root = createRoot(host);
  root.render(
    <Tldraw
      onMount={onMount}
      shapeUtils={[RefShapeUtil]}
      assetUrls={assetUrls}
      options={{ maxPages: 1 }}
    />,
  );

  return {
    get editor() { return editor; },
    flush,

    // Pull the server's records after a change made elsewhere.
    async refresh() {
      corpus.refreshAll();
      if (!editor) return;
      await flush();
      const { records: remote } = await call('get_table', { id });
      if (put.size || remove.size) return; // edited meanwhile; the next refresh catches up
      const local = new Map(synced(editor).map((r) => [r.id, r]));
      const incoming = onCurrentPage(editor, remote);
      const changed = incoming.filter((r) => JSON.stringify(local.get(r.id)) !== JSON.stringify(r));
      const keep = new Set(incoming.map((r) => r.id));
      const gone = [...local.keys()].filter((k) => !keep.has(k));
      if (!changed.length && !gone.length) return;
      mergeRemote(editor, changed, gone, onError);
    },

    // Put a card for corpus item `target` at a screen point, or the middle
    // of the view.
    addRef(target, screen) {
      if (!editor) return;
      const at = screen ? editor.screenToPage(screen) : editor.getViewportPageBounds().center;
      const shapeId = createShapeId();
      editor.createShape({ id: shapeId, type: 'ref', x: at.x - CARD.w / 2, y: at.y - CARD.h / 2, props: { ...CARD, target } });
      editor.select(shapeId);
    },

    setDark(on) {
      editor?.user.updateUserPreferences({ colorScheme: on ? 'dark' : 'light' });
    },

    async destroy() {
      await flush();
      unlisten?.();
      host.removeEventListener('pointerdown', refocus, true);
      host.removeEventListener('pointerenter', refocus);
      host.removeEventListener('wheel', refocus, { capture: true });
      delete host.editor;
      if (current?.corpus === corpus) current = null;
      root.unmount();
    },
  };
}

// A read-only canvas for looking at saved versions of a table. `show`
// swaps in a version's records without moving the camera, so stepping
// through versions shows what changed in place.
export function mountPreview(host, { call, onOpen }) {
  const corpus = new Corpus(call);
  let editor = null;
  let fitted = false;
  let ready;
  const mounted = new Promise((resolve) => { ready = resolve; });
  const root = createRoot(host);
  root.render(
    <Tldraw
      hideUi
      shapeUtils={[RefShapeUtil]}
      assetUrls={assetUrls}
      options={{ maxPages: 1 }}
      onMount={(ed) => {
        editor = ed;
        host.editor = ed; // for debugging and browser tests
        ed.updateInstanceState({ isReadonly: true });
        ready();
      }}
    />,
  );
  const previous = current;
  if (!current) current = { corpus, onOpen };

  return {
    // Show `records`, outlining the shapes in `changed`.
    async show(records, changed = []) {
      await mounted;
      const incoming = onCurrentPage(editor, records);
      const keep = new Set(incoming.map((r) => r.id));
      const gone = synced(editor).map((r) => r.id).filter((id) => !keep.has(id));
      mergeRemote(editor, incoming, gone, console.error);
      editor.setHintingShapes(changed.filter((id) => keep.has(id)));
      if (!fitted && incoming.length) {
        fitted = true;
        editor.zoomToFit({ animation: { duration: 0 } });
        if (editor.getZoomLevel() > 1) editor.resetZoom(editor.getViewportScreenCenter(), { animation: { duration: 0 } });
      }
    },
    destroy() {
      if (current?.corpus === corpus) current = previous;
      root.unmount();
    },
  };
}
