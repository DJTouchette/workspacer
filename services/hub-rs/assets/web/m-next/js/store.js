// Everything the screens render from: live session snapshots (local and
// federated), the shared archive, the hub's open set, conversations,
// usage, jobs, nodes and config. Ported from /m's data layer — the fold,
// federation routing, peer seeds/tombstones, archive ordering and the
// conversation polling fallback behave exactly as they did there.
//
// Views never call the bus for data directly; they read here and call
// `changed()` listeners via `onChange`.
import { bus, call, can, isOperator, on as onBus, setFirstReads } from './bus.js';
import { basename, hash, errText, userWords } from './util.js';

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
export const hubGone = (id) => { const h = sessionHub.get(id); return !!h && offlineHubs.has(h); };
/** A linked machine's assistant (its Lookout's row, `lookout: true`) is
 *  read-only here: its hub refuses every control that arrives over the link,
 *  since the link cannot tell you from that machine's agents. Reading works. */
export const readOnlyLookout = (s) => !!hubOf(s) && !!s && s.lookout === true;
/** Why `s` is read-only here (see readOnlyLookout). */
export const readOnlyLine = (s) =>
  `${(s && String(s.label || '').trim()) || 'The assistant'} on ${hubOf(s)} is read-only here. Talk to it on that machine, or ask your assistant to tell it.`;
/** The bus applies the tier check to the BARE method either way. */
export const qualify = (id, method) => { const h = sessionHub.get(id); return h ? `hub:${h}/${method}` : method; };
export let peers = [];

// Two providers serve snapshots: rich desktop rows and sparse headless rows.
// A sparse row must never clobber detail we already hold — merge it over.
function fold(snap) {
  // Whatever the hub last hashed for this row no longer describes what is
  // held: the next list read must send it again (see readFleet).
  rowHashes.delete(snap.sessionId);
  const prev = sessions.get(snap.sessionId);
  const next = snap.sparse && prev ? Object.assign({}, prev, snap) : snap;
  // `starting` is present only while the hub calls the row Starting; a later
  // sparse row without it must not inherit the stale flag through the merge.
  if (next !== snap && !('starting' in snap)) delete next.starting;
  // The card's id moves with the card: the hub leaves `pendingRequestId` out
  // when a card has none, and a held one would name the card before it.
  if (next !== snap && !('pendingRequestId' in snap) && ['pendingApproval', 'pendingQuestions'].some((k) => k in snap)) delete next.pendingRequestId;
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
    if (hubName) { row.hub = hubName; sessionHub.set(row.sessionId, hubName); }
    else sessionHub.delete(row.sessionId);
    seen.add(row.sessionId);
    fold(row);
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
export async function seed() {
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
      if (seen.has(id)) continue;
      const h = sessionHub.get(id);
      if (h && offlineHubs.has(h)) continue;
      sessions.delete(id); sessionHub.delete(id); rowHashes.delete(id);
    }
    pruneConv();
    seeded = true;
    changed();
  } catch { /* the hub line shows offline */ }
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
  await seed();
}

/** The peer list and each connected peer's fleet. Reads only (never rejects):
 *  null when the list could not be read, null rows for a peer that did not
 *  answer. */
async function readPeers() {
  let list;
  // A reconnect knows the links it had: their fleets need not wait for the list.
  const early = new Map(peers.filter((p) => p.connected).map((p) => [p.name, readFleet(p.name).catch(() => null)]));
  try { list = (await call('federation.peers', {})) || []; } catch { return null; }
  const named = list.filter((p) => p && p.name);
  const rows = await Promise.all(named.map((p) => (p.connected ? early.get(p.name) || readFleet(p.name).catch(() => null) : null)));
  return { named, rows };
}
function applyPeers(read, seen) {
  if (!read) { peers = []; return; }
  peers = read.named;
  const names = new Set();
  for (const p of peers) {
    names.add(p.name);
    if (p.connected) offlineHubs.delete(p.name);
    else if (!offlineHubs.has(p.name)) offlineHubs.set(p.name, p.lastSeen || 0);
  }
  // An UNLINKED hub is gone, not offline: its tombstones go with the link.
  for (const h of [...offlineHubs.keys()]) if (!names.has(h)) offlineHubs.delete(h);
  peers.forEach((p, i) => {
    if (!p.connected) return;
    const fleet = read.rows[i];
    if (!fleet) {
      // A blip on a nominally-connected link must not wipe the peer's rows.
      for (const [id, h] of sessionHub) if (h === p.name) seen.add(id);
      return;
    }
    applyFleet(fleet, p.name, seen);
  });
}
/** A peer's link came back: replace its fleet wholesale. */
async function reseedPeer(name) {
  try {
    const seen = new Set();
    applyFleet(await readFleet(name), name, seen);
    for (const [id, h] of [...sessionHub]) {
      if (h === name && !seen.has(id)) { sessions.delete(id); sessionHub.delete(id); rowHashes.delete(id); }
    }
  } catch { /* the 25s reconcile retries */ }
  changed();
}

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
  return true;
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
/** Stopped by the host closing rather than ended: resumable from the composer. */
export const isPaused = (s) =>
  !!s && !isLive(s) && kept.has(s.sessionId) && !ended.has(s.sessionId) && RESUMABLE.has(s.provider || 'claude');
