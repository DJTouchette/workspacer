// The hub bus connection: token, socket, calls, reconnect, wake and the
// machine-stop pause. The protocol and the machine-power half are /m's
// (mobile.html "transport" and "connection"); the reconnect is this client's.
//
// Nothing here renders. Views subscribe with `on(type, fn)`:
//   'state'        connected flipped (bus.connected)
//   'open'         a socket opened (seed now; scope is not known yet)
//   'hello'        the bus said what this token may do (bus.scope)
//   'event'        a published event envelope {type, data, hub?}
//   'unauthorized' this browser is not (or no longer) paired
//   'paused'       a machine stop was requested; reconnect is paused
//   'waking'       a sleep-on-idle host is (probably) cold-starting
//
// That is the machine that served this page. Others the phone is paired with
// have a connection of their own (machines.js) and are reached from here too:
// `call('hub:@<id>/<method>')`, `can(method, session)`, `linkFor(session)`.
import { errText } from './util.js';

const listeners = new Map();
export function on(type, fn) {
  if (!listeners.has(type)) listeners.set(type, new Set());
  listeners.get(type).add(fn);
  return () => listeners.get(type).delete(fn);
}
export function emit(type, arg) {
  for (const fn of listeners.get(type) || []) {
    try { fn(arg); } catch (e) { console.error('[bus]', type, e); }
  }
}

const qs = new URLSearchParams(location.search);
const busURL = `${location.protocol === 'https:' ? 'wss:' : 'ws:'}//${location.host}/bus`;
// What the hub may send smaller (server/wire.rs; an older hub ignores both and
// sends plain text): row events in the shape the fleet list has, and larger
// frames deflated, where this browser can inflate them.
export const canInflate = (() => { try { return !!new DecompressionStream('deflate-raw'); } catch { return false; } })();
const dialURL = `${busURL}?rows=fleet${canInflate ? '&z=deflate' : ''}`;

