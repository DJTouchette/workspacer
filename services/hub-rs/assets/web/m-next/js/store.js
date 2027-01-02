// Everything the screens render from: live session snapshots (local and
// federated), the shared archive, the hub's open set, conversations,
// usage, jobs, nodes and config. Ported from /m's data layer — the fold,
// federation routing, peer seeds/tombstones, archive ordering and the
// conversation polling fallback behave exactly as they did there.
//
// Views never call the bus for data directly; they read here and call
// `changed()` listeners via `onChange`.
import { askEverywhere, missing } from './everywhere.js';
import { bus, call, can, isOperator, on as onBus, setFirstReads, machines, machineKey, machineName, linkFor, ownMethod } from './bus.js';
import { basename, hash, errText, userWords } from './util.js';
import { rowOf, sidebarRead } from './sidebar.js';
import { takeRead } from './readmark.js';

const listeners = new Set();
export const onChange = (fn) => { listeners.add(fn); return () => listeners.delete(fn); };
let scheduled = false;
const changedIds = new Set();
/** Coalesce bursts of events into one render per frame. */
export function changed(id) {
  changedIds.add(id || '*');
  if (scheduled) return;
  scheduled = true;
  requestAnimationFrame(() => {
    scheduled = false;
    const ids = new Set(changedIds);
    changedIds.clear();
    for (const fn of listeners) {
      try { fn(ids); } catch (e) { console.error('[store]', e); }
    }
  });
}

/** Live snapshots keyed by sessionId — the one source every screen renders from. */
export const sessions = new Map();

// ── federation ─────────────────────────────────────────────────────────────
// Linked hubs republish their agents' events with the peer's name on the
// ENVELOPE (absent = local); `hub:<peer>/<method>` routes a call back over the
// link. A hub whose link is down keeps its rows as read-only tombstones.
export const sessionHub = new Map();   // sessionId -> peer hub name
export const offlineHubs = new Map();  // peer hub name -> last-seen ts
export const hubOf = (s) => (s && s.hub) || '';
export const hubDown = (s) => { const h = hubOf(s); return !!h && offlineHubs.has(h); };
/** Whether what is asked of `s` can reach it now. */
export const online = (s) => linkFor(s).connected && !hubDown(s);
export const hubGone = (id) => { const h = sessionHub.get(id); return !!h && offlineHubs.has(h); };
/** A linked machine's assistant (its Lookout's row, `lookout: true`) is
 *  read-only here: its hub refuses every control that arrives over the link,
 *  since the link cannot tell you from that machine's agents. Reading works. */
export const readOnlyLookout = (s) => !!hubOf(s) && !directly(hubOf(s)) && !!s && s.lookout === true;
/** Why `s` is read-only here (see readOnlyLookout). */
export const readOnlyLine = (s) =>
  `${(s && String(s.label || '').trim()) || 'The assistant'} on ${machineName(hubOf(s))} is read-only here. Talk to it on that machine, or ask your assistant to tell it.`;
/** The bus applies the tier check to the BARE method either way. */
export const qualify = (id, method) => { const h = sessionHub.get(id); return h ? `hub:${h}/${method}` : method; };
export let peers = [];

// ── machines this phone is paired with itself ─────────────────────────────
// Such a machine is a hub too, named by its key (bus.js `machines`), and what
// is linked to it is "<key>:<name>". One session can be told of by several of
// them; it is shown once, as the nearest one that answers tells it: the
// machine it runs on, then a link of this page's hub, then a link of another.
// When that one goes away the next takes over, until it is back.
const directly = (hub) => !!hub && machineKey(hub) === hub;
/** How far from its machine a hub tells of a session. */
export const distance = (hub) => (!hub || directly(hub) ? 0 : machineKey(hub) ? 2 : 1);
/** Moves when a session is told by another machine than before (sidebar.js). */
export let ownersMoved = 0;
/** What a link is called ("<name>", "<key>:<name>") -> the key of the machine
 *  behind it, '' for this page's own, once a session came both ways. */
export const linkedAs = new Map();
/** Whether the machine behind the link `hub` tells of its sessions itself. */
const toldDirectly = (hub) => linkedAs.has(hub) && linkFor(linkedAs.get(hub)).connected;
const answers = (hub) => (machineKey(hub) || !hub ? linkFor(hub).connected : bus.connected) && !offlineHubs.has(hub);
/** Whether `hub` may tell of session `id`; takes it over where it does. */
function tells(id, hub) {
  if (sessions.get(id)?.past) sessions.delete(id);
  const held = sessionHub.get(id) || '';
  if (sessions.has(id) && held !== hub && (machineKey(held) || machineKey(hub))) {
    const [near, far] = distance(hub) < distance(held) ? [hub, held] : [held, hub];
    if (!distance(near) && distance(far)) linkedAs.set(far, near);
    if (near === held && answers(held)) return false;
    // Nothing of the other's copy is mixed into this one's.
    sessions.delete(id); rowHashes.delete(id);
    ownersMoved++;
    // The open chat is read from there now, once its row is in.
    if (id === watching) setTimeout(() => {
      if (id !== watching) return;
      const st = convOf(id);
      clearTimeout(st.timer); st.timer = null;
      fetchConv(id);
    }, 0);
  }
  if (hub) sessionHub.set(id, hub); else sessionHub.delete(id);
  return true;
}

/** The rest of a queue that its list speaks for (hub message_queue.rs). */
// A listed row of a session with no queue carries none of it; an event's may
// leave it out for another reason (a changed model, live_controls.rs).
const QUEUE_REST = ['queuePaused', 'queueError', 'queueUncertain', 'queueConfirmed', 'queueHeld', 'continuesAt', 'continuedAt'];
/** What a row told in full leaves out when it no longer holds. */
const FULL_REST = ['browserAsk', 'plan', 'lastTurn', 'quietSince', 'interruptUnanswered', 'surfacedAt'];
// Two providers serve snapshots: rich desktop rows and sparse headless rows.
// A sparse row must never clobber detail we already hold — merge it over.
// `whole`: the row as the hub has it, so what it leaves out is gone.
function fold(snap, whole = false) {
  // Whatever the hub last hashed for this row no longer describes what is
  // held: the next list read must send it again (see readFleet).
  rowHashes.delete(snap.sessionId);
  // A row read from the history says too little to be merged over.
  const held = sessions.get(snap.sessionId), prev = held && held.past ? undefined : held;
  const next = snap.sparse && prev ? Object.assign({}, prev, snap) : snap;
  // `starting` is present only while the hub calls the row Starting; a later
  // sparse row without it must not inherit the stale flag through the merge.
  if (next !== snap && !('starting' in snap)) delete next.starting;
  // The card's id moves with the card: the hub leaves `pendingRequestId` out
  // when a card has none, and a held one would name the card before it.
  if (next !== snap && !('pendingRequestId' in snap) && ['pendingApproval', 'pendingQuestions'].some((k) => k in snap)) delete next.pendingRequestId;
  const full = whole || typeof snap.compacting === 'boolean';
  if (next !== snap && (whole || 'queuedMessages' in snap)) for (const k of ['queuedMessages', ...QUEUE_REST]) if (!(k in snap)) delete next[k];
  // A row told in full (`compacting`, as the hub's sidebar reads it) names the
  // site its browser waits for, how its last turn ended and since when it is
  // silent, or there is none.
  if (next !== snap && full) for (const k of FULL_REST) if (!(k in snap)) delete next[k];
  if (next !== snap && whole) for (const k of ['pullRequest', 'references']) if (!(k in snap)) delete next[k];
  sessions.set(snap.sessionId, next);
}
export function upsert(snap) {
  if (!snap || !snap.sessionId) return;
  fold(snap);
  changed(snap.sessionId);
}

export let seeded = false;

// ── fleet reads ───────────────────────────────────────────────────────────
// The list is read with `view: "fleet"` (no per-session detail this client
// never renders) and `known`: the hash the hub gave for each row held. The
// hub then sends only rows that changed and names the rest in `same`, so a
// reconnect or a reconcile costs the rows that moved, not the fleet. A hub
// (or peer) without that answers with the plain array, read as a full list.
// A row a live event changed has its hash dropped (fold), so the next read
// sends it again: nothing held is ever trusted past what the hub hashed.
const rowHashes = new Map();            // sessionId -> the hub's hash of the row held
async function readFleet(hubName) {
  const known = {};
  for (const [id, h] of rowHashes) {
    if ((sessionHub.get(id) || '') === hubName && sessions.has(id)) known[id] = h;
  }
  const method = hubName ? `hub:${hubName}/sessions.snapshots` : 'sessions.snapshots';
  const r = await call(method, { view: 'fleet', known });
  if (Array.isArray(r)) return { rows: r, same: [], hashes: {} };
  if (!r || !Array.isArray(r.rows)) return { rows: [], same: [], hashes: {} };
  return {
    rows: r.rows,
    same: Array.isArray(r.same) ? r.same : [],
    hashes: (r.hashes && typeof r.hashes === 'object') ? r.hashes : {},
  };
}
/** Fold one fleet read; every listed id goes into `seen`. */
function applyFleet(read, hubName, seen) {
  for (const row of read.rows) {
    if (!row || !row.sessionId) continue;
    seen.add(row.sessionId);
    if (!tells(row.sessionId, hubName)) continue;
    if (hubName) row.hub = hubName;
    fold(row, true);
    const h = read.hashes[row.sessionId];
    if (typeof h === 'string') rowHashes.set(row.sessionId, h);
  }
  for (const id of read.same) {
    // Dropped here since the read went out: the next read asks for it.
    if (sessions.has(id)) seen.add(id);
  }
}

let lastSeedAt = 0, lastEventAt = 0;
/** While events are arriving the socket is plainly live and rows are being
 *  pushed: the reconcile only has missed events to repair, so it runs this
 *  often instead of every 25s. */
const BUSY_RECONCILE_MS = 120000;
/** The list has been read since this connection opened: what it says of a
 *  session is not from before. */
let seededFor = -1;
// A linked machine's rows are read apart from this hub's, and again whenever
// its link comes back: the connection and link each was last read on.
const linkOf = new Map(), readOn = new Map();
const opensOf = (hub) => (machineKey(hub) ? linkFor(hub).opens : opens);
/** Changes whenever `name` has been out of reach since. */
export const linked = (name) => `${opensOf(name)}:${linkOf.get(name) || 0}`;
const linkChanged = (name) => linkOf.set(name, (linkOf.get(name) || 0) + 1);
// A list that could not be read is asked for again soon: the reconcile may be
// two minutes off. '' is this hub's own; LINKS, which machines are linked.
const LINKS = '?links';
let linksRead = true;
const RETRY_MS = 3000, RETRY_MAX_MS = 60000;
const retries = new Map();   // hub -> {timer, ms}
function readAgain(hub) {
  const r = retries.get(hub) || { timer: 0, ms: RETRY_MS };
  if (r.timer || !linkFor(hub).connected) return;
  r.timer = setTimeout(() => {
    r.timer = 0;
    if (!linkFor(hub).connected || (hub === LINKS ? linksRead : upToDate(hub) || (hub && offlineHubs.has(hub)))) return;
    if (directly(hub)) seedMachine(machines.get(hub)); else if (hub && hub !== LINKS) reseedPeer(hub); else seed();
  }, r.ms);
  r.ms = Math.min(r.ms * 2, RETRY_MAX_MS);
  retries.set(hub, r);
}
function wasRead(hub) { clearTimeout(retries.get(hub)?.timer); retries.delete(hub); }
export const upToDate = (hub = '') => linkFor(hub).connected && (hub ? readOn.get(hub) === linked(hub) : seededFor === opens);
export async function seed() {
  const asked = opens;
  try {
    lastSeedAt = Date.now();
    // The peer fleets and the sidebar set do not depend on the local roster:
    // ask for all three at once (a reconnect then costs the slowest read, not
    // their sum over a phone link) and apply them in the order they are owed.
    const peersRead = readPeers();
    const openRead = readOpen();
    const local = await readFleet('');
    const seen = new Set();
    applyFleet(local, '', seen);
    // What this hub says of its own sessions waits for no linked machine.
    if (asked === opens) wasRead('');
    if (seededFor !== asked) { seededFor = asked; changed(); }
    settleConversation();
    // This hub's own sessions do not wait for the linked machines: one that
    // is slow to answer would hold back the whole first list.
    if (!seeded && seen.size) openRead?.then((read) => { if (read && !seeded && !openDoc) applyOpen(read.doc, true); changed(); });
    applyPeers(await peersRead, seen);
    await seedKept(seen, openRead);
    settleConversation();
    // The providers' lists ARE the visible fleet — drop what they no longer
    // show. A down peer answered nothing: its rows are tombstones to keep.
    for (const id of [...sessions.keys()]) {
      if (seen.has(id) || (id === watching && sessions.get(id).past)) continue;
      const h = sessionHub.get(id);
      if (h && (machineKey(h) || offlineHubs.has(h))) continue;
      sessions.delete(id); sessionHub.delete(id); rowHashes.delete(id);
    }
    pruneConv();
    seeded = true;
    changed();
    findPast();
  } catch { if (!upToDate()) readAgain(''); /* the hub line shows offline */ }
}
function reconcile() {
  if (Date.now() - lastEventAt < 25000 && Date.now() - lastSeedAt < BUSY_RECONCILE_MS) return;
  seed();
}