/** The providers whose conversation the hub can resume (native's `resumable`). */
const RESUMABLE = new Set(['claude', 'codex', 'antigravity', 'acp']);
/** A stopped session of one of them can be resumed by sending. */
export const canResume = (s) => !!s && !isLive(s) && RESUMABLE.has(s.provider || 'claude') && !!s.cwd;
export const providerOf = (s) => (s && s.provider) || 'claude';

/** Native's status vocabulary (ui.rs session_status, kept.rs status_of). */
export function status(s) {
  if (hubDown(s)) return { label: 'Offline', tone: 'muted', key: 'offline' };
  if (!isLive(s)) return isPaused(s) ? { label: 'Paused', tone: 'accent', key: 'paused' } : { label: 'Ended', tone: 'muted', key: 'ended' };
  if (s.pendingApproval) return { label: 'Needs approval', tone: 'warning', key: 'approval' };
  if (s.pendingQuestions && s.pendingQuestions.length) return { label: 'Needs your input', tone: 'warning', key: 'question' };
  if (s.starting) return { label: 'Starting', tone: 'muted', key: 'starting' };
  const a = s.ambientState || s.mode || '';
  if (WORKING.has(a)) return { label: 'Working', tone: 'busy', key: 'working' };
  if (a === 'waiting_approval' || a === 'approval') return { label: 'Needs approval', tone: 'warning', key: 'approval' };
  if (a === 'waiting_input' || a === 'question') return { label: 'Needs your input', tone: 'warning', key: 'question' };
  if (a === 'starting' || a === 'initializing') return { label: 'Starting', tone: 'muted', key: 'starting' };
  if (a === 'background') return { label: 'Background', tone: 'muted', key: 'background' };
  if (a === 'idle' || a === 'input') return { label: 'Ready', tone: 'success', key: 'ready' };
  return { label: 'Session', tone: 'muted', key: 'other' };
}
export const needsYou = (s) => isLive(s) && !hubDown(s) && isBlocked(s);

/** The row title: the launch label (or hub auto-title), else the folder. */
export const titleOf = (s) => (s && (s.label || s.customName || s.name || s.title)) || basename(s && s.cwd) ||
  String((s && s.sessionId) || '').slice(0, 8) || 'Session';
/** The project a session is about: where it runs in a worktree, the project
 *  that was made from (`projectCwd`), never the worktree's own folder. */
export const projectOf = (s) => basename((s && (s.projectCwd || s.cwd)) || '');

// ── lineage (native shell/navigation.rs) ──────────────────────────────────
/** The session that started this one. Like native's wire DTO, the engine's
 *  `parent_session_id` spelling counts too. */
export const parentOf = (s) => String((s && (s.parentSessionId || s.parent_session_id)) || '');
/** Filters apply to whole lineages, not single rows (native lineage_filter):
 *  spawned workers run in their own worktrees and states, so a filter that
 *  matches only the manager would drop its workers, and one that matches only
 *  a worker would show it with no manager, as a row of its own. A session is
 *  kept when it or an ancestor in `list` matches; the ancestors of every kept
 *  session are kept too, as context, so nesting survives filtering. */
export function lineageFilter(list, matches) {
  const byId = new Map(list.map((s) => [s.sessionId, s]));
  const ancestors = (s) => {
    const out = [], seen = new Set([s.sessionId]);
    for (let cur = s; ;) {
      const p = parentOf(cur);
      const up = p && !seen.has(p) && byId.get(p);
      if (!up) return out;
      seen.add(p); out.push(up); cur = up;
    }
  };
  const keep = new Set();
  for (const s of list) {
    const chain = ancestors(s);
    if (matches(s) || chain.some(matches)) {
      keep.add(s.sessionId);
      for (const a of chain) keep.add(a.sessionId);
    }
  }
  return list.filter((s) => keep.has(s.sessionId));
}
/** When the session was made (ms), for newest-first children; 0 unknown. */
export const createdAt = (s) => {
  const t = Date.parse((s && s.startedAt) || '');
  return Number.isFinite(t) ? t : 0;
};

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
export const permissionOf = (s) => (s && (s.livePermissionMode || (s.settings && s.settings.permissionMode))) || '';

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
export const costOf = (s) => (s.statusLine && s.statusLine.costUSD) ?? (s.usage && s.usage.costUSD) ?? null;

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
  if (['stopped', 'ended'].includes(st)) return { label: 'Ended', tone: 'muted' };
  if (['failed', 'error'].includes(st)) return { label: 'Failed', tone: 'error' };
  if (st === 'lost') return { label: 'Unavailable', tone: 'muted' };
  if (['approval', 'waiting_approval'].includes(st)) return { label: 'Needs approval', tone: 'warning' };
  if (['question', 'waiting_input'].includes(st)) return { label: 'Needs input', tone: 'warning' };
  if (['input', 'idle'].includes(st)) return { label: 'Ready', tone: 'success' };
  return { label: 'Starting', tone: 'muted' };
}

