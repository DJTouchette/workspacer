// Other machines this phone is paired with, each with a connection of its own.
//
// The page belongs to the hub that served it, and that hub's cookie works for
// it alone. For any other hub the phone holds a key made in this browser
// (docs/remote-sharing-security.md, server/device.rs there): it is not
// extractable, so no script can read it, and each connection signs a challenge
// that works once. What is kept is in IndexedDB, for this page's origin.
//
// The rest of the page sees a machine through bus.js (`machines`): calls to
// `hub:@<id>/…` come here, and its events go out stamped with that key. This
// tells the page of changes with
//   'other'            something about one changed (connected, its name, …)
//   'other-open'       connected, and its hello has come
//   'other-reconcile'  time to read again what an event may have missed
import { machines, emit, inflate, canInflate } from './bus.js';
import { errText } from './util.js';

const TOPICS = ['sessions.snapshot', 'hub.peer.*', 'sidebar.changed', 'sessionRead.changed'];
const OPEN_MS = 12000, PROBE_MS = 4000, FRESH_MS = 4000, STALE_MS = 30000, RETRY_MAX_MS = 30000, DETACH_MS = 30000;
const NONE = { name: '', methods: [], fullAccess: false };

// ── what is kept ──────────────────────────────────────────────────────────
/** One transaction on the store; resolves to what `fn`'s request found. */
function stored(mode, fn) {
  return new Promise((resolve, reject) => {
    const open = indexedDB.open('wks-machines', 1);
    open.onupgradeneeded = () => open.result.createObjectStore('machines', { keyPath: 'id' });
    open.onerror = () => reject(open.error);
    open.onsuccess = () => {
      const db = open.result, tx = db.transaction('machines', mode), asked = fn(tx.objectStore('machines'));
      tx.oncomplete = () => { db.close(); resolve(asked && asked.result); };
      tx.onerror = tx.onabort = () => { db.close(); reject(tx.error); };
    };
  });
}
/** Change what is kept of a machine, unless another page of this browser
 *  removed it or paired it anew meanwhile: then it is not this one's. */
const amend = ({ id, device }, more) => stored('readwrite', (s) => {
  const asked = s.get(id);
  asked.onsuccess = () => { if (asked.result && asked.result.device === device) s.put({ ...asked.result, ...more }); };
  return asked;
});
const keep = (rec) => stored('readwrite', (s) => s.put(rec));

// ── proof ─────────────────────────────────────────────────────────────────
const b64 = (bytes) => btoa(String.fromCharCode(...new Uint8Array(bytes))).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
const fail = (text, status = 0) => Object.assign(new Error(text), { status });
const NO_ANSWER = 'That machine did not answer. It may be off, not reachable from this phone, or run an older Workspacer.';
/** Ask a machine's /auth/device. Never with a cookie; the body goes as plain
 *  text, which needs no permission asked beforehand. */
async function ask(url, path, body) {
  let response;
  try {
    response = await fetch(url + path, { method: body ? 'POST' : 'GET', body: body && JSON.stringify(body),
      credentials: 'omit', cache: 'no-store', redirect: 'error', signal: AbortSignal.timeout(OPEN_MS) });
  } catch { throw fail(NO_ANSWER); }
  if (!response.ok) throw fail((await response.text().catch(() => '')) || NO_ANSWER, response.status);
  try { return await response.json(); } catch { throw fail(NO_ANSWER); }
}
/** An answer to a fresh challenge, good once, for `purpose` ('bus', 'forget'). */
async function proof(rec, purpose) {
  const { challenge } = await ask(rec.url, '/auth/device?id=' + encodeURIComponent(rec.device));
  const text = ['workspacer-device-v1', purpose, location.origin, new URL(rec.url).host, rec.device, challenge].join('\n');
  const signed = await crypto.subtle.sign({ name: 'ECDSA', hash: 'SHA-256' }, rec.key, new TextEncoder().encode(text));
  return { challenge, proof: b64(signed) };
}