/** Pull everything again from scratch: the fleet with no hashes (every row
 *  resent), the shared documents, what the open screen shows, and the open
 *  chat's conversation. For when something looks wrong. */
export async function refresh() {
  rowHashes.clear();
  loadConfig(); loadArchive(); loadNodes(); loadUsage(true); loadJobs();
  if (recentsHolds) loadRecents();
  if (watching) refreshConversation(watching);
  for (const m of machines.values()) seedMachine(m);
  await seed();
}

/** The peer list and each connected peer's fleet. Reads only (never rejects):
 *  `failed` when the list could not be read, null rows for a peer that did not
 *  answer. */
async function readPeers() {
  let list;
  // A reconnect knows the links it had: their fleets need not wait for the list.
  const early = new Map(peers.filter((p) => p.connected && !toldDirectly(p.name)).map((p) => [p.name, readFleet(p.name).catch(() => null)]));
  try { list = (await call('federation.peers', {})) || []; }
  catch (e) { return { failed: true, none: /no provider|unknown method|not authorized/i.test(errText(e)) }; }
  const named = list.filter((p) => p && p.name);
  const on = new Map(named.map((p) => [p.name, linked(p.name)]));
  const rows = await Promise.all(named.map((p) => (p.connected && !toldDirectly(p.name) ? early.get(p.name) || readFleet(p.name).catch(() => null) : null)));
  return { named, rows, on };
}
function applyPeers(read, seen) {
  if (read.none) { peers = []; return; }
  if (read.failed) {
    // Not told: the machines known stay as they are.
    for (const [id, h] of sessionHub) if (h) seen.add(id);
    linksRead = false; readAgain(LINKS);
    return;
  }
  linksRead = true; wasRead(LINKS);
  peers = read.named;
  const names = new Set();
  for (const p of peers) {
    names.add(p.name);
    if (p.connected) offlineHubs.delete(p.name);
    else if (!offlineHubs.has(p.name)) offlineHubs.set(p.name, p.lastSeen || 0);
  }
  // An UNLINKED hub is gone, not offline: its tombstones go with the link.
  for (const h of [...offlineHubs.keys()]) if (!names.has(h) && !machineKey(h)) offlineHubs.delete(h);
  peers.forEach((p, i) => {
    if (!p.connected) return;
    if (toldDirectly(p.name)) {
      if (!upToDate(linkedAs.get(p.name))) for (const [id, h] of sessionHub) if (h === p.name) seen.add(id);
      return;
    }
    const fleet = read.rows[i];
    // Read before its link came back, and read again since: older than what is held.
    const old = read.on.get(p.name) !== linked(p.name);
    if (!fleet || old) {
      if (!upToDate(p.name)) readAgain(p.name);
      // A blip on a nominally-connected link must not wipe the peer's rows.
      for (const [id, h] of sessionHub) if (h === p.name) seen.add(id);
      return;
    }
    applyFleet(fleet, p.name, seen);
    readOn.set(p.name, read.on.get(p.name)); wasRead(p.name);
  });
}
/** A peer's link came back: replace its fleet wholesale. */
async function reseedPeer(name) {
  try {
    const seen = new Set(), on = linked(name);
    const fleet = await readFleet(name);
    if (on !== linked(name)) return;   // linked again since: a newer read is on its way
    applyFleet(fleet, name, seen);
    readOn.set(name, on);
    if (upToDate(name)) wasRead(name);
    for (const [id, h] of [...sessionHub]) {
      if (h === name && !seen.has(id) && !openPast(id)) { sessions.delete(id); sessionHub.delete(id); rowHashes.delete(id); }
    }
  } catch { if (!upToDate(name)) readAgain(name); }
  changed();
}

// ── a machine this phone is paired with ──────────────────────────────────
/** Its fleet, then those of what is linked to it. */
async function seedMachine(m) {
  if (!m || !m.connected) return;
  const { key } = m;
  await reseedPeer(key);
  settleConversation();
  const list = await call(ownMethod(key, 'federation.peers'), {}).catch(() => null);
  if (!Array.isArray(list) || !m.connected) return;
  const named = new Map(list.filter((p) => p && p.name).map((p) => [`${key}:${p.name}`, p]));
  for (const [id, h] of [...sessionHub]) if (h !== key && machineKey(h) === key && !named.has(h) && !openPast(id)) forgetRow(id);
  for (const h of [...offlineHubs.keys()]) if (h !== key && machineKey(h) === key && !named.has(h)) offlineHubs.delete(h);
  await Promise.all([...named].map(([hub, p]) => {
    if (p.connected) {
      offlineHubs.delete(hub);
      if (!toldDirectly(hub)) return reseedPeer(hub);
      // Read from itself since: what only the link still tells of is gone.
      if (upToDate(linkedAs.get(hub))) for (const [id, h] of [...sessionHub]) if (h === hub && !openPast(id)) forgetRow(id);
      return null;
    }
    if (!offlineHubs.has(hub)) offlineHubs.set(hub, Date.parse(p.lastSeen || '') || 0);
    return null;
  }));
  settleConversation();
  changed();
}
/** The open chat is of a session in no list (findPast): none speaks for it. */
const openPast = (id) => id === watching && (!sessions.has(id) || !!sessions.get(id).past);
function forgetRow(id) { sessions.delete(id); sessionHub.delete(id); rowHashes.delete(id); ownersMoved++; }
onBus('other', (m) => {
  const mine = (hub) => machineKey(hub) === m.key;
  if (!machines.has(m.key)) {
    for (const [id, h] of [...sessionHub]) if (mine(h)) forgetRow(id);
    for (const h of [...offlineHubs.keys()]) if (mine(h)) offlineHubs.delete(h);
    for (const [name, key] of linkedAs) if (key === m.key || machineKey(name) === m.key) linkedAs.delete(name);
  } else if (m.connected) offlineHubs.delete(m.key);
  else for (const h of [m.key, ...[...sessionHub.values()].filter(mine)]) if (!offlineHubs.has(h)) offlineHubs.set(h, m.lastSeen);
  // A machine paired anew starts over.
  if (!m.connected) readOn.delete(m.key);
  // Another machine may tell of its sessions meanwhile.
  if (!m.connected && bus.connected && peers.length) seed();
  changed();
});
onBus('other-open', (m) => {
  if (watching && machineKey(sessions.get(watching)) === m.key) { const st = convOf(watching); clearTimeout(st.timer); st.timer = null; fetchConv(watching); }
  seedMachine(m);
});
onBus('other-reconcile', seedMachine);

// ── sidebar set (Paused / Ended) ──────────────────────────────────────────
// The hub owns one shared sidebar set (`sessionOpen`, docs/session-roster.md):
// `open` is every session the sidebar keeps, and `ended` marks the ones that
// were ended on purpose. Stopped + open + not ended reads as Paused in every
// client; stopped + open + ended reads as Ended and stays listed. The hub's
// roster already lists open sessions, so nothing is read by id. Hide is the
// archive; this client never writes the set. Hubs without `sessionOpen` fall
// back to `sessions.kept` (open and not ended) and the by-id reads that older
// roster needed.
export const kept = new Map();          // sessionId -> since (ms), the open set
export const ended = new Set();         // open ids ended on purpose
export let keptSupported = false;
let openDoc = null;                     // {version, open: {id: ms}, ended: {id: ms}}
let openReadSeq = 0, openEventSinceRead = false;
function applyOpen(doc, force) {
  if (!doc || typeof doc.version !== 'number' || !doc.open || typeof doc.open !== 'object') return false;
  if (!force && openDoc && openDoc.version >= doc.version) return false;
  openDoc = doc;
  kept.clear();
  for (const [id, since] of Object.entries(doc.open)) if (id) kept.set(id, typeof since === 'number' ? since : 0);
  // Tolerant: an absent or malformed `ended` is no marks, not a bad document.
  ended.clear();
  if (doc.ended && typeof doc.ended === 'object' && !Array.isArray(doc.ended)) {
    for (const id of Object.keys(doc.ended)) if (id) ended.add(id);
  }
  keptSupported = true;
  // Told again once it was well in between.
  if (!doc.chatsProblem && localStorage.getItem(TOLD_CHATS)) localStorage.removeItem(TOLD_CHATS);
  return true;
}
const TOLD_CHATS = 'wks.mnext.chatsProblem';
/** Why this hub cannot save chats, until it was read here once; else ''. */
export function chatsProblem() {
  const why = openDoc && typeof openDoc.chatsProblem === 'string' ? openDoc.chatsProblem : '';
  return why === localStorage.getItem(TOLD_CHATS) ? '' : why;
}
export function chatsProblemRead() {
  localStorage.setItem(TOLD_CHATS, chatsProblem());
  changed();
}
/** The sidebar set read, started early; null where the hub has no such method
 *  or the read failed (the legacy kept set answers instead). */
function readOpen() {
  if (!can('sessionOpen.get')) return null;
  const seq = ++openReadSeq;
  openEventSinceRead = false;
  return call('sessionOpen.get', {}).then((doc) => ({ seq, doc }), () => null);
}
async function seedKept(seen, openRead) {
  const read = await openRead;
  if (read) {
    if (read.seq === openReadSeq) applyOpen(read.doc, !openEventSinceRead);
    if (openDoc) return;
  }
  openDoc = null;
  ended.clear();
  if (!can('sessions.kept')) { keptSupported = false; kept.clear(); return; }
  let rows = [];
  try {
    const r = await call('sessions.kept', {});
    rows = (r && Array.isArray(r.sessions)) ? r.sessions : [];
    keptSupported = true;
  } catch { keptSupported = false; kept.clear(); return; }
  kept.clear();
  for (const k of rows) if (k && k.sessionId) kept.set(k.sessionId, k.since || 0);
  // Legacy roster: a kept session it has aged out is read by id.
  await Promise.all([...kept.keys()].filter((id) => !seen.has(id)).map(async (id) => {
    try {
      const row = await call('sessions.snapshot', { sessionId: id });
      if (row && row.sessionId === id) { seen.add(id); fold(row); }
    } catch { /* gone from the hub too */ }
  }));
}

// ── sidebar cleanup prompt ────────────────────────────────────────────────
// Nothing leaves the sidebar on its own, so the hub says when it needs a
// cleanup (`cleanup.suggested` in the sessionOpen document) and every client
// renders the same prompt. A cleanup archives (so the sessions stay in
// History) and returns the ids it hid, which Undo restores in one change.
const UNDO_MS = 8000;
export let cleanupUndo = null;          // {ids, until}
let undoTimer = null;
/** The offer to show, or null: not suggested, or this hub lacks the methods. */
export function cleanupOffer() {
  const c = openDoc && openDoc.cleanup;
  if (!c || c.suggested !== true || !can('sessionOpen.cleanup') || !can('sessionOpen.snoozeCleanup')) return null;
  return { ended: Math.max(0, Number(c.ended) || 0) };
}
/** Hide every counted ended session, or only those ended `olderThanMs` ago. */
export async function runCleanup(olderThanMs) {
  const params = olderThanMs ? { olderThanMs } : {};
  const r = await call('sessionOpen.cleanup', params);
  const ids = (r && Array.isArray(r.hidden)) ? r.hidden.filter((id) => typeof id === 'string' && id) : [];
  clearTimeout(undoTimer);
  cleanupUndo = ids.length && can('sessionArchive.setMany') ? { ids, until: Date.now() + UNDO_MS } : null;
  if (cleanupUndo) undoTimer = setTimeout(() => { cleanupUndo = null; changed(); }, UNDO_MS);
  changed();
  return ids;
}
/** Not now: the hub holds the prompt back until more sessions have ended. */
export async function snoozeCleanup() {
  const doc = await call('sessionOpen.snoozeCleanup', {});
  if (applyOpen(doc, false)) changed();
}
/** Restore what the last cleanup hid. */
export async function undoCleanup() {
  const undo = cleanupUndo;
  clearTimeout(undoTimer);
  cleanupUndo = null;
  changed();
  if (!undo) return 0;
  const doc = await call('sessionArchive.setMany', { sessionIds: undo.ids, archived: false });
  if (applyArchive(doc, false)) changed();
  return undo.ids.length;
}