// ── cleared children (device-local, like native's cleared_children) ───────
const CLEARED_KEY = 'wks.mnext.clearedChildren';
const cleared = new Set(JSON.parse(localStorage.getItem(CLEARED_KEY) || '[]'));
export const isCleared = (parentId, childId) => cleared.has(parentId + '/' + childId);
export function clearChild(parentId, childId) {
  cleared.add(parentId + '/' + childId);
  localStorage.setItem(CLEARED_KEY, JSON.stringify([...cleared].slice(-500)));
  changed(parentId);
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
  return call('sessionArchive.set', { sessionId: id, archived: on })
    .then((doc) => { applyArchive(doc, false); settle(); return ''; })
    .catch((e) => { settle(); return errText(e); })
    .finally(() => changed());
}

// ── Triage view (sessionTriage, lookout.status) ───────────────────────────
// The user's own decisions about lineages: Pin, Later and Done, shared by
// every client of this hub (docs/triage-view-and-lookout.md). Keyed by
// lineage root. View state only: it never starts, stops or changes a
// session. Which presentation the list uses (Status or Triage) is this
// device's choice; the state it renders is the hub's. A peer's sessions are
// never triaged from here.
const SIDEBAR_VIEW_KEY = 'wks.mnext.sidebarView';
/** 'status' or 'triage': this device's Sidebar view (any other value reads
 *  as Status, like native). */
export const sidebarView = () => (localStorage.getItem(SIDEBAR_VIEW_KEY) === 'triage' ? 'triage' : 'status');
export function setSidebarView(v) {
  localStorage.setItem(SIDEBAR_VIEW_KEY, v === 'triage' ? 'triage' : 'status');
  changed();
}
/** The Triage view is shown: chosen here, and this hub's document is held. */
export const triageView = () => sidebarView() === 'triage' && !!triage;

