// Members: signing in with a passkey, joining by invite link, and the
// people, devices, agents and invites of the workspace. Every grant here
// is a UCAN delegation signed in this browser (see identity.js); the
// server checks the chain and keeps it. Credentials go through /auth/*,
// never through the command set agents can call.

import { h, icon, relTime } from './util.js';
import { state } from './state.js';
import { toast, confirmDialog } from './menus.js';
import * as id from './identity.js';

async function auth(path, body) {
  if (body === undefined) {
    const res = await fetch(`/auth/${path}`);
    const data = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(data.error || `${path} failed`);
    return data;
  }
  return id.post(path, body);
}

// The signed-in member; null when signed out. Anything other than a
// member or a 401 means the server cannot sign anyone in, which is not
// the same as being signed out.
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
  return { ...body.member, account: body.account, device: body.device, owner: body.owner === body.member.id };
}

const inviteSecret = () => (location.pathname === '/join' ? location.hash.slice(1) : '');

const busy = async (button, fn) => {
  const label = button.textContent;
  button.disabled = true;
  button.textContent = 'Waiting for your passkey…';
  try {
    return await fn();
  } finally {
    button.disabled = false;
    button.textContent = label;
  }
};

// The signed-out screen: join with an invite link, or sign in with a
// passkey this site already has.
export async function showSignedOut(message) {
  const app = document.getElementById('app');
  app.textContent = '';
  let info = { claimed: true };
  try { info = await id.info(); } catch (e) { message = message || e.message; }
  const error = h('p', { class: 'signed-out-error', role: 'alert', hidden: !message }, message || '');
  const fail = (e) => {
    error.textContent = e?.name === 'NotAllowedError'
      ? 'The passkey request was cancelled or timed out. Try again.'
      : e.message || String(e);
    error.hidden = false;
  };
  const done = () => location.replace('/');
  const signInButton = h('button', { class: 'btn' + (inviteSecret() ? '' : ' primary'), onclick: (e) => busy(e.currentTarget, id.signIn).then(done, fail) }, 'Sign in with a passkey');
  const secret = inviteSecret();
  let card;
  if (secret) {
    const name = h('input', { class: 'text-input', placeholder: 'Your name', 'aria-label': 'Your name', autocomplete: 'name' });
    const join = (e) => {
      if (!name.value.trim()) { name.focus(); return; }
      busy(e.currentTarget, () => id.claim(secret, name.value.trim())).then(done, fail);
    };
    name.addEventListener('keydown', (e) => { if (e.key === 'Enter') join({ currentTarget: joinButton }); });
    const joinButton = h('button', { class: 'btn primary', onclick: join }, info.claimed ? 'Create a passkey and join' : 'Create a passkey and claim');
    card = [
      h('h1', {}, info.claimed ? 'Join this workspace' : 'Claim this workspace'),
      h('p', {}, info.claimed
        ? 'You were invited. Joining makes a passkey for this site on this device; it is how you sign in from now on. The link works once.'
        : 'No one owns this workspace yet. Whoever claims it first becomes its owner and can invite everyone else.'),
      h('div', { class: 'signed-out-form' }, name, joinButton),
      h('p', { class: 'signed-out-alt' }, 'Already a member?', ' ', signInButton),
    ];
  } else {
    card = [
      h('h1', {}, 'Sign in to this workspace'),
      h('p', {}, info.claimed
        ? 'Use the passkey you made when you joined. New here? Ask an admin for an invite link.'
        : 'No one has claimed this workspace yet. Open the claim link the server printed when it started.'),
      info.claimed ? h('div', { class: 'signed-out-form' }, signInButton) : null,
    ];
  }
  app.append(h('div', { class: 'signed-out' }, h('div', { class: 'signed-out-card' }, ...card, error)));
}

export async function signOut() {
  if (!(await confirmDialog('Sign out of this browser? Its key is revoked, so signing in again needs your passkey.', { confirm: 'Sign out', danger: false }))) return;
  await auth('signout', {}).catch(() => {});
  await id.forgetDevice();
  location.replace('/');
}

const snippet = (text) => h('div', { class: 'code-snippet' },
  h('code', {}, text),
  h('button', { class: 'btn small', onclick: () => { navigator.clipboard?.writeText(text); toast('Copied'); } }, 'Copy'));

const lead = (text) => h('p', { class: 'settings-lead' }, text);

const LEVEL_LABEL = { admin: 'Admin', write: 'Can edit', read: 'Can view' };

function levelSelect(levels, value) {
  return h('select', { class: 'text-input', 'aria-label': 'Access' },
    ...levels.map((l) => h('option', { value: l, selected: l === value }, LEVEL_LABEL[l])));
}

const badge = (text) => h('span', { class: 'member-badge' }, text);

async function loadRoster() {
  const roster = await auth('roster');
  const live = (g) => !g.revoked;
  const byMember = (kind, member) => roster.grants.filter((g) => g.kind === kind && g.member === member);
  return { ...roster, live, byMember };
}

