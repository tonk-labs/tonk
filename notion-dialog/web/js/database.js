// Databases: views (table, board, list, gallery, calendar), cells,
// filters and sorts, and property menus. Every change is a command.

import { call, onChange, newId } from './api.js';
import { h, icon, pageIcon, titleOf, plainText, fmtDate, fmtDateTime, isoDate, formatNumber, coverStyle, COLORS, COLOR_NAMES, PROP_ICONS, PROP_LABELS, VIEW_ICONS, MOD } from './util.js';
import { state, navigate, refreshSidebar, act, remember } from './state.js';
import { menu, popover, prompt, toast, confirmDialog } from './menus.js';

const PROP_TYPES = ['text', 'number', 'select', 'multi_select', 'status', 'date', 'checkbox', 'url', 'email', 'phone', 'relation', 'formula', 'created_time', 'last_edited_time'];
const VIEW_TYPES = ['table', 'board', 'list', 'gallery', 'calendar'];
const VIEW_LABELS = { table: 'Table', board: 'Board', list: 'List', gallery: 'Gallery', calendar: 'Calendar' };
const STATUS_GROUPS = [['todo', 'To-do'], ['in_progress', 'In progress'], ['complete', 'Complete']];
const NUMBER_FORMATS = [['number', 'Number'], ['number_with_commas', 'Number with commas'], ['percent', 'Percent'], ['dollar', 'US dollar'], ['euro', 'Euro'], ['pound', 'Pound'], ['yen', 'Yen']];
const OPS = {
  text: [['contains', 'contains'], ['not_contains', 'does not contain'], ['equals', 'is'], ['not_equals', 'is not'], ['starts_with', 'starts with'], ['ends_with', 'ends with'], ['is_empty', 'is empty'], ['is_not_empty', 'is not empty']],
  number: [['equals', '='], ['not_equals', '≠'], ['gt', '>'], ['lt', '<'], ['gte', '≥'], ['lte', '≤'], ['is_empty', 'is empty'], ['is_not_empty', 'is not empty']],
  select: [['equals', 'is'], ['not_equals', 'is not'], ['is_empty', 'is empty'], ['is_not_empty', 'is not empty']],
  multi_select: [['contains', 'contains'], ['not_contains', 'does not contain'], ['is_empty', 'is empty'], ['is_not_empty', 'is not empty']],
  date: [['on_or_after', 'is on or after'], ['on_or_before', 'is on or before'], ['equals', 'is'], ['before', 'is before'], ['after', 'is after'], ['is_empty', 'is empty'], ['is_not_empty', 'is not empty']],
  checkbox: [['equals', 'is']],
};
function opsFor(type) {
  if (type === 'status') return OPS.select;
  if (['number'].includes(type)) return OPS.number;
  if (['select', 'multi_select', 'date', 'checkbox'].includes(type)) return OPS[type];
  if (['created_time', 'last_edited_time'].includes(type)) return OPS.date;
  return OPS.text;
}

export function isReadOnly(prop) { return ['formula', 'created_time', 'last_edited_time'].includes(prop.type); }
export function isEmpty(v) {
  return v == null || v === '' || (Array.isArray(v) && !v.length) || (typeof v === 'object' && !Array.isArray(v) && 'start' in v && !v.start);
}
function optionOf(prop, name) { return (prop.options || []).find((o) => o.name === name); }
function tag(prop, name, { status = false, onRemove } = {}) {
  const o = optionOf(prop, name);
  return h('span', { class: `tag c-${o?.color || 'default'} ${status ? 'status' : ''}` }, name,
    onRemove ? h('span', { class: 'x', onmousedown: (e) => e.preventDefault(), onclick: (e) => { e.stopPropagation(); onRemove(); } }, icon('x', 10)) : null);
}
function dateText(v) {
  if (!v) return '';
  const d = typeof v === 'string' ? { start: v } : v;
  if (!d.start) return '';
  return d.end ? `${fmtDate(d.start)} → ${fmtDate(d.end)}` : fmtDate(d.start);
}

// A property value for display.
export function renderValue(prop, v, refs = {}, { full = false } = {}) {
  if (v && typeof v === 'object' && !Array.isArray(v) && 'error' in v) return h('span', { class: 'cell-error', title: v.error }, 'Error');
  if (isEmpty(v) && prop.type !== 'checkbox') return document.createTextNode('');
  switch (prop.type) {
    case 'title': return h('span', { class: 'cell-text' }, titleOf({ title: v }));
    case 'number': return h('span', {}, formatNumber(v, prop.format));
    case 'select': return tag(prop, v);
    case 'status': return tag(prop, v, { status: true });
    case 'multi_select': return h('span', { style: { display: 'contents' } }, ...(v || []).map((n) => tag(prop, n)));
    case 'date': return h('span', {}, dateText(v));
    case 'checkbox': return h('span', { class: `checkbox db-check ${v ? 'on' : ''}` }, v ? icon('check', 12) : null);
    case 'url': return h('a', { class: 'link-val', href: v, target: '_blank', rel: 'noopener', onclick: (e) => e.stopPropagation() }, full ? v : v.replace(/^https?:\/\/(www\.)?/, ''));
    case 'email': return h('a', { class: 'link-val', href: `mailto:${v}`, onclick: (e) => e.stopPropagation() }, v);
    case 'phone': return h('a', { class: 'link-val', href: `tel:${v}`, onclick: (e) => e.stopPropagation() }, v);
    case 'relation': return h('span', { style: { display: 'contents' } }, ...(v || []).map((id) => {
      const r = refs[id] || state.info.get(id) || { id };
      return h('span', { class: 'relation-chip', onclick: (e) => { e.stopPropagation(); openRow(id); } }, pageIcon(r, 14), titleOf(r));
    }));
    case 'formula':
      if (typeof v === 'boolean') return h('span', { class: `checkbox db-check ${v ? 'on' : ''}` }, v ? icon('check', 12) : null);
      if (typeof v === 'number') return h('span', {}, formatNumber(v));
      return h('span', {}, String(v));
    case 'created_time':
    case 'last_edited_time': return h('span', {}, fmtDateTime(v));
    default: return h('span', { class: 'cell-text' }, plainText(String(v)));
  }
}

function openRow(id) {
  import('./peek.js').then((p) => p.openPeek(id));
}

// ----------------------------------------------------------------------
// Editing a value

// Edit `prop` of `row` ({id, values}) in a popover at `anchor`.
export function editValue(anchor, dbId, row, prop, onDone) {
  const set = async (value) => {
    if (prop.type === 'title') await act('update_page', { id: row.id, title: value });
    else await act('update_row', { id: row.id, values: { [prop.id]: value } });
    onDone?.();
  };
  const v = row.values?.[prop.id];
  switch (prop.type) {
    case 'checkbox': set(!v); return null;
    case 'select': case 'status': return optionPicker(anchor, dbId, prop, v ? [v] : [], false, (names) => set(names[0] ?? null), onDone);
    case 'multi_select': return optionPicker(anchor, dbId, prop, v || [], true, (names) => set(names), onDone);
    case 'date': return datePicker(anchor, v, (d) => set(d));
    case 'relation': return relationPicker(anchor, prop, v || [], (ids) => set(ids));
    case 'formula': case 'created_time': case 'last_edited_time': return null;
    default: return textEditor(anchor, prop, v, (text) => {
      if (prop.type === 'number') {
        const n = text.trim() === '' ? null : Number(text.replace(/[,$€£¥%\s]/g, ''));
        if (n !== null && Number.isNaN(n)) { toast('Enter a number'); return; }
        set(n);
      } else set(text === '' && prop.type !== 'title' ? null : text);
    });
  }
}

function textEditor(anchor, prop, value, save) {
  const rect = anchor.getBoundingClientRect();
  const multi = prop.type === 'text' || prop.type === 'title';
  const field = multi
    ? h('textarea', { rows: 1, style: { minHeight: `${Math.max(34, rect.height)}px` } })
    : h('input', { type: 'text', inputmode: prop.type === 'number' ? 'decimal' : undefined });
  field.value = value == null ? '' : prop.type === 'title' || prop.type === 'text' ? plainText(String(value)) : String(value);
  let done = false;
  const finish = () => { if (done) return; done = true; if (field.value !== (field.dataset.orig ?? '')) save(field.value); };
  field.dataset.orig = field.value;
  const pop = popover(rect, h('div', { class: 'cell-editor' }, field), { width: Math.max(rect.width, 240), onClose: finish });
  pop.el.style.left = `${rect.left}px`;
  pop.el.style.top = `${rect.top}px`;
  const grow = () => { if (multi) { field.style.height = 'auto'; field.style.height = `${field.scrollHeight}px`; } };
  field.addEventListener('input', grow);
  field.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); pop.close(); }
  });
  setTimeout(() => { field.focus(); field.select?.(); grow(); }, 0);
  return pop;
}

