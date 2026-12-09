// Keys and UCAN delegations, in the browser and in Node: did:key for
// Ed25519 keys, and UCAN 1.0 delegations in the DAG-CBOR envelope dialog-db
// verifies (dialog-ucan-core). Only what this workspace signs is encoded:
// strings, byte strings, small integers, null, arrays and maps.

const subtle = globalThis.crypto.subtle;

// --- base58btc and base64url ------------------------------------------------

const B58 = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz';

export function base58(bytes) {
  let zeros = 0;
  while (zeros < bytes.length && bytes[zeros] === 0) zeros++;
  const digits = [];
  for (const byte of bytes) {
    let carry = byte;
    for (let i = 0; i < digits.length; i++) {
      carry += digits[i] << 8;
      digits[i] = carry % 58;
      carry = (carry / 58) | 0;
    }
    while (carry) {
      digits.push(carry % 58);
      carry = (carry / 58) | 0;
    }
  }
  return '1'.repeat(zeros) + digits.reverse().map(d => B58[d]).join('');
}

export function unbase58(text) {
  let zeros = 0;
  while (zeros < text.length && text[zeros] === '1') zeros++;
  const bytes = [];
  for (const ch of text) {
    let carry = B58.indexOf(ch);
    if (carry < 0) throw new Error('not base58');
    for (let i = 0; i < bytes.length; i++) {
      carry += bytes[i] * 58;
      bytes[i] = carry & 0xff;
      carry >>= 8;
    }
    while (carry) {
      bytes.push(carry & 0xff);
      carry >>= 8;
    }
  }
  return new Uint8Array([...new Array(zeros).fill(0), ...bytes.reverse()]);
}

export function base64url(bytes) {
  let s = '';
  for (const b of bytes) s += String.fromCharCode(b);
  return btoa(s).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

export function unbase64url(text) {
  const s = atob(text.replace(/-/g, '+').replace(/_/g, '/'));
  return Uint8Array.from(s, c => c.charCodeAt(0));
}

export const hex = (bytes) => Array.from(bytes, b => b.toString(16).padStart(2, '0')).join('');
export const unhex = (text) => Uint8Array.from(text.match(/../g) || [], h => parseInt(h, 16));
export const utf8 = (text) => new TextEncoder().encode(text);

export function concat(...parts) {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) {
    out.set(p, at);
    at += p.length;
  }
  return out;
}

export function random(n) {
  return globalThis.crypto.getRandomValues(new Uint8Array(n));
}

// --- Ed25519 keys and did:key ------------------------------------------------

// The multicodec prefix for an Ed25519 public key.
const ED25519_PUB = [0xed, 0x01];
// PKCS#8 wrapping of a raw 32-byte Ed25519 seed.
const PKCS8_PREFIX = unhex('302e020100300506032b657004220420');

export function didKey(publicKey) {
  return `did:key:z${base58(new Uint8Array([...ED25519_PUB, ...publicKey]))}`;
}

export function publicKeyOf(did) {
  if (!did.startsWith('did:key:z')) throw new Error(`not a did:key: ${did}`);
  const bytes = unbase58(did.slice('did:key:z'.length));
  if (bytes[0] !== 0xed || bytes[1] !== 0x01 || bytes.length !== 34) {
    throw new Error('not an Ed25519 did:key');
  }
  return bytes.slice(2);
}

// A signer from a 32-byte seed: { did, sign(bytes) }. `extractable`
// stays false unless the key must be stored as bytes.
export async function signerFromSeed(seed) {
  const privateKey = await subtle.importKey(
    'pkcs8', concat(PKCS8_PREFIX, seed), { name: 'Ed25519' }, true, ['sign']);
  const jwk = await subtle.exportKey('jwk', privateKey);
  const publicKey = unbase64url(jwk.x);
  const key = await subtle.importKey(
    'pkcs8', concat(PKCS8_PREFIX, seed), { name: 'Ed25519' }, false, ['sign']);
  return signerFromKeys(key, publicKey);
}

// A signer over a (possibly non-extractable) private CryptoKey.
export function signerFromKeys(privateKey, publicKey) {
  return {
    did: didKey(publicKey),
    privateKey,
    publicKey,
    sign: async (bytes) => new Uint8Array(await subtle.sign({ name: 'Ed25519' }, privateKey, bytes)),
  };
}