// ── session state ─────────────────────────────────────────────────────────
export const isLive = (s) => !!s && s.status !== 'ended' && s.mode !== 'stopped';
export const isBlocked = (s) => !!(s && (s.pendingApproval || (s.pendingQuestions && s.pendingQuestions.length)));
/** The site a session's browser holds a page for until someone allows it:
 *  `{id, site}`, or null. Not in `isBlocked`: the agent is told after a while
 *  that nobody answered and goes on, so it can be stopped or written to. */
export const siteAsk = (s) => {
  const ask = s && s.browserAsk;
  return ask && typeof ask.id === 'string' && ask.id && typeof ask.site === 'string' && ask.site ? ask : null;
};
const WORKING = new Set(['streaming', 'thinking', 'responding', 'working', 'running']);
export const isWorking = (s) => {
  // A down hub's snapshots are frozen at the moment the link dropped.
  if (hubDown(s)) return false;
  return isLive(s) && !isBlocked(s) && (WORKING.has(s.ambientState) || WORKING.has(s.mode));
};
/** Ms left while a working Codex Persistent-mode turn rests between checks
 *  (its `sleep` tool, no tokens spent); 0 when it is not resting. */
export const restingLeft = (s) => {
  const until = s && (s.restingUntil ?? s.resting_until);
  return isWorking(s) && typeof until === 'number' ? Math.max(0, until - Date.now()) : 0;
};
/** Deleted from History, as its chat said when it was read: a list read before
 *  that still has it. */
export const isDeleted = (s) => !isLive(s) && !!conv.get(s.sessionId)?.deleted;
/** Stopped by the host closing rather than ended: resumable from the composer.
 *  A linked machine's row says so itself: `kept` is this hub's own set. */
export const isPaused = (s) =>
  !!s && !isLive(s) && !isDeleted(s) && (hubOf(s) ? s.paused === true : kept.has(s.sessionId) && !ended.has(s.sessionId)) && RESUMABLE.has(s.provider || 'claude');
/** The providers whose conversation the hub can resume (native's `resumable`). */
const RESUMABLE = new Set(['claude', 'codex', 'antigravity', 'opencode', 'pi', 'acp']);
/** A stopped session of one of them can be resumed by sending. Copilot too,
 *  though it is never paused: a stopped one is started again only on request. */
export const canResume = (s) => !!s && !isLive(s) && !isDeleted(s) && (RESUMABLE.has(s.provider || 'claude') || s.provider === 'copilot') && !!s.cwd;
export const providerOf = (s) => (s && s.provider) || 'claude';

/** What a session is doing, in the words the session list uses. The snapshot
 *  says what it does this moment; what else a word depends on (agents it
 *  waits on, a failed start, a finish nobody opened) only the hub's row says. */
const REST = new Set(['Idle', 'Ended', 'Paused', 'Finished', 'Agents working', 'Background task', 'Couldn’t start',
  'Failed', 'Limit', 'Interrupted', 'Blocked', 'Stopped']);
export function status(s) {
  const now = snapshotStatus(s), row = REST.has(now.label) && rowOf(s.sessionId);
  return row && REST.has(row.status) ? { ...now, label: row.status, tone: row.tone } : now;
}
function snapshotStatus(s) {
  if (hubDown(s)) return { label: 'Unreachable', tone: 'disabled' };
  if (!isLive(s)) return isPaused(s) ? { label: 'Paused', tone: 'accent' } : { label: 'Ended', tone: 'muted' };
  if (s.pendingApproval) return { label: 'Needs approval', tone: 'warning' };
  if (s.pendingQuestions && s.pendingQuestions.length) return { label: 'Needs your input', tone: 'warning' };
  if (siteAsk(s)) return { label: 'Allow a site?', tone: 'warning' };
  if (s.starting) return { label: 'Starting', tone: 'muted' };
  const a = s.ambientState || s.mode || '';
  if (WORKING.has(a)) return { label: 'Working', tone: 'busy' };
  if (a === 'waiting_approval' || a === 'approval') return { label: 'Needs approval', tone: 'warning' };
  if (a === 'waiting_input' || a === 'question') return { label: 'Needs your input', tone: 'warning' };
  if (a === 'starting' || a === 'initializing') return { label: 'Starting', tone: 'muted' };
  if (a === 'background') return { label: 'Background', tone: 'muted' };
  if (a === 'idle' || a === 'input') return { label: 'Idle', tone: 'muted' };
  return { label: 'Session', tone: 'muted' };
}
export const needsYou = (s) => isLive(s) && !hubDown(s) && (isBlocked(s) || !!siteAsk(s));

/** The row title: the launch label (or hub auto-title), else the folder. */
export const titleOf = (s) => (s && (s.label || s.customName || s.name || s.title)) || basename(s && s.cwd) ||
  String((s && s.sessionId) || '').slice(0, 8) || 'Session';
/** The project a session is about: where it runs in a worktree, the project
 *  that was made from (`projectCwd`), never the worktree's own folder. */
export const projectOf = (s) => basename((s && (s.projectCwd || s.cwd)) || '');

/** The session that started this one. Like native's wire DTO, the engine's
 *  `parent_session_id` spelling counts too. */
export const parentOf = (s) => String((s && (s.parentSessionId || s.parent_session_id)) || '');
/** The model this session runs: the requested selection, else the runtime's. */
export function modelOf(s) {
  if (!s) return '';
  return (s.requestedSelection && s.requestedSelection.model) || (s.settings && s.settings.model) ||
    (s.usage && s.usage.model) || (s.statusLine && s.statusLine.modelDisplay) || s.model || '';
}
export const effortOf = (s) => (s && ((s.settings && s.settings.effort) || s.effort || (s.statusLine && s.statusLine.effort))) || '';
/** The access to show: what the agent's own program says it is in (it leaves
 *  plan mode when a plan is approved), else what was asked for. */
export const accessOf = (s) => (s && s.observedPermissionMode) || permissionOf(s);
/** What it was asked for, which a resume or a handoff carries on. Codex has no
 *  mode of its own to leave, so there the engine's word is the latest. */
export const permissionOf = (s) => (s && ((providerOf(s) === 'codex' && s.observedPermissionMode) || s.livePermissionMode || (s.settings && s.settings.permissionMode))) || '';

/** How far occupancy may pass a claimed window before the claim is false.
 *  TWIN: DRIFT_TOLERANCE in modelContextWindows.ts / ContextUsage::reading. */
const DRIFT = 1.02;
/** Context occupancy: the status line's pair unless the held tokens disprove
 *  its window, then the resolved window. Unknown stays unknown. */
export function context(s) {
  const sl = s.statusLine || {}, u = s.usage || {};
  if (sl.contextUsageState === 'waitingForRuntimeUsage') return null;
  const held = typeof u.contextTokens === 'number' ? u.contextTokens : 0;
  const owner = s.resolvedContextWindow || u.contextLimit || null;
  const fromUsage = () => (owner && held > 0 ? { pct: (held / owner) * 100, tokens: held, window: owner } : null);
  const slWindow = sl.contextWindowSize || null;
  if (slWindow && held > slWindow * DRIFT) return fromUsage();
  if (typeof sl.contextUsedPct === 'number' && Number.isFinite(sl.contextUsedPct)) {
    const window = slWindow || owner;
    return { pct: sl.contextUsedPct, tokens: slWindow ? Math.round((sl.contextUsedPct / 100) * slWindow) : held || null, window };
  }
  return fromUsage();
}
export const gaugeTone = (pct) => (pct >= 90 ? 'error' : pct >= 70 ? 'warning' : 'success');
/** What a session cost, and whether that leaves out tokens on a model with no
 *  known price (`costUSD` alone would guess one). `usd` is null when unknown. */
export function costOf(s) {
  const u = s.usage || {}, sl = s.statusLine || {};
  if (u.unpricedTokens) return { usd: u.pricedCostUSD || null, unpriced: true };
  const usd = sl.costUSD ?? (u.costUSD || null);
  const used = (sl.totalInputTokens || 0) + (sl.totalOutputTokens || 0) > 0;
  return { usd, unpriced: usd == null && used };
}

/** The session's prompt cache once it has expired, judged on this clock;
 *  null while warm, unknown, or working (its next request is on its way). */
export function coldCache(s, now = Date.now()) {
  const c = s && s.promptCache;
  if (!c || typeof c.expiresAt !== 'number' || isWorking(s)) return null;
  return now >= c.expiresAt ? c : null;
}
/** The composer note speaks up from this context size (native LARGE_CONTEXT). */
export const LARGE_CONTEXT = 50000;

/** Background tasks (`background_task_list`), running first then newest. */
export function tasksOf(s) {
  const raw = (s && (s.background_task_list || s.backgroundTaskList)) || [];
  const running = (t) => !['completed', 'failed', 'killed', 'stopped'].includes(t.status);
  const rows = raw.filter((t) => t && t.id).slice(0, 40);
  rows.sort((a, b) => (running(b) - running(a)) ||
    (running(a) ? (a.startedAt || 0) - (b.startedAt || 0) : (b.endedAt || b.startedAt || 0) - (a.endedAt || a.startedAt || 0)));
  return rows.map((t) => ({ ...t, running: running(t) }));
}
export const runningTasks = (s) => tasksOf(s).filter((t) => t.running).length;

/** Provider-native children (Claude Task/Agent subagents), capped like native. */
export function childrenOf(s) {
  const rows = ((s && s.subagents) || []).filter((c) => c && c.id).slice(-32);
  return rows;
}
const CHILD_ACTIVE = new Set(['running', 'responding', 'streaming', 'working', 'thinking', 'background', 'approval', 'question', 'waiting_approval', 'waiting_input']);
export const childActive = (c) => CHILD_ACTIVE.has(c.status || 'running');
export function childStatus(c) {
  const st = c.status || 'running';
  if (['running', 'working', 'thinking', 'responding', 'streaming'].includes(st)) return { label: 'Working', tone: 'busy' };
  if (['complete', 'completed', 'done'].includes(st)) return { label: 'Completed', tone: 'success' };
  if (['stopped', 'ended'].includes(st)) return { label: 'Ended', tone: 'success' };
  if (['failed', 'error'].includes(st)) return { label: 'Failed', tone: 'error' };
  if (st === 'lost') return { label: 'Unavailable', tone: 'error' };
  if (['approval', 'waiting_approval'].includes(st)) return { label: 'Needs approval', tone: 'warning' };
  if (['question', 'waiting_input'].includes(st)) return { label: 'Needs input', tone: 'warning' };
  if (['input', 'idle'].includes(st)) return { label: 'Idle', tone: 'muted' };
  if (['starting', 'initializing'].includes(st)) return { label: 'Starting', tone: 'muted' };
  if (st === 'background') return { label: 'Background', tone: 'busy' };
  return { label: 'Status unavailable', tone: 'muted' };
}

// ── shared archive ────────────────────────────────────────────────────────
// Sessions every client of this hub hides from its normal list. View state
// only: archiving never stops or forgets a session.
export let archive = null;          // {version, archived: {id: ms}}
export let archiveReady = false;
let archiveReadSeq = 0, archiveEventSinceRead = false, archiveOpSeq = 0;
const archivePending = new Map();
export function isArchived(id) {
  if (archivePending.has(id)) return archivePending.get(id).on;
  // Its own machine keeps it, and lists no archived one.
  if (machineKey(sessionHub.get(id))) return false;
  return !!(archive && archive.archived && Object.prototype.hasOwnProperty.call(archive.archived, id));
}
function applyArchive(doc, force) {
  if (!doc || typeof doc.version !== 'number' || !doc.archived || typeof doc.archived !== 'object') return false;
  if (!force && archive && archive.version >= doc.version) return false;
  archive = doc;
  return true;
}
function loadArchive() {
  const seq = ++archiveReadSeq;
  archiveEventSinceRead = false;
  if (!can('sessionArchive.get')) { archiveReady = true; changed(); return; }
  call('sessionArchive.get', {})
    .then((doc) => { if (seq === archiveReadSeq) applyArchive(doc, !archiveEventSinceRead); })
    .catch(() => {})
    .finally(() => { if (seq === archiveReadSeq) { archiveReady = true; changed(); } });
}
/** Hide or restore a session's row: only that. The user's Archive is
 *  actions.js `archiveSession`, which ends a live agent first. Resolves to
 *  an error text or ''. */
