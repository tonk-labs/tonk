// Accounts and passkeys, as tonk-identity keeps them.
//
// An account is 32 random bytes. Its root key, the account's did:key, is
// HKDF(secret, "tonk/sign/v1"). The secret never leaves the browser in the
// clear: each passkey wraps it with AES-GCM under a key its PRF derives,
// and the server keeps only that envelope, under a custody key the same
// PRF derives. Signing in is proving the custody key to fetch the
// envelope, opening it, and signing a delegation from the account to a
// key this browser makes and can never export. That device key then signs
// the server's challenges; the root key is dropped as soon as it has
// signed. Agents and new passkeys need the root again, so they ask for a
// passkey too.

import * as u from './ucan.js';

const SIGN_CONTEXT = 'tonk/sign/v1';
const CUSTODY_KEY_CONTEXT = 'tonk/custody/key/v1';
const CUSTODY_KEK_CONTEXT = 'tonk/custody/kek/v1';
const INVITE_CONTEXT = 'notion-dialog/invite/v1';
const SESSION_CONTEXT = 'notion-dialog/session/v1';
const CUSTODY_CONTEXT = 'notion-dialog/custody/v1';

export const LEVEL_COMMANDS = { read: '/use/get', write: '/use', admin: '/' };

const NO_PRF = 'This passkey cannot derive keys (the WebAuthn PRF extension). Use a passkey from iCloud Keychain, Google Password Manager, 1Password or a recent security key.';

// --- the server ---------------------------------------------------------------

export async function post(path, body) {
  const res = await fetch(`/auth/${path}`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body ?? {}),
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    const e = new Error(data.error || `${path} failed (${res.status})`);
    e.status = res.status;
    throw e;
  }
  return data;
}

// The workspace's DID and whether anyone is signed in here.
export async function info() {
  const res = await fetch('/auth/me');
  const data = await res.json().catch(() => null);
  if (!data?.workspace) throw new Error('The workspace server does not support passkeys. It may be an older build: restart it.');
  return { ...data, signedIn: res.ok };
}

const challenge = async () => (await post('challenge')).nonce;

// --- this browser's device key ------------------------------------------------

function idb() {
  return new Promise((resolve, reject) => {
    const req = indexedDB.open('notion-dialog-identity', 1);
    req.onupgradeneeded = () => req.result.createObjectStore('device');
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}

async function store(mode, fn) {
  const db = await idb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction('device', mode);
    const req = fn(tx.objectStore('device'));
    tx.oncomplete = () => resolve(req?.result);
    tx.onerror = () => reject(tx.error);
  });
}

const loadDevice = () => store('readonly', (s) => s.get('current')).catch(() => null);
const saveDevice = (device) => store('readwrite', (s) => s.put(device, 'current'));
export const forgetDevice = () => store('readwrite', (s) => s.delete('current')).catch(() => {});

function deviceLabel() {
  const ua = navigator.userAgent;
  const browser = /Edg\//.test(ua) ? 'Edge' : /Firefox\//.test(ua) ? 'Firefox' : /Chrome\//.test(ua) ? 'Chrome' : /Safari\//.test(ua) ? 'Safari' : 'Browser';
  const os = /iPhone|iPad/.test(ua) ? 'iOS' : /Android/.test(ua) ? 'Android' : /Mac OS X/.test(ua) ? 'macOS' : /Windows/.test(ua) ? 'Windows' : /Linux/.test(ua) ? 'Linux' : '';
  return [browser, os].filter(Boolean).join(' on ');
}

// Sign a new device key in for `account`, delegating to it.
async function enrollDevice(workspace, account) {
  const device = await u.generateSigner();
  const delegation = await u.delegate({ issuer: account, audience: device.did, subject: null, cmd: '/' });
  return { device, delegation };
}

async function sessionBody(workspace, device) {
  const nonce = await challenge();
  const signature = await u.signChallenge(device, SESSION_CONTEXT, workspace, nonce);
  return { device: device.did, nonce, signature: u.base64url(signature) };
}

// Sign this browser in again with the device key it already holds: no
// passkey needed until the device is revoked. True when signed in, false
// when this device cannot sign in, null when the server could not say.
export async function resume() {
  const saved = await loadDevice();
  if (!saved) return false;
  try {
    const { workspace } = await info();
    if (saved.workspace !== workspace) {
      await forgetDevice();
      return false;
    }
    const device = u.signerFromKeys(saved.privateKey, saved.publicKey);
    await post('session', await sessionBody(workspace, device));
    return true;
  } catch (e) {
    if (e.status === 401) {
      await forgetDevice();
      return false;
    }
    return null;
  }
}