function optionPicker(anchor, dbId, prop, chosen, multi, save, refresh) {
  let current = [...chosen];
  let query = '';
  const input = h('input', { placeholder: multi ? 'Search for an option…' : 'Select an option or create one' });
  const chips = h('div', { class: 'multi-input' });
  const list = h('div', { class: 'menu', style: { maxHeight: '320px', overflowY: 'auto', padding: '4px' } });
  let active = 0;
  let rows = [];
  const renderChips = () => {
    chips.textContent = '';
    for (const n of current) chips.append(tag(prop, n, { status: prop.type === 'status', onRemove: () => { current = current.filter((x) => x !== n); commit(); } }));
    chips.append(input);
  };
  const commit = () => { save(current); renderChips(); render(); };
  const pick = (name) => {
    if (multi) {
      current = current.includes(name) ? current.filter((x) => x !== name) : [...current, name];
      input.value = '';
      query = '';
      commit();
    } else {
      current = current[0] === name ? [] : [name];
      save(current);
      pop.close();
    }
  };
  const render = () => {
    list.textContent = '';
    rows = [];
    const q = query.trim().toLowerCase();
    const opts = (prop.options || []).filter((o) => !q || o.name.toLowerCase().includes(q));
    const addRow = (o) => {
      const idx = rows.length;
      const row = h('div', { class: `opt-row ${idx === active ? 'active' : ''}`, onmouseenter: () => { active = idx; mark(); }, onmousedown: (e) => e.preventDefault(), onclick: () => pick(o.name) },
        h('span', { class: 'drag-dots' }, icon('drag', 12)),
        tag(prop, o.name, { status: prop.type === 'status' }),
        current.includes(o.name) ? h('span', { style: { marginLeft: '6px', color: 'var(--text-2)' } }, icon('check', 14)) : null,
        h('button', { class: 'opt-more', onmousedown: (e) => e.preventDefault(), onclick: (e) => { e.stopPropagation(); optionMenu(e.currentTarget, dbId, prop, o, async () => { await reload(); }); } }, icon('dots', 14)));
      rows.push({ name: o.name, row });
      list.append(row);
    };
    if (prop.type === 'status') {
      for (const [g, label] of STATUS_GROUPS) {
        const inGroup = opts.filter((o) => (o.group || 'todo') === g);
        if (!inGroup.length) continue;
        list.append(h('div', { class: 'menu-section' }, label));
        inGroup.forEach(addRow);
      }
    } else {
      list.append(h('div', { class: 'menu-section' }, 'Select an option or create one'));
      opts.forEach(addRow);
    }
    if (q && !(prop.options || []).some((o) => o.name.toLowerCase() === q) && prop.type !== 'status') {
      const idx = rows.length;
      const name = query.trim();
      const row = h('div', { class: `opt-row ${idx === active ? 'active' : ''}`, onmouseenter: () => { active = idx; mark(); }, onmousedown: (e) => e.preventDefault(), onclick: () => create(name) },
        h('span', {}, 'Create'), h('span', { class: 'tag c-default' }, name));
      rows.push({ create: name, row });
      list.append(row);
    }
    if (!rows.length) list.append(h('div', { class: 'menu-empty' }, 'No options'));
    pop?.reposition();
  };
  const mark = () => rows.forEach((r, i) => r.row.classList.toggle('active', i === active));
  const create = async (name) => {
    const color = COLORS[1 + Math.floor(Math.random() * (COLORS.length - 1))];
    prop.options = [...(prop.options || []), { name, color }];
    await act('update_property', { database: dbId, property: prop.id, options: prop.options });
    pick(name);
  };
  const reload = async () => {
    const db = await call('get_database', { id: dbId });
    const fresh = db.properties.find((p) => p.id === prop.id);
    if (fresh) prop.options = fresh.options;
    current = current.filter((n) => optionOf(prop, n));
    renderChips();
    render();
    refresh?.();
  };
  input.addEventListener('input', () => { query = input.value; active = 0; render(); });
  input.addEventListener('keydown', (e) => {
    if (e.key === 'ArrowDown') { e.preventDefault(); active = Math.min(rows.length - 1, active + 1); mark(); }
    else if (e.key === 'ArrowUp') { e.preventDefault(); active = Math.max(0, active - 1); mark(); }
    else if (e.key === 'Enter') {
      e.preventDefault();
      const r = rows[active];
      if (r?.create) create(r.create);
      else if (r) pick(r.name);
    } else if (e.key === 'Backspace' && !input.value && current.length && multi) {
      current = current.slice(0, -1);
      commit();
    }
  });
  const rect = anchor.getBoundingClientRect();
  const pop = popover(rect, h('div', {}, chips, list), { width: Math.max(280, rect.width), onClose: () => refresh?.() });
  pop.el.style.top = `${rect.top}px`;
  renderChips();
  render();
  setTimeout(() => input.focus(), 0);
  return pop;
}

function optionMenu(anchor, dbId, prop, option, after) {
  const save = async (options) => {
    await act('update_property', { database: dbId, property: prop.id, options });
    await after?.();
  };
  const input = h('input', { class: 'text-input', value: option.name });
  const rename = () => {
    const name = input.value.trim();
    if (!name || name === option.name) return;
    save(prop.options.map((o) => (o.name === option.name ? { ...o, name, previous: option.name } : o)));
  };
  input.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); pop.close(); } });
  const items = [
    { label: 'Delete', icon: 'trash', danger: true, action: () => save(prop.options.filter((o) => o.name !== option.name)) },
    { section: 'Colors' },
    ...COLORS.map((c) => ({
      label: COLOR_NAMES[c], thumb: h('span', { class: `swatch tag c-${c}`, style: { width: '18px', height: '18px', padding: 0 } }), check: (option.color || 'default') === c,
      action: () => save(prop.options.map((o) => (o.name === option.name ? { ...o, color: c } : o))),
    })),
  ];
  if (prop.type === 'status') {
    items.splice(1, 0, { section: 'Group' }, ...STATUS_GROUPS.map(([g, label]) => ({
      label, check: (option.group || 'todo') === g, action: () => save(prop.options.map((o) => (o.name === option.name ? { ...o, group: g } : o))),
    })));
  }
  const pop = menu(anchor, items, { header: h('div', { style: { padding: '8px 8px 4px' } }, input), width: 220, side: 'right', onClose: rename });
  setTimeout(() => { input.focus(); input.select(); }, 0);
}

export function datePicker(anchor, value, save) {
  const d0 = value && typeof value === 'object' ? value : value ? { start: value } : {};
  let start = d0.start || '';
  let end = d0.end || '';
  let withEnd = !!end;
  let editing = 'start';
  const base = start ? new Date(`${start.slice(0, 10)}T00:00`) : new Date();
  let month = new Date(base.getFullYear(), base.getMonth(), 1);
  const startIn = h('input', { class: 'text-input', type: 'date', value: start.slice(0, 10) });
  const endIn = h('input', { class: 'text-input', type: 'date', value: end.slice(0, 10) });
  const grid = h('div');
  const commit = () => save(start ? (withEnd && end ? { start, end } : { start }) : null);
  const render = () => {
    grid.textContent = '';
    grid.append(h('div', { class: 'dp-head' },
      h('span', {}, month.toLocaleDateString(undefined, { month: 'long', year: 'numeric' })),
      h('span', { style: { display: 'flex', gap: '2px' } },
        h('button', { onclick: () => { month = new Date(month.getFullYear(), month.getMonth() - 1, 1); render(); } }, icon('chevronLeft', 12)),
        h('button', { onclick: () => { const n = new Date(); month = new Date(n.getFullYear(), n.getMonth(), 1); render(); }, style: { width: 'auto', padding: '0 6px', fontSize: '12px' } }, 'Today'),
        h('button', { onclick: () => { month = new Date(month.getFullYear(), month.getMonth() + 1, 1); render(); } }, icon('chevronRight', 12)))));
    const cells = h('div', { class: 'dp-grid' });
    for (const d of ['Su', 'Mo', 'Tu', 'We', 'Th', 'Fr', 'Sa']) cells.append(h('div', { class: 'dow' }, d));
    const first = new Date(month);
    first.setDate(1 - first.getDay());
    const today = isoDate(new Date());
    for (let i = 0; i < 42; i++) {
      const day = new Date(first);
      day.setDate(first.getDate() + i);
      const iso = isoDate(day);
      const sel = iso === start.slice(0, 10) || (withEnd && iso === end.slice(0, 10));
      const inRange = withEnd && start && end && iso > start && iso < end;
      cells.append(h('button', {
        class: `${day.getMonth() !== month.getMonth() ? 'other' : ''} ${iso === today ? 'today' : ''} ${sel ? 'sel' : ''} ${inRange ? 'inrange' : ''}`,
        onclick: () => {
          if (withEnd && editing === 'end') { end = iso; if (end < start) [start, end] = [end, start]; editing = 'start'; }
          else { start = iso; if (withEnd) { editing = 'end'; if (end && end < start) end = ''; } }
          startIn.value = start; endIn.value = end;
          commit();
          render();
        },
      }, String(day.getDate())));
    }
    grid.append(cells);
  };
  startIn.addEventListener('change', () => { start = startIn.value; commit(); render(); });
  endIn.addEventListener('change', () => { end = endIn.value; commit(); render(); });
  const endToggle = h('label', { style: { display: 'flex', alignItems: 'center', justifyContent: 'space-between', fontSize: '14px', padding: '6px 4px' } },
    'End date', h('input', { type: 'checkbox', checked: withEnd, onchange: (e) => { withEnd = e.target.checked; endIn.hidden = !withEnd; if (!withEnd) end = ''; editing = withEnd ? 'end' : 'start'; commit(); render(); } }));
  endIn.hidden = !withEnd;
  const pop = popover(anchor, h('div', {},
    h('div', { class: 'dp-inputs' }, startIn, endIn), grid,
    h('div', { class: 'menu-sep' }), endToggle,
    h('button', { class: 'menu-item', style: { width: '100%' }, onclick: () => { start = ''; end = ''; save(null); pop.close(); } }, h('span', { class: 'mi-label' }, 'Clear'))),
  { class: 'date-pop' });
  render();
  pop.reposition();
  return pop;
}

function relationPicker(anchor, prop, chosen, save) {
  let current = [...chosen];
  let rows = [];
  const pop = menu(anchor, () => rows.map((r) => ({
    label: titleOf(r), thumb: h('span', { class: 'mi-icon' }, pageIcon(r, 16)), check: current.includes(r.id), keepOpen: true,
    action: () => { current = current.includes(r.id) ? current.filter((x) => x !== r.id) : [...current, r.id]; save(current); },
  })), { search: true, placeholder: 'Link or create a page…', width: 300, empty: prop.relation ? 'No pages' : 'Choose a related database in the property settings' });
  if (prop.relation) {
    call('query_database', { id: prop.relation }).then((res) => {
      rows = res.rows;
      rows.forEach((r) => remember({ ...r, type: 'page' }));
      pop.rerender();
    }).catch(() => {});
  }
  return pop;
}