function row({ iconName, label, help, badges = [], actions = [], removed }) {
  return h('div', { class: `setting member-row ${removed ? 'removed' : ''}` },
    h('div', { class: 'member-main' },
      h('span', { class: 'member-icon' }, icon(iconName)),
      h('div', {},
        h('div', { class: 's-label' }, label, ...badges),
        h('div', { class: 's-help' }, help))),
    h('div', { class: 'member-actions' }, ...actions));
}

const action = (text, fn, danger) => h('button', { class: `btn small${danger ? ' danger' : ''}`, onclick: fn }, text);

function freshLink(title, help, link) {
  return h('div', { class: 'setting fresh-credential', style: { display: 'block' } },
    h('div', { class: 's-label' }, title), h('div', { class: 's-help' }, help), snippet(link));
}

// Settings > Members: the people here, their access, and invites.
export async function membersPane(body) {
  const render = async (fresh) => {
    const roster = await loadRoster();
    const me = roster.me;
    const admin = me.level === 'admin';
    const names = Object.fromEntries(roster.members.map((m) => [m.id, m.name]));
    body.textContent = '';
    body.append(h('h2', {}, 'Members'),
      lead('Everyone here signs in with their own key: people with passkeys, agents with keys their person signed for. Every change is recorded as theirs in version history.'));

    if (admin) {
      const name = h('input', { class: 'text-input', placeholder: 'Their name', 'aria-label': 'Name of the person to invite' });
      const level = levelSelect(['write', 'read', 'admin'], 'write');
      const invite = async () => {
        if (!name.value.trim()) { name.focus(); return; }
        try {
          const link = await id.createInvite({ name: name.value.trim(), level: level.value });
          render({ link, name: name.value.trim() });
        } catch (e) { toast(e.message); }
      };
      name.addEventListener('keydown', (e) => { if (e.key === 'Enter') invite(); });
      body.append(h('div', { class: 'setting setting-form' },
        h('div', {}, h('div', { class: 's-label' }, 'Invite a person'), h('div', { class: 's-help' }, 'They make a passkey when they open the link.')),
        h('div', { class: 'member-invite' }, name, level, h('button', { class: 'btn primary small', onclick: invite }, 'Create link'))));
    }
    if (fresh?.link) {
      body.append(freshLink(`Invite link for ${fresh.name}`, 'Send it to them privately. It works once, for 7 days, and only this page ever shows it.', fresh.link));
    }

    const people = roster.members.filter((m) => m.kind === 'person');
    body.append(h('h3', { class: 'settings-sub' }, 'People'), ...people.map((m) => {
      const removed = !!m.removed || !m.level;
      const devices = roster.byMember('device', m.id).filter(roster.live).length;
      const badges = [];
      if (m.id === me.member) badges.push(h('span', { class: 'member-you' }, 'You'));
      if (roster.owner === m.id) badges.push(badge('Owner'));
      else if (m.level) badges.push(badge(LEVEL_LABEL[m.level]));
      const help = removed
        ? (m.removed ? `Removed ${relTime(m.removed)}` : 'Has not signed in with a passkey')
        : `Joined ${relTime(m.joined)} · ${devices} signed-in ${devices === 1 ? 'device' : 'devices'}`;
      const actions = [];
      if (admin && !m.removed && m.id !== me.member) {
        actions.push(action('Passkey link', async () => {
          try {
            const link = await id.createInvite({ name: m.name, level: m.level || 'write', member: m.id });
            render({ link, name: `${m.name} (a new passkey)` });
          } catch (e) { toast(e.message); }
        }));
        if (roster.owner !== m.id && m.level) {
          actions.push(action('Remove', async () => {
            if (!(await confirmDialog(`Remove ${m.name}? Their passkeys, devices and agents stop working at once. What they wrote stays, with their name on it.`, { confirm: 'Remove' }))) return;
            try { await auth('remove', { member: m.id }); render(); } catch (e) { toast(e.message); }
          }, true));
        }
      }
      return row({ iconName: 'people', label: m.name, help, badges, actions, removed });
    }));

    const invites = roster.grants.filter((g) => g.kind === 'invite' && roster.live(g) && !g.invite?.claimed && (!g.expires || g.expires > Date.now()));
    if (invites.length && admin) {
      body.append(h('h3', { class: 'settings-sub' }, 'Open invites'), ...invites.map((g) => row({
        iconName: 'link',
        label: g.invite.attach ? `A new passkey for ${names[g.invite.attach] || 'a member'}` : g.invite.name,
        help: `${LEVEL_LABEL[g.level]} · made by ${names[g.member] || 'a member'} ${relTime(g.issued)} · expires ${relTime(g.expires)}`,
        actions: [action('Revoke', async () => {
          try { await auth('revoke', { cid: g.cid }); render(); } catch (e) { toast(e.message); }
        }, true)],
      })));
    }

    body.append(h('h3', { class: 'settings-sub' }, 'Your devices'),
      lead('Each browser you sign in on holds a key of its own, delegated by your account. Revoke one you no longer use: it is signed out at once and cannot sign in again.'),
      ...roster.byMember('device', me.member).filter(roster.live).map((g) => row({
        iconName: 'lock',
        label: g.label || 'A browser',
        badges: g.audience === me.device ? [h('span', { class: 'member-you' }, 'This browser')] : [],
        help: `Signed in ${relTime(g.issued)}`,
        actions: g.audience === me.device ? [] : [action('Revoke', async () => {
          try { await auth('revoke', { cid: g.cid }); render(); } catch (e) { toast(e.message); }
        }, true)],
      })),
      h('div', { class: 'setting' },
        h('div', {}, h('div', { class: 's-label' }, 'Add a passkey'), h('div', { class: 's-help' }, 'Another passkey for your account, for example on a security key or in another password manager. You confirm with a passkey you have first.')),
        h('button', { class: 'btn small', onclick: async (e) => {
          try {
            await busy(e.currentTarget, () => id.addPasskey(state.me.name));
            toast('Passkey added');
          } catch (err) { if (err?.name !== 'NotAllowedError') toast(err.message); }
        } }, 'Add a passkey')));
  };
  await render();
}

