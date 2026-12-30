// Messages this phone has not heard were taken. Each is written down here
// before it is sent, and goes out in the order written once the hub answers
// again: from this page while it is open, never in the background.
//
// Only messages: a decision or an answer is made on what is on the screen, so
// it is never kept for later, and none of these go out while the agent waits
// for one (a message could be taken for the answer).
//
// A message keeps its id (`messageUuid`) for as long as its text. A hub that
// says `sendsOnce` delivers an id once, so one whose answer was lost is sent
// again; any other hub might say it twice, so the person decides.
import { bus, on, can, linkFor, machineKey, machines } from './bus.js';
import { sessions, hubOf, hubDown, isBlocked, siteAsk, isLive, turnsOf, upToDate, changed, onChange } from './store.js';
import { send } from './actions.js';
import { notice } from './ui.js';

const KEY = 'wks-outbox', MAX = 50, RETRY_MS = 4000;
// A first send may take the hub minutes (it resumes the session for it): it is
// asked about for longer than that.
const GIVE_UP_MS = 10 * 60000;
/** The hub remembers an id for a week (sent.rs `KEPT_MS`). */
const REMEMBERED_MS = 6 * 24 * 3600000;
/** Older than this, it is sent only when told to: much may have happened. */
export const STALE_MS = 24 * 3600000;

/** {id, s: session, hub, text, at, state: 'wait' | 'unsure' | 'failed',
 *   tried: when it first left, if nobody said since that it arrived, once: to a
 *   hub that delivers an id once, now: the person has just sent it, over: with
 *   what the agent asks on the screen, why} */
let entries = [];
const busy = new Set();      // ids on their way
const tries = new Map();     // id -> {n, since}: no answer while connected
const rest = new Map();      // id -> not tried again before then
const listeners = new Set();
/** `fn({session, to})` when a message was taken; `to`: the session it went to. */
export const onSent = (fn) => { listeners.add(fn); return () => listeners.delete(fn); };
/** Taken, and not in the conversation yet: session -> [{text, at, steers, had}]. */
export const pendingSends = new Map();
export const saidTimes = (turns, text) => turns.filter((t) => t.role === 'user' && String(t.content || '').trim() === text).length;

const valid = (e) => e && ['id', 's', 'text'].every((k) => typeof e[k] === 'string' && e[k]) && ['wait', 'unsure', 'failed'].includes(e.state);
/** What storage has: another page of this phone may have sent or changed some. */
function read() {
  let list;
  try { list = JSON.parse(localStorage.getItem(KEY) || '[]'); } catch { return; }
  if (Array.isArray(list)) entries = list.filter(valid);
}
let stored = true;
function save() {
  try {
    if (entries.length) localStorage.setItem(KEY, JSON.stringify(entries)); else localStorage.removeItem(KEY);
    stored = true;
  } catch { stored = false; }
}
/** Change what is kept, on top of what another page did. */
function change(fn) { if (stored) read(); fn(); save(); }
const patch = (id, over) => change(() => { entries = entries.map((e) => (e.id === id ? { ...e, ...over } : e)); });
const drop = (id) => change(() => { entries = entries.filter((e) => e.id !== id); });
const get = (id) => entries.find((e) => e.id === id);

/** A UUID; `crypto.randomUUID` is missing on a page served over plain http. */
export function newId() {
  const b = crypto.getRandomValues(new Uint8Array(16));
  b[6] = (b[6] & 15) | 64; b[8] = (b[8] & 63) | 128;
  const hex = [...b].map((x) => x.toString(16).padStart(2, '0')).join('');
  return hex.replace(/^(.{8})(.{4})(.{4})(.{4})/, '$1-$2-$3-$4-');
}

/** What is kept for session `id`; all of it without one. */
export const unsent = (id) => entries.filter((e) => (!id || e.s === id) && !(busy.has(e.id) && e.now));
/** What just left for session `id`, for the first time. */
export const leaving = (id) => entries.filter((e) => e.s === id && busy.has(e.id) && e.now);
export const isBusy = (id) => busy.has(id);