// ----------------------------------------------------------------------
// Property menus

export function addPropertyMenu(anchor, dbId, onDone, { after } = {}) {
  return menu(anchor, [
    { section: 'Type' },
    ...PROP_TYPES.map((t) => ({
      label: PROP_LABELS[t] || t, icon: PROP_ICONS[t] || 'text', keywords: t,
      action: async () => {
        const args = { database: dbId, type: t };
        if (after) args.after = after;
        await act('add_property', args);
        onDone?.();
      },
    })),
  ], { search: true, placeholder: 'Search for a property type…', width: 260 });
}

// The menu on a property: rename, type, options, format, and (in a view)
// sort, filter, hide.
export function propertyMenu(anchor, dbId, prop, onDone, viewCtx = null) {
  const update = async (args) => { await act('update_property', { database: dbId, property: prop.id, ...args }); onDone?.(); };
  const nameIn = h('input', { class: 'text-input', value: prop.name });
  nameIn.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); pop.close(); } });
  const items = [];
  if (prop.type !== 'title') {
    items.push({ label: 'Type', icon: PROP_ICONS[prop.type] || 'text', hint: PROP_LABELS[prop.type], submenu: () => PROP_TYPES.map((t) => ({
      label: PROP_LABELS[t] || t, icon: PROP_ICONS[t], check: t === prop.type, action: () => update({ type: t }),
    })), subSearch: true, subWidth: 240 });
  }
  if (['select', 'multi_select', 'status'].includes(prop.type)) {
    items.push({ label: 'Edit options', icon: 'list', action: () => optionsEditor(anchor, dbId, prop, onDone) });
  }
  if (prop.type === 'number') {
    items.push({ label: 'Number format', icon: 'number', hint: (NUMBER_FORMATS.find((f) => f[0] === (prop.format || 'number')) || [])[1], submenu: () => NUMBER_FORMATS.map(([f, label]) => ({ label, check: (prop.format || 'number') === f, action: () => update({ format: f }) })) });
  }
  if (prop.type === 'formula') items.push({ label: 'Edit formula', icon: 'formula', action: () => formulaEditor(anchor, dbId, prop, onDone) });
  if (prop.type === 'relation') {
    items.push({ label: 'Related database', icon: 'relation', hint: prop.relation ? titleOf(state.info.get(prop.relation)) : 'None', submenu: () => allDatabases().map((d) => ({
      label: titleOf(d), thumb: h('span', { class: 'mi-icon' }, pageIcon(d, 16)), check: d.id === prop.relation, action: () => update({ relation: d.id }),
    })), subSearch: true, subWidth: 260 });
  }
  if (viewCtx) {
    items.push({ separator: true });
    items.push({ label: 'Sort ascending', icon: 'arrowUp', action: () => viewCtx.setConfig({ sorts: [{ property: prop.id, direction: 'asc' }] }) });
    items.push({ label: 'Sort descending', icon: 'arrowDown', action: () => viewCtx.setConfig({ sorts: [{ property: prop.id, direction: 'desc' }] }) });
    items.push({ label: 'Filter', icon: 'filter', action: () => viewCtx.addFilter(prop) });
    if (prop.type !== 'title') items.push({ label: 'Hide in view', icon: 'eyeOff', action: () => viewCtx.hide(prop.id) });
    if (viewCtx.view.type === 'table') {
      items.push({ label: viewCtx.view.config.wrap ? 'Unwrap column' : 'Wrap column', icon: 'wrap', action: () => viewCtx.setConfig({ wrap: !viewCtx.view.config.wrap }) });
      items.push({ label: 'Insert right', icon: 'plus', action: () => addPropertyMenu(anchor, dbId, onDone, { after: prop.id }) });
    }
  }
  if (prop.type !== 'title') {
    items.push({ separator: true });
    items.push({ label: 'Duplicate property', icon: 'duplicate', action: async () => {
      const spec = { database: dbId, type: prop.type, name: `${prop.name} (copy)`, after: prop.id };
      for (const k of ['options', 'format', 'formula', 'relation']) if (prop[k]) spec[k] = prop[k];
      await act('add_property', spec);
      onDone?.();
    } });
    items.push({ label: 'Delete property', icon: 'trash', danger: true, action: async () => {
      if (!(await confirmDialog(`Delete the “${prop.name}” property and its values from every row?`))) return;
      await act('delete_property', { database: dbId, property: prop.id });
      onDone?.();
    } });
  }
  const pop = menu(anchor, items, {
    header: h('div', { style: { padding: '8px 8px 4px', display: 'flex', gap: '6px', alignItems: 'center' } }, h('span', { style: { color: 'var(--text-2)', display: 'grid' } }, icon(PROP_ICONS[prop.type] || 'text')), nameIn),
    width: 260,
    onClose: () => { const n = nameIn.value.trim(); if (n && n !== prop.name) update({ name: n }); },
  });
  setTimeout(() => nameIn.focus(), 0);
  return pop;
}

function allDatabases() {
  const out = [];
  const walk = (nodes) => { for (const n of nodes || []) { if (n.type === 'database') out.push(n); walk(n.children); } };
  walk(state.sidebar?.pages);
  return out;
}

function optionsEditor(anchor, dbId, prop, onDone) {
  let options = (prop.options || []).map((o) => ({ ...o }));
  const list = h('div', { style: { padding: '4px', maxHeight: '360px', overflowY: 'auto' } });
  const save = async () => { await act('update_property', { database: dbId, property: prop.id, options }); prop.options = options.map(({ previous, ...o }) => o); options = prop.options.map((o) => ({ ...o })); onDone?.(); };
  const render = () => {
    list.textContent = '';
    for (const o of options) {
      const name = h('input', { class: 'text-input', value: o.name, style: { flex: 1, height: '26px' } });
      name.addEventListener('change', () => { if (name.value.trim() && name.value !== o.name) { o.previous = o.previous || o.name; o.name = name.value.trim(); save(); } });
      list.append(h('div', { class: 'opt-row' },
        h('button', { class: `tag c-${o.color || 'default'}`, style: { width: '18px', height: '18px', padding: 0 }, title: 'Color', onclick: (e) => menu(e.currentTarget, COLORS.map((c) => ({ label: COLOR_NAMES[c], check: (o.color || 'default') === c, action: () => { o.color = c; save().then(render); } })), { width: 180 }) }),
        name,
        prop.type === 'status' ? h('button', { class: 'btn small', onclick: (e) => menu(e.currentTarget, STATUS_GROUPS.map(([g, l]) => ({ label: l, check: (o.group || 'todo') === g, action: () => { o.group = g; save().then(render); } })), { width: 180 }) }, (STATUS_GROUPS.find(([g]) => g === (o.group || 'todo')) || [])[1]) : null,
        h('button', { class: 'opt-more', style: { opacity: 1 }, title: 'Delete option', onclick: () => { options = options.filter((x) => x !== o); save().then(render); } }, icon('trash', 14))));
    }
    const add = h('input', { class: 'text-input', placeholder: 'Add an option…', style: { margin: '6px 4px', width: 'calc(100% - 8px)' } });
    add.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && add.value.trim()) {
        options.push({ name: add.value.trim(), color: COLORS[1 + (options.length % (COLORS.length - 1))], ...(prop.type === 'status' ? { group: 'todo' } : {}) });
        save().then(() => { render(); list.querySelector('input[placeholder="Add an option…"]')?.focus(); });
      }
    });
    list.append(add);
  };
  render();
  popover(anchor, h('div', {}, h('div', { class: 'menu-section', style: { padding: '10px 12px 2px' } }, `Options for ${prop.name}`), list), { width: 340 });
}

function formulaEditor(anchor, dbId, prop, onDone) {
  const ta = h('textarea', { rows: 4, style: { width: '100%', fontFamily: 'var(--mono)', fontSize: '13px', border: 'none', outline: 'none', background: 'var(--input-bg)', padding: '10px', resize: 'vertical' } }, prop.formula || '');
  const help = h('div', { class: 'formula-help', style: { padding: '8px 12px', fontSize: '12px', color: 'var(--text-2)' } },
    'Reference properties with prop("Name"). Functions: if, concat, length, lower, upper, contains, replace, round, floor, ceil, abs, min, max, sum, sqrt, pow, empty, format, toNumber, now, today, dateBetween, year, month, day.');
  const done = async () => { pop.close(); };
  const pop = popover(anchor, h('div', { class: 'formula-editor' }, ta, help,
    h('div', { style: { display: 'flex', justifyContent: 'flex-end', padding: '0 12px 10px' } }, h('button', { class: 'btn primary small', onclick: done }, 'Done'))),
  { width: 460, onClose: async () => { if (ta.value !== (prop.formula || '')) { await act('update_property', { database: dbId, property: prop.id, formula: ta.value }); onDone?.(); } } });
  ta.addEventListener('keydown', (e) => { if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) done(); });
  setTimeout(() => ta.focus(), 0);
}

// ----------------------------------------------------------------------
// A mounted database

export async function mountDatabase(host, id, opts = {}) {
  const db = new DatabaseView(host, id, opts);
  await db.load();
  return db;
}

const REFRESHING = new Set(['create_row', 'update_row', 'update_page', 'trash_page', 'restore_page', 'move_blocks', 'duplicate', 'delete_forever', 'add_property', 'update_property', 'delete_property', 'add_view', 'update_view', 'delete_view', 'batch', 'undo', 'redo', 'create_page', 'append_markdown', 'replace_page_content']);

class DatabaseView {
  constructor(host, id, opts) {
    this.host = host;
    this.id = id;
    this.opts = opts;
    this.search = '';
    this.month = null;
    this.off = onChange((ev) => {
      if (!document.body.contains(this.host)) { this.destroy(); return; }
      if (ev.mine && !REFRESHING.has(ev.command)) return;
      clearTimeout(this.t);
      this.t = setTimeout(() => this.refresh(), ev.mine ? 60 : 150);
    });
  }