// --- passkeys -----------------------------------------------------------------

const prfInputs = () => ({ eval: { first: u.utf8(CUSTODY_KEY_CONTEXT), second: u.utf8(CUSTODY_KEK_CONTEXT) } });

function prfResults(credential) {
  const r = credential.getClientExtensionResults().prf?.results;
  if (!r?.first || !r?.second) return null;
  return { first: new Uint8Array(r.first), second: new Uint8Array(r.second) };
}

function checkSupport() {
  if (!window.PublicKeyCredential || !navigator.credentials) {
    throw new Error('This browser does not support passkeys.');
  }
  if (!window.isSecureContext) throw new Error('Passkeys need https (or localhost).');
}

// Use a passkey this site already has (any, or the one `rawId` names).
async function getPasskey(rawId) {
  checkSupport();
  const credential = await navigator.credentials.get({
    publicKey: {
      challenge: u.random(32),
      userVerification: 'required',
      allowCredentials: rawId ? [{ type: 'public-key', id: rawId }] : [],
      extensions: { prf: prfInputs() },
    },
  });
  const prf = prfResults(credential);
  if (!prf) throw new Error(NO_PRF);
  return prf;
}

// Make a new passkey for `name`, and evaluate its PRF.
async function createPasskey(name, workspaceName) {
  checkSupport();
  const credential = await navigator.credentials.create({
    publicKey: {
      rp: { name: workspaceName || 'Pages on dialog' },
      user: { id: u.random(16), name, displayName: name },
      challenge: u.random(32),
      pubKeyCredParams: [
        { type: 'public-key', alg: -8 },
        { type: 'public-key', alg: -7 },
        { type: 'public-key', alg: -257 },
      ],
      authenticatorSelection: { residentKey: 'required', requireResidentKey: true, userVerification: 'required' },
      extensions: { prf: prfInputs() },
    },
  });
  const ext = credential.getClientExtensionResults();
  if (ext.prf?.enabled === false) throw new Error(NO_PRF);
  // Some authenticators only evaluate the PRF when the passkey is used.
  return prfResults(credential) || getPasskey(credential.rawId);
}

async function custodyOf(prf) {
  const custody = await u.signerFromSeed(await u.hkdf(prf.first, CUSTODY_KEY_CONTEXT));
  const kek = await crypto.subtle.importKey(
    'raw', await u.hkdf(prf.second, CUSTODY_KEK_CONTEXT), 'AES-GCM', false, ['encrypt', 'decrypt']);
  return { custody, kek };
}

// tonk-identity's envelope: version 2, generation 0, method passkey (1),
// AES-256-GCM (0), account clearance (1), then nonce and ciphertext; the
// header is the associated data.
const HEADER = new Uint8Array([2, 0, 0, 0, 0, 1, 0, 1]);

async function seal(secret, kek) {
  const nonce = u.random(12);
  const ct = await crypto.subtle.encrypt({ name: 'AES-GCM', iv: nonce, additionalData: HEADER }, kek, secret);
  return u.concat(HEADER, nonce, new Uint8Array(ct));
}

async function open(envelope, kek) {
  const header = envelope.slice(0, 8);
  if (header[0] !== 2 || header[5] !== 1 || header[7] !== 1) throw new Error('This passkey\'s envelope is not one this app reads.');
  const nonce = envelope.slice(8, 20);
  try {
    const secret = await crypto.subtle.decrypt({ name: 'AES-GCM', iv: nonce, additionalData: header }, kek, envelope.slice(20));
    return new Uint8Array(secret);
  } catch {
    throw new Error('This passkey did not open its account.');
  }
}

const accountOf = async (secret) => u.signerFromSeed(await u.hkdf(secret, SIGN_CONTEXT));

// The account a passkey unlocks: the root signer, briefly.
async function unlockAccount(workspace, prf) {
  const { custody, kek } = await custodyOf(prf);
  const nonce = await challenge();
  const signature = await u.signChallenge(custody, CUSTODY_CONTEXT, workspace, nonce, 'unlock');
  const { envelope } = await post('unlock', { custody: custody.did, nonce, signature: u.base64url(signature) });
  return { account: await accountOf(await open(u.unbase64url(envelope), kek)), custody };
}

// --- flows --------------------------------------------------------------------

// The key an invite link's secret (its fragment) stands for.
const inviteKey = async (secret) => u.signerFromSeed(await u.hkdf(u.utf8(secret), INVITE_CONTEXT));