export let triage = null;               // {version, pinned, later, done, resurfaced}
/** This hub keeps triage (a read succeeded since hello said it may). */
export let triageSupported = false;
let triageReadSeq = 0;
const obj = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? v : {});
function applyTriage(doc, force) {
  if (!doc || typeof doc !== 'object' || typeof doc.version !== 'number') return false;
  if (!force && triage && triage.version >= doc.version) return false;
  // Tolerant: a missing or malformed map is an empty one.
  triage = { version: doc.version, pinned: obj(doc.pinned), later: obj(doc.later), done: obj(doc.done), resurfaced: obj(doc.resurfaced) };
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
/** `root`'s Later mark unless its time has come: `{until|null, at}`. */
export function laterOf(root, now = Date.now(), doc = triage) {
  const l = doc && doc.later[root];
  if (!l || typeof l !== 'object') return null;
  const until = finite(l.until);
  return until === null || until > now ? { until, at: finite(l.at) || 0 } : null;
}
/** The mark that decides `root`'s place, by precedence: Later (unexpired) >
 *  Done > Pinned. `{kind, until?, at, order?}` or null. */
export function triageOf(root, now = Date.now(), doc = triage) {
  if (!doc || !root || sessionHub.has(root)) return null;
  const later = laterOf(root, now, doc);
  if (later) return { kind: 'later', ...later };
  const d = doc.done[root];
  if (d) return { kind: 'done', at: finite(d.at) || 0 };
  const p = doc.pinned[root];
  if (p) return { kind: 'pinned', order: Number.isInteger(p.order) ? p.order : null, at: finite(p.at) || 0 };
  return null;
}
/** When `root` last came back: the hub's stamp, or an expired Later's time. */
function resurfacedStamp(root, now, doc) {
  const r = finite(doc && doc.resurfaced[root]);
  const l = doc && doc.later[root];
  const until = l && finite(l.until);
  const expired = until !== null && until !== undefined && until <= now ? until : null;
  return Math.max(r || 0, expired || 0) || null;
}
/** `root` is pinned (Pinned can coexist with Later or Done). */
export const isPinned = (root, doc = triage) => !!(doc && root && Object.prototype.hasOwnProperty.call(doc.pinned, root));
/** The pinned roots in their order (ties by when pinned, then id). */
export function pinOrder(doc = triage) {
  if (!doc) return [];
  const key = (p) => (Number.isInteger(p && p.order) ? p.order : Number.MAX_SAFE_INTEGER);
  return Object.keys(doc.pinned).sort((a, b) => {
    const pa = doc.pinned[a], pb = doc.pinned[b];
    return key(pa) - key(pb) || ((finite(pa && pa.at) || 0) - (finite(pb && pb.at) || 0)) || (a < b ? -1 : a > b ? 1 : 0);
  });
}

/** A time field as epoch ms: a number, or an ISO string; null unknown. */
const msOf = (v) => {
  if (typeof v === 'number') return Number.isFinite(v) && v > 0 ? v : null;
  const t = Date.parse(v || '');
  return Number.isFinite(t) ? t : null;
};
/** The visible sessions as lineages (native lineages_of): each root, in the
 *  list's order, with its rows parent first and children newest made first.
 *  A parent that is not listed leaves its child a root; malformed cycles
 *  become lineages of their own. */
export function lineagesOf(list) {
  const ids = new Map(list.map((s) => [s.sessionId, s]));
  const kids = new Map(), roots = [];
  for (const s of list) {
    const p = parentOf(s);
    if (p && p !== s.sessionId && ids.has(p)) { if (!kids.has(p)) kids.set(p, []); kids.get(p).push(s); }
    else roots.push(s);
  }
  for (const k of kids.values()) k.sort((a, b) => (msOf(b.startedAt) || 0) - (msOf(a.startedAt) || 0));
  const seen = new Set(), out = [];
  for (const root of roots.concat(list)) {
    const rows = [], stack = [[root, 0]];
    while (stack.length) {
      const [s, depth] = stack.pop();
      if (seen.has(s.sessionId)) continue;
      seen.add(s.sessionId);
      rows.push({ s, depth });
      const k = kids.get(s.sessionId) || [];
      for (let i = k.length - 1; i >= 0; i--) stack.push([k[i], depth + 1]);
    }
    if (rows.length) out.push({ root: root.sessionId, rows });
  }
  return out;
}
/** A member's own status group (native SessionSection::of, without the
 *  unseen-finish mark this client does not hold). */
function memberGroup(s) {
  if (isLive(s) && !hubDown(s) && isBlocked(s)) return 0;            // needs you
  if (isLive(s) && !hubDown(s) && (isWorking(s) || s.starting || runningTasks(s) > 0)) return 1; // working
  return 2;                                                           // idle
}
/** Top to bottom, as native's triage_sections. */
export const TRIAGE_SECTIONS = [
  { id: 'pinned', label: 'Pinned' },
  { id: 'needs', label: 'Needs you' },
  { id: 'working', label: 'Working' },
  { id: 'idle', label: 'Idle' },
  { id: 'later', label: 'Later' },
  { id: 'done', label: 'Done' },
];
/** The Triage view's sections, each `{id, label, lineages}`; a lineage is
 *  `{root, rows: [{s, depth}], resurfaced, mark}`. A lineage stays together:
 *  the root's mark decides first (Later, then Done, then Pinned), else its
 *  most urgent member. Pinned in the user's order; Needs you and Idle most
 *  recently resurfaced first; Working newest made first; Later soonest back
 *  first ("until brought back" last); Done most recently done first. Ties
 *  keep the list's order. Empty sections are left out. */
export function triageSections(list, now = Date.now(), doc = triage) {
  const pins = new Map(pinOrder(doc).map((id, i) => [id, i]));
  const keyed = [];
  for (const lin of lineagesOf(list)) {
    let resurfaced = resurfacedStamp(lin.root, now, doc) || 0;
    for (const { s } of lin.rows) {
      for (const t of [msOf(s.startedAt), msOf(s.lastActivity), msOf(s.completedAt), msOf(s.endedAt)]) {
        if (t && t > resurfaced) resurfaced = t;
      }
    }
    const mark = triageOf(lin.root, now, doc);
    let section, key;
    if (mark && mark.kind === 'later') { section = 'later'; key = mark.until === null ? Infinity : mark.until; }
    else if (mark && mark.kind === 'done') { section = 'done'; key = -mark.at; }
    else if (mark && mark.kind === 'pinned') { section = 'pinned'; key = pins.has(lin.root) ? pins.get(lin.root) : Infinity; }
    else {
      const g = Math.min(...lin.rows.map((r) => memberGroup(r.s)));
      section = g === 0 ? 'needs' : g === 1 ? 'working' : 'idle';
      key = section === 'working' ? -(msOf(lin.rows[0].s.startedAt) || 0) : -resurfaced;
    }
    keyed.push({ section, key, lineage: { root: lin.root, rows: lin.rows, resurfaced: resurfaced || null, mark } });
  }
  const order = TRIAGE_SECTIONS.map((x) => x.id);
  keyed.sort((a, b) => (order.indexOf(a.section) - order.indexOf(b.section)) || (a.key === b.key ? 0 : a.key < b.key ? -1 : 1));
  const out = [];
  for (const k of keyed) {
    const last = out[out.length - 1];
    if (last && last.id === k.section) last.lineages.push(k.lineage);
    else out.push({ ...TRIAGE_SECTIONS.find((x) => x.id === k.section), lineages: [k.lineage] });
  }
  return out;
}

// Words for time (native sessions/triage.rs).
const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const dayStart = (d) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
const daysApart = (a, b) => Math.round((dayStart(a) - dayStart(b)) / 86400000);
const dateLabel = (d) => `${MONTHS[d.getMonth()]} ${d.getDate()}`;
/** A row's short age: "now", "4m", "2h", then the weekday within a week
 *  ("Tue"), then the date ("Mar 3"). */
export function ageLabel(at, now = Date.now()) {
  if (!at) return '';
  const minutes = Math.floor((now - at) / 60000);
  if (minutes < 1) return 'now';
  if (minutes < 60) return `${minutes}m`;
  if (minutes < 1440) return `${Math.floor(minutes / 60)}h`;
  const then = new Date(at);
  return minutes < 7 * 1440 ? DAYS[then.getDay()] : dateLabel(then);
}
/** A Later row's time: "until 9:00" today, "until Tue" within a week, else
 *  "until Mar 3"; "until brought back" with no time. */
export function untilLabel(until, now = Date.now()) {
  if (until === null || until === undefined) return 'until brought back';
  const then = new Date(until), today = new Date(now);
  if (daysApart(then, today) === 0) return 'until ' + then.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
  if (daysApart(then, today) < 7) return 'until ' + DAYS[then.getDay()];
  return 'until ' + dateLabel(then);
}
/** Do later's choices, as native's LaterPreset; `until` is null for "until
 *  I bring it back". A choice whose time has passed (this evening, after
 *  18:00) is not offered. */
export function laterPresets(now = Date.now()) {
  const d = new Date(now);
  const at = (days, hour) => new Date(d.getFullYear(), d.getMonth(), d.getDate() + days, hour, 0, 0, 0).getTime();
  const ahead = 7 - ((d.getDay() + 6) % 7);
  return [
    { id: 'hour', label: 'In 1 hour', until: now + 3600000 },
    { id: 'evening', label: 'This evening', until: at(0, 18) },
    { id: 'tomorrow', label: 'Tomorrow', until: at(1, 9) },
    { id: 'nextWeek', label: 'Next week', until: at(ahead, 9) },
    { id: 'open', label: 'Until I bring it back', until: null },
  ].filter((p) => p.until === null || p.until > now);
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
export const rootOf = (id) => { const c = ancestry(id); return c[c.length - 1]; };
/** The pinned roots the Triage view lists, in their order: held, not
 *  archived, and not the Lookout's own session. */
export const listedPins = () => {
  const own = lookoutSession();
  return pinOrder().filter((x) => sessions.has(x) && !isArchived(x) && x !== own && rootOf(x) === x);
};
/** May this connection change triage on `id`: this hub's own session, a hub
 *  that keeps triage, and the method in this token's tier. */
export const canTriage = (id, method = 'sessionTriage.done') =>
  !!triage && !!id && !sessionHub.has(id) && bus.connected && can(method);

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
  if (!id || sessionHub.has(id) || !triage || !can('sessionTriage.restore')) return '';
  const now = Date.now();
  const marked = ancestry(id).filter((x) => { const m = triageOf(x, now); return m && m.kind === 'done'; });
  let err = '';
  for (const x of marked) err = (await restoreRoot(x)) || err;
  return err;
}

/** "Moved by Juno: why" ("Pinned by …" for a pin), `name` being the
 *  assistant's display name, when the entry that decides `root`'s place now
 *  is one the Lookout made (`by: "lookout"`); '' for the user's own marks.
 *  Lenient: another author, or a reason that is not a string, reads as
 *  none; a reason is cut to 200. */
export function lookoutNote(root, now = Date.now(), doc = triage, name = assistantName()) {
  const mark = triageOf(root, now, doc);
  if (!mark) return '';
  const entry = doc[mark.kind === 'pinned' ? 'pinned' : mark.kind][root];
  if (!entry || typeof entry !== 'object' || entry.by !== 'lookout') return '';
  const verb = mark.kind === 'pinned' ? 'Pinned' : 'Moved';
  const reason = typeof entry.reason === 'string' ? entry.reason.trim().slice(0, 200) : '';
  return reason ? `${verb} by ${name}: ${reason}` : `${verb} by ${name}`;
}

// ── First tidy ──────────────────────────────────────────────────────────
// A one-time offer in the Triage view: when five or more lineages have sat
// in Idle for more than a week, move them to Done in one change
// (`sessionTriage.doneMany`), with a short Undo of exactly what the hub
// moved (`sessionTriage.restoreMany`). Moving or "Not now" is remembered on
// this device, and the offer never returns.
const FIRST_TIDY_KEY = 'wks.mnext.firstTidy';
export const FIRST_TIDY_MIN = 5;
export const FIRST_TIDY_IDLE_MS = 7 * 86400000;
const TIDY_UNDO_MS = 10000;
export let tidyUndo = null;             // {ids, skipped, until}
let tidyUndoTimer = null, tidyBusy = false;
/** This connection's hub answered that it has no bulk move. */
let tidyUnsupported = false;
export const firstTidyDecided = () => !!localStorage.getItem(FIRST_TIDY_KEY);
/** Not now: never offered again on this device. */
export function dismissFirstTidy() { localStorage.setItem(FIRST_TIDY_KEY, 'dismissed'); changed(); }
/** The roots a tidy would move among `list` (every listed local session):
 *  lineages in Idle whose newest activity is more than a week old. */
export function staleIdleRoots(list, now = Date.now(), doc = triage) {
  const idle = triageSections(list, now, doc).find((sec) => sec.id === 'idle');
  return idle ? idle.lineages.filter((l) => l.resurfaced && l.resurfaced < now - FIRST_TIDY_IDLE_MS && !sessionHub.has(l.root)).map((l) => l.root) : [];
}
/** The roots the card offers to move, or null: the Triage view, connected,
 *  a hub (and token) with the bulk move, not answered on this device,
 *  nothing on its way, and enough lineages. */
export function firstTidyOffer(list, now = Date.now()) {
  if (!triageView() || !bus.connected || firstTidyDecided() || tidyUnsupported || tidyBusy || !can('sessionTriage.doneMany')) return null;
  const roots = staleIdleRoots(list, now);
  return roots.length >= FIRST_TIDY_MIN ? roots : null;
}
const unsupportedErr = (e) => /unknown method|method not found|no provider|not offered/i.test(errText(e));
/** One bulk change, retried once after a lost compare-and-swap. Resolves
 *  to the reply (the document plus `applied` and `skipped`). */
async function triageMany(method, ids) {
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
/** Move `roots` to Done. Resolves `{err, applied, skipped}`; a hub without
 *  the bulk move stops offering it on this connection (not remembered, so
 *  an updated hub may still offer it). */
export async function runFirstTidy(roots) {
  tidyBusy = true;
  clearTimeout(tidyUndoTimer);
  tidyUndo = null;
  changed();
  try {
    const r = await triageMany('doneMany', roots);
    const applied = (Array.isArray(r.applied) ? r.applied : []).filter((id) => typeof id === 'string' && id);
    const skipped = Array.isArray(r.skipped) ? r.skipped.length : 0;
    localStorage.setItem(FIRST_TIDY_KEY, 'moved');
    if (applied.length && can('sessionTriage.restoreMany')) {
      tidyUndo = { ids: applied, skipped, until: Date.now() + TIDY_UNDO_MS };
      tidyUndoTimer = setTimeout(() => { tidyUndo = null; changed(); }, TIDY_UNDO_MS);
    }
    return { err: '', applied, skipped };
  } catch (e) {
    if (unsupportedErr(e)) { tidyUnsupported = true; return { err: 'this hub cannot move sessions to Done in bulk; update it to tidy from here', applied: [], skipped: 0 }; }
    return { err: errText(e), applied: [], skipped: 0 };
  } finally {
    tidyBusy = false;
    changed();
  }
}
/** Bring back exactly what the last tidy moved. Resolves an error text or ''. */
export async function undoFirstTidy() {
  const undo = tidyUndo;
  clearTimeout(tidyUndoTimer);
  tidyUndo = null;
  changed();
  if (!undo) return '';
  try { await triageMany('restoreMany', undo.ids); return ''; } catch (e) { return errText(e); }
}
/** "Moved 6 to Done", or "Moved 6 (2 skipped)". */
export const movedText = (n, skipped) => (skipped ? `Moved ${n} (${skipped} skipped)` : `Moved ${n} to Done`);

// The Lookout: one always-present companion session per hub. The phone shows
// its status and opens its chat; it never starts one (lookout.open is not in
// a phone's tier).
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
/** The Lookout row: the assistant's name, its dot tone and second line. */
export function lookoutRow() {
  if (!lookout) return null;
  const id = lookoutSession();
  const name = assistantName();
  const own = id && sessions.get(id);
  if (own && isLive(own) && isBlocked(own)) return { id, name, state: 'needsYou', text: 'Needs your answer' };
  const counts = obj(lookout.counts);
  const n = (v) => Math.max(0, Number(v) || 0);
  switch (lookout.state) {
    case 'idle': return { id, name, state: 'idle', text: 'Nothing new' };
    case 'noticing': return { id, name, state: 'noticing', text: `${n(lookout.unread)} new` };
    case 'needsYou': return { id, name, state: 'needsYou', text: `${n(counts.needsYou)} need you` };
    default: return { id: '', name, state: 'off', text: 'Off' };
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
export const nodeState = { pending: new Set(), sleeping: new Set(), errors: new Map() };

export async function loadConfig() {
  if (!can('config.get')) return;
  try { cfg = await call('config.get', {}); changed(); } catch { /* derived marks stand */ }
}
// History (docs/session-roster.md §5). sessions.history pages every session
// the hub has ever seen; an older hub only has the in-memory sessions.recent.
export let historyAvailable = false;  // the first page came from sessions.history
export let historyNext = null;        // cursor for older rows, or null
export let historySearch = null;      // {query, rows}: the hub's own matches
const HISTORY_PAGE = 200;
const historyRows = (page) => (page && Array.isArray(page.sessions) ? page.sessions : null);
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
      const page = await call('sessions.history', { limit: HISTORY_PAGE });
      const rows = historyRows(page);
      if (rows) {
        recents = rows;
        recentsAt = Date.now();
        historyNext = (page && typeof page.next === 'string' && page.next) || null;
        historyAvailable = true;
        changed();
        return;
      }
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
  const cursor = historyNext;
  if (!historyAvailable || !cursor) return null;
  try {
    const page = await call('sessions.history', { limit: HISTORY_PAGE, cursor });
    const rows = historyRows(page);
    if (!rows) return 'invalid history page';
    if (historyNext !== cursor) return null;
    const known = new Set(recents.map((r) => r && r.sessionId));
    recents = recents.concat(rows.filter((r) => r && r.sessionId && !known.has(r.sessionId)));
    historyNext = (typeof page.next === 'string' && page.next) || null;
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
    const rows = historyRows(await call('sessions.history', { limit: HISTORY_PAGE, query: q }));
    if (rows) { historySearch = { query: q, rows }; changed(); }
  } catch { /* the page's own search still applies */ }
}
// Delete a stopped session from history for good (row, events, transcript
// copy). The hub refuses a live one. Returns an error string, or null.
export async function forgetSession(id) {
  try {
    await call('sessions.forget', { sessionId: id });
  } catch (err) { return errText(err); }
  recents = recents.filter((r) => r && r.sessionId !== id);
  if (historySearch) historySearch = { ...historySearch, rows: historySearch.rows.filter((r) => r && r.sessionId !== id) };
  const s = sessions.get(id);
  if (s && !isLive(s)) sessions.delete(id);
  changed();
  return null;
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
export async function loadJobs() {
  jobsError = '';
  if (!can('jobs.list')) { jobs = null; return; }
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
    st = { seq: 0, turns: [], tools: new Map(), at: 0, loaded: false, inflight: false, timer: null, error: '',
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
  for (const [id, st] of conv) if (!sessions.has(id)) { clearTimeout(st.timer); conv.delete(id); }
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
  if (st.blind && hubOf(s)) { st.blind = false; if (!st.inflight) refreshConversation(watching); return; }
  if (st.blind && st.loaded) { st.blind = false; refold(watching, st, s); changed(watching); }
  if (!st.loaded && !st.inflight) fetchConv(watching);
}
/** Poll the conversation of the open chat (one at a time). */
export function watchConversation(id) {
  if (watching && watching !== id) { const st = conv.get(watching); if (st) { clearTimeout(st.timer); st.timer = null; } }
  watching = id || '';
  if (id) fetchConv(id);
}
/** The next poll of the open chat. `soon`: something moved (its snapshot
 *  changed), so read after the short throttle even if it is idle. */
function scheduleConv(id, soon) {
  const st = convOf(id);
  // Offline: the next open reads it (see 'open' below).
  if (st.inflight || watching !== id || !bus.connected) return;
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
  st.seq = 0; st.turns = []; st.tools = new Map(); st.items = []; st.windowFirst = 0;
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
  if (st.inflight || !bus.connected) return;
  if (!s) {
    // Opened before the first list has come: ask anyway, it is one of this
    // hub's unless the list says otherwise (settleConversation).
    if (seeded) return;
    st.blind = true;
  }
  if (s && s.conversation && s.conversation.length) { st.loaded = true; st.loadingOlder = false; st.older = false; return; }
  if (hubDown(s)) { st.loadingOlder = false; st.older = false; return; }
  st.inflight = true;
  const onOpen = opens;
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
    const windowFirst = r && typeof r.window_first_seq === 'number' ? r.window_first_seq : 0;
    const first = Math.max(1, r && typeof r.first_seq === 'number' ? r.first_seq : 1);
    if (seq < st.seq) {
      // The daemon rebuilt its log: nothing held describes it. Start over.
      resetConv(st); st.inflight = false;
      return fetchConv(id);
    }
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
  else if (failed && onOpen !== opens && watching === id) fetchConv(id);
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
  const head = before[0];
  const same = (t) => t.role === head.role && t.content === head.content && (t.timestamp || 0) === (head.timestamp || 0);
  const at = after.findIndex(same);
  return at >= 0 ? at : Math.max(0, after.length - before.length);
}
const tsOf = (it) => {
  const raw = it.timestamp || it.updatedAt || it.ts;
  if (typeof raw === 'number') return raw;
  const t = raw ? Date.parse(raw) : NaN;
  return Number.isFinite(t) ? t : 0;
};
const OUTCOMES = new Set(['allowed', 'allowed_always', 'denied', 'answered', 'declined']);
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
      st.turns.push({ role: 'user', content: text, timestamp: at, messageId: it.message_id || '' });
    } else if (kind === 'assistant_text') {
      const text = it.text || '';
      if (!text) continue;
      const last = st.turns[st.turns.length - 1], messageId = it.message_id || '';
      // Another message is a turn of its own, reacted to on its own.
      if (streaming && last && !last.notice && it.notice !== true && last.role === 'assistant' && last.messageId === messageId && !last.decision && !(last.toolCalls && last.toolCalls.length)) {
        if (last.content && text.startsWith(last.content)) last.content = text;
        else last.content += text;
        if (at) last.timestamp = at;
      } else {
        const same = told('assistant', text, at, messageId);
        if (!same) st.turns.push({ role: 'assistant', content: text, timestamp: at, messageId, ...(it.notice === true && { notice: true }) });
        else if (at) same.timestamp = at;
      }
    } else if (kind === 'tool_use') {
      const tid = it.id || '';
      if (tid && st.tools.has(tid)) continue;
      const tc = { id: tid, name: it.name || 'tool', input: it.input, status: 'running', startedAt: at };
      if (tid) st.tools.set(tid, tc);
      // A terminal agent writes a call down only after it was allowed.
      const early = tid ? st.turns.findLastIndex((t) => t.decision && t.decision.toolUseId === tid) : -1;
      if (early >= 0) tc.decision = st.turns.splice(early, 1)[0].decision;
      st.turns.push({ role: 'assistant', content: '', timestamp: at, toolCalls: [tc] });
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
      st.turns.push({ role: 'user', content: '', timestamp: at, command: { name: it.name || '', args: it.args || '' } });
    } else if (kind === 'command_output') {
      for (let i = st.turns.length - 1; i >= 0; i--) {
        const c = st.turns[i].command;
        if (c) { c.output = String(it.output || '').slice(0, MAX_RESULT); c.outputIsError = !!it.is_error; break; }
      }
    } else if (kind === 'plan') {
      st.plan = { steps: Array.isArray(it.steps) ? it.steps : [], at };
    }
  }
  // Bound the client copy: the phone can stay open for days.
  if (st.turns.length > MAX_TURNS) st.turns.splice(0, st.turns.length - MAX_TURNS);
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
  set(id, text) {
    super.delete(id);
    if (text && text.trim()) super.set(id, text);
    this.save();
    return this;
  }
  delete(id) { const had = super.delete(id); if (had) this.save(); return had; }
  clear() { super.clear(); this.save(); }
  save() {
    if (!this.ready) return;
    try {
      const kept = [...this].slice(-DRAFTS_KEPT).filter(([, text]) => text.length <= DRAFT_MAX);
      if (kept.length) localStorage.setItem(DRAFTS_KEY, JSON.stringify(kept)); else localStorage.removeItem(DRAFTS_KEY);
    } catch { /* full or blocked: this visit only */ }
  }
}
export const drafts = new Drafts();
try {
  for (const [id, text] of JSON.parse(localStorage.getItem(DRAFTS_KEY) || '[]')) if (typeof id === 'string' && typeof text === 'string') drafts.set(id, text);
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
  if (!on) { triage = null; lookout = null; triageReadSeq++; lookoutReadSeq++; tidyUnsupported = false; }
  changed();
});
onBus('event', (ev) => {
  lastEventAt = Date.now();
  const t = ev.type || '';
  const peer = ev.hub || '';
  if (t === 'sessions.snapshot' && ev.data && ev.data.sessionId) {
    const snap = ev.data;
    if (peer) {
      snap.hub = peer;
      sessionHub.set(snap.sessionId, peer);
      // A stamped push can only have crossed a live link.
      offlineHubs.delete(peer);
    }
    upsert(snap);
    if (watching === snap.sessionId) scheduleConv(snap.sessionId, true);
  } else if (t === 'hub.peer.disconnected') {
    const d = ev.data || {};
    if (d.peer) { offlineHubs.set(d.peer, Date.parse(d.lastSeen || '') || Date.now()); changed(); }
  } else if (t === 'hub.peer.connected') {
    const d = ev.data || {};
    if (d.peer) { offlineHubs.delete(d.peer); reseedPeer(d.peer); }
  } else if (t === 'node.state_changed') {
    applyNodeState((ev.data || {}).node);
  } else if (t === 'sessionOpen.changed' && !peer) {
    openEventSinceRead = true;
    if (applyOpen(ev.data, false)) changed();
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
  } else if (t.indexOf('workflow.') === 0) {
    changed();
  }
});

export { bus };