  destroy() { this.off?.(); }

  get viewKey() { return `view:${this.id}`; }

  async load() {
    try {
      await this.fetch();
    } catch (e) {
      this.host.textContent = '';
      this.host.append(h('div', { class: 'empty-state', style: { color: 'var(--text-3)', padding: '8px 2px' } }, `Database unavailable: ${e.message}`));
      return;
    }
    this.render();
  }

  async fetch() {
    this.db = await call('get_database', { id: this.id });
    remember({ id: this.id, title: this.db.title, icon: this.db.icon, type: 'database' });
    const saved = localStorage.getItem(this.viewKey);
    this.view = this.db.views.find((v) => v.id === saved) || this.db.views[0];
    if (!this.view) return;
    const args = { id: this.id, view: this.view.id };
    if (this.search) args.search = this.search;
    this.data = await call('query_database', args);
    for (const r of this.data.rows) remember({ ...r, type: 'page' });
    for (const r of Object.values(this.data.refs || {})) remember(r);
  }

  async refresh() {
    if (this.busy) { this.pending = true; return; }
    this.busy = true;
    try {
      await this.fetch();
      this.render();
    } catch {} finally {
      this.busy = false;
      if (this.pending) { this.pending = false; this.refresh(); }
    }
  }

  props() { return this.data?.properties || this.db.properties; }
  prop(id) { return this.props().find((p) => p.id === id); }

  // Properties shown in the current view, in column order.
  visibleProps() {
    const cfg = this.view.config || {};
    const hidden = new Set(cfg.hidden || []);
    let list = this.props();
    if (cfg.order?.length) {
      const pos = new Map(cfg.order.map((id, i) => [id, i]));
      list = [...list].sort((a, b) => (a.type === 'title' ? -1 : b.type === 'title' ? 1 : (pos.get(a.id) ?? 1e9) - (pos.get(b.id) ?? 1e9)));
    }
    return list.filter((p) => p.type === 'title' || !hidden.has(p.id));
  }

  async setConfig(config) {
    Object.assign(this.view.config, config);
    for (const [k, v] of Object.entries(config)) if (v === null) delete this.view.config[k];
    await act('update_view', { id: this.view.id, config });
    await this.refresh();
  }

  hide(pid) {
    const hidden = new Set(this.view.config.hidden || []);
    hidden.add(pid);
    this.setConfig({ hidden: [...hidden] });
  }

  // Values a new row gets so it shows in this view (from simple filters).
  defaults(extra = {}) {
    const values = {};
    for (const f of this.view.config.filters || []) {
      const p = this.prop(f.property);
      if (!p || isReadOnly(p)) continue;
      if (f.op === 'equals' && ['select', 'status', 'checkbox', 'text', 'number'].includes(p.type) && f.value !== '' && f.value != null) values[p.id] = Array.isArray(f.value) ? f.value[0] : f.value;
      if (f.op === 'contains' && p.type === 'multi_select' && f.value) values[p.id] = [f.value];
    }
    return { ...values, ...extra };
  }

  async newRow({ values = {}, after, open = true, title = '' } = {}) {
    const id = newId();
    const args = { id, database: this.id, title, values: this.defaults(values) };
    if (after) args.after = after;
    await act('create_row', args);
    remember({ id, title, type: 'page' });
    await this.refresh();
    if (open) openRow(id);
    return id;
  }