// A new key this browser keeps but can never export.
export async function generateSigner() {
  const pair = await subtle.generateKey({ name: 'Ed25519' }, false, ['sign', 'verify']);
  const publicKey = new Uint8Array(await subtle.exportKey('raw', pair.publicKey));
  return signerFromKeys(pair.privateKey, publicKey);
}

// --- HKDF -------------------------------------------------------------------

// HKDF-SHA256 with no salt, 32 bytes out, as tonk-identity derives keys.
export async function hkdf(ikm, info) {
  const key = await subtle.importKey('raw', ikm, 'HKDF', false, ['deriveBits']);
  const bits = await subtle.deriveBits(
    { name: 'HKDF', hash: 'SHA-256', salt: new Uint8Array(0), info: utf8(info) }, key, 256);
  return new Uint8Array(bits);
}

// --- DAG-CBOR ---------------------------------------------------------------

function head(major, n) {
  if (n < 24) return [(major << 5) | n];
  if (n < 0x100) return [(major << 5) | 24, n];
  if (n < 0x10000) return [(major << 5) | 25, n >> 8, n & 0xff];
  if (n < 0x100000000) return [(major << 5) | 26, n >>> 24, (n >> 16) & 0xff, (n >> 8) & 0xff, n & 0xff];
  const hi = Math.floor(n / 0x100000000);
  const lo = n >>> 0;
  return [(major << 5) | 27, hi >>> 24, (hi >> 16) & 0xff, (hi >> 8) & 0xff, hi & 0xff,
    lo >>> 24, (lo >> 16) & 0xff, (lo >> 8) & 0xff, lo & 0xff];
}

// DAG-CBOR sorts map keys by encoded length, then bytewise.
function compareKeys(a, b) {
  const ea = utf8(a);
  const eb = utf8(b);
  if (ea.length !== eb.length) return ea.length - eb.length;
  for (let i = 0; i < ea.length; i++) if (ea[i] !== eb[i]) return ea[i] - eb[i];
  return 0;
}

export function cbor(value) {
  const out = [];
  const put = (v) => {
    if (v === null || v === undefined) out.push(0xf6);
    else if (v === true) out.push(0xf5);
    else if (v === false) out.push(0xf4);
    else if (typeof v === 'number') {
      if (!Number.isSafeInteger(v)) throw new Error('only integers are encoded');
      if (v >= 0) out.push(...head(0, v));
      else out.push(...head(1, -1 - v));
    } else if (typeof v === 'string') {
      const b = utf8(v);
      out.push(...head(3, b.length), ...b);
    } else if (v instanceof Uint8Array) {
      out.push(...head(2, v.length), ...v);
    } else if (Array.isArray(v)) {
      out.push(...head(4, v.length));
      v.forEach(put);
    } else if (typeof v === 'object') {
      const keys = Object.keys(v).filter(k => v[k] !== undefined).sort(compareKeys);
      out.push(...head(5, keys.length));
      for (const k of keys) {
        put(k);
        put(v[k]);
      }
    } else throw new Error(`cannot encode ${typeof v}`);
  };
  put(value);
  return new Uint8Array(out);
}

// --- UCAN delegations -------------------------------------------------------

// The varsig header for an Ed25519 signature over DAG-CBOR.
const VARSIG_ED25519_DAGCBOR = unhex('3401ed01ed011371');
const DELEGATION_TAG = 'ucan/dlg@1.0.0-rc.1';

// A command as UCAN writes it: '/' alone, or '/'-joined segments.
export function command(segments) {
  if (typeof segments === 'string') return segments;
  return `/${segments.join('/')}`;
}

// Sign a delegation from `issuer` (a signer) to `audience` (a DID).
// `subject` is a DID, or null for any subject. `expiration` is Unix
// seconds or null. `meta` is an optional map of strings.
export async function delegate({ issuer, audience, subject, cmd = '/', expiration = null, meta, nonce }) {
  const payload = {
    iss: issuer.did,
    aud: audience,
    sub: subject ?? null,
    cmd: command(cmd),
    pol: [],
    exp: expiration,
    nonce: nonce ?? random(16),
  };
  if (meta && Object.keys(meta).length) payload.meta = meta;
  const signed = { h: VARSIG_ED25519_DAGCBOR, [DELEGATION_TAG]: payload };
  const signature = await issuer.sign(cbor(signed));
  return cbor([signature, signed]);
}

// Sign a challenge the server set, under a context naming what the
// signature is for, so it cannot be replayed as anything else.
export async function signChallenge(signer, context, ...fields) {
  return signer.sign(utf8([context, ...fields].join('\n')));
}
