// Inline markdown <-> HTML for contenteditable text.
//
// Stored form (what the server and MCP clients see):
//   **bold** *italic* ~~strike~~ `code` [label](href) <u>under</u>
//   <span color="red">..</span>  <span color="red_background">..</span>
//   page mention: [Title](page:<id>)
// Special characters in plain text are escaped with a backslash.

import { escapeHtml } from './util.js';

const SPECIAL = /[\\*~`[\]<]/g;

export function escapeMd(text) {
  return text.replace(SPECIAL, (c) => '\\' + c);
}

function findClose(s, i, token) {
  // Index of the next unescaped `token` from i, or -1.
  for (let j = i; j < s.length; j++) {
    if (s[j] === '\\') { j++; continue; }
    if (s.startsWith(token, j)) return j;
  }
  return -1;
}

function matchingBracket(s, i) {
  let depth = 0;
  for (let j = i; j < s.length; j++) {
    if (s[j] === '\\') { j++; continue; }
    if (s[j] === '[') depth++;
    else if (s[j] === ']') { depth--; if (depth === 0) return j; }
  }
  return -1;
}

export function mdToHtml(md, ctx = {}) {
  return parse(String(md ?? ''), ctx);
}

function colorClass(color) {
  if (!color || color === 'default') return '';
  if (color.endsWith('_background')) return `bg-${color.replace('_background', '')}`;
  return `c-${color}`;
}

function parse(s, ctx) {
  let out = '';
  let i = 0;
  while (i < s.length) {
    const c = s[i];
    if (c === '\\' && i + 1 < s.length) {
      out += escapeHtml(s[i + 1]);
      i += 2;
      continue;
    }
    if (s.startsWith('**', i)) {
      const end = findClose(s, i + 2, '**');
      if (end > i + 2) { out += `<b>${parse(s.slice(i + 2, end), ctx)}</b>`; i = end + 2; continue; }
    }
    if (s.startsWith('~~', i)) {
      const end = findClose(s, i + 2, '~~');
      if (end > i + 2) { out += `<s>${parse(s.slice(i + 2, end), ctx)}</s>`; i = end + 2; continue; }
    }
    if (c === '*' && s[i + 1] !== '*' && s[i + 1] !== ' ') {
      let end = findClose(s, i + 1, '*');
      while (end > 0 && s[end + 1] === '*') end = findClose(s, end + 2, '*');
      if (end > i + 1) { out += `<i>${parse(s.slice(i + 1, end), ctx)}</i>`; i = end + 1; continue; }
    }
    if (c === '`') {
      const end = s.indexOf('`', i + 1);
      if (end > i) { out += `<code>${escapeHtml(s.slice(i + 1, end))}</code>`; i = end + 1; continue; }
    }
    if (c === '[') {
      const close = matchingBracket(s, i);
      if (close > 0 && s[close + 1] === '(') {
        const end = s.indexOf(')', close + 2);
        if (end > 0) {
          const label = s.slice(i + 1, close);
          const href = s.slice(close + 2, end);
          if (href.startsWith('page:')) {
            const id = href.slice(5);
            const info = ctx.pages?.(id);
            const icon = info?.icon ? `<span class="m-icon">${escapeHtml(info.icon)}</span>` : '<span class="m-icon">📄</span>';
            const title = info?.title || unescapeLabel(label) || 'Untitled';
            const destination = ctx.pageLinks && /^[a-z0-9_-]+$/i.test(id) ? ` href="/${id}"` : '';
            out += `<a${destination} class="mention" contenteditable="false" data-page="${escapeHtml(id)}" data-label="${escapeHtml(label)}">${icon}<span class="m-title">${escapeHtml(title)}</span></a>`;
          } else if (ctx.pageLinks && !/^(https?:|mailto:|tel:)/i.test(URL.parse(href, document.baseURI)?.protocol || '')) {
            out += parse(label, ctx);
          } else {
            out += `<a href="${escapeHtml(href)}" target="_blank" rel="noopener">${parse(label, ctx)}</a>`;
          }
          i = end + 1;
          continue;
        }
      }
    }
    if (c === '<') {
      const m = /^<u>/.exec(s.slice(i));
      if (m) {
        const end = s.indexOf('</u>', i + 3);
        if (end > 0) { out += `<u>${parse(s.slice(i + 3, end), ctx)}</u>`; i = end + 4; continue; }
      }
      const sp = /^<span color="([a-z_]+)">/.exec(s.slice(i));
      if (sp) {
        const start = i + sp[0].length;
        const end = closingSpan(s, start);
        if (end > 0) {
          out += `<span class="${colorClass(sp[1])}" data-color="${sp[1]}">${parse(s.slice(start, end), ctx)}</span>`;
          i = end + 7;
          continue;
        }
      }
      const cm = /^<comment id="([a-z0-9_-]+)">/.exec(s.slice(i));
      if (cm) {
        const start = i + cm[0].length;
        const end = s.indexOf('</comment>', start);
        if (end > 0) {
          out += `<span class="comment-mark" data-comment="${cm[1]}">${parse(s.slice(start, end), ctx)}</span>`;
          i = end + 10;
          continue;
        }
      }
    }
    if (c === '\n') { out += '<br>'; i++; continue; }
    out += escapeHtml(c);
    i++;
  }
  // A trailing <br> needs a second one to render the empty last line.
  if (out.endsWith('<br>')) out += '<br>';
  return out;
}