  render() {
    const host = this.host;
    host.textContent = '';
    const db = this.db;
    const inline = !this.opts.full;
    const root = h('div', { class: `db ${inline ? 'db-inline' : 'db-full'}` });
    if (inline) {
      const title = h('div', { class: 'db-inline-title', contenteditable: 'true', spellcheck: 'false' }, db.title || '');
      let t;
      title.addEventListener('input', () => { clearTimeout(t); t = setTimeout(() => { act('update_page', { id: this.id, title: title.textContent }).then(refreshSidebar); }, 400); });
      title.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); title.blur(); } });
      root.append(h('div', { class: 'db-inline-head' }, title,
        h('button', { class: 'open-full', title: 'Open as full page', onclick: () => navigate(this.id) }, icon('expand', 14))));
    }
    if (!this.view) {
      root.append(h('div', { class: 'empty-state' }, 'This database has no views.'));
      host.append(root);
      return;
    }
    root.append(this.renderBar(), this.renderChips());
    const body = h('div', { class: 'db-view' });
    const kind = this.view.type;
    if (kind === 'board') this.renderBoard(body);
    else if (kind === 'list') this.renderList(body);
    else if (kind === 'gallery') this.renderGallery(body);
    else if (kind === 'calendar') this.renderCalendar(body);
    else this.renderTable(body);
    root.append(body);
    host.append(root);
  }

  // Tabs and tools --------------------------------------------------------

  renderBar() {
    const tabs = h('div', { class: 'db-tabs' });
    for (const v of this.db.views) {
      const tab = h('button', {
        class: `db-tab ${v.id === this.view.id ? 'on' : ''}`,
        onclick: (e) => {
          if (v.id === this.view.id) { this.viewMenu(e.currentTarget, v); return; }
          localStorage.setItem(this.viewKey, v.id);
          this.refresh();
        },
        oncontextmenu: (e) => { e.preventDefault(); this.viewMenu(e.currentTarget, v); },
      }, icon(VIEW_ICONS[v.type] || 'table', 14), v.name);
      tabs.append(tab);
    }
    tabs.append(h('button', { class: 'db-tool', title: 'Add a view', onclick: (e) => this.addViewMenu(e.currentTarget) }, icon('plus', 14)));
    const cfg = this.view.config || {};
    const searchIn = h('input', { placeholder: 'Type to search…', value: this.search });
    const search = h('div', { class: `db-search ${this.search ? 'open' : ''}` },
      h('button', { class: 'db-tool', title: 'Search', onclick: () => { search.classList.add('open'); searchIn.focus(); } }, icon('search', 14)), searchIn);
    let st;
    searchIn.addEventListener('input', () => { clearTimeout(st); st = setTimeout(async () => { this.search = searchIn.value; await this.refresh(); const i = this.host.querySelector('.db-search input'); i?.focus(); i?.setSelectionRange(i.value.length, i.value.length); }, 200); });
    searchIn.addEventListener('blur', () => { if (!searchIn.value) search.classList.remove('open'); });
    searchIn.addEventListener('keydown', (e) => { if (e.key === 'Escape') { searchIn.value = ''; this.search = ''; this.refresh(); } });
    const tools = h('div', { class: 'db-tools' },
      h('button', { class: `db-tool ${cfg.filters?.length ? 'active' : ''}`, title: 'Filter', onclick: (e) => this.filterPropertyMenu(e.currentTarget) }, icon('filter', 14)),
      h('button', { class: `db-tool ${cfg.sorts?.length ? 'active' : ''}`, title: 'Sort', onclick: (e) => this.sortEditor(e.currentTarget) }, icon('sort', 14)),
      search,
      h('button', { class: 'db-tool', title: 'View settings', onclick: (e) => this.settingsMenu(e.currentTarget) }, icon('dots', 14)),
      h('div', { class: 'new-btn' },
        h('button', { onclick: () => this.newRow() }, 'New'),
        h('button', { style: { padding: '0 6px', borderLeft: '1px solid rgba(255,255,255,0.25)' }, title: 'New in a side peek or at the top', onclick: (e) => menu(e.currentTarget, [
          { label: 'New page (open in side peek)', icon: 'doubleRight', action: () => this.newRow() },
          { label: 'New page (open as full page)', icon: 'expand', action: async () => { const id = await this.newRow({ open: false }); navigate(id); } },
          { label: 'New row without opening', icon: 'plus', action: () => this.newRow({ open: false }) },
        ], { width: 260, align: 'end' }) }, icon('chevronDown', 10))));
    return h('div', { class: 'db-bar' }, tabs, tools);
  }

  renderChips() {
    const cfg = this.view.config || {};
    const filters = cfg.filters || [];
    const sorts = cfg.sorts || [];
    if (!filters.length && !sorts.length) return document.createTextNode('');
    const box = h('div', { class: 'db-filters' });
    if (sorts.length) {
      const first = this.prop(sorts[0].property);
      box.append(h('button', { class: 'chip sort', onclick: (e) => this.sortEditor(e.currentTarget) },
        icon(sorts[0].direction === 'desc' ? 'arrowDown' : 'arrowUp', 12),
        h('span', { class: 'chip-text' }, sorts.length > 1 ? `${sorts.length} sorts` : first?.name || 'Sort'), icon('chevronDown', 10)));
      if (filters.length) box.append(h('span', { class: 'chips-sep' }));
    }
    filters.forEach((f, i) => {
      const p = this.prop(f.property);
      const opLabel = (opsFor(p?.type || 'text').find(([o]) => o === f.op) || [, f.op])[1];
      const val = ['is_empty', 'is_not_empty'].includes(f.op) ? '' : Array.isArray(f.value) ? f.value.join(', ') : f.value === true ? 'Checked' : f.value === false ? 'Unchecked' : (f.value ?? '');
      box.append(h('button', { class: 'chip', onclick: (e) => this.filterEditor(e.currentTarget, i) },
        h('span', { class: 'chip-text' }, `${p?.name || f.property}: ${val ? `${opLabel === 'is' || opLabel === 'contains' ? '' : `${opLabel} `}${val}` : opLabel}`),
        icon('chevronDown', 10)));
    });
    box.append(h('button', { class: 'chip ghost', onclick: (e) => this.filterPropertyMenu(e.currentTarget) }, icon('plus', 12), 'Add filter'));
    if (filters.length > 1) {
      box.append(h('button', { class: 'chip ghost', title: 'Match all or any', onclick: () => this.setConfig({ filter_mode: cfg.filter_mode === 'or' ? 'and' : 'or' }) }, cfg.filter_mode === 'or' ? 'Match any' : 'Match all'));
    }
    return box;
  }

  filterPropertyMenu(anchor) {
    menu(anchor, this.props().map((p) => ({ label: p.name, icon: PROP_ICONS[p.type] || 'text', action: () => this.addFilter(p) })),
      { search: true, placeholder: 'Filter by…', width: 240 });
  }

  async addFilter(p) {
    const filters = [...(this.view.config.filters || [])];
    const op = opsFor(p.type)[0][0];
    filters.push({ property: p.id, op, value: p.type === 'checkbox' ? true : '' });
    await this.setConfig({ filters });
    const chips = this.host.querySelectorAll('.db-filters .chip:not(.ghost):not(.sort)');
    const chip = chips[chips.length - 1];
    if (chip) this.filterEditor(chip, filters.length - 1);
  }

  filterEditor(anchor, index) {
    const filters = (this.view.config.filters || []).map((f) => ({ ...f }));
    const f = filters[index];
    const p = this.prop(f.property);
    if (!p) return;
    const save = () => this.setConfig({ filters });
    const opSel = h('select', { class: 'text-input', style: { width: 'auto' } }, ...opsFor(p.type).map(([o, l]) => h('option', { value: o, selected: o === f.op }, l)));
    opSel.addEventListener('change', () => { f.op = opSel.value; renderValueInput(); save(); });
    const valueBox = h('div', { style: { marginTop: '8px' } });
    const renderValueInput = () => {
      valueBox.textContent = '';
      if (['is_empty', 'is_not_empty'].includes(f.op)) return;
      if (p.type === 'checkbox') {
        const sel = h('select', { class: 'text-input' }, h('option', { value: 'true', selected: f.value === true }, 'Checked'), h('option', { value: 'false', selected: f.value === false }, 'Unchecked'));
        sel.addEventListener('change', () => { f.value = sel.value === 'true'; save(); });
        valueBox.append(sel);
      } else if (['select', 'status', 'multi_select'].includes(p.type)) {
        for (const o of p.options || []) {
          const on = Array.isArray(f.value) ? f.value.includes(o.name) : f.value === o.name;
          valueBox.append(h('div', { class: 'opt-row', onclick: () => {
            if (p.type === 'multi_select') f.value = on ? '' : o.name;
            else {
              const cur = Array.isArray(f.value) ? f.value : f.value ? [f.value] : [];
              const next = on ? cur.filter((x) => x !== o.name) : [...cur, o.name];
              f.value = next.length === 1 ? next[0] : next.length ? next : '';
            }
            save().then(() => this.filterEditor(this.host.querySelectorAll('.db-filters .chip:not(.ghost):not(.sort)')[index] || anchor, index));
            pop.close();
          } }, h('input', { type: 'checkbox', checked: on }), tag(p, o.name, { status: p.type === 'status' })));
        }
      } else if (['date', 'created_time', 'last_edited_time'].includes(p.type)) {
        const sel = h('select', { class: 'text-input' }, ...[['', 'Exact date'], ['today', 'Today'], ['tomorrow', 'Tomorrow'], ['yesterday', 'Yesterday'], ['one_week_ago', 'One week ago'], ['one_week_from_now', 'One week from now']].map(([v, l]) => h('option', { value: v, selected: v && f.value === v }, l)));
        const date = h('input', { class: 'text-input', type: 'date', value: /^\d{4}/.test(f.value || '') ? f.value : '', style: { marginTop: '6px' } });
        sel.addEventListener('change', () => { f.value = sel.value || date.value; save(); });
        date.addEventListener('change', () => { sel.value = ''; f.value = date.value; save(); });
        valueBox.append(sel, date);
      } else {
        const input = h('input', { class: 'text-input', value: f.value ?? '', placeholder: 'Type a value…', type: p.type === 'number' ? 'number' : 'text' });
        let t;
        input.addEventListener('input', () => { clearTimeout(t); t = setTimeout(() => { f.value = p.type === 'number' && input.value !== '' ? Number(input.value) : input.value; save(); }, 300); });
        valueBox.append(input);
        setTimeout(() => input.focus(), 0);
      }
    };
    renderValueInput();
    const pop = popover(anchor, h('div', { style: { padding: '10px' } },
      h('div', { style: { display: 'flex', alignItems: 'center', gap: '6px', fontSize: '13px', color: 'var(--text-2)' } }, p.name, opSel,
        h('button', { class: 'tb-btn icon-only', style: { marginLeft: 'auto' }, title: 'Delete filter', onclick: () => { pop.close(); filters.splice(index, 1); save(); } }, icon('trash', 14))),
      valueBox), { width: 300 });
  }

  sortEditor(anchor) {
    const sorts = (this.view.config.sorts || []).map((s) => ({ ...s }));
    if (!sorts.length) {
      menu(anchor, this.props().map((p) => ({ label: p.name, icon: PROP_ICONS[p.type] || 'text', action: () => this.setConfig({ sorts: [{ property: p.id, direction: 'asc' }] }) })),
        { search: true, placeholder: 'Sort by…', width: 240 });
      return;
    }
    const box = h('div', { style: { padding: '8px', display: 'flex', flexDirection: 'column', gap: '6px' } });
    const save = () => this.setConfig({ sorts: sorts.length ? sorts : null });
    const render = () => {
      box.textContent = '';
      sorts.forEach((s, i) => {
        const propSel = h('select', { class: 'text-input', style: { flex: 1 } }, ...this.props().map((p) => h('option', { value: p.id, selected: p.id === s.property }, p.name)));
        propSel.addEventListener('change', () => { s.property = propSel.value; save(); });
        const dirSel = h('select', { class: 'text-input', style: { width: '120px' } }, h('option', { value: 'asc', selected: s.direction !== 'desc' }, 'Ascending'), h('option', { value: 'desc', selected: s.direction === 'desc' }, 'Descending'));
        dirSel.addEventListener('change', () => { s.direction = dirSel.value; save(); });
        box.append(h('div', { style: { display: 'flex', gap: '6px', alignItems: 'center' } }, propSel, dirSel,
          h('button', { class: 'tb-btn icon-only', onclick: () => { sorts.splice(i, 1); save(); render(); } }, icon('x', 14))));
      });
      box.append(h('div', { style: { display: 'flex', gap: '6px' } },
        h('button', { class: 'btn small', onclick: () => { const used = new Set(sorts.map((s) => s.property)); const p = this.props().find((x) => !used.has(x.id)); if (p) { sorts.push({ property: p.id, direction: 'asc' }); save(); render(); } } }, icon('plus', 12), 'Add sort'),
        h('button', { class: 'btn small', onclick: () => { sorts.length = 0; save(); pop.close(); } }, icon('trash', 12), 'Delete sort')));
      pop?.reposition();
    };
    const pop = popover(anchor, box, { width: 400 });
    render();
  }

  addViewMenu(anchor) {
    menu(anchor, VIEW_TYPES.map((t) => ({
      label: VIEW_LABELS[t], icon: VIEW_ICONS[t],
      action: async () => {
        const res = await act('add_view', { database: this.id, type: t, name: VIEW_LABELS[t] });
        localStorage.setItem(this.viewKey, res.id);
        this.refresh();
      },
    })), { width: 200 });
  }

  viewMenu(anchor, v) {
    const nameIn = h('input', { class: 'text-input', value: v.name });
    nameIn.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); pop.close(); } });
    const pop = menu(anchor, [
      { label: 'Layout', icon: VIEW_ICONS[v.type], hint: VIEW_LABELS[v.type], submenu: () => VIEW_TYPES.map((t) => ({ label: VIEW_LABELS[t], icon: VIEW_ICONS[t], check: t === v.type, action: async () => { await act('update_view', { id: v.id, type: t }); this.refresh(); } })) },
      { label: 'Duplicate view', icon: 'duplicate', action: async () => {
        const res = await act('add_view', { database: this.id, type: v.type, name: `${v.name} (copy)`, config: v.config });
        localStorage.setItem(this.viewKey, res.id);
        this.refresh();
      } },
      { label: 'Copy link to view', icon: 'link', action: () => { navigator.clipboard?.writeText(`${location.origin}/${this.id}?v=${v.id}`); toast('Copied link to view'); } },
      { separator: true },
      { label: 'Delete view', icon: 'trash', danger: true, disabled: this.db.views.length <= 1, action: async () => { await act('delete_view', { id: v.id }); localStorage.removeItem(this.viewKey); this.refresh(); } },
    ], {
      header: h('div', { style: { padding: '8px 8px 4px' } }, nameIn), width: 260,
      onClose: async () => { const n = nameIn.value.trim(); if (n && n !== v.name) { await act('update_view', { id: v.id, name: n }); this.refresh(); } },
    });
    setTimeout(() => { nameIn.focus(); nameIn.select(); }, 0);
  }

  settingsMenu(anchor) {
    const v = this.view;
    const cfg = v.config || {};
    const items = [
      { section: 'View options' },
      { label: 'Layout', icon: VIEW_ICONS[v.type], hint: VIEW_LABELS[v.type], submenu: () => VIEW_TYPES.map((t) => ({ label: VIEW_LABELS[t], icon: VIEW_ICONS[t], check: t === v.type, action: async () => { await act('update_view', { id: v.id, type: t }); this.refresh(); } })) },
      { label: 'Properties', icon: 'list', hint: `${this.visibleProps().length} shown`, action: () => this.propertiesPanel(anchor) },
      { label: 'Filter', icon: 'filter', hint: cfg.filters?.length ? `${cfg.filters.length}` : '', action: () => this.filterPropertyMenu(anchor) },
      { label: 'Sort', icon: 'sort', hint: cfg.sorts?.length ? `${cfg.sorts.length}` : '', action: () => this.sortEditor(anchor) },
    ];
    const groupable = this.props().filter((p) => ['select', 'status', 'multi_select', 'checkbox'].includes(p.type));
    const datable = this.props().filter((p) => ['date', 'created_time', 'last_edited_time'].includes(p.type));
    if (v.type === 'board') {
      items.push({ label: 'Group by', icon: 'board', hint: this.prop(cfg.group_by)?.name || 'None', submenu: () => groupable.map((p) => ({ label: p.name, icon: PROP_ICONS[p.type], check: p.id === cfg.group_by, action: () => this.setConfig({ group_by: p.id }) })) });
      items.push({ label: 'Hide empty groups', icon: 'eyeOff', check: cfg.show_empty_groups === false, keepOpen: true, action: () => this.setConfig({ show_empty_groups: cfg.show_empty_groups === false }) });
    }
    if (v.type === 'calendar') {
      items.push({ label: 'Show calendar by', icon: 'calendar', hint: this.prop(cfg.date_property)?.name || 'None', submenu: () => datable.map((p) => ({ label: p.name, icon: PROP_ICONS[p.type], check: p.id === cfg.date_property, action: () => this.setConfig({ date_property: p.id }) })) });
    }
    if (v.type === 'gallery' || v.type === 'board') {
      items.push({ label: 'Card preview', icon: 'image', hint: cfg.card_preview || 'none', submenu: () => ['none', 'cover'].map((c) => ({ label: c === 'none' ? 'None' : 'Page cover', check: (cfg.card_preview || 'none') === c, action: () => this.setConfig({ card_preview: c }) })) });
    }
    if (v.type === 'gallery') {
      items.push({ label: 'Card size', icon: 'gallery', hint: cfg.card_size || 'medium', submenu: () => ['small', 'medium', 'large'].map((c) => ({ label: c[0].toUpperCase() + c.slice(1), check: (cfg.card_size || 'medium') === c, action: () => this.setConfig({ card_size: c }) })) });
    }
    if (v.type === 'table') {
      items.push({ label: 'Wrap all columns', icon: 'wrap', check: !!cfg.wrap, keepOpen: true, action: () => this.setConfig({ wrap: !cfg.wrap }) });
    }
    items.push({ separator: true });
    items.push({ label: 'Edit properties', icon: 'settings', action: () => this.propertiesPanel(anchor) });
    items.push({ label: 'Open as full page', icon: 'expand', action: () => navigate(this.id) });
    items.push({ label: 'Delete view', icon: 'trash', danger: true, disabled: this.db.views.length <= 1, action: async () => { await act('delete_view', { id: v.id }); localStorage.removeItem(this.viewKey); this.refresh(); } });
    menu(anchor, items, { width: 280, align: 'end' });
  }

  propertiesPanel(anchor) {
    const hidden = new Set(this.view.config.hidden || []);
    const list = h('div', { style: { padding: '4px', maxHeight: '400px', overflowY: 'auto' } });
    const render = () => {
      list.textContent = '';
      for (const p of this.visibleProps().concat(this.props().filter((x) => hidden.has(x.id) && x.type !== 'title'))) {
        const shown = !hidden.has(p.id);
        list.append(h('div', { class: 'opt-row' },
          icon(PROP_ICONS[p.type] || 'text', 14),
          h('span', { style: { flex: 1, cursor: 'pointer' }, onclick: (e) => propertyMenu(e.currentTarget, this.id, p, () => this.refresh()) }, p.name),
          p.type === 'title' ? h('span', { style: { color: 'var(--text-3)', fontSize: '12px' } }, 'Always shown') : h('button', { class: 'opt-more', style: { opacity: 1 }, title: shown ? 'Hide' : 'Show', onclick: async () => {
            if (shown) hidden.add(p.id); else hidden.delete(p.id);
            await this.setConfig({ hidden: [...hidden] });
            render();
          } }, icon(shown ? 'eye' : 'eyeOff', 14))));
      }
      list.append(h('button', { class: 'menu-item', style: { width: '100%' }, onclick: (e) => addPropertyMenu(e.currentTarget, this.id, async () => { await this.refresh(); render(); }) }, h('span', { class: 'mi-icon' }, icon('plus')), h('span', { class: 'mi-label' }, 'New property')));
    };
    render();
    popover(anchor, h('div', {}, h('div', { class: 'menu-section', style: { padding: '10px 12px 2px' } }, 'Properties'), list), { width: 300, align: 'end' });
  }

  viewCtx() {
    return { view: this.view, setConfig: (c) => this.setConfig(c), addFilter: (p) => this.addFilter(p), hide: (id) => this.hide(id) };
  }

  // Table ------------------------------------------------------------------

  renderTable(body) {
    const cfg = this.view.config || {};
    const props = this.visibleProps();
    const widths = cfg.widths || {};
    const wrap = h('div', { class: 'table-wrap' });
    const table = h('div', { class: 'table' });
    const width = (p) => widths[p.id] || (p.type === 'title' ? 280 : p.type === 'checkbox' ? 90 : 180);
    const head = h('div', { class: 't-row t-head' });
    for (const p of props) {
      const cell = h('div', { class: 't-cell', style: { width: `${width(p)}px` }, draggable: p.type === 'title' ? undefined : 'true', dataset: { pid: p.id },
        onclick: (e) => { if (!e.target.classList.contains('resizer')) propertyMenu(cell, this.id, p, () => this.refresh(), this.viewCtx()); } },
      icon(PROP_ICONS[p.type] || 'text', 14), h('span', { class: 'h-name' }, p.name), h('div', { class: 'resizer', onmousedown: (e) => this.resizeColumn(e, cell, p) }));
      this.columnDnD(cell, p, props);
      head.append(cell);
    }
    head.append(h('div', { class: 't-cell add-col', title: 'Add a property', onclick: (e) => addPropertyMenu(e.currentTarget, this.id, () => this.refresh()) }, icon('plus', 14)), h('div', { class: 't-cell fill' }));
    table.append(head);
    const tbody = h('div', { class: 't-body' });
    const sorted = !!(cfg.sorts || []).length;
    for (const row of this.data.rows) {
      const tr = h('div', { class: 't-row', dataset: { id: row.id } });
      tr.append(h('div', { class: 'row-gutter' },
        h('button', { title: 'Add below', onclick: () => this.newRow({ after: row.id, open: false }).then((id) => this.editTitle(id)) }, icon('plus', 12)),
        h('button', { title: sorted ? 'Rows are sorted by the view' : 'Drag to move · Click for menu', onmousedown: (e) => this.rowDrag(e, row, tbody, sorted) }, icon('drag', 12))));
      for (const p of props) {
        const v = row.values[p.id];
        const cell = h('div', { class: `t-cell ${isReadOnly(p) ? '' : 'editable'} ${cfg.wrap ? '' : 'nowrap'} ${p.type === 'title' ? 'title-cell' : ''} ${p.type === 'number' || (p.type === 'formula' && typeof v === 'number') ? 'num' : ''}`, style: { width: `${width(p)}px` } });
        if (p.type === 'title') {
          if (row.icon) cell.append(h('span', { class: 'ti-ico' }, row.icon));
          cell.append(h('span', { class: 'cell-text' }, titleOf(row)), h('button', { class: 'open-btn', onclick: (e) => { e.stopPropagation(); openRow(row.id); } }, icon('doubleRight', 12), 'Open'));
          cell.addEventListener('click', () => this.editTitle(row.id, cell));
        } else {
          cell.append(renderValue(p, v, this.data.refs));
          if (!isReadOnly(p)) cell.addEventListener('click', () => editValue(cell, this.id, row, p, () => this.refresh()));
        }
        tr.append(cell);
      }
      tr.append(h('div', { class: 't-cell add-col' }), h('div', { class: 't-cell fill' }));
      tr.addEventListener('contextmenu', (e) => { e.preventDefault(); this.rowMenu({ x: e.clientX, y: e.clientY }, row); });
      tbody.append(tr);
    }
    table.append(tbody);
    table.append(h('div', { class: 't-new', onclick: async () => { const id = await this.newRow({ open: false }); this.editTitle(id); } }, icon('plus', 14), 'New page'));
    // Calculations: a count under the title column, and per-column
    // calculations chosen from a menu.
    const calcs = cfg.calcs || {};
    const calcRow = h('div', { class: 't-calc' });
    for (const p of props) {
      const kind = calcs[p.id] || (p.type === 'title' ? 'count' : null);
      const value = kind ? calculate(kind, p, this.data.rows) : '';
      calcRow.append(h('div', { class: `t-cell ${kind ? 'has' : ''}`, style: { width: `${width(p)}px` }, onclick: (e) => this.calcMenu(e.currentTarget, p) },
        h('span', { class: 'calc-label' }, kind ? CALC_LABELS[kind] : 'Calculate'), kind ? h('span', { class: 'calc-value' }, value) : icon('chevronDown', 10)));
    }
    table.append(calcRow);
    wrap.append(table);
    body.append(wrap);
  }

  calcMenu(anchor, p) {
    const calcs = { ...(this.view.config.calcs || {}) };
    const kinds = ['none', 'count', 'count_values', 'count_empty', 'count_not_empty', 'percent_empty', 'percent_not_empty'];
    if (['number'].includes(p.type) || p.type === 'formula') kinds.push('sum', 'average', 'median', 'min', 'max', 'range');
    if (p.type === 'checkbox') kinds.push('checked', 'unchecked', 'percent_checked');
    menu(anchor, kinds.map((k) => ({ label: CALC_LABELS[k], check: (calcs[p.id] || 'none') === k, action: () => { if (k === 'none') delete calcs[p.id]; else calcs[p.id] = k; this.setConfig({ calcs }); } })), { width: 220, above: true });
  }

  editTitle(id, cell) {
    const td = cell || this.host.querySelector(`.t-row[data-id="${id}"] .title-cell`);
    if (!td) return;
    const row = this.data.rows.find((r) => r.id === id);
    const prop = this.props().find((p) => p.type === 'title');
    textEditor(td, prop, row?.title || '', async (text) => { await act('update_page', { id, title: text }); this.refresh(); });
  }

  rowMenu(anchor, row) {
    menu(anchor, [
      { label: 'Open in side peek', icon: 'doubleRight', action: () => openRow(row.id) },
      { label: 'Open as full page', icon: 'expand', action: () => navigate(row.id) },
      { separator: true },
      { label: 'Copy link', icon: 'link', action: () => { navigator.clipboard?.writeText(`${location.origin}/${row.id}`); toast('Copied link'); } },
      { label: 'Duplicate', icon: 'duplicate', hint: `${MOD}D`, action: async () => { await act('duplicate', { id: row.id }); this.refresh(); } },
      { label: 'Delete', icon: 'trash', danger: true, action: async () => {
        await act('trash_page', { id: row.id });
        this.refresh();
        toast(`Deleted “${titleOf(row)}”`, { label: 'Undo', run: async () => { await act('restore_page', { id: row.id }); this.refresh(); } });
      } },
    ], { width: 240 });
  }

  resizeColumn(e, cell, p) {
    e.preventDefault();
    e.stopPropagation();
    const x0 = e.clientX;
    const w0 = cell.offsetWidth;
    const handle = e.currentTarget;
    handle.classList.add('dragging');
    const cells = [...this.host.querySelectorAll('.t-row')].map((r) => r.children[[...cell.parentNode.children].indexOf(cell) + (r.classList.contains('t-head') || r.parentNode.classList.contains('t-calc') ? 0 : 1)]);
    let w = w0;
    const move = (ev) => {
      w = Math.max(80, w0 + ev.clientX - x0);
      cell.style.width = `${w}px`;
      for (const c of cells) if (c) c.style.width = `${w}px`;
    };
    const up = () => {
      handle.classList.remove('dragging');
      window.removeEventListener('mousemove', move);
      window.removeEventListener('mouseup', up);
      this.setConfig({ widths: { ...(this.view.config.widths || {}), [p.id]: Math.round(w) } });
    };
    window.addEventListener('mousemove', move);
    window.addEventListener('mouseup', up);
  }

  columnDnD(cell, p, props) {
    if (p.type === 'title') return;
    cell.addEventListener('dragstart', (e) => { e.dataTransfer.setData('text/x-column', p.id); e.dataTransfer.effectAllowed = 'move'; });
    cell.addEventListener('dragover', (e) => { if ([...e.dataTransfer.types].includes('text/x-column')) { e.preventDefault(); cell.style.boxShadow = 'inset 2px 0 0 var(--accent)'; } });
    cell.addEventListener('dragleave', () => { cell.style.boxShadow = ''; });
    cell.addEventListener('drop', (e) => {
      cell.style.boxShadow = '';
      const moving = e.dataTransfer.getData('text/x-column');
      if (!moving || moving === p.id) return;
      e.preventDefault();
      const order = props.filter((x) => x.type !== 'title').map((x) => x.id).filter((id) => id !== moving);
      order.splice(order.indexOf(p.id), 0, moving);
      const all = this.props().filter((x) => x.type !== 'title').map((x) => x.id);
      this.setConfig({ order: [...order, ...all.filter((id) => !order.includes(id))] });
    });
  }

  rowDrag(e, row, tbody, sorted) {
    e.preventDefault();
    const y0 = e.clientY;
    let dragging = false;
    let target = null;
    let after = false;
    const tr = tbody.querySelector(`.t-row[data-id="${row.id}"]`);
    const clear = () => tbody.querySelectorAll('.row-drop-before,.row-drop-after').forEach((r) => r.classList.remove('row-drop-before', 'row-drop-after'));
    const move = (ev) => {
      if (!dragging && Math.abs(ev.clientY - y0) < 4) return;
      if (sorted) return;
      dragging = true;
      tr.style.opacity = '0.4';
      clear();
      const over = document.elementFromPoint(ev.clientX, ev.clientY)?.closest('.t-body .t-row');
      if (!over || over === tr) { target = null; return; }
      const r = over.getBoundingClientRect();
      after = ev.clientY > r.top + r.height / 2;
      over.classList.add(after ? 'row-drop-after' : 'row-drop-before');
      target = over.dataset.id;
    };
    const up = async (ev) => {
      window.removeEventListener('mousemove', move);
      window.removeEventListener('mouseup', up);
      tr.style.opacity = '';
      clear();
      if (!dragging) { this.rowMenu({ x: ev.clientX, y: ev.clientY }, row); return; }
      if (!target) return;
      await act('move_blocks', { ids: [row.id], parent: this.id, [after ? 'after' : 'before']: target });
      this.refresh();
    };
    window.addEventListener('mousemove', move);
    window.addEventListener('mouseup', up);
  }

  // Board ------------------------------------------------------------------

  cardProps(row, exclude = []) {
    const box = h('div', { class: 'card-props' });
    for (const p of this.visibleProps()) {
      if (p.type === 'title' || exclude.includes(p.id)) continue;
      const v = row.values[p.id];
      if (isEmpty(v) || (p.type === 'checkbox' && !v)) continue;
      box.append(renderValue(p, v, this.data.refs));
    }
    return box;
  }

  renderCard(row, cls, exclude) {
    const cfg = this.view.config || {};
    const card = h('div', { class: cls, dataset: { id: row.id }, onclick: () => openRow(row.id) });
    if (cfg.card_preview === 'cover' && row.cover) {
      const st = coverStyle(row.cover, 50);
      card.append(h('div', { class: `g-cover ${st.className || ''}`, style: st.image ? { backgroundImage: `url("${st.image}")` } : {} }));
    }
    return card;
  }

  renderBoard(body) {
    const cfg = this.view.config || {};
    const gp = this.prop(cfg.group_by) || this.props().find((p) => ['status', 'select'].includes(p.type));
    if (!gp) {
      body.append(h('div', { class: 'empty-state', style: { padding: '24px 0', color: 'var(--text-2)' } }, 'Add a select or status property to group this board by.',
        h('button', { class: 'btn small', style: { marginLeft: '8px' }, onclick: async () => { await act('add_property', { database: this.id, type: 'status' }); this.refresh(); } }, 'Add a status property')));
      return;
    }
    const groups = [];
    if (gp.type === 'checkbox') groups.push({ key: true, label: 'Checked', color: 'green' }, { key: false, label: 'Unchecked', color: 'default' });
    else {
      groups.push({ key: null, label: `No ${gp.name}`, color: 'default' });
      for (const o of gp.options || []) groups.push({ key: o.name, label: o.name, color: o.color || 'default' });
    }
    const groupOf = (row) => {
      const v = row.values[gp.id];
      if (gp.type === 'checkbox') return [!!v];
      if (gp.type === 'multi_select') return v?.length ? v : [null];
      return [v ?? null];
    };
    const board = h('div', { class: 'board' });
    for (const g of groups) {
      const rows = this.data.rows.filter((r) => groupOf(r).includes(g.key));
      if (!rows.length && (cfg.show_empty_groups === false || (g.key === null && gp.type !== 'checkbox'))) continue;
      const col = h('div', { class: `board-col c-${g.color}`, dataset: { key: JSON.stringify(g.key) } });
      col.append(h('div', { class: 'board-col-head' },
        g.key === null ? h('span', { class: 'tag c-default', style: { color: 'var(--text-2)' } }, g.label) : tag(gp, g.label, { status: gp.type === 'status' }),
        h('span', { class: 'count' }, String(rows.length)),
        h('div', { class: 'actions' },
          g.key !== null && gp.type !== 'checkbox' ? h('button', { title: 'Group options', onclick: (e) => optionMenu(e.currentTarget, this.id, gp, optionOf(gp, g.key), () => this.refresh()) }, icon('dots', 14)) : null,
          h('button', { title: 'New page', onclick: () => this.newRow({ values: { [gp.id]: gp.type === 'multi_select' ? (g.key ? [g.key] : []) : g.key } }) }, icon('plus', 14)))));
      const cards = h('div', { class: 'board-cards' });
      for (const row of rows) {
        const card = this.renderCard(row, 'board-card');
        card.draggable = true;
        card.append(h('div', { class: 'card-title' }, row.icon ? h('span', {}, row.icon) : null, titleOf(row)), this.cardProps(row, [gp.id]),
          h('div', { class: 'card-menu' }, h('button', { onclick: (e) => { e.stopPropagation(); this.rowMenu(e.currentTarget, row); } }, icon('dots', 14))));
        card.addEventListener('dragstart', (e) => { e.dataTransfer.setData('text/x-row', row.id); e.dataTransfer.setData('text/x-from', JSON.stringify(g.key)); card.classList.add('dragging'); });
        card.addEventListener('dragend', () => card.classList.remove('dragging'));
        cards.append(card);
      }
      col.append(cards, h('div', { class: 'board-add', onclick: () => this.newRow({ values: { [gp.id]: gp.type === 'multi_select' ? (g.key ? [g.key] : []) : g.key } }) }, icon('plus', 14), 'New page'));
      col.addEventListener('dragover', (e) => { if ([...e.dataTransfer.types].includes('text/x-row')) { e.preventDefault(); col.classList.add('drop-target'); } });
      col.addEventListener('dragleave', (e) => { if (!col.contains(e.relatedTarget)) col.classList.remove('drop-target'); });
      col.addEventListener('drop', async (e) => {
        col.classList.remove('drop-target');
        const id = e.dataTransfer.getData('text/x-row');
        if (!id) return;
        e.preventDefault();
        const from = JSON.parse(e.dataTransfer.getData('text/x-from') || 'null');
        const row = this.data.rows.find((r) => r.id === id);
        // Where among the cards it was dropped.
        const over = [...cards.children].find((c) => c.dataset.id !== id && e.clientY < c.getBoundingClientRect().top + c.offsetHeight / 2);
        const cmds = [];
        if (from !== g.key) {
          let value = g.key;
          if (gp.type === 'multi_select') value = [...(row.values[gp.id] || []).filter((x) => x !== from), ...(g.key ? [g.key] : [])];
          cmds.push({ command: 'update_row', args: { id, values: { [gp.id]: value } } });
        }
        if (!(cfg.sorts || []).length) {
          if (over) cmds.push({ command: 'move_blocks', args: { ids: [id], parent: this.id, before: over.dataset.id } });
          else if (cards.lastElementChild && cards.lastElementChild.dataset.id !== id) cmds.push({ command: 'move_blocks', args: { ids: [id], parent: this.id, after: cards.lastElementChild.dataset.id } });
        }
        if (!cmds.length) return;
        await act(cmds.length === 1 ? cmds[0].command : 'batch', cmds.length === 1 ? cmds[0].args : { commands: cmds });
        this.refresh();
      });
      board.append(col);
    }
    if (['select', 'status', 'multi_select'].includes(gp.type)) {
      board.append(h('button', { class: 'add-group', onclick: async (e) => {
        const name = await prompt(e.currentTarget, { placeholder: 'Group name', button: 'Add' });
        if (!name) return;
        await act('update_property', { database: this.id, property: gp.id, options: [...(gp.options || []), { name, color: COLORS[1 + ((gp.options || []).length % 9)], ...(gp.type === 'status' ? { group: 'todo' } : {}) }] });
        this.refresh();
      } }, icon('plus', 14), 'Add a group'));
    }
    body.append(board);
  }

  // List -------------------------------------------------------------------

  renderList(body) {
    const box = h('div', { class: 'list-view' });
    for (const row of this.data.rows) {
      const props = this.cardProps(row);
      props.className = 'lr-props';
      const item = h('div', { class: 'list-row', onclick: () => openRow(row.id), oncontextmenu: (e) => { e.preventDefault(); this.rowMenu({ x: e.clientX, y: e.clientY }, row); } },
        h('div', { class: 'lr-title' }, pageIcon({ icon: row.icon, type: 'page' }, 16), titleOf(row)), props);
      box.append(item);
    }
    box.append(h('div', { class: 't-new', onclick: () => this.newRow() }, icon('plus', 14), 'New page'));
    body.append(box);
  }

  // Gallery ----------------------------------------------------------------

  renderGallery(body) {
    const cfg = this.view.config || {};
    const grid = h('div', { class: `gallery ${cfg.card_size || 'medium'}` });
    for (const row of this.data.rows) {
      const card = h('div', { class: 'g-card', onclick: () => openRow(row.id), oncontextmenu: (e) => { e.preventDefault(); this.rowMenu({ x: e.clientX, y: e.clientY }, row); } });
      if ((cfg.card_preview || 'cover') !== 'none') {
        const st = coverStyle(row.cover, 50);
        card.append(h('div', { class: `g-cover ${st.className || ''}`, style: st.image ? { backgroundImage: `url("${st.image}")` } : {} }, !row.cover && row.icon ? row.icon : null));
      }
      const props = this.cardProps(row);
      props.className = 'g-props';
      card.append(h('div', { class: 'g-body' }, h('div', { class: 'g-title' }, row.icon && row.cover ? `${row.icon} ` : '', titleOf(row)), props));
      grid.append(card);
    }
    grid.append(h('div', { class: 'g-new', onclick: () => this.newRow() }, icon('plus', 14), 'New page'));
    body.append(grid);
  }

  // Calendar ---------------------------------------------------------------

  renderCalendar(body) {
    const cfg = this.view.config || {};
    const dp = this.prop(cfg.date_property) || this.props().find((p) => p.type === 'date');
    if (!dp) {
      body.append(h('div', { class: 'empty-state', style: { padding: '24px 0', color: 'var(--text-2)' } }, 'Add a date property to show this calendar.',
        h('button', { class: 'btn small', style: { marginLeft: '8px' }, onclick: async () => { await act('add_property', { database: this.id, type: 'date' }); this.refresh(); } }, 'Add a date property')));
      return;
    }
    const now = new Date();
    if (!this.month) this.month = new Date(now.getFullYear(), now.getMonth(), 1);
    const m = this.month;
    body.append(h('div', { class: 'cal-head' },
      h('span', { class: 'cal-title' }, m.toLocaleDateString(undefined, { month: 'long', year: 'numeric' })),
      h('button', { class: 'db-tool', onclick: () => { this.month = new Date(m.getFullYear(), m.getMonth() - 1, 1); this.render(); } }, icon('chevronLeft', 14)),
      h('button', { class: 'db-tool', onclick: () => { this.month = new Date(now.getFullYear(), now.getMonth(), 1); this.render(); } }, 'Today'),
      h('button', { class: 'db-tool', onclick: () => { this.month = new Date(m.getFullYear(), m.getMonth() + 1, 1); this.render(); } }, icon('chevronRight', 14))));
    const grid = h('div', { class: 'cal-grid' });
    for (const d of ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat']) grid.append(h('div', { class: 'cal-dow' }, d));
    const byDay = new Map();
    for (const row of this.data.rows) {
      const v = row.values[dp.id];
      let start = null;
      let end = null;
      if (typeof v === 'number') start = isoDate(new Date(v));
      else if (v && typeof v === 'object') { start = v.start?.slice(0, 10); end = v.end?.slice(0, 10); }
      else if (typeof v === 'string') start = v.slice(0, 10);
      if (!start) continue;
      const d = new Date(`${start}T00:00`);
      const last = end ? new Date(`${end}T00:00`) : d;
      for (let x = new Date(d), n = 0; x <= last && n < 62; x.setDate(x.getDate() + 1), n++) {
        const key = isoDate(x);
        if (!byDay.has(key)) byDay.set(key, []);
        byDay.get(key).push(row);
      }
    }
    const first = new Date(m);
    first.setDate(1 - first.getDay());
    const today = isoDate(now);
    const editable = dp.type === 'date';
    for (let i = 0; i < 42; i++) {
      const day = new Date(first);
      day.setDate(first.getDate() + i);
      const iso = isoDate(day);
      const cell = h('div', { class: `cal-day ${day.getMonth() !== m.getMonth() ? 'other' : ''} ${iso === today ? 'today' : ''}` },
        h('div', { class: 'cal-num' }, h('span', {}, day.getDate() === 1 ? day.toLocaleDateString(undefined, { month: 'short', day: 'numeric' }) : String(day.getDate()))),
        editable ? h('button', { class: 'cal-add', title: 'New page', onclick: () => this.newRow({ values: { [dp.id]: iso } }) }, icon('plus', 14)) : null);
      for (const row of byDay.get(iso) || []) {
        const item = h('div', { class: 'cal-item', draggable: editable ? 'true' : undefined, onclick: () => openRow(row.id) }, row.icon ? `${row.icon} ` : '', titleOf(row));
        item.addEventListener('dragstart', (e) => e.dataTransfer.setData('text/x-row', row.id));
        cell.append(item);
      }
      if (editable) {
        cell.addEventListener('dragover', (e) => { if ([...e.dataTransfer.types].includes('text/x-row')) { e.preventDefault(); cell.classList.add('drop-target'); } });
        cell.addEventListener('dragleave', () => cell.classList.remove('drop-target'));
        cell.addEventListener('drop', async (e) => {
          cell.classList.remove('drop-target');
          const id = e.dataTransfer.getData('text/x-row');
          if (!id) return;
          e.preventDefault();
          const row = this.data.rows.find((r) => r.id === id);
          const v = row?.values[dp.id];
          let value = iso;
          if (v && typeof v === 'object' && v.end && v.start) {
            const span = (new Date(`${v.end.slice(0, 10)}T00:00`) - new Date(`${v.start.slice(0, 10)}T00:00`)) / 864e5;
            const endD = new Date(`${iso}T00:00`);
            endD.setDate(endD.getDate() + span);
            value = { start: iso, end: isoDate(endD) };
          }
          await act('update_row', { id, values: { [dp.id]: value } });
          this.refresh();
        });
      }
      grid.append(cell);
    }
    body.append(grid);
  }
}

