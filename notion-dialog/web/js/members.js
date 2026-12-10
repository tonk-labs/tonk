// Members: who is signed in, joining by invite link, and the people and
// agents in the workspace. Credentials go through /auth/*, never through
// the command set agents can call.

import { call } from './api.js';
import { h, icon, relTime } from './util.js';
import { state } from './state.js';
import { toast, confirmDialog } from './menus.js';

async function auth(path, body) {
  const res = await fetch(`/auth/${path}`, {
    method: body === undefined ? 'GET' : 'POST',
    headers: { 'content-type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data.error || `${path} failed`);
  return data;
}

// The signed-in member; null when signed out. Anything other than a
// member or a 401 means the server cannot sign anyone in (an older build
// without /auth answers with the app's HTML), which is not the same as
// being signed out.
export async function whoami() {
  let res;
  try {
    res = await fetch('/auth/me');
  } catch {
    throw new Error('The workspace server cannot be reached.');
  }
  if (res.status === 401) return null;
  const body = await res.json().catch(() => null);
  if (!res.ok || !body?.member) {
    throw new Error('The workspace server does not support sign-in. It may be an older build: restart it.');
  }
  return body.member;
}

// Opened from a join link, /join#<code>: spend the code for a cookie.
// The code is in the fragment so it never reaches a server log. The team
// link asks for a name first, and signs in the person with that name.
export async function joinFromLink() {
  if (location.pathname !== '/join') return null;
  const code = location.hash.slice(1);
  history.replaceState(null, '', '/');
  if (!code) return 'This invite link is incomplete.';
  const join = async (name) => {
    const res = await fetch('/auth/join', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(name === undefined ? { code } : { code, name }),
    });
    const data = await res.json().catch(() => ({}));
    return res.ok ? { ok: true } : { error: data.error || 'Joining failed', nameRequired: !!data.name_required };
  };
  const first = await join();
  if (first.ok) return null;
  if (!first.nameRequired) return first.error;
  return askName(join);
}

// The team link's form: your name, then in. It settles only on an error
// it shows itself; on success the page reloads.
function askName(join) {
  return new Promise((resolve) => {
    const app = document.getElementById('app');
    app.textContent = '';
    const input = h('input', { type: 'text', placeholder: 'Your name', autocomplete: 'name', required: true });
    const error = h('p', { class: 'signed-out-error', role: 'alert', hidden: true });
    const button = h('button', { class: 'btn primary', type: 'submit' }, 'Join');
    const form = h('form', { class: 'signed-out-form', onsubmit: async (e) => {
      e.preventDefault();
      const name = input.value.trim();
      if (!name) return;
      button.disabled = true;
      const r = await join(name);
      button.disabled = false;
      // The form replaced the app's markup: start again, signed in.
      if (r.ok) return location.replace('/');
      error.textContent = r.error;
      error.hidden = false;
    } }, input, button);
    app.append(h('div', { class: 'signed-out' },
      h('div', { class: 'signed-out-card' },
        h('h1', {}, 'Join the workspace'),
        h('p', {}, 'Enter your name. Use the same name on every device and you sign in as the same person.'),
        form, error)));
    input.focus();
  });
}

export function showSignedOut(message, { title = 'Sign in to this workspace', help = 'Open the team link, or an invite link a member sent you.' } = {}) {
  const app = document.getElementById('app');
  app.textContent = '';
  app.append(h('div', { class: 'signed-out' },
    h('div', { class: 'signed-out-card' },
      h('h1', {}, title),
      h('p', {}, help),
      message ? h('p', { class: 'signed-out-error', role: 'alert' }, message) : null)));
}

export async function signOut() {
  await auth('signout', {}).catch(() => {});
  showSignedOut();
}

const snippet = (text) => h('div', { class: 'code-snippet' },
  h('code', {}, text),
  h('button', { class: 'btn small', onclick: () => { navigator.clipboard?.writeText(text); toast('Copied'); } }, 'Copy'));

const lead = (text) => h('p', { class: 'settings-lead' }, text);

function memberRow(m, members, onChange) {
  const me = state.me;
  const owner = m.owner_name ? `Connected by ${m.owner_name}` : null;
  const status = m.removed ? `Removed ${relTime(m.removed)}` : `Added ${relTime(m.joined)}`;
  const actions = h('div', { class: 'member-actions' });
  if (!m.removed && m.id !== me.id) {
    if (m.kind === 'person') {
      actions.append(h('button', { class: 'btn small', onclick: async () => {
        try {
          const r = await auth('invite', { member: m.id });
          onChange({ link: r.link, name: m.name });
        } catch (e) { toast(e.message); }
      } }, 'New sign-in link'));
    }
    actions.append(h('button', { class: 'btn small danger', onclick: async () => {
      const what = m.kind === 'agent' ? 'Its token stops working.' : 'Their sign-in stops working.';
      if (!(await confirmDialog(`Remove ${m.name}? ${what} What they wrote stays, with their name on it.`, { confirm: 'Remove' }))) return;
      try {
        await auth('remove', { member: m.id });
        onChange();
      } catch (e) { toast(e.message); }
    } }, 'Remove'));
  }
  return h('div', { class: `setting member-row ${m.removed ? 'removed' : ''}` },
    h('div', { class: 'member-main' },
      h('span', { class: 'member-icon' }, icon(m.kind === 'agent' ? 'bot' : 'people')),
      h('div', {},
        h('div', { class: 's-label' }, m.name, m.id === me.id ? h('span', { class: 'member-you' }, 'You') : null),
        h('div', { class: 's-help' }, [owner, status].filter(Boolean).join(' · ')))),
    actions);
}

async function loadMembers() {
  return (await call('list_members')).members;
}

// Settings > Members: the people here, and inviting more.
export async function membersPane(body) {
  const render = async (fresh) => {
    const members = await loadMembers();
    body.textContent = '';
    const name = h('input', { class: 'text-input', placeholder: 'Their name', 'aria-label': 'Name of the person to invite' });
    const invite = async () => {
      if (!name.value.trim()) { name.focus(); return; }
      try {
        const r = await auth('invite', { name: name.value });
        render({ link: r.link, name: r.member.name });
      } catch (e) { toast(e.message); }
    };
    name.addEventListener('keydown', (e) => { if (e.key === 'Enter') invite(); });
    body.append(
      h('h2', {}, 'Members'),
      lead('Everyone here, people and agents, signs in as themselves, and every change is recorded as theirs in version history.'),
      h('div', { class: 'setting' },
        h('div', {}, h('div', { class: 's-label' }, 'Invite a person'), h('div', { class: 's-help' }, 'They get a link that signs them in on one browser.')),
        h('div', { class: 'member-invite' }, name, h('button', { class: 'btn primary small', onclick: invite }, 'Create link'))));
    if (fresh?.link) {
      body.append(h('div', { class: 'setting fresh-credential', style: { display: 'block' } },
        h('div', { class: 's-label' }, `Sign-in link for ${fresh.name}`),
        h('div', { class: 's-help' }, 'Send it to them privately. It works once, for 7 days.'),
        snippet(fresh.link)));
    }
    body.append(h('h3', { class: 'settings-sub' }, 'People'),
      ...members.filter((m) => m.kind === 'person').map((m) => memberRow(m, members, render)));
    const agents = members.filter((m) => m.kind === 'agent');
    if (agents.length) {
      body.append(h('h3', { class: 'settings-sub' }, 'Agents'), ...agents.map((m) => memberRow(m, members, render)));
    }
  };
  await render();
}

// Settings > Agents: connect your own agent as a member of its own.
export async function agentsPane(body) {
  const render = async (fresh) => {
    const members = await loadMembers();
    body.textContent = '';
    const name = h('input', { class: 'text-input', value: `${state.me.name}'s agent`, 'aria-label': 'Agent name' });
    const connect = async () => {
      if (!name.value.trim()) { name.focus(); return; }
      try {
        render(await auth('agent', { name: name.value }));
      } catch (e) { toast(e.message); }
    };
    name.addEventListener('keydown', (e) => { if (e.key === 'Enter') connect(); });
    body.append(
      h('h2', {}, 'Connect an agent'),
      lead('An agent joins as a member of its own, connected by you. Its edits appear here live and are recorded as its own in version history. It can use every command the interface uses, except managing members.'),
      h('div', { class: 'setting' },
        h('div', {}, h('div', { class: 's-label' }, 'Name'), h('div', { class: 's-help' }, 'How its changes are labelled.')),
        h('div', { class: 'member-invite' }, name, h('button', { class: 'btn primary small', onclick: connect }, 'Connect'))));
    if (fresh?.token) {
      const config = JSON.stringify({ mcpServers: { pages: { type: 'http', url: fresh.url, headers: { Authorization: `Bearer ${fresh.token}` } } } });
      body.append(
        h('div', { class: 'setting fresh-credential', style: { display: 'block' } },
          h('div', { class: 's-label' }, `${fresh.member.name} is connected`),
          h('div', { class: 's-help' }, 'Copy this now: the token is shown only once. Anyone with it can act as this agent until you remove it.'),
          h('div', { class: 's-label', style: { marginTop: '12px' } }, 'Claude Code'), snippet(fresh.command),
          h('div', { class: 's-label', style: { marginTop: '12px' } }, 'Other clients (JSON config)'), snippet(config)));
    }
    const agents = members.filter((m) => m.kind === 'agent');
    if (agents.length) {
      body.append(h('h3', { class: 'settings-sub' }, 'Connected agents'), ...agents.map((m) => memberRow(m, members, render)));
    }
  };
  await render();
}