export function setArchived(id, on) {
  const op = ++archiveOpSeq;
  archivePending.set(id, { on, op });
  changed();
  const settle = () => { const p = archivePending.get(id); if (p && p.op === op) archivePending.delete(id); };
  const hub = sessionHub.get(id);
  return call(ownMethod(hub, 'sessionArchive.set'), { sessionId: id, archived: on })
    .then((doc) => {
      // That machine's list says so in a moment.
      if (machineKey(hub)) setTimeout(() => { settle(); changed(); }, 3000); else { applyArchive(doc, false); settle(); }
      return '';
    })
    .catch((e) => { settle(); return errText(e); })
    .finally(() => changed());
}

// ── Triage view (sessionTriage, lookout.status) ───────────────────────────
// The user's own decisions about lineages: Pin, Later and Done, shared by
// every client of this hub (docs/triage-view-and-lookout.md). Keyed by
// lineage root. View state only: it never starts, stops or changes a
// session. Where a mark puts a lineage is the hub's to say (sidebar.js); the
// document is held here for the version every change is made against. A
// peer's sessions are never triaged from here.
export let triage = null;               // {version, pinned, later, done, resurfaced}
/** This hub keeps triage (a read succeeded since hello said it may). */
export let triageSupported = false;
let triageReadSeq = 0;
const obj = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? v : {});
function applyTriage(doc, force) {
  if (!doc || typeof doc !== 'object' || typeof doc.version !== 'number') return false;
  if (!force && triage && triage.version >= doc.version) return false;
  // Tolerant: a missing or malformed map is an empty one.
  triage = { version: doc.version, linked: doc.linked === true, pinned: obj(doc.pinned), later: obj(doc.later), done: obj(doc.done), resurfaced: obj(doc.resurfaced) };
  triageSupported = true;
  return true;
}
/** Read the document. A reply is applied only over an older version (a
 *  disconnect drops what is held, so the first read after it always lands),
 *  and not at all once a later read was asked for. Resolves true once
 *  applied. */
export function loadTriage() {
  if (!can('sessionTriage.get')) { triage = null; triageSupported = false; changed(); return Promise.resolve(false); }
  const seq = ++triageReadSeq;
  return call('sessionTriage.get', {})
    .then((doc) => {
      if (seq !== triageReadSeq) return false;
      const applied = applyTriage(doc, false);
      changed();
      return applied;
    })
    .catch((e) => {
      if (/unknown method|no provider|not authorized/i.test(errText(e))) { triage = null; triageSupported = false; changed(); }
      return false;
    });
}
const finite = (v) => (typeof v === 'number' && Number.isFinite(v) ? v : null);
/** The pinned roots in their order (ties by when pinned, then id). */
export function pinOrder(doc = triage) {
  if (!doc) return [];
  const key = (p) => (Number.isInteger(p && p.order) ? p.order : Number.MAX_SAFE_INTEGER);
  return Object.keys(doc.pinned).sort((a, b) => {
    const pa = doc.pinned[a], pb = doc.pinned[b];
    return key(pa) - key(pb) || ((finite(pa && pa.at) || 0) - (finite(pb && pb.at) || 0)) || (a < b ? -1 : a > b ? 1 : 0);
  });
}

/** `id`'s lineage root among the held local sessions (the top-most held
 *  ancestor), and the chain from `id` up to it. */
export function ancestry(id) {
  const chain = [];
  const seen = new Set();
  // An archived parent is not listed, so its child is a root of its own.
  const up = (s) => { const p = parentOf(s); return p && !isArchived(p) ? sessions.get(p) : null; };
  for (let cur = sessions.get(id); cur && !seen.has(cur.sessionId); cur = up(cur)) {
    seen.add(cur.sessionId);
    chain.push(cur.sessionId);
  }
  if (!chain.length && id) chain.push(id);
  return chain;
}
/** What this page's hub keeps the marks of `id` under (`sidebar.js` rootKey
 *  says it of a row): a session of a machine linked to it by that machine too;
 *  '' for one of another machine the phone is paired with, whose own hub keeps
 *  them. */
export function triageKey(id) {
  const hub = sessionHub.get(id);
  return !hub ? id : machineKey(hub) ? '' : `hub:${hub}/${id}`;
}
/** May this connection change triage on what is kept under `key`: a hub that
 *  keeps it for that session, and the method in this token's tier. */
export const canTriage = (key, method = 'sessionTriage.done') =>
  !!triage && !!key && (triage.linked || !key.startsWith('hub:')) && bus.connected && can(method);

const conflict = (e) => /sessionTriage: version conflict/.test(errText(e));
/** Send one change. `build(doc)` makes its params from the document held
 *  (null: nothing to do any more); `ifVersion` is that document's version. A
 *  lost compare-and-swap re-reads the document and tries once more, built
 *  again from what it now says. Resolves to an error text, or ''. */
export async function triageChange(method, build) {
  const full = 'sessionTriage.' + method;
  if (!triage || !can(full)) return 'this hub does not keep triage';
  for (let attempt = 0; ; attempt++) {
    const params = build(triage);
    if (!params) return '';
    params.ifVersion = triage.version;
    try {
      const doc = await call(full, params);
      if (applyTriage(doc, false)) changed();
      return '';
    } catch (e) {
      if (attempt === 0 && conflict(e)) {
        // Read again (not a stale-guarded read: this must see the newest).
        try { const doc = await call('sessionTriage.get', {}); applyTriage(doc, false); changed(); }
        catch (err) { return errText(err); }
        if (!triage) return errText(e);
        continue;
      }
      return errText(e);
    }
  }
}
export const pinRoot = (root) => triageChange('pin', () => ({ sessionId: root }));
export const unpinRoot = (root) => triageChange('unpin', () => ({ sessionId: root }));
export const doneRoot = (root) => triageChange('done', () => ({ sessionId: root }));
export const restoreRoot = (root) => triageChange('restore', () => ({ sessionId: root }));
export const laterRoot = (root, until) => triageChange('later', () => ({ sessionId: root, until: until ?? null }));
let moves = Promise.resolve('');
/** Move a pinned root one place up (-1) or down (1) among the pins `listed`
 *  (a predicate: which pinned roots the list shows); the hub keeps the pins
 *  not named after them. Moves run one after another, each computed from
 *  the document the one before it left. */
export function movePin(root, step, listed = () => true) {
  const run = () => triageChange('reorder', (doc) => {
    const order = pinOrder(doc).filter(listed);
    const at = order.indexOf(root), to = at + step;
    if (at < 0 || to < 0 || to >= order.length) return null;
    [order[at], order[to]] = [order[to], order[at]];
    return { sessionIds: order };
  });
  moves = moves.then(run, run);
  return moves;
}
/** The user sent a message into `id`: a lineage they marked Done comes back
 *  (native user_sent_to). Later stays: writing to a session set aside is
 *  not a reason to bring it back. The session and every held ancestor are
 *  checked, so a filter hiding an ancestor never leaves its mark in place. */
export async function restoreOnSend(id) {
  if (!canTriage(triageKey(id), 'sessionTriage.restore')) return '';
  const now = Date.now();
  const set = (x) => { const l = obj(triage.later[x]), until = finite(l.until); return triage.later[x] && (until === null || until > now); };
  const marked = ancestry(id).map(triageKey).filter((x) => triage.done[x] && !set(x));
  let err = '';
  for (const x of marked) err = (await restoreRoot(x)) || err;
  return err;
}

/** One bulk change, retried once after a lost compare-and-swap. Resolves
 *  to the reply (the document plus `applied` and `skipped`). */
export async function triageMany(method, ids) {
  for (let attempt = 0; ; attempt++) {
    const params = { sessionIds: ids };
    if (triage) params.ifVersion = triage.version;
    try {
      const r = await call('sessionTriage.' + method, params);
      if (applyTriage(r, false)) changed();
      return r || {};
    } catch (e) {
      if (attempt === 0 && conflict(e)) {
        const doc = await call('sessionTriage.get', {});
        applyTriage(doc, false);
        changed();
        continue;
      }
      throw e;
    }
  }
}
// The Lookout: one always-present companion session per hub. The phone shows
// its status and opens its chat; it starts one only where its token may (a
// phone's may not).
export let lookout = null;              // {state, name, sessionId?, unread, counts}
let lookoutReadSeq = 0, lookoutEventSinceRead = false;
function applyLookout(st) {
  if (!st || typeof st !== 'object' || typeof st.state !== 'string') return false;
  lookout = st;
  return true;
}
export function loadLookout() {
  if (!can('lookout.status')) { lookout = null; changed(); return Promise.resolve(false); }
  const seq = ++lookoutReadSeq;
  lookoutEventSinceRead = false;
  return call('lookout.status', {})
    .then((st) => {
      if (seq !== lookoutReadSeq || lookoutEventSinceRead) return false;
      const skillsBefore = lookout ? lookout.skillsVersion : undefined;
      const ok = applyLookout(st);
      changed();
      if (ok && skillList !== null && lookout.skillsVersion !== skillsBefore) loadSkills();
      return ok;
    })
    .catch(() => false);
}
/** The Lookout's own session while one is recorded (hidden from the
 *  Triage view's sections: its row stands for it). */
export const lookoutSession = () => (lookout && lookout.state !== 'off' && typeof lookout.sessionId === 'string' && lookout.sessionId) || '';
// "Lookout" is the role's internal name; users read the assistant's display
// name (`agents.lookout.name`, sent as `lookout.status`'s `name`).
export const DEFAULT_ASSISTANT_NAME = 'Juno';
export const MAX_ASSISTANT_NAME = 24;
/** The assistant's name as shown: trimmed, spaces collapsed, at most 24
 *  characters; missing or blank reads as Juno. */
export function assistantName(st = lookout) {
  const raw = st && typeof st.name === 'string' ? st.name : '';
  const name = raw.split(/\s+/).filter(Boolean).join(' ').slice(0, MAX_ASSISTANT_NAME).trim();
  return name || DEFAULT_ASSISTANT_NAME;
}
/** Whether this token may rename the assistant: the hub has one, and the
 *  token may save the hub's config (an operator, as for project pins). */
export const canRenameAssistant = () => !!lookout && can('config.save') && isOperator();
/** Save `agents.lookout.name` (blank: the default). Resolves '' or an
 *  error text; the hub publishes the new name as `lookout.changed`. */
export async function renameAssistant(raw) {
  const name = String(raw || '').split(/\s+/).filter(Boolean).join(' ') || DEFAULT_ASSISTANT_NAME;
  try {
    const saved = await call('config.save', { agents: { lookout: { name } } });
    const held = saved && saved.agents && saved.agents.lookout && saved.agents.lookout.name;
    if (held !== name) return 'The hub did not save the name. Its config may be locked by another writer; try again.';
    if (lookout) { lookout = { ...lookout, name }; changed(); }
    return '';
  } catch (e) { return errText(e); }
}
/** Whether the hub keeps running lineage summaries (`lookout.status`'s
 *  `summaries`; an older hub that does not say reads as on). */
export const summariesOn = (st = lookout) => !st || st.summaries !== false;
/** Turn the hub's running summaries on or off (`agents.lookout.summaries`;
 *  only where the assistant may be renamed). Resolves '' or an error text;
 *  the hub publishes the change as `lookout.changed`. */
export async function setSummaries(on) {
  const want = on === true;
  try {
    const saved = await call('config.save', { agents: { lookout: { summaries: want } } });
    const held = saved && saved.agents && saved.agents.lookout && saved.agents.lookout.summaries;
    if (held !== want) return 'The hub did not save the setting. Its config may be locked by another writer; try again.';
    if (lookout) { lookout = { ...lookout, summaries: want }; changed(); }
    return '';
  } catch (e) { return errText(e); }
}
/** The assistant's own folder when `agents.lookout.cwd` is blank. */
export const ASSISTANT_DEFAULT_FOLDER = '~/.workspacer/lookout';
/** The choices of `agents.lookout.freshAfterIdleHours` (0: never). */
export const FRESH_AFTER_IDLE_CHOICES = [0, 4, 8, 24];
const lookoutConfig = (c) => (c && c.agents && c.agents.lookout && typeof c.agents.lookout === 'object') ? c.agents.lookout : {};
/** The assistant's folder as the hub's config holds it ('' is the default). */
export const assistantFolder = (c = cfg) => (typeof lookoutConfig(c).cwd === 'string' ? lookoutConfig(c).cwd : '');
/** Hours without the user's messages before the next one starts a fresh
 *  conversation (`agents.lookout.freshAfterIdleHours`; 8 when unset). */