/** Why nothing goes out to `s` now: 'offline' | 'hub' | 'asks' | 'scope', or ''. */
export function heldBy(s) {
  const hub = hubOf(s), key = machineKey(hub);
  if (key ? !linkFor(hub).connected : !linkFor('').connected || !upToDate()) return key ? 'hub' : 'offline';
  if (hubDown(s)) return 'hub';
  if (!upToDate(hubOf(s))) return 'offline';
  if (!can('sessions.sendMessage', hub)) return 'scope';
  return isLive(s) && (isBlocked(s) || siteAsk(s)) ? 'asks' : '';
}

/** Sent by a tap just now, with the agent as it is on the screen; only while
 *  that is how it is. */
function justSent(s) {
  const held = heldBy(s);
  return { now: !held || held === 'asks', over: held === 'asks' };
}
/** Can the hub still tell `e` by its id? One it runs on itself, and the same as
 *  took it the first time: a session's machine may be reached another way now. */
export const repeatable = (e) => linkFor(e.hub).sendsOnce && machineKey(e.hub) === (e.hub || '') && (!e.tried || hubOf(sessions.get(e.s)) === (e.hub || '')) && (!e.tried || (e.once && Date.now() - e.tried < REMEMBERED_MS));
export const isStale = (e, now = Date.now()) => e.state === 'wait' && !e.now && now - e.at > STALE_MS;

/** Keep `text` for session `id` and send it. False when there is no room. */
export function submit(id, text) {
  if (entries.length >= MAX) { notice(`${MAX} messages wait on this phone already. Send or remove some first.`, 'warning'); return false; }
  const entry = { id: newId(), s: id, hub: hubOf(sessions.get(id)) || '', text, at: Date.now(), state: 'wait', tried: 0, once: false, ...justSent(sessions.get(id)) };
  change(() => { entries = [...entries, entry]; });
  if (!stored) notice('This phone could not save the message: keep this page open until it is sent.', 'warning');
  flush();
  changed(id);
  return true;
}
/** Send it now, or again. One that may have arrived is a new message then:
 *  the hub would refuse the old one. */
export function sendNow(id) {
  const e = get(id);
  if (!e || busy.has(id)) return;
  tries.delete(id); rest.delete(id);
  patch(id, { state: 'wait', ...justSent(sessions.get(e.s)), at: Date.now(), why: '', ...(e.state === 'unsure' ? { id: newId(), tried: 0, once: false } : {}) });
  flush();
  changed(e.s);
}
/** Take it out, and return it; null when it is on its way or gone. */
export function take(id) {
  if (stored) read();
  const e = get(id);
  if (!e || busy.has(id)) { changed(); return null; }
  drop(id);
  changed(e.s);
  return e;
}
/** Those of session `s` and machine `hub` that `gone` says. */
export function clearOutbox(gone = () => true) { entries = entries.filter((e) => !gone(e.s, e.hub)); if (!entries.length) tries.clear(); save(); }

/** Whether `e` waits for the machine it was sent to: it may have arrived, and
 *  only that one can tell, while another tells of its session. */