function closingSpan(s, from) {
  let depth = 1;
  let i = from;
  while (i < s.length) {
    if (s[i] === '\\') { i += 2; continue; }
    if (s.startsWith('<span ', i)) depth++;
    if (s.startsWith('</span>', i)) {
      depth--;
      if (depth === 0) return i;
    }
    i++;
  }
  return -1;
}

function unescapeLabel(label) {
  return label.replace(/\\(.)/g, '$1');
}

// --------------------------------------------------------------------
// HTML -> markdown

function marksOf(el) {
  const marks = new Set();
  const tag = el.tagName;
  if (tag === 'B' || tag === 'STRONG') marks.add('b');
  if (tag === 'I' || tag === 'EM') marks.add('i');
  if (tag === 'S' || tag === 'DEL' || tag === 'STRIKE') marks.add('s');
  if (tag === 'U' || tag === 'INS') marks.add('u');
  const st = el.style;
  if (st) {
    if (st.fontWeight === 'bold' || Number(st.fontWeight) >= 600) marks.add('b');
    if (st.fontStyle === 'italic') marks.add('i');
    const deco = `${st.textDecoration} ${st.textDecorationLine}`;
    if (deco.includes('line-through')) marks.add('s');
    if (deco.includes('underline')) marks.add('u');
  }
  return marks;
}