export const freshAfterIdleHours = (c = cfg) => {
  const hours = lookoutConfig(c).freshAfterIdleHours;
  return FRESH_AFTER_IDLE_CHOICES.includes(hours) ? hours : 8;
};
/** Keep what config.save answered for one `agents.lookout` key. */
function keepLookoutConfig(key, value) {
  const agents = (cfg && cfg.agents && typeof cfg.agents === 'object') ? cfg.agents : {};
  cfg = { ...(cfg || {}), agents: { ...agents, lookout: { ...lookoutConfig(cfg), [key]: value } } };
  changed();
}
/** Save the assistant's folder (`agents.lookout.cwd`; blank: the default).
 *  The hub refuses a relative path. Resolves '' or an error text. */
export async function setAssistantFolder(raw) {
  const want = String(raw == null ? '' : raw).trim();
  try {
    const saved = await call('config.save', { agents: { lookout: { cwd: want } } });
    const held = lookoutConfig(saved).cwd;
    if (held !== want) return 'The hub did not save the setting. Its config may be locked by another writer; try again.';
    keepLookoutConfig('cwd', want);
    return '';
  } catch (e) { return errText(e); }
}
/** Save `agents.lookout.freshAfterIdleHours`. Resolves '' or an error text. */
export async function setFreshAfterIdleHours(hours) {
  const want = Number(hours);
  if (!FRESH_AFTER_IDLE_CHOICES.includes(want)) return 'Choose Off, 4, 8 or 24 hours.';
  try {
    const saved = await call('config.save', { agents: { lookout: { freshAfterIdleHours: want } } });
    const held = lookoutConfig(saved).freshAfterIdleHours;
    if (held !== want) return 'The hub did not save the setting. Its config may be locked by another writer; try again.';
    keepLookoutConfig('freshAfterIdleHours', want);
    return '';
  } catch (e) { return errText(e); }
}
/** What the assistant starts on, as the hub works it out: its own provider,
 *  else the manager's. `acpAgent` names a custom agent. */
export function assistantAgent(c = cfg) {
  const own = lookoutConfig(c);
  if (own.provider === 'acp') return { provider: 'acp', acpAgent: own.acpAgent || '' };
  return { provider: own.provider || (c && c.agents && c.agents.managerProvider) || 'claude', acpAgent: '' };
}
/** What it can start on, from `launch.providers`. */
export const assistantAgents = async () => {
  const rows = await call('launch.providers', {});
  return (Array.isArray(rows) ? rows : []).filter((r) => r && r.provider && (r.provider !== 'acp' || r.acpAgent));
};
/** Start the assistant on `agent` ({provider, acpAgent}) from its next new
 *  conversation. A provider writes titles too. Resolves '' or an error text. */
export async function setAssistantAgent({ provider, acpAgent }) {
  const agents = provider === 'acp' ? { lookout: { provider, acpAgent } } : { managerProvider: provider, lookout: { provider: null } };
  try {
    const now = assistantAgent(await call('config.save', { agents }));
    if (now.provider !== provider || now.acpAgent !== (acpAgent || '')) return 'The hub did not save the setting. Its config may be locked by another writer; try again.';
    if (agents.managerProvider) cfg = { ...(cfg || {}), agents: { ...((cfg && cfg.agents) || {}), managerProvider: provider } };
    keepLookoutConfig('acpAgent', acpAgent || '');
    keepLookoutConfig('provider', agents.lookout.provider);
    return '';
  } catch (e) { return errText(e); }
}
/** The user's own skills (`lookout.skills`): null until read, then
 *  `{ skills: [{ name, description, by, request }], error }`. Every session
 *  the hub starts loads them; the assistant writes them on request. */
let skillList = null;
export const userSkills = () => skillList;
/** Whether this token may read the user's skills. */
export const canReadSkills = () => !!lookout && can('lookout.skills');
/** Whether this token may delete one (an operator token the hub allows). */
export const canRemoveSkills = () => canReadSkills() && isOperator() && can('lookout.skillRemove');
const skillRow = (s) => ({
  name: String(s && s.name || ''),
  description: String(s && s.description || ''),
  by: String(s && s.by || ''),
  request: String(s && s.request || ''),
});
let skillsLoading = null;
/** Read the user's skills (one read at a time). Resolves '' or an error
 *  text. The hub bumps `lookout.status`'s `skillsVersion` on every change,
 *  and a list already read is read again then. */
export function loadSkills() {
  if (!skillsLoading) skillsLoading = readSkills().finally(() => { skillsLoading = null; });
  return skillsLoading;
}
async function readSkills() {
  if (!canReadSkills()) { skillList = null; return ''; }
  try {
    const r = await call('lookout.skills', {});
    const rows = Array.isArray(r && r.skills) ? r.skills.map(skillRow).filter((s) => s.name) : [];
    skillList = { skills: rows, error: '' };
    changed();
    return '';
  } catch (e) {
    skillList = { skills: (skillList && skillList.skills) || [], error: errText(e) };
    changed();
    return skillList.error;
  }
}
/** Who wrote a skill, for its second line. */
export const skillAuthor = (s) => (!s || !s.by ? '' : s.by === 'assistant' ? `Written by ${assistantName()}` : 'Written by you');
/** Delete one of the user's skills. Resolves '' or an error text. */
export async function removeSkill(name) {
  if (!canRemoveSkills()) return 'This token cannot delete skills.';
  try {
    await call('lookout.skillRemove', { name: String(name || '') });
    if (skillList) { skillList = { ...skillList, skills: skillList.skills.filter((s) => s.name !== name) }; changed(); }
    return '';
  } catch (e) { return errText(e); }
}
/** Whether this token may start the assistant. */
export const canOpenLookout = () => !!lookout && bus.connected && can('lookout.open');
let lookoutOpening = false;
/** Start or resume it. Resolves `{id}` or `{err}`. */
export async function openLookout() {
  lookoutOpening = true;
  changed();
  try {
    const r = await call('lookout.open', {}, 425000);
    return { id: String((r && r.sessionId) || lookoutSession()) };
  } catch (e) { return { err: errText(e) }; }
  finally { lookoutOpening = false; changed(); }
}
/** The Lookout row: the assistant's name, its dot tone and second line. */
export function lookoutRow() {
  if (!lookout) return null;
  const id = lookoutSession();
  const name = assistantName();
  if (lookoutOpening) return { id: '', name, state: 'starting', text: 'Starting…' };
  const own = id && sessions.get(id);
  if (own && isLive(own) && isBlocked(own)) return { id, name, state: 'needsYou', text: 'Needs your answer' };
  const counts = obj(lookout.counts);
  const n = (v) => Math.max(0, Number(v) || 0);
  switch (lookout.state) {
    case 'idle': return { id, name, state: 'idle', text: 'Nothing new' };
    case 'noticing': return { id, name, state: 'noticing', text: `${n(lookout.unread)} new` };
    case 'needsYou': return { id, name, state: 'needsYou', text: `${n(counts.needsYou)} need you` };
    default: return { id: '', name, state: 'off', text: canOpenLookout() ? 'Off — tap to start' : 'Off' };
  }
}

// ── config, recents, nodes, usage, jobs ───────────────────────────────────
export let cfg = null;
export let recents = [];
export let nodes = null;
export let usage = null;
export let jobs = null;
/** Why the last read of the jobs failed, or ''. */
export let jobsError = '';
let jobsTimer = null;
export const nodeState = { pending: new Set(), sleeping: new Set(), errors: new Map() };

export async function loadConfig() {
  if (!can('config.get')) return;
  try { cfg = await call('config.get', {}); changed(); } catch { /* derived marks stand */ }
}
// History (docs/session-roster.md §5). sessions.history pages every session
// the hub has ever seen; an older hub only has the in-memory sessions.recent.
export let historyAvailable = false;  // the first page came from sessions.history
export let historyNext = null;        // what asks for older rows, or null
export let historySearch = null;      // {query, rows, missing}: the hub's own matches
export let historyMissing = '';       // which machines the list goes without
const HISTORY_PAGE = 200;
const historyRows = (page) => (page && Array.isArray(page.sessions) ? page.sessions : null);
/** The rows of every machine that answered, each once; one of another machine
 *  has that in `hub`. Null when this hub's answer is none (an older hub). */
function historyOf(answer) {
  const rows = new Map();
  for (const [key, page] of answer.rows) {
    const some = historyRows(page);
    if (!some) { if (key) continue; return null; }
    for (const r of some) if (r && r.sessionId && !rows.has(r.sessionId)) rows.set(r.sessionId, key ? { ...r, hub: key } : r);
  }
  return [...rows.values()];
}
/** History rows are a page of 200; only screens that show them hold this
 *  (History, New agent), and only then does a reconnect read them again. */
let recentsHolds = 0, recentsAt = 0;
/** Read within the last minute: a picker can open on what is held. */
export const recentsFresh = () => Date.now() - recentsAt < 60000;
export function holdRecents() {
  recentsHolds++;
  let held = true;
  return () => { if (held) { held = false; recentsHolds--; } };
}
export async function loadRecents() {
  if (can('sessions.history')) {
    try {
      const show = (answer) => {
        const rows = historyOf(answer);
        if (!rows) return false;
        recents = rows;
        recentsAt = Date.now();
        historyNext = answer.next;
        historyMissing = missing(answer, 'listed');
        historyAvailable = true;
        changed();
        return true;
      };
      // Rows of other machines that are listed do not go while they are asked.
      const first = recents.some((r) => r && r.hub) ? undefined : show;
      if (show(await askEverywhere('sessions.history', { limit: HISTORY_PAGE }, { first }))) return;
    } catch { /* an older hub: fall back below */ }
  }
  historyAvailable = false;
  historyNext = null;
  if (!can('sessions.recent')) { recents = []; changed(); return; }
  try { recents = (await call('sessions.recent', {})) || []; recentsAt = Date.now(); } catch { recents = []; }
  changed();
}
// One more page of the unfiltered list; dropped if a refresh replaced it.
export async function loadOlderHistory() {
  const next = historyNext;
  if (!historyAvailable || !next) return null;
  try {
    const answer = await askEverywhere('sessions.history', { limit: HISTORY_PAGE }, { next });
    const rows = historyOf(answer);
    if (!rows) return 'invalid history page';
    if (historyNext !== next) return null;
    const known = new Set(recents.map((r) => r && r.sessionId));
    recents = recents.concat(rows.filter((r) => r && r.sessionId && !known.has(r.sessionId)));
    historyNext = answer.next;
    historyMissing = missing(answer, 'listed');
    changed();
    return null;
  } catch (err) { return errText(err); }
}
// The hub's own search: it also matches fields the page does not have (a
// first prompt) and rows older than the pages loaded so far.
export async function searchHistory(query) {
  const q = String(query || '').trim();
  if (!historyAvailable || !q) return;
  try {
    const show = (answer) => {
      const rows = historyOf(answer);
      if (rows) { historySearch = { query: q, rows, missing: missing(answer, 'searched') }; changed(); }
    };
    show(await askEverywhere('sessions.history', { limit: HISTORY_PAGE, query: q }, { first: show }));
  } catch { /* the page's own search still applies */ }
}
/** The history row of `id` on `hub`, whichever page it is on; null when there is none. */
async function historyRow(id, hub) {
  return (historyRows(await call(hub ? `hub:${hub}/sessions.history` : 'sessions.history', { limit: 5, query: id })) || []).find((r) => r && r.sessionId === id) || null;
}
// Delete a stopped session from history for good (row, events, transcript
// copy). The hub refuses a live one. Returns an error string, or null.
export async function forgetSession(id, hub = '') {
  let failed = null;
  try {
    await call(hub ? `hub:${hub}/sessions.forget` : 'sessions.forget', { sessionId: id });
  } catch (err) {
    failed = errText(err);
    // Deleted, with something more to tell.
    if (!/^This session is deleted from History/.test(failed)) return failed;
  }
  recents = recents.filter((r) => r && r.sessionId !== id);
  if (historySearch) historySearch = { ...historySearch, rows: historySearch.rows.filter((r) => r && r.sessionId !== id) };
  const s = sessions.get(id);
  if (s && !isLive(s)) sessions.delete(id);
  changed();
  return failed;
}
async function loadNodes() {
  // can('nodes.list') is true even on a hub with no registry; the call's
  // "no provider" answer is the feature check, and means absent, not error.
  try { nodes = ((await call('nodes.list', {})) || []).filter((n) => n && n.id); }
  catch { nodes = null; }
  changed();
}
export function applyNodeState(n) {
  if (!n || !n.id) return;
  nodeState.pending.delete(n.id); nodeState.sleeping.delete(n.id); nodeState.errors.delete(n.id);
  if (!nodes) nodes = [n];
  else { const i = nodes.findIndex((x) => x.id === n.id); if (i < 0) nodes.push(n); else nodes[i] = n; }
  changed();
}
let usageAt = 0;
export async function loadUsage(force) {
  if (!can('usage.report') || (!force && Date.now() - usageAt < 60000)) return;
  usageAt = Date.now();
  try { usage = await call('usage.report', {}); } catch { /* keep the last reading */ }
  changed();
}
/** Whether this phone may see and run jobs: Full control, or the computer's
 *  own browser. Unknown before the hello, so not offered then. */
