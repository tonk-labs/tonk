// A code block opts into the runtime through its fence language. Bindings
// belong to the enclosing block. The guest cannot choose a database in a call.
import { call, write, onChange } from './api.js';

import { canvasKit, canvasTheme } from './canvas-kit.js';

export function canvasBinding(language) {
  const match = /^dialog-canvas(?::([a-z0-9_-]{3,40})(:create)?(?::query=([a-z0-9_]{1,64}))?(?::action=([a-z0-9_]{1,64}))?)?$/.exec(language);
  return match && { database: match[1], create: !!match[2], query: match[3], action: match[4] };
}

// Serialized into the opaque-origin frame before the author's HTML.
function install(token, theme) {
  function applyTheme(values) {
    for (const [key, value] of Object.entries(values)) document.documentElement.style.setProperty(key, value);
  }
  applyTheme(theme);
  const { port1, port2 } = new MessageChannel();
  const pending = new Map();
  let nextId = 0;
  let snapshot;
  const listeners = new Set();
  function request(message) {
    return new Promise((resolve, reject) => {
      const id = ++nextId;
      pending.set(id, { resolve, reject });
      port1.postMessage({ ...message, id });
    });
  }
  window.dialog = {
    watch(fn) {
      listeners.add(fn);
      if (snapshot !== undefined) fn(snapshot);
      return () => listeners.delete(fn);
    },
    createRow(title, values = {}) {
      return request({ method: 'create', title, values });
    },
    query(name, args = {}) {
      return request({ method: 'query', name, args });
    },
    act(name, args = {}) {
      return request({ method: 'action', name, args });
    },
  };
  port1.onmessage = ({ data }) => {
    if (data.dismissModal) {
      document.querySelector('dialog:modal')?.requestClose();
    } else if (data.theme) {
      applyTheme(data.theme);
    } else if ('snapshot' in data) {
      snapshot = data.snapshot;
      for (const fn of listeners) fn(snapshot);
    } else if (pending.has(data.id)) {
      const request = pending.get(data.id);
      pending.delete(data.id);
      if (data.error) request.reject(new Error(data.error));
      else request.resolve(data.result);
    }
  };
  document.addEventListener('DOMContentLoaded', () => {
    let showingModal = null;
    const syncModal = () => {
      const modal = document.querySelector('dialog:modal');
      if (modal !== showingModal) {
        showingModal = modal;
        port1.postMessage({ modal: !!modal, shade: modal && getComputedStyle(modal, '::backdrop').backgroundColor });
      }
    };
    new MutationObserver(syncModal).observe(document.body, {
      subtree: true, childList: true, attributes: true, attributeFilter: ['open'],
    });
    syncModal();
    const content = document.querySelector('[data-canvas-fit]') || document.querySelector('.nd-canvas');
    if (content) new ResizeObserver(() => {
      port1.postMessage({ height: Math.ceil(content.getBoundingClientRect().bottom + scrollY) });
    }).observe(content);
  }, { once: true });
  parent.postMessage(token, '*', [port2]);
}