export function htmlToMd(root) {
  let out = '';
  const walk = (node) => {
    for (const child of node.childNodes) {
      if (child.nodeType === Node.TEXT_NODE) {
        out += escapeMd(child.nodeValue.replace(/​/g, '').replace(/ /g, ' '));
        continue;
      }
      if (child.nodeType !== Node.ELEMENT_NODE) continue;
      const el = child;
      const tag = el.tagName;
      if (tag === 'BR') {
        // The browser's placeholder <br> at the very end is not content.
        if (el.nextSibling || el.parentNode !== root) out += '\n';
        else if (out.endsWith('\n')) out += '';
        continue;
      }
      if (tag === 'A' && el.dataset.page) {
        out += `[${el.dataset.label || escapeMd(el.textContent)}](page:${el.dataset.page})`;
        continue;
      }
      if (tag === 'CODE') {
        out += '`' + el.textContent.replace(/`/g, "'") + '`';
        continue;
      }
      if (tag === 'DIV' || tag === 'P') {
        if (out && !out.endsWith('\n')) out += '\n';
        walk(el);
        continue;
      }
      let open = '';
      let close = '';
      const marks = marksOf(el);
      if (marks.has('u')) { open += '<u>'; close = '</u>' + close; }
      if (marks.has('s')) { open += '~~'; close = '~~' + close; }
      if (marks.has('i')) { open += '*'; close = '*' + close; }
      if (marks.has('b')) { open += '**'; close = '**' + close; }
      if (tag === 'A' && el.getAttribute('href')) {
        open = '[' + open;
        close = close + `](${el.getAttribute('href')})`;
      }
      if (tag === 'SPAN' && el.dataset.color) {
        open = `<span color="${el.dataset.color}">` + open;
        close = close + '</span>';
      }
      if (tag === 'SPAN' && el.dataset.comment) {
        open = `<comment id="${el.dataset.comment}">` + open;
        close = close + '</comment>';
      }
      const before = out.length;
      walk(el);
      const inner = out.slice(before);
      out = out.slice(0, before);
      if (!inner) continue;
      // Keep marks off surrounding spaces, like **this** rather than ** this **.
      const lead = inner.match(/^\s*/)[0];
      const trail = inner.match(/\s*$/)[0];
      const core = inner.slice(lead.length, inner.length - trail.length);
      out += core ? lead + open + core + close + trail : inner;
    }
  };
  walk(root);
  return out.replace(/\*\*\*\*/g, '').replace(/~~~~/g, '');
}

// --------------------------------------------------------------------
// Caret helpers over a contenteditable element, in plain-text offsets.

export function textLength(el) {
  return el.textContent.length;
}

// The text of `el` as caret offsets count it: a line break is one character.
export function caretText(el) {
  let out = '';
  const walk = (node) => {
    for (const c of node.childNodes) {
      if (c.nodeType === Node.TEXT_NODE) out += c.nodeValue;
      else if (c.nodeName === 'BR') out += '\n';
      else walk(c);
    }
  };
  walk(el);
  return out;
}

// The runs that turn `a` into `b`, shortest first found (Myers):
// [['=', n] | ['-', n] | ['+', n]], or null past `limit` edits.
function diffRuns(a, b, limit = 2000) {
  const n = a.length, m = b.length, max = Math.min(n + m, limit), off = max + 1;
  const v = new Int32Array(2 * max + 3);
  const trace = [];
  for (let d = 0; d <= max; d++) {
    trace.push(v.slice());
    for (let k = -d; k <= d; k += 2) {
      let x = k === -d || (k !== d && v[off + k - 1] < v[off + k + 1]) ? v[off + k + 1] : v[off + k - 1] + 1;
      let y = x - k;
      while (x < n && y < m && a[x] === b[y]) { x++; y++; }
      v[off + k] = x;
      if (x >= n && y >= m) {
        const runs = [];
        const push = (op) => { const last = runs[runs.length - 1]; if (last?.[0] === op) last[1]++; else runs.push([op, 1]); };
        for (let dd = d; dd > 0; dd--) {
          const pv = trace[dd], kk = x - y;
          const down = kk === -dd || (kk !== dd && pv[off + kk - 1] < pv[off + kk + 1]);
          const pk = down ? kk + 1 : kk - 1, px = pv[off + pk], py = px - pk;
          while (x > px && y > py) { push('='); x--; y--; }
          push(down ? '+' : '-');
          x = px; y = py;
        }
        while (x > 0) { push('='); x--; }
        return runs.reverse();
      }
    }
  }
  return null;
}

// Where offset `at` in `before` falls in `after`: beside the same
// characters, after the characters inserted before it and ahead of those
// inserted at it, at the place of characters deleted around it. Past a large difference, an offset ahead of
// the changed stretch stays and one behind it moves by the change in length.
export function moveOffset(before, after, at) {
  const runs = diffRuns(before, after);
  if (!runs) {
    let head = 0;
    while (head < Math.min(before.length, after.length) && before[head] === after[head]) head++;
    return at <= head ? at : Math.max(head, at + after.length - before.length);
  }
  let i = 0, j = 0;
  for (const [op, len] of runs) {
    if (op === '=') {
      if (at <= i + len) return j + (at - i);
      i += len; j += len;
    } else if (op === '-') {
      if (at < i + len) return j;
      i += len;
    } else {
      if (at === i) return j;
      j += len;
    }
  }
  return j;
}

export function getCaret(el) {
  const sel = window.getSelection();
  if (!sel.rangeCount) return null;
  const range = sel.getRangeAt(0);
  if (!el.contains(range.startContainer)) return null;
  const pre = document.createRange();
  pre.selectNodeContents(el);
  pre.setEnd(range.startContainer, range.startOffset);
  const start = offsetText(pre);
  pre.setEnd(range.endContainer, range.endOffset);
  const end = offsetText(pre);
  return { start, end, collapsed: range.collapsed };
}

function offsetText(range) {
  const frag = range.cloneContents();
  let n = 0;
  const walk = (node) => {
    for (const c of node.childNodes) {
      if (c.nodeType === Node.TEXT_NODE) n += c.nodeValue.length;
      else if (c.nodeName === 'BR') n += 1;
      else walk(c);
    }
  };
  walk(frag);
  return n;
}

export function setCaret(el, offset, endOffset = offset) {
  const sel = window.getSelection();
  const range = document.createRange();
  const a = locate(el, offset);
  const b = endOffset === offset ? a : locate(el, endOffset);
  range.setStart(a.node, a.offset);
  range.setEnd(b.node, b.offset);
  sel.removeAllRanges();
  sel.addRange(range);
}

function locate(el, offset) {
  let remaining = Math.max(0, offset);
  let last = { node: el, offset: 0 };
  const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT | NodeFilter.SHOW_ELEMENT);
  let node;
  while ((node = walker.nextNode())) {
    if (node.nodeType === Node.TEXT_NODE) {
      const len = node.nodeValue.length;
      if (remaining <= len) return { node, offset: remaining };
      remaining -= len;
      last = { node, offset: len };
    } else if (node.nodeName === 'BR') {
      if (remaining === 0) {
        const parent = node.parentNode;
        return { node: parent, offset: Array.prototype.indexOf.call(parent.childNodes, node) };
      }
      remaining -= 1;
      const parent = node.parentNode;
      last = { node: parent, offset: Array.prototype.indexOf.call(parent.childNodes, node) + 1 };
    } else if (node.getAttribute?.('contenteditable') === 'false') {
      const len = node.textContent.length;
      if (remaining <= len) {
        const parent = node.parentNode;
        const idx = Array.prototype.indexOf.call(parent.childNodes, node);
        return { node: parent, offset: remaining === 0 ? idx : idx + 1 };
      }
      remaining -= len;
      // Skip the mention's inner text nodes.
      let skip = node.lastChild;
      while (skip && skip.lastChild) skip = skip.lastChild;
      if (skip) walker.currentNode = skip;
      const parent = node.parentNode;
      last = { node: parent, offset: Array.prototype.indexOf.call(parent.childNodes, node) + 1 };
    }
  }
  return last;
}