// Join with an invite link: a new passkey, a new account, a membership
// at the invite's level, and this browser signed in.
export async function claim(secret, name) {
  const { workspace } = await info();
  const prf = await createPasskey(name);
  const { custody, kek } = await custodyOf(prf);
  const accountSecret = u.random(32);
  const envelope = await seal(accountSecret, kek);
  const account = await accountOf(accountSecret);
  const invite = await inviteKey(secret);
  const claimed = await u.delegate({ issuer: invite, audience: account.did, subject: workspace, cmd: '/' });
  const { device, delegation } = await enrollDevice(workspace, account);
  const custodyNonce = await challenge();
  const custodySignature = await u.signChallenge(custody, CUSTODY_CONTEXT, workspace, custodyNonce, 'store');
  const session = await sessionBody(workspace, device);
  const result = await post('claim', {
    invite: invite.did,
    claim: u.base64url(claimed),
    name,
    custody: custody.did,
    envelope: u.base64url(envelope),
    custody_nonce: custodyNonce,
    custody_signature: u.base64url(custodySignature),
    delegation: u.base64url(delegation),
    label: deviceLabel(),
    ...session,
  });
  await saveDevice({ privateKey: device.privateKey, publicKey: device.publicKey, workspace, account: account.did });
  return result;
}

// Sign in with a passkey this site already has.
export async function signIn() {
  const { workspace } = await info();
  const prf = await getPasskey();
  const { account } = await unlockAccount(workspace, prf);
  const { device, delegation } = await enrollDevice(workspace, account);
  const result = await post('session', {
    ...(await sessionBody(workspace, device)),
    delegation: u.base64url(delegation),
    label: deviceLabel(),
  });
  await saveDevice({ privateKey: device.privateKey, publicKey: device.publicKey, workspace, account: account.did });
  return result;
}

// An invite link at `level`, signed by this device. `member` makes it a
// link for an existing person to add a passkey on another device.
export async function createInvite({ name, level, member }) {
  const { workspace } = await info();
  const saved = await loadDevice();
  if (!saved) throw new Error('Sign in again with your passkey to invite people.');
  const device = u.signerFromKeys(saved.privateKey, saved.publicKey);
  const secret = u.base58(u.random(24));
  const key = await inviteKey(secret);
  const week = Math.floor(Date.now() / 1000) + 7 * 24 * 60 * 60;
  const delegation = await u.delegate({
    issuer: device, audience: key.did, subject: workspace, cmd: LEVEL_COMMANDS[level], expiration: week,
  });
  await post('invite', { delegation: u.base64url(delegation), name, member });
  return `${location.origin}/join#${secret}`;
}

// Connect an agent: the account (unlocked by a passkey) delegates `level`
// to a new key for `days` days. The key's seed is the agent's token; the
// server keeps only the delegation.
export async function connectAgent({ name, level, days }) {
  const { workspace } = await info();
  const { account } = await unlockAccount(workspace, await getPasskey());
  const seed = u.random(32);
  const agent = await u.signerFromSeed(seed);
  const expiration = Math.floor(Date.now() / 1000) + days * 24 * 60 * 60;
  const delegation = await u.delegate({
    issuer: account, audience: agent.did, subject: workspace, cmd: LEVEL_COMMANDS[level], expiration,
  });
  const result = await post('agent', { delegation: u.base64url(delegation), name });
  return { ...result, token: `nd_agent_${u.base58(seed)}` };
}

// Add another passkey to this account: unlock with one it has, wrap the
// same secret under the new one.
export async function addPasskey(name) {
  const { workspace } = await info();
  const prf = await getPasskey();
  const { custody: oldCustody, kek: oldKek } = await custodyOf(prf);
  const nonce0 = await challenge();
  const unlockSig = await u.signChallenge(oldCustody, CUSTODY_CONTEXT, workspace, nonce0, 'unlock');
  const { envelope } = await post('unlock', { custody: oldCustody.did, nonce: nonce0, signature: u.base64url(unlockSig) });
  const secret = await open(u.unbase64url(envelope), oldKek);
  const account = await accountOf(secret);
  const fresh = await createPasskey(name);
  const { custody, kek } = await custodyOf(fresh);
  const nonce = await challenge();
  await post('passkey', {
    custody: custody.did,
    envelope: u.base64url(await seal(secret, kek)),
    nonce,
    custody_signature: u.base64url(await u.signChallenge(custody, CUSTODY_CONTEXT, workspace, nonce, 'store')),
    account_signature: u.base64url(await u.signChallenge(account, CUSTODY_CONTEXT, workspace, nonce, custody.did)),
  });
}