class DialogCanvas extends HTMLElement {
  connectedCallback() {
    const { source, binding, readOnly } = this;
    const token = crypto.randomUUID();
    const frame = document.createElement('iframe');
    frame.setAttribute('sandbox', 'allow-scripts allow-forms');
    frame.title = 'Custom canvas';
    frame.referrerPolicy = 'no-referrer';
    // Keep the iframe mounted when its dialog enters the host's top layer.
    // The slot keeps its position in the editor while the surface is modal.
    const slot = document.createElement('div');
    slot.className = 'canvas-slot';
    const surface = document.createElement('dialog');
    surface.className = 'canvas-surface';
    surface.setAttribute('aria-label', 'Custom canvas');
    surface.open = true;
    surface.setAttribute('role', 'presentation');
    surface.append(frame);
    slot.append(surface);
    const host = this.closest('.scroller, .peek-scroll') || document.documentElement;
    const layout = () => {
      const bounds = host.getBoundingClientRect();
      const rect = slot.getBoundingClientRect();
      const offset = rect.top - bounds.top + host.scrollTop;
      slot.style.setProperty('--canvas-room', Math.max(host.clientHeight * 0.55, host.clientHeight - offset - 16) + 'px');
      if (!surface.matches(':modal')) return;
      // Center the guest dialog in the visible part of its canvas, including
      // when a long page has already been scrolled.
      const top = Math.max(0, bounds.top, rect.top);
      const bottom = Math.min(innerHeight, bounds.bottom, slot.getBoundingClientRect().bottom);
      Object.assign(surface.style, { left: rect.left + 'px', top: top + 'px',
        width: rect.width + 'px', height: Math.max(1, bottom - top) + 'px' });
    };
    const sizeObserver = new ResizeObserver(layout);
    sizeObserver.observe(host);
    sizeObserver.observe(slot);
    surface.addEventListener('cancel', event => {
      event.preventDefault();
      port?.postMessage({ dismissModal: true });
    });
    const status = document.createElement('div');
    status.setAttribute('role', 'status');
    let port;
    let latest = 0;
    const refresh = async () => {
      if (!port || !binding.database) return;
      const serial = ++latest;
      try {
        const snapshot = binding.query
          ? (await call('run_query', { database: binding.database, name: binding.query })).value
          : await call('query_database', { id: binding.database });
        if (serial !== latest) return;
        port.postMessage({ snapshot });
        status.textContent = '';
      } catch (e) {
        if (serial === latest) status.textContent = e.message;
      }
    };
    const connect = (event) => {
      if (event.source !== frame.contentWindow || event.data !== token || !event.ports[0]) return;
      window.removeEventListener('message', connect);
      port = event.ports[0];
      sendTheme();
      port.onmessage = async ({ data }) => {
        if (typeof data?.modal === 'boolean') {
          if (data.modal && typeof data.shade === 'string' && CSS.supports('color', data.shade))
            surface.style.setProperty('--canvas-shade', data.shade);
          if (data.modal && !surface.matches(':modal')) {
            surface.removeAttribute('role');
            surface.open = false;
            surface.showModal();
            frame.focus({ preventScroll: true });
            layout();
            document.addEventListener('scroll', layout, true);
          } else if (!data.modal && surface.matches(':modal')) {
            surface.close();
            surface.open = true;
            surface.setAttribute('role', 'presentation');
            surface.removeAttribute('style');
            frame.focus({ preventScroll: true });
            document.removeEventListener('scroll', layout, true);
          }
          return;
        }
        if (Number.isSafeInteger(data?.height)) {
          slot.style.setProperty('--canvas-content-height', Math.min(1600, Math.max(120, data.height)) + 'px');
          return;
        }
        if (!Number.isSafeInteger(data?.id)) return;
        try {
          if (data.method === 'query' || data.method === 'action') {
            const query = data.method === 'query';
            const name = query ? binding.query : binding.action;
            if (!name || name !== data.name || (!query && readOnly)) throw new Error('Operation outside the canvas binding.');
            const args = { database: binding.database, name, args: data.args };
            const result = query ? (await call('run_query', args)).value : await write('run_action', args);
            port.postMessage({ id: data.id, result });
            return;
          }
          if (data.method !== 'create') throw new Error('Unknown canvas request.');
          if (readOnly || !binding.create) throw new Error('Row creation is disabled for this canvas.');
          if (typeof data.title !== 'string' || !data.values || typeof data.values !== 'object' || Array.isArray(data.values)) {
            throw new Error('Expected a title and property values.');
          }
          const result = await write('create_row', { database: binding.database, title: data.title, values: data.values });
          port.postMessage({ id: data.id, result });
        } catch (e) {
          port.postMessage({ id: data.id, error: e.message });
        }
      };
      refresh();
    };
    window.addEventListener('message', connect);
    const sendTheme = () => port?.postMessage({ theme: canvasTheme() });
    const observer = new MutationObserver(sendTheme);
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });
    const unsubscribe = onChange(refresh);
    this.cleanup = () => {
      latest++;
      unsubscribe();
      observer.disconnect();
      sizeObserver.disconnect();
      document.removeEventListener('scroll', layout, true);
      window.removeEventListener('message', connect);
      port?.close();
    };
    frame.srcdoc = `<!doctype html><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; form-action 'none'; base-uri 'none'"><style>${canvasKit}</style><script>(${install})(${JSON.stringify(token)},${JSON.stringify(canvasTheme()).replaceAll('<', '\\u003c')})</script>${source}`;
    this.replaceChildren(slot, status);
  }

  disconnectedCallback() { this.cleanup?.(); }
}

customElements.define('dialog-canvas', DialogCanvas);

export function canvasView(block, binding, readOnly) {
  return Object.assign(document.createElement('dialog-canvas'), { source: block.text || '', binding, readOnly });
}