// ── pairing ───────────────────────────────────────────────────────────────
// This phone's credential is a hub device session in an HttpOnly,
// SameSite=Strict cookie that no script can read; the bus handshake carries
// it (shared with /m: the same origin, the same cookie). A pairing link
// brings a one-time code in the fragment (#pair=); an old link or an older
// copy of these pages a long-lived token (#token=, ?token=, localStorage).
// Each is traded ONCE at POST /auth/pair, after it has been wiped from the
// address bar, history and storage, before the router reads the hash.
const PAIR_CODE = /^[A-Za-z0-9_-]{24}$/;
const arrivedWith = (() => {
  const fragment = new URLSearchParams((location.hash || '').replace(/^#/, ''));
  const inFragment = fragment.has('pair') || fragment.has('token');
  const stored = localStorage.getItem('hubToken');
  // A token an older copy of these pages kept in storage stays there until
  // the hub has answered for it (see authenticate).
  const found = fragment.get('pair') ? { code: fragment.get('pair') }
    : fragment.get('token') ? { token: fragment.get('token') }
    : qs.get('token') ? { token: qs.get('token') }
    : stored ? { token: stored, stored: true } : null;
  if (inFragment || qs.has('token')) {
    qs.delete('token');
    const rest = qs.toString();
    history.replaceState(null, '', location.pathname + (rest ? '?' + rest : '') + (inFragment ? '' : location.hash));
  }
  return found;
})();
/** A pasted pairing link, bare code, or (old) token; null if none. */
export function credentialFrom(text) {
  text = (text || '').trim();
  if (!text) return null;
  if (/^https?:\/\//i.test(text)) {
    try {
      const url = new URL(text);
      const fragment = new URLSearchParams(url.hash.replace(/^#/, ''));
      const query = new URLSearchParams(url.search);
      if (fragment.get('pair')) return { code: fragment.get('pair') };
      if (fragment.get('token')) return { token: fragment.get('token') };
      if (query.get('token')) return { token: query.get('token') };
    } catch { /* not a URL after all */ }
    return null;
  }
  return PAIR_CODE.test(text) ? { code: text } : { token: text };
}
async function pairDevice(credential) {
  const init = { method: 'POST', credentials: 'same-origin', cache: 'no-store', headers: { 'content-type': 'application/json' } };
  if (credential.code) init.body = JSON.stringify({ code: credential.code });
  else { init.headers.authorization = 'Bearer ' + credential.token; init.body = '{}'; }
  const fail = (message, status) => Object.assign(new Error(message), { status });
  let response;
  try { response = await fetch('/auth/pair', init); }
  catch { throw fail('Workspacer is not reachable; try again', 0); }
  if (response.status === 429) throw fail(`Too many failed attempts; try again in ${response.headers.get('retry-after') || 60}s`, 429);
  if (!response.ok) throw fail((await response.text()) || 'Pairing failed', response.status);
  return response.json();
}
/** Is this browser paired? true / false, or null when the hub is unreachable
 *  or cannot tell (its store is briefly unavailable). */
async function pairedNow() {
  try {
    const response = await fetch('/auth/pair', { credentials: 'same-origin', cache: 'no-store' });
    if (!response.ok) return null;
    const state = await response.json();
    return !!(state.paired || state.open);
  } catch { return null; }
}
function signedOut() {
  stopDialing();
  dropSocket();
  bus.token = '';
  bus.scope = { name: '', methods: [], fullAccess: false };
  emit('unauthorized');
}
/** Sign this browser out: the hub revokes its session and clears the cookie
 *  this page cannot read, then the pairing screen shows. Resolves to '' or
 *  why it did not happen; then the phone is still signed in. */
export async function signOut() {
  let response;
  try { response = await fetch('/auth/pair', { method: 'DELETE', credentials: 'same-origin', cache: 'no-store' }); }
  catch { return 'Workspacer is not reachable; try again'; }
  if (response.status === 405) return 'This hub is too old to do that from here. Revoke this phone in Settings → Remote on your computer.';
  if (!response.ok) return (await response.text().catch(() => '')) || 'The hub refused; try again';
  if ((await response.json().catch(() => ({}))).open) return 'This hub asks nobody to pair, so there is nothing to forget.';
  localStorage.removeItem('hubToken');
  signedOut();
  return '';
}
/** At start: redeem what the page arrived with, else ask whether this browser
 *  is paired. Unreachable counts as paired, so an offline start keeps trying. */
export async function authenticate() {
  if (arrivedWith) {
    try {
      await pairDevice(arrivedWith);
      if (arrivedWith.stored) localStorage.removeItem('hubToken');
      bus.token = 'session';
      return null;
    } catch (e) {
      // Forget an old stored token only once the hub has refused it.
      if (arrivedWith.stored && e.status === 401) localStorage.removeItem('hubToken');
      if (await pairedNow() === false) { bus.token = ''; return arrivedWith.stored ? null : errText(e); }
      return null;
    }
  }
  bus.token = (await pairedNow()) === false ? '' : 'session';
  return null;
}
/** Start: connect, and find out whether this browser is paired. With nothing
 *  to redeem both go out together, so a paired phone does not wait a round
 *  trip for an answer the handshake gives anyway. Resolves like
 *  `authenticate`. */
export async function start() {
  const dialled = !arrivedWith;
  if (dialled) connect();
  const error = await authenticate();
  if (!bus.token) { if (dialled) signedOut(); } else if (!dialled) connect();
  return error;
}
/** The gate: pair with a pasted link or code, then connect. Resolves to an
 *  error message, or '' once paired. */
export async function pairWith(text) {
  const credential = credentialFrom(text);
  if (!credential) return 'That is not a pairing link or code';
  try { await pairDevice(credential); } catch (e) { return errText(e); }
  bus.token = 'session';
  connect();
  return '';
}

/** Shared with /m on purpose: the same origin, the same device session. */
export const bus = {
  /** Not a credential: 'session' while this browser is (taken as) paired. */
  token: 'session',
  connected: false,
  /** What the hello frame said this token may do. Empty = not known yet. */
  scope: { name: '', methods: [], fullAccess: false },
  /** A machine stop was requested; nothing reconnects until Wake. */
  machinePaused: false,
  machineCanStop: false,
  machinePower: null,
  machineWakeURL: '',
  /** The hub runs in server mode: it sleeps when nobody is attached, so
   *  this page detaches when backgrounded and reads a failed dial as a
   *  cold start ("waking"), not an outage. From the bus hello. */
  sleepsWhenIdle: false,
  /** The hub delivers a message sent twice under one id once. From the hello. */
  sendsOnce: false,
  /** Dialling a sleep-on-idle host that has not answered yet. */
  waking: false,
  /** Nothing has answered for AWAY_MS of trying. */
  away: false,
};

/** The disconnected state, in words. */
export const offlineLabel = () => (bus.waking ? 'Waking remote host…' : bus.away ? 'Not answering' : 'Reconnecting…');
/** Why nothing answers, once that has lasted a while (`bus.away`); '' before. */
export function awayText(name = 'Your computer') {
  if (bus.connected || !bus.away) return '';
  if (navigator.onLine === false) return 'This phone is offline.';
  const at = lastHeard && new Date(lastHeard);
  const time = at && at.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
  const day = at && at.toDateString() !== new Date().toDateString() ? at.toLocaleDateString([], { month: 'short', day: 'numeric' }) + ', ' : '';
  return `${at ? `${name} hasn’t answered since ${day}${time}.` : `${name} isn’t answering.`} It may be asleep, or Workspacer may be closed.`;
}

/** May this token call `method`? Permissive before hello (older hubs send no
 *  method list); the bus enforces the real boundary either way. */
export const can = (method, at) => {
  const { methods } = linkFor(at).scope;
  return !methods.length || methods.some((p) => p === '*' || p === method || (p.endsWith('.*') && method.startsWith(p.slice(0, -1))));
};
export const isOperator = (at) => ['', 'operator'].includes(linkFor(at).scope.name);

// ── other machines this phone is paired with (machines.js) ────────────────
// To the rest of the page such a machine is a linked one whose name is a key,
// "@<id>", and what is linked to it is "@<id>:<name>". `at`, here and in
// `can`: a session, or that name; anything else is this page's own machine.
/** key -> its connection: {key, name, connected, scope, sendsOnce, opens, call}. */
export const machines = new Map();
const NOBODY = { connected: false, scope: { name: 'none', methods: ['-'], fullAccess: false }, sendsOnce: false, opens: 0, call: () => Promise.reject(new Error('offline')) };
const KEY = /^(@[0-9a-f]{8})(?::(.+))?$/;
/** The key of the machine that answers for `at`, '' for this page's own. */
export const machineKey = (at) => (KEY.exec(typeof at === 'string' ? at : (at && at.hub) || '') || [])[1] || '';
export const linkFor = (at) => { const key = machineKey(at); return key ? machines.get(key) || NOBODY : bus; };
/** `method` as asked of the machine that answers for `at` itself. */
export const ownMethod = (at, method) => { const key = machineKey(at); return key ? `hub:${key}/${method}` : method; };
/** What people call the machine a session's `hub` names. */
export function machineName(hub) {
  const [, key, linked] = KEY.exec(hub || '') || [];
  return !key ? hub || '' : linked || (machines.get(key) || {}).name || 'another machine';
}
const AWAY = /^hub:(@[0-9a-f]{8})(?::([^/]+))?\/(.+)$/;

// ── machine power (a node that was asked to stop) ────────────────────────
const machinePauseKey = 'wks.machine.paused:' + busURL;
const machineWakeKey = 'wks.machine.wake:' + busURL;
function safeWakeURL(raw) {
  try {
    const u = new URL(raw);
    return u.protocol === 'https:' && !u.username && !u.password && !u.search && !u.hash ? u.href : '';
  } catch { return ''; }
}
bus.machinePaused = localStorage.getItem(machinePauseKey) === '1';
const sleepsKey = 'wks.sleepsWhenIdle:' + busURL;
bus.sleepsWhenIdle = localStorage.getItem(sleepsKey) === '1';
bus.machineWakeURL = safeWakeURL(localStorage.getItem(machineWakeKey));

// ── socket ────────────────────────────────────────────────────────────────
// Reopening the app on a phone is the case this is shaped around. The socket
// the page went to sleep with may be fine or may be a zombie, and a fresh
// handshake over a tailnet that is still waking can stall for seconds. So:
//   - a quiet socket is PROBED (one frame, one round trip) while a spare
//     handshake is dialled beside it; whichever answers first is the socket.
//   - a handshake that has not opened within its budget is ABORTED and a
//     fresh one dialled. Browsers let only one WebSocket per host sit in the
//     connecting state (RFC 6455 4.1; Chrome and Firefox queue the rest), so
//     a handshake whose SYN went out before the tunnel was up, and is now in
//     the OS's exponential SYN retry, blocks every newer one until it is
//     closed. Dialling more beside it only queues them behind it.
//   - calls on a socket that is gone fail now, not at their 15s timeout.
let ws = null, callSeq = 0, backoff = 500, reconnectTimer = null, reconcileTimer = null;
let lastActivity = 0, lastInteractionSent = 0, lastDialAt = 0, probeTimer = null, attempt = 0;
const pending = new Map();
/** Handshakes in flight: socket -> the timer that gives up on it. */
const dialing = new Map();
/** No frame for this long while visible: the socket needs proving. */
const STALE_MS = 30000;
/** Back in the foreground: a socket this recently heard from is taken as live. */
const FRESH_MS = 4000;
/** A live hub acknowledges a subscribe in one round trip. */
const PROBE_MS = 2500;
/** How long each handshake since the last open gets before it is taken as
 *  stalled and replaced. A live tailnet opens in well under a second, even
 *  relayed; the budget grows so a genuinely slow link still gets a long try. */
const STALL_MS = [3000, 5000, 8000, 12000, 20000];
const TOPICS = ['sessions.snapshot', 'workflow.*', 'hub.peer.*', 'node.state_changed', 'sessionArchive.changed', 'sessionOpen.changed',
  'sessionTriage.changed', 'sidebar.changed', 'sessionRead.changed', 'lookout.changed', 'config.changed', 'tickets.proposalsChanged', 'launch.progress', 'jobs.changed'];
const isOpen = (sock) => !!sock && sock.readyState === WebSocket.OPEN;

/** How long a `sessions.sendMessage` is waited for. The user's message to
 *  the assistant may first start its fresh conversation (a launch: the hub
 *  allows the method 420 s); given up on sooner, the message still goes
 *  out but the phone never learns where. Every other send is answered
 *  well within the usual budget. */
export const SEND_ANSWER_MS = 425000;
/** How long a `launch.spawn` is waited for: a new worktree's setup commands
 *  run before it answers, and the hub allows it 360 s. */
export const SPAWN_ANSWER_MS = 365000;

/** What reads or changes a folder on the machine a session runs on. */
const FILES = /^hub:([^/]+)\/(git\.|fs\.|search\.|sessions\.(checkpoints|turnDiff)$)/;
/** A linked machine goes by what its link may do there, whatever this phone may
 *  do here. The hub's own words name a command line and the wrong side. */
function linkRefused(method, e) {
  const [, hub] = FILES.exec(method) || [], text = String((e && e.message) || '');
  const [, key, linked] = KEY.exec(hub || '') || [];
  if (key && !linked) return e;   // no link: this phone's own access there
  // One of the hub in between names the method as it was sent there.
  if (!hub || !text.includes('not authorized: method "') || text.includes('method "hub:')) return e;
  const name = machineName(hub);
  return Object.assign(new Error(`The link to ${name} does not reach its files. Link it again with a token that has Full control there, or pair this phone with it in Settings → Machines.`), { refused: true });
}
export function call(method, params, timeoutMs) {
  const asked = ask(method, params, timeoutMs);
  return FILES.test(method) ? asked.catch((e) => { throw linkRefused(method, e); }) : asked;
}
function ask(method, params, timeoutMs) {
  const [, key, linked, bare] = AWAY.exec(method) || [];
  if (key) return (machines.get(key) || NOBODY).call(linked ? `hub:${linked}/${bare}` : bare, params, timeoutMs);
  return new Promise((resolve, reject) => {
    if (bus.machinePaused || !isOpen(ws)) return reject(new Error('offline'));
    const sock = ws, sentAt = Date.now(), key = sock.first && readKey(method, params || {});
    const ahead = key ? sock.first.reads.get(key) : undefined;
    const id = ahead || 'c' + (++callSeq);
    pending.set(id, { resolve, reject, sock });
    const text = JSON.stringify({ op: 'call', id, method, params: params || {} });
    if (ahead) {
      sock.first.reads.delete(key);
      if (sock.first.taken === null) sock.first.asked.push(text);
    } else sock.send(text);
    setTimeout(() => {
      if (!pending.has(id)) return;
      pending.delete(id);
      reject(new Error('timeout'));
      // Not one frame since this was sent: doubt the socket, not the method.
      if (ws === sock && lastActivity < sentAt) verify();
    }, timeoutMs || 15000);
  });
}
/** Replies to these can no longer arrive: say so now. `sent`: the request had
 *  left, so the hub may still have carried it out. */
function failPending(sock) {
  for (const [id, c] of pending) {
    if (c.sock === sock) { pending.delete(id); c.reject(Object.assign(new Error('offline'), { sent: true })); }
  }
}

function killSocket(sock) {
  if (!sock) return;
  sock.onopen = sock.onmessage = sock.onerror = sock.onclose = null;
  // Mid-handshake too: the browser logs it as a failed connection, but a
  // handshake left to finish on its own holds the host's one connecting slot
  // (see the socket notes above) for as long as the OS keeps retrying it.
  try { sock.close(); } catch { /* gone */ }
}
function setConnected(on) {
  if (bus.connected === on) return;
  bus.connected = on;
  if (on) bus.sendsOnce = false;   // until this hub's hello
  if (on) { clearTimeout(awayTimer); awayTimer = null; bus.away = false; } else { rememberHeard(); lookAway(); }
  emit('state', on);
}
// ── a computer that does not answer ───────────────────────────────────────
// "Reconnecting…" is the truth for a few seconds. After that the likely cause
// is worth more than the attempt: the computer sleeps, or the app is closed.
// Only time spent trying counts, never what the phone itself slept through.
const AWAY_MS = 20000, heardKey = 'wks.lastHeard:' + busURL;
let awayTimer = null, lastHeard = Number(localStorage.getItem(heardKey)) || 0;
function rememberHeard() {
  if (lastActivity <= lastHeard) return;
  lastHeard = lastActivity;
  try { localStorage.setItem(heardKey, String(lastHeard)); } catch { /* storage full or refused */ }
}
function lookAway() {
  clearTimeout(awayTimer); awayTimer = null;
  if (bus.connected || bus.away || !bus.token || bus.machinePaused || document.visibilityState === 'hidden') return;
  awayTimer = setTimeout(() => {
    awayTimer = null;
    if (bus.connected) return;
    if (bus.waking) { lookAway(); return; }
    bus.away = true;
    emit('state', false);
  }, AWAY_MS);
}
document.addEventListener('visibilitychange', () => { if (bus.connected) rememberHeard(); lookAway(); });
function stopDialing() {
  for (const [sock, timer] of dialing) { clearTimeout(timer); killSocket(sock); }
  dialing.clear();
}
function dropSocket() {
  clearTimeout(probeTimer); probeTimer = null;
  const old = ws;
  ws = null;
  killSocket(old);
  if (old) failPending(old);
  setConnected(false);
}


// ── sleep-on-idle hosts ──────────────────────────────────────────────────
// A server-mode hub sleeps once nothing is attached, and the platform's
// first answers while it cold-starts are failures (502). So: a failed dial
// to such a hub reads "Waking remote host…" for up to WAKE_MS while the
// ordinary backoff keeps dialling; and a page hidden for DETACH_MS closes
// its socket, since every reply on an open socket keeps the host awake.
const WAKE_MS = 90000, DETACH_MS = 30000;
let wakingSince = 0, detachTimer = null, detached = false;
function setWaking(on) {
  if (on && !bus.sleepsWhenIdle) on = false;
  if (on && !wakingSince) wakingSince = Date.now();
  if (!on) wakingSince = 0;
  const now = on && Date.now() - wakingSince < WAKE_MS;
  if (bus.waking === now) return;
  bus.waking = now;
  emit('waking', now);
  emit('state', bus.connected);
}
/** The hello says whether this hub sleeps; remembered for the next cold
 *  start, when there is no hello to ask. */
function learnSleepMode(sleeps) {
  bus.sleepsWhenIdle = sleeps === true;
  if (bus.sleepsWhenIdle) localStorage.setItem(sleepsKey, '1'); else localStorage.removeItem(sleepsKey);
}
function detach() {
  detachTimer = null;
  if (document.visibilityState !== 'hidden' || !bus.sleepsWhenIdle) return;
  detached = true;
  clearTimeout(reconnectTimer); reconnectTimer = null;
  clearInterval(reconcileTimer); reconcileTimer = null;
  stopDialing();
  dropSocket();
}
document.addEventListener('visibilitychange', () => {
  clearTimeout(detachTimer); detachTimer = null;
  if (document.visibilityState === 'hidden' && bus.sleepsWhenIdle) detachTimer = setTimeout(detach, DETACH_MS);
});

/** Start over: drop the socket and every handshake, then dial. */
export function connect() {
  if (bus.machinePaused) return;
  if (!bus.token) { setConnected(false); emit('state', false); return; }
  if (!bus.connected && !awayTimer) lookAway();
  stopDialing();
  dropSocket();
  backoff = 500; attempt = 0;
  startDial();
}

// ── first reads ───────────────────────────────────────────────────────────
// What the page asks as soon as a socket opens is known before it is dialled,
// so it travels in the dial URL (`first`, server.rs `first_frames`) and the
// answers come back with the handshake: one round trip less on every open,
// which over a relayed tailnet is the longest part of it. A caller notices
// nothing: `call` hands it the reply already on its way. The hub says first
// which of them it took; one that does not know them (older) says hello
// first, and what was asked meanwhile is then sent as ordinary calls.
let firstReads = () => [];
/** `fn` returns the [method, params] pairs asked on every open. */
export const setFirstReads = (fn) => { firstReads = fn; };
const FIRST_MAX = 3000; // a request line far longer may be refused on the way
let firstSeq = 0;
// The hashes a fleet read vouches with are not sent ahead (they would be most
// of the URL): asked without them, the hub sends every slim row.
const readKey = (method, { known, ...rest } = {}) => method + JSON.stringify(rest);
/** `sock.first`: {taken: null until the hub has spoken, reads: key -> id,
 *  asked: frames claimed while that is unknown}. */
function dialWith() {
  const reads = new Map(), frames = [];
  for (const [method, params] of firstReads()) {
    const id = 'f' + (++firstSeq);
    reads.set(readKey(method, params), id);
    frames.push({ op: 'call', id, method, params });
  }
  // Subscribed before the reads, so nothing that moves after them is missed.
  frames.unshift({ op: 'subscribe', topics: TOPICS });
  const url = dialURL + '&first=' + encodeURIComponent(JSON.stringify(frames));
  if (!reads.size || url.length > FIRST_MAX) return { url: dialURL, first: null };
  return { url, first: { taken: null, reads, asked: [] } };
}
/** The first frame of a socket settles whether its first reads were taken. */
function settleFirst(sock, took) {
  const first = sock.first;
  if (!first || first.taken !== null) return;
  first.taken = took;
  if (!took) { first.reads.clear(); for (const text of first.asked) sock.send(text); }
  first.asked = [];
}

function dial() {
  let sock;
  // A spare dialled beside a live socket is usually let go: it asks nothing.
  const { url, first } = isOpen(ws) ? { url: dialURL, first: null } : dialWith();
  try { sock = new WebSocket(url); } catch { return false; }
  sock.first = first;
  sock.binaryType = 'arraybuffer';
  lastDialAt = Date.now();
  const budget = STALL_MS[Math.min(attempt++, STALL_MS.length - 1)];
  dialing.set(sock, setTimeout(() => stalled(sock), budget));
  sock.onopen = () => adopt(sock);
  sock.onmessage = (ev) => { if (ws === sock) arrived(sock, ev.data); };
  sock.onclose = (ev) => closed(sock, ev);
  sock.onerror = () => { try { sock.close(); } catch { /* gone */ } };
  return true;
}
/** Dial one handshake, unless one is already in flight. */
function startDial() {
  if (bus.machinePaused || !bus.token || dialing.size || detached) return;
  if (reconnectTimer) { clearTimeout(reconnectTimer); reconnectTimer = null; }
  if (!dial()) scheduleReconnect();
}
/** Not open within its budget: abort it, freeing the host's connecting slot,
 *  and dial a fresh one now. A path that has just come back answers the new
 *  SYN at once instead of at the old one's next retry. */
function stalled(sock) {
  if (!dialing.has(sock)) return;
  dialing.delete(sock);
  killSocket(sock);
  if (bus.machinePaused || dialing.size) return;
  if (!dial()) scheduleReconnect();
}
/** A handshake failed: the hub (or the path to it) answered no. Back off.
 *  An expired or revoked session is refused here too, and a browser reports
 *  that like a network failure: every few misses, ask the hub. */
let misses = 0;
function lost(sock) {
  clearTimeout(dialing.get(sock));
  dialing.delete(sock);
  killSocket(sock);
  setWaking(true);
  if (++misses % 3 === 0) pairedNow().then((paired) => { if (paired === false && bus.token) signedOut(); });
  if (dialing.size) return;
  if (!ws) scheduleReconnect();
}
/** The first handshake to open is the socket; the rest are let go. */
function adopt(sock) {
  clearTimeout(dialing.get(sock));
  dialing.delete(sock);
  stopDialing();
  clearTimeout(probeTimer); probeTimer = null;
  const old = ws;
  ws = sock;
  if (old) { killSocket(old); failPending(old); }
  backoff = 500; attempt = 0; misses = 0; lastActivity = Date.now();
  setWaking(false);
  setConnected(true);
  reportInteraction(true);
  sock.send(JSON.stringify({ op: 'subscribe', topics: TOPICS }));
  emit('open');
  // Reconcile every 25s so missed events self-heal. Its replies are also the
  // heartbeat: a visible page that heard nothing since the last one has a
  // socket worth proving.
  clearInterval(reconcileTimer);
  reconcileTimer = setInterval(() => {
    if (document.visibilityState !== 'visible' || !isOpen(ws)) return;
    rememberHeard();
    if (Date.now() - lastActivity > STALE_MS) verify(true);
    emit('reconcile');
  }, 25000);
}
/** A deflated frame inflates asynchronously; frames behind it wait their
 *  turn, so they are handled in the order the hub sent them. */
let inflating = Promise.resolve(), waiting = 0;
function arrived(sock, data) {
  lastActivity = Date.now();
  if (typeof data === 'string' && !waiting) { received(data); return; }
  waiting++;
  inflating = inflating.then(async () => {
    try {
      const text = typeof data === 'string' ? data : await inflate(data);
      if (ws === sock) received(text);
    } catch (e) {
      // A frame that cannot be read is a hole in the stream: start over.
      console.error('[bus] frame', e);
      if (ws === sock) { dropSocket(); startDial(); }
    } finally { waiting--; }
  });
}
export const inflate = (bytes) =>
  new Response(new Blob([bytes]).stream().pipeThrough(new DecompressionStream('deflate-raw'))).text();
function received(text) {
  // Any frame proves the socket: the spare handshakes are not needed.
  if (probeTimer) { clearTimeout(probeTimer); probeTimer = null; stopDialing(); }
  let f;
  try { f = JSON.parse(text); } catch { return; }
  settleFirst(ws, f.op === 'first');
  if (f.op === 'hello') {
    bus.scope = { name: f.scope || '', methods: Array.isArray(f.methods) ? f.methods : [], fullAccess: f.spawnFullAccess === true };
    learnSleepMode(f.sleepsWhenIdle);
    bus.sendsOnce = f.sendsOnce === true;
    emit('hello', bus.scope);
    // Whoever wanted a first read has claimed it by now: a later call of the
    // same shape is a new question.
    ws.first = null;
    discoverMachine();
  } else if (f.op === 'result') {
    const c = pending.get(f.id);
    if (c) { pending.delete(f.id); c.resolve(f.result); }
  } else if (f.op === 'error' && f.id) {
    const c = pending.get(f.id);
    if (c) { pending.delete(f.id); c.reject(Object.assign(new Error(f.error || 'error'), f.code ? { code: f.code } : {})); }
  } else if (f.op === 'event' && f.event) {
    emit('event', f.event);
  }
}
function closed(sock, ev) {
  if (ev.code === 4001) { pauseForMachineStop(); return; }
  if (ev.code === 1008 || ev.code === 4401) { signedOut(); return; }
  if (dialing.has(sock)) return lost(sock);
  if (ws !== sock) return;
  dropSocket();
  if (!dialing.size) scheduleReconnect();
}

function scheduleReconnect() {
  if (bus.machinePaused || reconnectTimer || dialing.size || detached) return;
  reconnectTimer = setTimeout(() => { reconnectTimer = null; startDial(); }, backoff);
  backoff = Math.min(backoff * 2, 5000);
}

/** Retry now rather than waiting out the backoff (a tap on "Reconnecting"). */
export function reconnectNow() { connect(); }

/** Is the socket still there? Ask it (a subscribe is acknowledged, and asking
 *  again changes nothing) and dial a spare beside it, so a zombie costs no
 *  more than the handshake that replaces it and a live one costs a round trip.
 *  `lazy` (a quiet spell while in the foreground, not a wake): dial only if
 *  the probe goes unanswered, so a live socket costs one small frame and no
 *  handshake. */
function verify(lazy = false) {
  if (bus.machinePaused || !bus.token || probeTimer) return;
  if (!isOpen(ws)) { dropSocket(); startDial(); return; }
  const sock = ws;
  try { sock.send(JSON.stringify({ op: 'subscribe', topics: TOPICS })); } catch { /* the timer decides */ }
  if (!lazy) startDial();
  probeTimer = setTimeout(() => {
    probeTimer = null;
    if (ws !== sock) return;
    dropSocket();
    if (!dialing.size) startDial();
  }, PROBE_MS);
}

// Mobile browsers suspend a backgrounded tab's socket, often without a close.
// On every sign we are foreground again: prove a quiet socket, or hurry a
// reconnect along rather than waiting out its backoff.
function wake() {
  if (bus.machinePaused || !bus.token || document.visibilityState === 'hidden') return;
  detached = false;
  if (isOpen(ws)) {
    if (Date.now() - lastActivity >= FRESH_MS) verify();
    return;
  }
  if (ws) dropSocket();
  backoff = 500;
  // Handshakes begun before the page slept may never finish: replace them
  // with a fresh one (these events arrive in bursts, so not one per event).
  if (dialing.size && Date.now() - lastDialAt > 1000) { stopDialing(); attempt = 0; }
  startDial();
}
document.addEventListener('visibilitychange', wake);
window.addEventListener('online', wake);
window.addEventListener('focus', wake);
window.addEventListener('pageshow', wake);

/** Tell an idle-aware hub a person is here (at most every 30s). */
function reportInteraction(force = false) {
  if (bus.machinePaused || !bus.connected || !isOpen(ws)) return;
  if (!force && Date.now() - lastInteractionSent < 30000) return;
  lastInteractionSent = Date.now();
  ws.send(JSON.stringify({ op: 'activity' }));
}
for (const type of ['pointerdown', 'keydown', 'wheel', 'touchmove']) {
  document.addEventListener(type, (event) => {
    if (event.isTrusted && document.visibilityState === 'visible') reportInteraction();
  }, { capture: true, passive: true });
}

// ── machine power ────────────────────────────────────────────────────────
function discoverMachine() {
  if (!can('machine.power')) return;
  call('machine.power').then((info) => {
    bus.machineCanStop = info.canStop === true;
    bus.machinePower = info;
    bus.machineWakeURL = safeWakeURL(info.wakeUrl);
    if (bus.machineWakeURL) localStorage.setItem(machineWakeKey, bus.machineWakeURL);
    else localStorage.removeItem(machineWakeKey);
    emit('machine');
    if (info.error) alert(info.error);
  }).catch(() => { bus.machineCanStop = false; emit('machine'); });
}

function pauseForMachineStop() {
  bus.machinePaused = true;
  localStorage.setItem(machinePauseKey, '1');
  clearTimeout(reconnectTimer); reconnectTimer = null;
  clearInterval(reconcileTimer);
  stopDialing();
  // Reject with the reason before dropSocket's generic 'offline' can.
  const waiting = [...pending.values()];
  pending.clear();
  for (const c of waiting) c.reject(new Error('Machine disconnected after stop request'));
  dropSocket();
  emit('paused');
}

/** Stop the server this hub runs on (machine.stop), after a confirm. */
export async function stopMachine() {
  if (!bus.machineCanStop || !bus.connected) return;
  if (!confirm('Stop this server? This ends running work and disconnects everyone. Storage charges continue.')) return;
  try { await call('machine.stop'); pauseForMachineStop(); }
  catch (err) { if (!bus.machinePaused) alert(errText(err)); }
}

/** Wake a paused machine: ping its doorbell, then reconnect. */
export async function wakeMachine() {
  if (bus.machineWakeURL) {
    await fetch(bus.machineWakeURL, {
      mode: 'no-cors', credentials: 'omit', cache: 'no-store', redirect: 'follow', signal: AbortSignal.timeout(60000),
    });
  }
  bus.machinePaused = false;
  localStorage.removeItem(machinePauseKey);
  emit('paused');
  connect();
}

/** The idle summary machine.power reports, as one readable block. */
export async function machineIdleText() {
  const info = await call('machine.power');
  const idle = info.idle;
  return 'Idle mode: ' + info.idleMode + '\n' +
    Math.floor((idle?.calmSeconds || 0) / 60) + ' / ' + Math.ceil((idle?.dwellSeconds || 0) / 60) + ' minutes quiet\n\n' +
    (idle?.quiescent ? 'Ready to stop.' : (idle?.blockers || []).map((b) => b.detail).join('\n'));
}