export const seesJobs = () => bus.scope.name === 'operator' && can('jobs.list');
/** Each job's runs, newest first, read when it is opened. */
export const jobRuns = new Map();
export async function loadJobRuns(id) {
  try { const r = await call('jobs.history', { id }); jobRuns.set(id, Array.isArray(r && r.runs) ? r.runs : []); }
  catch (e) { jobRuns.set(id, { error: errText(e) }); }
  changed();
}
export async function loadJobs() {
  jobsError = '';
  if (!seesJobs()) { jobs = null; return; }
  try { const r = await call('jobs.list', {}); jobs = Array.isArray(r && r.jobs) ? r.jobs : []; }
  catch (e) { jobs = null; jobsError = errText(e); }
  changed();
}
export const proposals = () => (jobs || []).filter((j) => j && String(j.proposedBy || '').trim());

// ── conversation (sessions.conversation polling) ──────────────────────────
// Headless snapshots carry no conversation; the transcript lives behind
// sessions.conversation. Items fold into turns here: assistant text from
// stream transports coalesces, PTY blocks dedup, tool results attach to their
// call. `sinceSeq` anchors follow-ups; a backwards seq means the daemon
// rebuilt its log and we resync from zero.
//
// A chat opens on a small page (`limit`: the newest CONV_FIRST items), so a
// long session paints without shipping its log. Older items remain while the
// reply's `window_first_seq` exceeds `first_seq`; loadOlder asks for the page
// before it (`beforeSeq`), each item once, and the first older page is fetched
// behind the first paint so scrolling up is already there.
//
// The items themselves are kept (`st.items`), and a page that lands in front
// is folded together with them from scratch. A tool call on one page and its
// result on the next, or a streamed reply that straddles the seam, then fold
// exactly as they would have in one read.
//
// A daemon without `beforeSeq` answers such a read with its newest page and
// no `before` echo: from then on that chat pages by re-reading a larger
// window. One without paging at all answers in full and never reports a
// window, so it never offers older items.
const conv = new Map();
// Only what is on screen is fetched: a chat opens on its newest page, older
// pages come when the reader scrolls toward the top (chat.js backfill), and
// the open chat is polled quickly only while its agent works. Idle, it is
// polled slowly; any snapshot event for it fetches at once (a new message
// moves the row); a hidden page does not poll at all.
const CONV_LIVE_MS = 300;          // while its reply is being written: the last read brought more
const CONV_REFRESH_MS = 1000;      // while the agent works
const CONV_IDLE_MS = 15000;        // otherwise; its snapshot events fetch sooner
const CONV_FIRST = 50;   // the page a chat opens on
const CONV_PAGE = 100;   // each older page
const CONV_MAX = 3000;   // past this the phone stops paging; History owns the rest
const MAX_TURNS = 1500;
const MAX_RESULT = 4000;
export function convOf(id) {
  let st = conv.get(id);
  if (!st) {
    st = { seq: 0, space: null, turns: [], tools: new Map(), at: 0, loaded: false, inflight: false, timer: null, error: '',
      items: [], windowFirst: 0, cursor: true, older: false, fetchingOlder: false, prefetched: false,
      limit: CONV_FIRST, hasOlder: false, loadingOlder: false, reload: false };
    conv.set(id, st);
  }
  return st;
}
/** The turns to render: a rich snapshot's own conversation, else the fetched one. */
export function turnsOf(s) {
  if (s && s.conversation && s.conversation.length) return s.conversation;
  const st = conv.get(s && s.sessionId);
  return (st && st.turns) || [];
}
function pruneConv() {
  // The open one's machine may not have told of it yet.
  for (const [id, st] of conv) if (!sessions.has(id) && id !== watching) { clearTimeout(st.timer); conv.delete(id); }
  for (const id of earlier.keys()) if (!sessions.has(id)) earlier.delete(id);
}
let watching = '';
/** How often a socket has opened: a read that failed on an older one. */
let opens = 0;
/** What a read of `id`'s conversation asks: its newest page, or what came
 *  after the items held. resultChars: the daemon clips each tool result to
 *  what is kept here, so a page is not the weight of every file an agent
 *  read. An older daemon ignores it and the slice in applyItems applies. */
function convParams(id, st) {
  const params = { sessionId: id, resultChars: MAX_RESULT };
  if (st.seq === 0 || st.reload) params.limit = st.limit; else params.sinceSeq = st.seq;
  // The reactions held: sent whole again only when they are others.
  if (st.reactions && st.reactions.version) params.reactions = st.reactions.version;
  return params;
}
/** The fleet has been read: the open chat's row says how its items fold and
 *  which hub to ask, neither known when a chat is opened straight from a
 *  notification. Fold what came ahead of it, or read it now. */
function settleConversation() {
  const st = conv.get(watching), s = sessions.get(watching);
  if (!st || !s) return;
  // Another's: what this hub answers is not it. Its answer still out ends here.
  if (st.blind && hubOf(s)) { if (!st.inflight) { st.blind = false; refreshConversation(watching); } return; }
  if (st.blind && st.loaded) { st.blind = false; refold(watching, st, s); changed(watching); }
  if (!st.loaded && !st.inflight) fetchConv(watching);
}
/** Poll the conversation of the open chat (one at a time). */
export function watchConversation(id, hub = '') {
  if (watching && watching !== id) {
    const st = conv.get(watching);
    if (st) { clearTimeout(st.timer); st.timer = null; }
    if (sessions.get(watching)?.past || !sessions.has(watching)) { sessions.delete(watching); sessionHub.delete(watching); }
  }
  watching = id || '';
  // One in no list is read where it was found.
  if (id && hub && !sessions.has(id)) sessionHub.set(id, hub);
  pastMissing = '';
  if (id) { fetchConv(id); findPast(); }
}
/** What a chat that was deleted says in place of its messages. */
export const DELETED = 'This session is not in History any more: it was deleted.';
/** What the empty chat of a stopped session says, '' where there is nothing to
 *  add (the kernel's `Provider::empty_chat`, in the same words). Only of one
 *  that was read. */
export function emptyChat(s) {
  const provider = providerOf(s), st = conv.get(s.sessionId);
  const recites = provider === 'antigravity' || provider === 'acp';
  if (isLive(s) || isDeleted(s) || !st || !st.loaded || st.error || !(recites || ['copilot', 'pi', 'opencode'].includes(provider))) return '';
  return 'This chat is empty, or from before Workspacer saved chats of this agent.' + (recites ? ' Resuming it may bring it back.' : '');
}
/** The open chat's id, when no list and no history has it. */
export let pastMissing = '';
/** The open chat is of a session in no list: it stopped long since. The
 *  history says enough of it to read it, resume it and hand it off, and it is
 *  held (`past`) while its chat is open. */
async function findPast() {
  const id = watching;
  if (!id || !seeded || sessions.has(id) || !can('sessions.history')) return;
  let r;
  const hub = sessionHub.get(id) || '';
  // Asked anew: it may have been deleted since a list showed it.
  try { r = await historyRow(id, hub); } catch { return; /* the next list read asks again */ }
  if (watching !== id || sessions.has(id)) return;
  // One that runs is on its way in a list.
  if (r && r.mode && r.mode !== 'stopped') return;
  if (!r) pastMissing = id;
  else {
    sessions.set(id, { sessionId: id, ...(hub ? { hub } : {}), past: true, mode: 'stopped', cwd: r.cwd, provider: r.provider || 'claude', transport: r.transport,
      name: r.title || r.name, model: r.model, lastActivity: r.updatedAt || r.startedAt, parentSessionId: r.parentSessionId });
    settleConversation();
  }
  changed(id);
}
/** The next poll of the open chat. `soon`: something moved (its snapshot
 *  changed), so read after the short throttle even if it is idle. */
function scheduleConv(id, soon) {
  const st = convOf(id);
  // Offline: the next open reads it (see 'open' below).
  if (st.inflight || watching !== id || !linkFor(sessions.get(id)).connected) return;
  if (document.visibilityState === 'hidden') { clearTimeout(st.timer); st.timer = null; return; }
  const s = sessions.get(id);
  const every = isWorking(s) && st.live ? CONV_LIVE_MS : soon || isWorking(s) || !st.loaded ? CONV_REFRESH_MS : CONV_IDLE_MS;
  const due = st.at + every;
  if (st.timer) {
    if (!soon || st.due <= due) return;
    clearTimeout(st.timer);
  }
  st.due = due;
  st.timer = setTimeout(() => { st.timer = null; fetchConv(id); }, Math.max(0, due - Date.now()));
}
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState === 'visible' && watching) scheduleConv(watching, true);
});
/** Read the open chat's newest page again from scratch. */
export function refreshConversation(id) {
  const st = conv.get(id);
  if (!st) return;
  clearTimeout(st.timer); st.timer = null;
  resetConv(st);
  st.loaded = false;
  st.reload = true;
  changed(id);
  if (!st.inflight) fetchConv(id);
}
function resetConv(st) {
  st.seq = 0; st.space = null; st.turns = []; st.tools = new Map(); st.items = []; st.windowFirst = 0; st.plan = null;
  st.limit = CONV_FIRST; st.hasOlder = false; st.older = false; st.prefetched = false;
}
/** Fold every held item from scratch (a page landed in front, or the window
 *  was re-read), keeping answered-question anchors on their turns. */