// Split the contents of el at a text offset: [beforeMd, afterMd].
export function splitAt(el, offset) {
  const a = locate(el, offset);
  const before = document.createRange();
  before.selectNodeContents(el);
  before.setEnd(a.node, a.offset);
  const after = document.createRange();
  after.selectNodeContents(el);
  after.setStart(a.node, a.offset);
  const wrap = (frag) => { const d = document.createElement('div'); d.append(frag); return htmlToMd(d); };
  return [wrap(before.cloneContents()), wrap(after.cloneContents())];
}

export function isCaretAtStart(el) {
  const c = getCaret(el);
  return c && c.collapsed && c.start === 0;
}

export function isCaretAtEnd(el) {
  const c = getCaret(el);
  return c && c.collapsed && c.end >= textLength(el);
}

// Whether the caret sits on the first (or last) visual line of el.
export function caretOnEdgeLine(el, edge) {
  const sel = window.getSelection();
  if (!sel.rangeCount) return true;
  const range = sel.getRangeAt(0).cloneRange();
  range.collapse(true);
  let rect = range.getClientRects()[0];
  if (!rect) {
    const span = document.createElement('span');
    span.textContent = '​';
    range.insertNode(span);
    rect = span.getBoundingClientRect();
    span.remove();
    el.normalize();
  }
  const box = el.getBoundingClientRect();
  const lh = parseFloat(getComputedStyle(el).lineHeight) || 24;
  if (edge === 'top') return rect.top - box.top < lh * 0.9;
  return box.bottom - rect.bottom < lh * 0.9;
}