const CALC_LABELS = {
  none: 'None', count: 'Count all', count_values: 'Count values', count_empty: 'Count empty', count_not_empty: 'Count not empty',
  percent_empty: 'Percent empty', percent_not_empty: 'Percent not empty', sum: 'Sum', average: 'Average', median: 'Median', min: 'Min', max: 'Max', range: 'Range',
  checked: 'Checked', unchecked: 'Unchecked', percent_checked: 'Percent checked',
};

function calculate(kind, p, rows) {
  const vals = rows.map((r) => (p.type === 'title' ? r.title : r.values[p.id]));
  const empty = vals.filter((v) => isEmpty(v)).length;
  const nums = vals.filter((v) => typeof v === 'number').sort((a, b) => a - b);
  const pct = (n) => `${rows.length ? Math.round((n / rows.length) * 100) : 0}%`;
  const fmt = (n) => formatNumber(n, p.format);
  switch (kind) {
    case 'count': return String(rows.length);
    case 'count_values': return String(vals.flat().filter((v) => !isEmpty(v)).length);
    case 'count_empty': return String(empty);
    case 'count_not_empty': return String(rows.length - empty);
    case 'percent_empty': return pct(empty);
    case 'percent_not_empty': return pct(rows.length - empty);
    case 'sum': return fmt(nums.reduce((a, b) => a + b, 0));
    case 'average': return nums.length ? fmt(nums.reduce((a, b) => a + b, 0) / nums.length) : '';
    case 'median': return nums.length ? fmt(nums.length % 2 ? nums[(nums.length - 1) / 2] : (nums[nums.length / 2 - 1] + nums[nums.length / 2]) / 2) : '';
    case 'min': return nums.length ? fmt(nums[0]) : '';
    case 'max': return nums.length ? fmt(nums[nums.length - 1]) : '';
    case 'range': return nums.length ? fmt(nums[nums.length - 1] - nums[0]) : '';
    case 'checked': return String(vals.filter(Boolean).length);
    case 'unchecked': return String(vals.filter((v) => !v).length);
    case 'percent_checked': return pct(vals.filter(Boolean).length);
    default: return '';
  }
}