function refold(id, st, s) {
  const fresh = { seq: 0, turns: [], tools: new Map(), plan: st.plan, reactions: st.reactions };
  applyItems(fresh, st.items, s);
  shiftResolved(id, prependedTurns(st.turns, fresh.turns));
  st.turns = fresh.turns; st.tools = fresh.tools; st.plan = fresh.plan;
}
async function fetchConv(id) {
  const s = sessions.get(id);
  const st = convOf(id);
  if (st.inflight || !linkFor(s).connected) return;
  if (!s) {
    // Opened before the first list has come: ask anyway, it is one of this
    // hub's unless the list says otherwise (settleConversation).
    if (seeded) return;
    st.blind = true;
  }
  if (s && s.conversation && s.conversation.length) { st.loaded = true; st.loadingOlder = false; st.older = false; return; }
  if (hubDown(s)) { st.loadingOlder = false; st.older = false; return; }
  st.inflight = true;
  const onOpen = opensOf(hubOf(s));
  let didChange = false, failed = false;
  // Three reads: the page before the held window (`older`), a windowed read
  // that replaces it (first load, or a larger window on a daemon without a
  // cursor), and a follow-up that appends what came after the cursor.
  const older = st.older && st.seq > 0 && !st.reload;
  const full = !older && (st.seq === 0 || st.reload);
  const before = st.windowFirst;
  st.older = false;
  st.fetchingOlder = older;
  const params = older ? { sessionId: id, resultChars: MAX_RESULT, beforeSeq: before, limit: CONV_PAGE } : convParams(id, st);
  if (full) st.reload = false;
  try {
    const r = await call(qualify(id, 'sessions.conversation'), params);
    st.at = Date.now();
    const seq = r && typeof r.seq === 'number' ? r.seq : 0;
    const items = r && Array.isArray(r.items) ? r.items : [];
    // Each one's place in the chat, for what is asked of a part of it.
    if (r && Array.isArray(r.item_ids) && r.item_ids.length === items.length) items.forEach((it, i) => { it.seq = r.item_ids[i]; });
    const windowFirst = r && typeof r.window_first_seq === 'number' ? r.window_first_seq : 0;
    const first = Math.max(1, r && typeof r.first_seq === 'number' ? r.first_seq : 1);
    // The sequence space `seq` counts in; an older engine names none.
    const space = r && typeof r.epoch === 'number' ? r.epoch : r && typeof r.idle_epoch === 'number' ? r.idle_epoch : null;
    const moved = !full && space !== null && st.space !== null && space !== st.space;
    if (seq < st.seq || moved) {
      // The daemon rebuilt its log: nothing held describes it. Start over.
      resetConv(st); st.inflight = false;
      return fetchConv(id);
    }
    if (full || space !== null) st.space = space;
    if (older && !(r && r.before === before)) {
      // No echo: this daemon ignored the cursor and sent its newest page.
      // Page this chat the old way, by re-reading a larger window.
      st.cursor = false;
      st.limit = Math.min(CONV_MAX, st.items.length + CONV_PAGE);
      st.reload = true;
    } else if (older) {
      if (before === st.windowFirst && items.length) {
        st.items = items.concat(st.items);
        st.windowFirst = windowFirst || st.windowFirst;
        refold(id, st, s);
        didChange = true;
      }
      st.hasOlder = items.length > 0 && st.windowFirst > first && st.items.length < CONV_MAX && st.turns.length < MAX_TURNS;
    } else if (full) {
      st.items = items;
      st.deleted = !!r && r.deleted === true;
      st.windowFirst = windowFirst;
      refold(id, st, s);
      st.hasOlder = windowFirst > first && st.turns.length < MAX_TURNS &&
        (st.cursor ? st.items.length < CONV_MAX : st.limit < CONV_MAX);
      st.seq = seq;
      didChange = true;
    } else {
      // Only a real advance counts: an empty log answers {seq:0} forever.
      didChange = items.length > 0 || (st.seq === 0 && seq > 0) || !st.loaded;
      if (items.length) {
        applyItems(st, items, s);
        for (const it of items) st.items.push(it);
        // Bound the held items like the turns: past this, paging is over.
        if (st.items.length > CONV_MAX + CONV_PAGE) {
          st.items.splice(0, st.items.length - CONV_MAX);
          st.windowFirst = 0; st.hasOlder = false;
        }
      }
      if (st.turns.length >= MAX_TURNS) st.hasOlder = false;
      st.live = items.length > 0;
      st.seq = seq;
    }
    if (r && r.reactions && !older) { st.reactions = r.reactions; didChange = true; }
    st.loaded = true;
    st.error = '';
  } catch (e) {
    st.at = Date.now();
    // Asked before the list came, and not one of this hub's: not an error.
    if (!s) st.at = 0; else st.error = errText(e);
    didChange = didChange || st.loadingOlder;
    failed = true;
  }
  if (older || full) st.loadingOlder = st.reload;
  st.inflight = false; st.fetchingOlder = false;
  if (didChange) changed(id);
  // Older pages wait for the reader to scroll toward them (loadOlder).
  if ((st.reload || st.older) && watching === id) fetchConv(id);
  // Lost with its socket, and another has opened since: ask that one now.
  else if (failed && onOpen !== opensOf(hubOf(s)) && watching === id) fetchConv(id);
  else if (!s) settleConversation();
  else scheduleConv(id);
}
/** Ask for the next older page of `id`'s conversation. False when there is
 *  none (or one is already on its way). */
export function loadOlder(id) {
  const st = conv.get(id);
  if (!st || !st.hasOlder || st.loadingOlder) return false;
  st.loadingOlder = true;
  // The page fetched behind the first paint is already on its way: wait for it.
  if (st.older || st.fetchingOlder) { changed(id); return true; }
  if (st.cursor && st.windowFirst) st.older = true;
  else { st.limit = Math.min(CONV_MAX, st.limit + CONV_PAGE); st.reload = true; }
  clearTimeout(st.timer); st.timer = null;
  if (!st.inflight) fetchConv(id);
  changed(id);
  return true;
}
/** How many turns a wider window added in front of the ones already held. */
function prependedTurns(before, after) {
  if (!before.length) return 0;
  // What only held items may have gone: they hang on a turn before them now.
  const from = Math.max(0, before.findIndex((t) => !t.holder)), head = before[from];
  const same = (t) => t.role === head.role && t.content === head.content && (t.timestamp || 0) === (head.timestamp || 0);
  const at = after.findIndex(same);
  return Math.max(0, at >= 0 ? at - from : after.length - before.length);
}
const tsOf = (it) => {
  const raw = it.timestamp || it.updatedAt || it.ts;
  if (typeof raw === 'number') return raw;
  const t = raw ? Date.parse(raw) : NaN;
  return Number.isFinite(t) ? t : 0;
};
const OUTCOMES = new Set(['allowed', 'allowed_always', 'denied', 'answered', 'declined', 'blocked']);
/** A `decision` item (claudemon session/conversation/decisions.rs) as the page
 *  shows it, or null for one this page cannot word. It never says who decided. */
function decisionOf(it, at) {
  if (!OUTCOMES.has(it.outcome)) return null;
  const text = (v) => (typeof v === 'string' ? v : '');
  return {
    subject: text(it.subject), outcome: it.outcome, requestId: text(it.request_id), toolUseId: text(it.tool_use_id),
    tool: text(it.tool), summary: text(it.summary), rule: text(it.rule), note: text(it.note), at,
    questions: (Array.isArray(it.questions) ? it.questions : []).filter((q) => q && typeof q === 'object').map((q) => ({
      question: text(q.question), header: text(q.header).trim(), multi: q.multi_select === true, secret: q.secret === true,
      answer: text(q.answer).trim(), options: (Array.isArray(q.options) ? q.options : []).map(String),
    })),
  };
}
const MADE = new Set(['board', 'pull_request', 'ticket', 'agent', 'file']);
/** What an agent made or touched (contracts/schemas/chat-item.schema.json), as
 *  the page keeps it, or null when it names nothing. `key`: the same one told
 *  again; `call`: the tool call it came from; `url`: a web address or ''. */