// Settings > Agents: connect an agent, as a member of its own, with a key
// your account signs for.
export async function agentsPane(body) {
  const render = async (fresh) => {
    const roster = await loadRoster();
    const me = roster.me;
    const names = Object.fromEntries(roster.members.map((m) => [m.id, m.name]));
    body.textContent = '';
    const name = h('input', { class: 'text-input', value: `${state.me.name}'s agent`, 'aria-label': 'Agent name' });
    const level = levelSelect(me.level === 'read' ? ['read'] : ['write', 'read'], me.level === 'read' ? 'read' : 'write');
    const days = h('select', { class: 'text-input', 'aria-label': 'Expires after' },
      ...[[7, '7 days'], [30, '30 days'], [90, '90 days'], [365, 'A year']].map(([d, l]) => h('option', { value: d, selected: d === 90 }, l)));
    const connect = async (e) => {
      if (!name.value.trim()) { name.focus(); return; }
      try {
        const result = await busy(e.currentTarget, () => id.connectAgent({ name: name.value.trim(), level: level.value, days: Number(days.value) }));
        render(result);
      } catch (err) { if (err?.name !== 'NotAllowedError') toast(err.message); }
    };
    body.append(
      h('h2', {}, 'Connect an agent'),
      lead('An agent joins as a member of its own, with a key your account signs for: confirm with your passkey. It can use every command the interface uses, except managing members, at the access you give it, until it expires or you revoke it. Removing you from the workspace removes it too.'),
      h('div', { class: 'setting setting-form' },
        h('div', {}, h('div', { class: 's-label' }, 'Name and access'), h('div', { class: 's-help' }, 'Its name labels its changes. It can have read or edit access, never more than yours.')),
        h('div', { class: 'member-invite' }, name, level, days, h('button', { class: 'btn primary small', onclick: connect }, 'Connect'))));
    if (fresh?.token) {
      const server = fresh.member.name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') || 'pages';
      const command = `claude mcp add --transport http ${server} ${fresh.url} --header "Authorization: Bearer ${fresh.token}"`;
      const config = JSON.stringify({ mcpServers: { [server]: { type: 'http', url: fresh.url, headers: { Authorization: `Bearer ${fresh.token}` } } } });
      body.append(
        h('div', { class: 'setting fresh-credential', style: { display: 'block' } },
          h('div', { class: 's-label' }, `${fresh.member.name} is connected`),
          h('div', { class: 's-help' }, 'Copy this now: the key is shown only once, and the server never had it. Anyone with it can act as this agent until it expires or you revoke it.'),
          h('div', { class: 's-label', style: { marginTop: '12px' } }, 'Claude Code'), snippet(command),
          h('div', { class: 's-label', style: { marginTop: '12px' } }, 'Other clients (JSON config)'), snippet(config)));
    }
    const agents = roster.grants.filter((g) => g.kind === 'agent' && roster.live(g)
      && (me.level === 'admin' || g.parent_member === me.member));
    if (agents.length) {
      body.append(h('h3', { class: 'settings-sub' }, me.level === 'admin' ? 'Connected agents' : 'Your agents'), ...agents.map((g) => {
        const expired = g.expires && g.expires < Date.now();
        return row({
          iconName: 'bot',
          label: g.label || names[g.member] || 'Agent',
          badges: [badge(LEVEL_LABEL[g.level] || g.level)],
          help: `Connected by ${names[g.parent_member] || 'a member'} ${relTime(g.issued)} · ${expired ? 'expired' : 'expires'} ${relTime(g.expires)}`,
          removed: expired,
          actions: [action('Revoke', async () => {
            if (!(await confirmDialog(`Revoke ${g.label}? Its key stops working at once.`, { confirm: 'Revoke' }))) return;
            try { await auth('revoke', { cid: g.cid }); render(); } catch (e) { toast(e.message); }
          }, true)],
        });
      }));
    }
  };
  await render();
}