export function awaits(e) {
  if (e.state !== 'wait' || !e.tried || !e.once || Date.now() - e.tried > REMEMBERED_MS) return false;
  const hub = e.hub || '', m = machines.get(hub);
  if (hubOf(sessions.get(e.s)) === hub || machineKey(hub) !== hub) return false;
  // One that will not be back by itself is not waited for.
  return hub ? !!m && !m.unpaired && !m.stopped : !bus.machinePaused;
}
/** The next message for session `id`, or null when it has to wait. */
function next(id) {
  // An old one waits for a tap, and one that may have arrived for its
  // machine: neither holds up what was written since.
  const e = entries.find((x) => x.s === id && x.state === 'wait' && !isStale(x) && !awaits(x));
  if (!e || busy.has(e.id) || rest.get(e.id) > Date.now()) return null;
  const s = sessions.get(id);
  // A linked machine's rows come after this hub's.
  if (!s && e.hub) return null;
  const held = heldBy(s);
  if (held === 'asks' && e.now && e.over) return e;
  if (!held) return e;
  if (e.now) patch(e.id, { now: false });
  return null;
}
const running = new Set();
export function flush() {
  if (!entries.length) return;
  for (const id of new Set(entries.map((e) => e.s))) if (!running.has(id)) run(id);
}
async function run(id) {
  running.add(id);
  try {
    if (stored) read();
    for (let e = next(id); e; e = next(id)) if (!(await attempt(e))) break;
  } finally { running.delete(id); }
}
/** Send one. False when the rest has to wait. */
async function attempt(e) {
  // Not tried yet: it goes to whichever machine tells of its session now.
  if (!e.tried) e = { ...e, hub: hubOf(sessions.get(e.s)) || '' };
  const repeats = repeatable(e);
  if (e.tried && !repeats) { patch(e.id, { state: 'unsure', now: false }); changed(e.s); return true; }
  const s = sessions.get(e.s), first = !e.tried;
  const had = saidTimes(turnsOf(s), e.text) + (pendingSends.get(e.s) || []).filter((p) => p.text === e.text).length;
  const steers = !!s && isLive(s) && s.mode === 'responding';
  // Written before it leaves: a page closed on the way knows it was tried.
  patch(e.id, { hub: e.hub || '', tried: e.tried || Date.now(), once: first ? repeats : e.once });
  busy.add(e.id);
  changed(e.s);
  let r;
  try { r = await send(e.s, e.text, { uuid: e.id, fresh: !!e.now, onResume: () => patch(e.id, { once: false }) }); }
  finally { busy.delete(e.id); }
  if (r.ok) {
    drop(e.id); tries.delete(e.id);
    const to = r.to || e.s;
    // One that had arrived before is in the conversation already.
    if (!r.duplicate) pendingSends.set(to, [...(pendingSends.get(to) || []), { text: e.text, at: Date.now(), steers: steers && to === e.s, had: to === e.s ? had : 0 }]);
    for (const fn of listeners) fn({ session: e.s, to });
    changed(e.s);
    return true;
  }
  if (r.refused) {
    patch(e.id, { state: 'failed', why: r.refused, tried: 0, now: false });
    notice('Not sent: ' + r.refused, 'error');
    changed(e.s);
    return true;
  }
  // It never left, or nobody said what became of it.
  patch(e.id, { now: false, ...(r.lost && first ? { tried: 0 } : {}), ...(r.why ? { why: r.why } : {}) });
  changed(e.s);
  if (r.final) { patch(e.id, { state: 'unsure' }); return true; }
  if (!r.lost && linkFor(s).connected) {
    const t = tries.get(e.id) || { n: 0, since: Date.now() };
    t.n++;
    tries.set(e.id, t);
    const n = Math.min(t.n, 5);
    if (Date.now() - t.since > GIVE_UP_MS) { patch(e.id, { state: 'unsure' }); return true; }
    rest.set(e.id, Date.now() + RETRY_MS * n);
    setTimeout(flush, RETRY_MS * n + 50);
  }
  return false;
}

read();
/** Nobody is looking at how those agents are now. */
function notNow() { if (entries.some((e) => e.now)) change(() => { entries = entries.map((e) => ({ ...e, now: false })); }); }
notNow();
on('state', (up) => { if (!up) notNow(); });
on('hello', flush);
on('other', (m) => { if (!m.connected) notNow(); });
on('other-open', flush);
onChange(flush);
window.addEventListener('storage', (e) => { if (e.key === KEY || e.key === null) { read(); changed(); } });