function madeOf(kind, it) {
  const text = (v, max = 400) => (typeof v === 'string' ? v.slice(0, max).trim() : ''), part = (v) => (v && typeof v === 'object' ? v : {});
  const count = (v) => (Number.isSafeInteger(v) && v > 0 ? v : 0);
  const id = text(it.id, 4096), link = part(it.link), to = link.open === 'url' ? text(link.target, 4096) : '', call = text(part(it.by).tool_use_id);
  if (!id) return null;
  const made = { kind, id, call, title: text(it.title, 300), url: /^https?:\/\//i.test(to) ? to : '' };
  let as = [];
  if (kind === 'board') as = [made.revision = count(it.revision) || 1];
  else if (kind === 'file') {
    Object.assign(made, { path: text(it.path, 4096) || id, oldPath: text(it.old_path, 4096), change: text(it.change), via: text(it.via), shared: it.shared === true, more: count(it.more), at: tsOf(it) });
    as = [made.change, made.via, call, it.timestamp];
  } else if (kind !== 'agent') as = [made.action = text(it.action)];
  if (kind === 'board') made.summary = text(it.summary);
  if (kind === 'pull_request') Object.assign(made, { repo: text(it.repo), number: count(it.number) });
  if (kind === 'ticket') made.ticket = text(it.key) || id;
  if (kind === 'agent') Object.assign(made, { label: text(it.label), provider: text(it.provider, 40) });
  made.key = JSON.stringify([kind, id, ...as]);
  return made;
}
/** What is known of an error, or true when it does not say. */
const errorOf = (e) => (typeof e.message === 'string' && e.message.trim()
  ? { scope: e.scope, message: e.message.trim().slice(0, 4000) } : true);
/** Your reaction was saved: show it now. The version held stays, so the next
 *  read brings the list as the hub has it. */
export function noteReaction(id, messageId, emoji) {
  const st = conv.get(id);
  if (!st) return;
  const held = st.reactions || { version: '', items: [] };
  const items = held.items.filter((r) => r.message_id !== messageId || r.by !== 'user');
  if (emoji) items.push({ message_id: messageId, by: 'user', emoji });
  st.reactions = { version: held.version, items };
  changed(id);
  scheduleConv(id, true);
}
const reacted = (st, id) => !!id && !!st.reactions && st.reactions.items.some((r) => r.message_id === id);
export function applyItems(st, items, s) {
  const streaming = !!s && (s.transport === 'stream' || (s.provider && s.provider !== 'claude'));
  // The same message told twice: by its name, or a stream's echo, which has
  // no time, met by the provider's transcript, which has (native
  // transcript.rs). The same words said again are another message, and a
  // reply is never one from before the last thing you said.
  const told = (role, content, at, messageId) => {
    const from = Math.max(0, st.turns.length - 5);
    const near = st.turns.slice(role === 'assistant' ? Math.max(from, st.turns.findLastIndex((t) => t.role === 'user')) : from).filter((t) => t.role === role && t.content === content);
    return near.find((t) => messageId && t.messageId === messageId) || near.find((t) => at && (!t.timestamp || t.timestamp === at));
  };
  let keys = null;   // of what was made, once some is told of
  for (const it of items) {
    const kind = it.kind || it.type;
    const at = tsOf(it);
    if (kind === 'user_message') {
      const text = userWords(it.text || '');
      if (!text) continue;
      // A stream send is echoed without a timestamp, then the transcript
      // delivers the same turn with one: merge rather than duplicate.
      const echo = told('user', text, at, it.message_id);
      if (echo) {
        if (at) echo.timestamp = at;
        // The provider's own name for it, unless the first is reacted to.
        if (it.message_id && !reacted(st, echo.messageId)) echo.messageId = it.message_id;
        continue;
      }
      st.turns.push({ role: 'user', content: text, timestamp: at, messageId: it.message_id || '', ...(it.seq && { seq: it.seq }) });
    } else if (kind === 'assistant_text') {
      const text = it.text || '';
      if (!text) continue;
      const last = st.turns[st.turns.length - 1], messageId = it.message_id || '';
      // Another message is a turn of its own, reacted to on its own.
      if (streaming && last && !last.holder && !last.notice && it.notice !== true && !last.error && !it.error && last.role === 'assistant' && last.messageId === messageId && !last.decision && !(last.toolCalls && last.toolCalls.length)) {
        if (last.content && text.startsWith(last.content)) last.content = text;
        else last.content += text;
        if (at) { last.begunAt = last.begunAt || last.timestamp; last.timestamp = at; }
      } else {
        const error = it.error && errorOf(it.error), same = told('assistant', text, at, messageId);
        if (!same) st.turns.push({ role: 'assistant', content: text, timestamp: at, messageId, ...(it.notice === true && { notice: true }), ...(error && { error }) });
        else if (at) same.timestamp = at;
      }
    } else if (kind === 'tool_use') {
      const tid = it.id || '';
      if (tid && st.tools.has(tid)) continue;
      const tc = { id: tid, name: it.name || 'tool', input: it.input, status: 'running', startedAt: at };
      if (tid) st.tools.set(tid, tc);
      // A terminal agent writes a call down only after it was allowed.
      const early = tid ? st.turns.findLastIndex((t) => t.decision && t.decision.toolUseId === tid) : -1;
      const [asked] = early >= 0 ? st.turns.splice(early, 1) : [];
      if (asked) tc.decision = asked.decision;
      st.turns.push({ role: 'assistant', content: '', timestamp: at, toolCalls: [tc] });
      if (asked && asked.made) {
        if (!early) st.turns.unshift({ role: 'assistant', content: '', timestamp: asked.timestamp, holder: true });
        const on = st.turns[Math.max(0, early - 1)];
        on.made = [...(on.made || []), ...asked.made];
      }
    } else if (kind === 'tool_result') {
      const tc = st.tools.get(it.tool_use_id);
      if (tc) {
        tc.status = it.is_error ? 'failed' : 'complete';
        tc.completedAt = at || tc.startedAt;
        tc.output = String(it.content || '').slice(0, MAX_RESULT);
      }
    } else if (kind === 'decision') {
      // What was settled on a card: on its call, else a turn of its own. Told
      // twice, it shows once.
      const decision = decisionOf(it, at);
      if (!decision) continue;
      const tc = st.tools.get(decision.toolUseId);
      if (tc) { tc.decision = decision; continue; }
      const same = st.turns.findLast((t) => t.decision && t.decision.requestId && t.decision.requestId === decision.requestId && t.decision.at === at);
      if (same) same.decision = decision;
      else st.turns.push({ role: 'assistant', content: '', timestamp: at, decision });
    } else if (kind === 'slash_command') {
      st.turns.push({ role: 'user', content: '', timestamp: at, ...(it.seq && { seq: it.seq }), command: { name: it.name || '', args: it.args || '' } });
    } else if (kind === 'command_output') {
      for (let i = st.turns.length - 1; i >= 0; i--) {
        const c = st.turns[i].command;
        if (c) { c.output = String(it.output || '').slice(0, MAX_RESULT); c.outputIsError = !!it.is_error; break; }
      }
    } else if (kind === 'plan') {
      st.plan = { steps: Array.isArray(it.steps) ? it.steps : [], at };
    } else if (MADE.has(kind)) {
      // It hangs on the turn it came after, so it splits no message; with none
      // yet, on one of no words. Told twice, it shows once.
      const made = madeOf(kind, it);
      keys ||= new Set(st.turns.flatMap((t) => (t.made || []).map((m) => m.key)));
      if (!made || keys.has(made.key)) continue;
      keys.add(made.key);
      if (!st.turns.length) st.turns.push({ role: 'assistant', content: '', timestamp: at, holder: true });
      const on = st.turns.at(-1);
      on.made = [...(on.made || []), made];
    }
  }
  // Bound the client copy: the phone can stay open for days.
  if (st.turns.length > MAX_TURNS) st.turns.splice(0, st.turns.length - MAX_TURNS);
}

// ── the conversation a switched session carries on ────────────────────────
// A session moved to another provider is a new one that names the old
// (`continuesFrom`, native navigation.rs `earlier_ids`). What was said before
// is read once, when the reader reaches the start of the newest part.
const EARLIER_ITEMS = 200, EARLIER_PARTS = 16;
const earlier = new Map();   // sessionId -> {ids, parts: [{id, s, turns, cut}], loading, error}
/** The sessions `s` carries on, oldest first; the oldest may be one the list
 *  no longer has. A loop stops. */
export function earlierIds(s) {
  const ids = [], text = (x) => String((x && x.continuesFrom) || '');
  for (let id = text(s); id && id !== s.sessionId && !ids.includes(id) && ids.length < EARLIER_PARTS; id = text(sessions.get(id))) ids.unshift(id);
  return ids;
}
/** The earlier parts of `s`, asked for the first time they are wanted; null
 *  when it has none. */
export function earlierOf(s) {
  const ids = earlierIds(s);
  if (!ids.length) return null;
  let st = earlier.get(s.sessionId);
  if (!st || st.ids.join() !== ids.join() || (st.error && st.opens !== opensOf(hubOf(s)))) {
    if (!online(s)) return st || { ids, parts: [], loading: true, error: '' };
    st = { ids, parts: [], loading: true, error: '', opens: opensOf(hubOf(s)) };
    earlier.set(s.sessionId, st);
    readEarlier(s, st);
  }
  return st;
}
async function readEarlier(s, st) {
  try {
    const parts = [];
    for (const id of st.ids) {
      const own = sessions.get(id) || { sessionId: id, cwd: s.cwd, transport: 'stream', ...(hubOf(s) && { hub: hubOf(s) }) };
      const r = await call(qualify(s.sessionId, 'sessions.conversation'), { sessionId: id, resultChars: MAX_RESULT, limit: EARLIER_ITEMS });
      const fold = { turns: [], tools: new Map() };
      applyItems(fold, (r && Array.isArray(r.items) && r.items) || [], own);
      parts.push({ id, s: own, turns: fold.turns, cut: !!r && r.window_first_seq > Math.max(1, r.first_seq || 1) });
    }
    st.parts = parts;
  } catch (e) { st.error = errText(e); }
  st.loading = false;
  changed(s.sessionId);
}

// ── provider subagent (child) conversation ────────────────────────────────
const childConv = new Map();
export function childConvOf(parentId, agentId) {
  const key = parentId + '/' + agentId;
  let st = childConv.get(key);
  if (!st) { st = { seq: 0, turns: [], tools: new Map(), loaded: false, error: '', at: 0 }; childConv.set(key, st); }
  return st;
}
export async function fetchChild(parentId, agentId) {
  const st = childConvOf(parentId, agentId);
  try {
    // `known`: the copy held, so an unchanged transcript is not sent again.
    const r = await call(qualify(parentId, 'sessions.subagentConversation'), { sessionId: parentId, agentId, resultChars: MAX_RESULT, known: st.hash || '' });
    if (r && r.same === true) { st.at = Date.now(); return; }
    if (!r) { st.error = 'Child transcript is not available yet'; st.loaded = true; changed(parentId); return; }
    const fresh = { ...st, seq: 0, turns: [], tools: new Map() };
    applyItems(fresh, Array.isArray(r.items) ? r.items : [], { transport: 'stream', provider: 'claude' });
    st.turns = fresh.turns; st.tools = fresh.tools; st.plan = fresh.plan;
    st.hash = r.hash || '';
    st.loaded = true; st.error = ''; st.at = Date.now();
  } catch (e) { st.loaded = true; st.error = errText(e); }
  changed(parentId);
}

/** Composer drafts survive navigation (and carry a handoff's staged message),
 *  and a reload or a phone that closed the app: what you typed, nothing of the
 *  session, kept on this device for the newest few until sent or signed out. */
const DRAFTS_KEY = 'wks-drafts', DRAFTS_KEPT = 30, DRAFT_MAX = 20000;
class Drafts extends Map {
  /** Session -> the machine it was on when this was written: its row may be
   *  gone, or not here yet, when that machine is let go of. */
  on = new Map();
  /** The key of the machine `id` was written for, '' for this page's own;
   *  undefined when nothing says. */
  machine(id) {
    const [, about, hub] = /^(commit|prnew|prreview|pr):(@[^:]*)?/.exec(id) || [];
    return about ? machineKey(hub || '') : sessions.has(id) ? machineKey(sessionHub.get(id)) : this.on.get(id);
  }
  set(id, text, on = this.machine(id)) {
    super.delete(id);
    if (text && text.trim()) super.set(id, text);
    if (on !== undefined) this.on.set(id, on);
    this.save();
    return this;
  }
  delete(id) { const had = super.delete(id); if (had) this.save(); return had; }
  clear() { super.clear(); this.save(); }
  save() {
    if (!this.ready) return;
    try {
      const kept = [...this].slice(-DRAFTS_KEPT).filter(([, text]) => text.length <= DRAFT_MAX).map(([id, text]) => [id, text, this.machine(id)]);
      if (kept.length) localStorage.setItem(DRAFTS_KEY, JSON.stringify(kept)); else localStorage.removeItem(DRAFTS_KEY);
    } catch { /* full or blocked: this visit only */ }
  }
}
export const drafts = new Drafts();
try {
  for (const [id, text, on] of JSON.parse(localStorage.getItem(DRAFTS_KEY) || '[]')) if (typeof id === 'string' && typeof text === 'string') drafts.set(id, text, typeof on === 'string' ? on : undefined);
} catch { /* none, or not ours */ }
drafts.ready = true;

/** The New agent task not yet started: kept on this device, so leaving the
 *  page (or the phone reloading it) does not lose what was typed. */
const NEW_TASK_KEY = 'wks.mnext.newTask';
export const newTask = () => { try { return localStorage.getItem(NEW_TASK_KEY) || ''; } catch { return ''; } };
export function keepNewTask(text) {
  try {
    if (text && text.trim()) localStorage.setItem(NEW_TASK_KEY, text); else localStorage.removeItem(NEW_TASK_KEY);
  } catch { /* storage full or refused: the open page still holds it */ }
}

// ── answered questions (client-side trace, anchored by turn count) ────────
export const resolved = new Map();
export function recordResolved(id, declined, answers, questions, anchorLen) {
  if (!questions || !questions.length) return;
  const sig = questions.map((q) => q.question).join('\u0000');
  const list = resolved.get(id) || [];
  if (list.some((r) => r.sig === sig && r.anchorLen === anchorLen)) return;
  list.push({ sig, anchorLen, questions, answers, declined });
  resolved.set(id, list);
}
/** Older turns arrived in front: answered-question traces move with theirs. */
function shiftResolved(id, by) {
  if (!by) return;
  for (const r of resolved.get(id) || []) r.anchorLen += by;
}
/** The id of the card the session shows, or '' when it has none (a hook
 *  approval, an older daemon): the hub then takes the decision for whatever
 *  card is up when it arrives. */
export const cardId = (s) => String((s && (s.pendingRequestId || (s.pendingApproval && s.pendingApproval.requestId))) || '');
/** A pick belongs to the question SET it was made against. */
export function questionSig(s) {
  const qs = (s && s.pendingQuestions) || [];
  return hash(qs.map((q) => q.question).join('\u0000'));
}

// ── bus wiring ────────────────────────────────────────────────────────────
setFirstReads(() => {
  const reads = [
    ['sessions.snapshots', { view: 'fleet' }],
    ['federation.peers', {}],
    ['sessionOpen.get', {}],
    ['sessionArchive.get', {}],
    sidebarRead(),
  ];
  const s = sessions.get(watching);
  if (watching && !hubOf(s) && !(s && s.conversation && s.conversation.length)) {
    reads.push(['sessions.conversation', convParams(watching, convOf(watching))]);
  }
  return reads;
});
onBus('open', () => {
  opens++;
  seed();
  // What the open chat missed while the socket was gone.
  if (watching) { const st = convOf(watching); clearTimeout(st.timer); st.timer = null; fetchConv(watching); }
});
onBus('reconcile', reconcile);
onBus('hello', () => {
  loadConfig();
  loadArchive();
  if (recentsHolds) loadRecents();
  loadNodes();
  loadUsage(true);
  loadJobs();
  loadTriage();
  loadLookout();
  changed();
});
onBus('state', (on) => {
  // Disconnected: nothing held says what the hub's triage is now (the next
  // hello reads it again).
  if (!on) { triage = null; lookout = null; triageReadSeq++; lookoutReadSeq++; }
  changed();
});
onBus('event', (ev) => {
  lastEventAt = Date.now();
  const t = ev.type || '';
  const peer = ev.hub || '';
  if (t === 'sessions.snapshot' && ev.data && ev.data.sessionId) {
    const snap = ev.data;
    // A stamped push can only have crossed a live link.
    if (peer) offlineHubs.delete(peer);
    if ((peer || machineKey(sessionHub.get(snap.sessionId))) && !tells(snap.sessionId, peer)) return;
    if (peer) snap.hub = peer;
    upsert(snap);
    if (watching === snap.sessionId) scheduleConv(snap.sessionId, true);
  } else if (t === 'hub.peer.disconnected') {
    const d = ev.data || {};
    if (d.peer) { linkChanged(d.peer); offlineHubs.set(d.peer, Date.parse(d.lastSeen || '') || Date.now()); changed(); }
  } else if (t === 'hub.peer.connected') {
    const d = ev.data || {};
    if (d.peer) { linkChanged(d.peer); offlineHubs.delete(d.peer); reseedPeer(d.peer); }
  } else if (t === 'node.state_changed') {
    applyNodeState((ev.data || {}).node);
  } else if (t === 'sessionOpen.changed' && !peer) {
    openEventSinceRead = true;
    if (applyOpen(ev.data, false)) changed();
  } else if (t === 'sessionRead.changed' && (!peer || directly(peer))) {
    const id = takeRead(ev.data, peer);
    if (id) changed(id);
  } else if (t === 'sessionTriage.changed' && !peer) {
    if (applyTriage(ev.data, false)) changed();
  } else if (t === 'lookout.changed' && !peer) {
    lookoutEventSinceRead = true;
    const skillsBefore = lookout ? lookout.skillsVersion : undefined;
    if (applyLookout(ev.data)) changed();
    if (skillList !== null && lookout && lookout.skillsVersion !== skillsBefore) loadSkills();
  } else if (t === 'sessionArchive.changed' && !peer) {
    archiveEventSinceRead = true;
    if (applyArchive(ev.data, false)) changed();
  } else if (t === 'jobs.changed' && !peer) {
    // A signal without fields; a run starting and ending says it twice.
    clearTimeout(jobsTimer);
    if (seesJobs()) jobsTimer = setTimeout(() => { loadJobs(); for (const id of jobRuns.keys()) loadJobRuns(id); }, 300);
  } else if (t.indexOf('workflow.') === 0) {
    changed();
  }
});

export { bus };