// ── names ─────────────────────────────────────────────────────────────────
/** A machine by its address: "pc" for pc.tail1234.ts.net. */
export const hostName = (host) => (/^[\d.]+$|^\[|^localhost$/.test(host) ? host : host.split('.')[0]);
export const homeName = () => hostName(location.hostname);
/** One word each, unless two share it. */
function nameAll() {
  const hosts = [location.host, ...[...machines.values()].map((m) => new URL(m.url).host)];
  const short = (host) => hostName(new URL('https://' + host).hostname);
  for (const m of machines.values()) {
    const host = new URL(m.url).host;
    m.name = hosts.filter((h) => short(h) === short(host)).length > 1 ? host : short(host);
  }
}

// ── one connection ────────────────────────────────────────────────────────
let running = false;
const hidden = () => document.visibilityState === 'hidden';
function connection(rec) {
  let ws = null, dialing = null, turn = 0, timer = null, probing = null, proving = false, backoff = 1000, dialledAt = 0, seq = 0;
  let over = false, heard = 0, told = 0, queue = Promise.resolve(), waiting = 0;
  const pending = new Map();
  const m = {
    key: '@' + rec.id, url: rec.url, name: '', connected: false, scope: { ...NONE, name: rec.scope || '' }, sendsOnce: false, opens: 0,
    /** The machine no longer knows this phone: revoked there, or expired. */
    unpaired: false,
    /** It was stopped on purpose; dialling it might start it again. */
    stopped: rec.stopped === true,
    lastSeen: rec.lastSeen || 0,
    call, dial, drop, wake, tick, retry, record: () => rec, remember,
    /** Another page of this browser may have switched its notifications. */
    async reread() { const kept = await stored('readonly', (s) => s.get(rec.id)).catch(() => null); if (kept && kept.device === rec.device) rec = { ...rec, push: kept.push }; },
  };
  const changed = () => emit('other', m);
  function remember(more) { if (over) return; rec = { ...rec, ...more }; return amend(rec, more).catch(() => { /* this visit only */ }); }
  function call(method, params, timeoutMs) {
    return new Promise((resolve, reject) => {
      if (!m.connected) { reject(new Error('offline')); return; }
      const id = 'm' + (++seq), at = Date.now();
      const limit = setTimeout(() => {
        pending.delete(id);
        reject(new Error('timeout'));
        if (heard < at) probe();
      }, timeoutMs || 15000);
      pending.set(id, { resolve, reject, limit });
      ws.send(JSON.stringify({ op: 'call', id, method, params: params || {} }));
    });
  }
  /** Let go of the socket and any dial. */
  function drop() {
    turn++;
    clearTimeout(timer); clearTimeout(probing);
    timer = probing = null; proving = false;
    for (const sock of [ws, dialing]) {
      if (!sock) continue;
      sock.onopen = sock.onmessage = sock.onerror = sock.onclose = null;
      try { sock.close(); } catch { /* gone */ }
    }
    ws = dialing = null;
    // They had left, so they may have been carried out (bus.js failPending).
    for (const c of pending.values()) { clearTimeout(c.limit); c.reject(Object.assign(new Error('offline'), { sent: true })); }
    pending.clear();
    if (!m.connected) return;
    m.connected = m.sendsOnce = false;
    m.lastSeen = heard;
    remember({ lastSeen: heard });
    changed();
  }
  function again() {
    drop();
    if (!running || m.unpaired || m.stopped || hidden()) return;
    timer = setTimeout(dial, backoff);
    backoff = Math.min(backoff * 2, RETRY_MAX_MS);
  }
  async function dial() {
    if (!running || m.unpaired || m.stopped || hidden()) return;
    drop();
    const mine = turn;
    dialledAt = Date.now(); proving = true;
    let said;
    try { said = await proof(rec, 'bus'); }
    catch (e) {
      if (mine !== turn) return;
      if (e.status !== 401) { again(); return; }
      drop();
      m.unpaired = true;
      changed();
      return;
    }
    if (mine !== turn) return;
    proving = false;
    const query = new URLSearchParams({ rows: 'fleet', ...(canInflate ? { z: 'deflate' } : {}), device: rec.device, ...said });
    const sock = dialing = new WebSocket(`${rec.url.replace(/^http/, 'ws')}/bus?${query}`);
    sock.binaryType = 'arraybuffer';
    timer = setTimeout(again, OPEN_MS);
    sock.onopen = () => { ws = sock; dialing = null; heard = Date.now(); sock.send(JSON.stringify({ op: 'subscribe', topics: TOPICS })); };
    sock.onmessage = (ev) => arrived(sock, ev.data);
    sock.onclose = (ev) => {
      if (ev.code === 4001) { m.stopped = true; remember({ stopped: true }); drop(); changed(); return; }
      again();
    };
  }
  /** A deflated frame inflates apart; what comes behind it waits its turn. */
  function arrived(sock, data) {
    heard = Date.now();
    clearTimeout(probing); probing = null;
    if (typeof data === 'string' && !waiting) { received(data); return; }
    waiting++;
    queue = queue.then(async () => {
      try {
        const text = typeof data === 'string' ? data : await inflate(data);
        if (ws === sock) received(text);
      } catch (e) {
        console.error('[machine] frame', e);
        if (ws === sock) again();
      } finally { waiting--; }
    });
  }
  function received(text) {
    let f;
    try { f = JSON.parse(text); } catch { return; }
    const c = pending.get(f.id);
    if (f.op === 'hello') {
      // Connected once it has said what this phone may do.
      clearTimeout(timer); timer = null;
      backoff = 1000;
      m.scope = { name: f.scope || '', methods: Array.isArray(f.methods) ? f.methods : [], fullAccess: f.spawnFullAccess === true };
      m.sendsOnce = f.sendsOnce === true;
      m.sleeps = f.sleepsWhenIdle === true;
      m.connected = true;
      m.opens++;
      if (rec.scope !== m.scope.name) remember({ scope: m.scope.name });
      active(true);
      changed();
      emit('other-open', m);
    } else if (f.op === 'event' && f.event) {
      const at = (hub) => (hub ? `${m.key}:${hub}` : m.key), { data, hub } = f.event;
      const peer = String(f.event.type).startsWith('hub.peer.') && data && data.peer;
      emit('event', { ...f.event, hub: at(hub), ...(peer ? { data: { ...data, peer: at(peer) } } : {}) });
    } else if (c && (f.op === 'result' || f.op === 'error')) {
      pending.delete(f.id);
      clearTimeout(c.limit);
      if (f.op === 'result') c.resolve(f.result);
      else c.reject(Object.assign(new Error(f.error || 'error'), f.code ? { code: f.code } : {}));
    }
  }
  /** Is the socket still there? It answers a subscribe in one round trip. */
  function probe() {
    if (!m.connected || probing) return;
    ws.send(JSON.stringify({ op: 'subscribe', topics: TOPICS }));
    probing = setTimeout(() => { probing = null; backoff = 1000; dial(); }, PROBE_MS);
  }
  function wake() {
    if (m.connected) { if (Date.now() - heard >= FRESH_MS) probe(); return; }
    // These come in bursts, and one dial at a time is enough.
    if ((proving || dialing) && Date.now() - dialledAt < 1000) return;
    backoff = 1000;
    dial();
  }
  function retry() {
    if (m.stopped) { m.stopped = false; remember({ stopped: false }); }
    m.unpaired = false;
    backoff = 1000;
    dial();
    changed();
  }
  function tick() {
    if (!m.connected) { if (!timer && !dialing && !proving) dial(); return; }
    if (Date.now() - heard > STALE_MS) probe();
    emit('other-reconcile', m);
  }
  /** A person is here: a machine that sleeps when idle counts them. */
  function active(force) {
    if (!m.connected || (!force && Date.now() - told < 30000)) return;
    told = Date.now();
    ws.send(JSON.stringify({ op: 'activity' }));
  }
  m.active = active;
  /** For good: what is kept is another's to write now. */
  m.end = () => { over = true; drop(); };
  return m;
}

// ── all of them ───────────────────────────────────────────────────────────
const each = (fn) => { for (const m of machines.values()) fn(m); };
let read = null;
/** Resolves once the machines kept here are known. */
export const known = () => (read ||= readKept());
const readKept = () => (typeof indexedDB === 'undefined' ? Promise.resolve() : stored('readonly', (s) => s.getAll()).then((list) => {
  for (const rec of list || []) machines.set('@' + rec.id, connection(rec));
  nameAll();
  each((m) => emit('other', m));
}).catch((e) => console.error('[machines]', e)));
/** Connect to every machine this phone is paired with; until `stop`. */
export async function start() {
  running = true;
  await known();
  if (running) each((m) => m.wake());
}
/** Let go of all of them, as long as this page's own machine does not know
 *  the phone. They stay paired. */
export function stop() { running = false; each((m) => m.drop()); }

let detach = null;
function wakeAll() {
  clearTimeout(detach); detach = null;
  if (!running) return;
  if (!hidden()) { each((m) => m.wake()); return; }
  // An open socket keeps a machine that sleeps when idle awake.
  detach = setTimeout(() => each((m) => { if (m.sleeps) m.drop(); }), DETACH_MS);
}
document.addEventListener('visibilitychange', wakeAll);
for (const type of ['online', 'focus', 'pageshow']) window.addEventListener(type, wakeAll);
setInterval(() => { if (running && !hidden()) each((m) => m.tick()); }, 25000);
for (const type of ['pointerdown', 'keydown']) {
  document.addEventListener(type, (e) => { if (e.isTrusted) each((m) => m.active()); }, { capture: true, passive: true });
}

/** Why this page cannot use another machine, or ''. */
export function unavailable() {
  if (!window.isSecureContext || !(globalThis.crypto && crypto.subtle)) {
    return 'Other machines need this page over HTTPS. Turn on Tailscale HTTPS on your computer (Settings → Remote) and pair this phone from that address.';
  }
  return typeof indexedDB === 'undefined' ? 'This browser keeps nothing for this page, so it cannot stay paired with another machine.' : '';
}
/** Pair with the machine a pasted link names. Resolves to an error or ''. */
export async function add(text) {
  const no = unavailable();
  if (no) return no;
  let url, code;
  await known();
  try { url = new URL(String(text || '').trim()); code = new URLSearchParams(url.hash.slice(1)).get('pair'); } catch { /* said below */ }
  if (!url || !/^https?:$/.test(url.protocol)) return 'Paste the whole pairing link, with the address of the machine.';
  if (url.origin === location.origin) return 'That is the machine this page comes from. It is paired already.';
  if (!code) return 'That link has no pairing code. Create a new pairing link on that machine.';
  if (url.protocol !== 'https:') {
    return 'That machine’s link is not HTTPS, and this page can only reach it over HTTPS. Turn on Tailscale HTTPS there and create the link again.';
  }
  try {
    const pair = await crypto.subtle.generateKey({ name: 'ECDSA', namedCurve: 'P-256' }, false, ['sign']);
    const key = b64(await crypto.subtle.exportKey('raw', pair.publicKey));
    const said = await ask(url.origin, '/auth/device', { code, key });
    // Paired again: the machine keeps its place, and drops the old key.
    const held = [...machines.values()].find((m) => m.url === url.origin), old = held && held.record();
    const id = old ? old.id : [...crypto.getRandomValues(new Uint8Array(4))].map((x) => x.toString(16).padStart(2, '0')).join('');
    const rec = { id, url: url.origin, device: said.id, key: pair.privateKey, scope: said.scope || '', lastSeen: 0, ...(old && old.push === false ? { push: false } : {}) };
    try { await keep(rec); }
    catch { await forget(rec).catch(() => {}); return 'This browser could not keep the pairing, so nothing was paired.'; }
    if (held) { held.end(); forget(old).catch(() => { /* it ends by itself, unused */ }); }
    const m = connection(rec);
    machines.set(m.key, m);
    nameAll();
    emit('other', m);
    m.dial();
    // Asked for, not needed: a browser short of space may clear the rest.
    if (navigator.storage && navigator.storage.persist) navigator.storage.persist().catch(() => {});
    return '';
  } catch (e) { return errText(e); }
}
const forget = async (rec) => ask(rec.url, '/auth/device/forget', { id: rec.device, ...(await proof(rec, 'forget')) });
/** Forget a machine: its key here, and this phone there. Resolves to '' or
 *  what is left to do. */
export async function remove(key) {
  const m = machines.get(key);
  if (!m) return '';
  const rec = m.record(), known = !m.unpaired;
  let left = '';
  if (known) await forget(rec).catch((e) => { if (e.status !== 401) left = `Removed from this phone. ${m.name} could not be told: it lists this phone under Settings → Remote → Paired devices until you revoke it there.`; });
  m.end();
  machines.delete(key);
  await stored('readwrite', (s) => s.delete(rec.id)).catch(() => {});
  nameAll();
  emit('other', m);
  return left;
}
/** What the machine's line says: [words, tone]. */
export const stateOf = (m) => (m.connected ? ['Connected', 'success'] : m.unpaired ? ['No longer paired', 'warning'] : m.stopped ? ['Stopped', 'muted'] : ['Not answering', 'warning']);
