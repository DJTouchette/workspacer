// The session list, as every client of this hub shows it: sections, order,
// nesting, words, icons and menus all come from the hub (`sidebar.get`, then
// `sidebar.changed`), worked out by the rules the native app runs itself
// (crates/workspacer-kernel/src/sidebar). This module holds that document,
// hides rows (filters, folded sections, an archive on its way) and says the
// times by this phone's clock. It decides nothing else about the list.
//
// With other machines paired (machines.js) each one's list is read the same
// way, and they are drawn as one: see `merged`.
import { bus, call, can, on as onBus, machines, machineKey, linkFor, ownMethod } from './bus.js';
import { changed, isArchived, sessions, sessionHub, triageMany, distance, ownersMoved, linkedAs } from './store.js';
import { errText } from './util.js';

/** `{version, view, sections, total, hosts, tidy?, assistant?, rows, menuItems}`;
 *  null until first read. Kept through a disconnect, drawn as offline. */
export let sidebar = null;
/** Each machine's list, this page's own under ''. `newest`: the newest version
 *  an event named; a read that is older is read again. */
const held = new Map([['', { doc: null, newest: 0, reading: false, again: false }]]);
let rev = 0;
function hold(key, doc) {
  held.get(key).doc = doc;
  if (!key) sidebar = doc;
  rev++;
}

const list = (v) => (Array.isArray(v) ? v : []);
const map = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? v : {});

/** The read a dial can carry ahead of the socket. */
export const sidebarRead = (key = '') => { const { doc } = held.get(key); return ['sidebar.get', doc && !doc.loading ? { known: doc.version } : {}]; };
export async function loadSidebar(key = '') {
  const h = held.get(key);
  if (!h || !can('sidebar.get', key)) return;
  if (h.reading) { h.again = true; return; }
  h.reading = true;
  try {
    const [method, params] = sidebarRead(key);
    const doc = await call(ownMethod(key, method), params);
    if (doc && !doc.same && Array.isArray(doc.sections)) { hold(key, { ...doc, rows: map(doc.rows) }); changed(); }
    if (h.doc && (h.doc.loading || h.doc.version < h.newest)) h.again = true;
    if (!key && sidebar && !sidebar.loading) handOver();
  } catch { /* the next connect or reconcile reads it */ }
  h.reading = false;
  if (h.again && linkFor(key).connected) { h.again = false; setTimeout(() => loadSidebar(key), 250); }
}
function take(key, change) {
  const h = held.get(key);
  if (!h || typeof change.version !== 'number') return;
  h.newest = Math.max(h.newest, change.version);
  // Before the first read answers, that read says it all.
  if (!h.doc || h.doc.version >= change.version) return;
  if (h.doc.version !== change.base) { loadSidebar(key); return; }
  const { base, rows, gone, ...head } = change;
  const next = { ...h.doc.rows, ...map(rows) };
  for (const id of list(gone)) delete next[id];
  hold(key, { ...head, rows: next, menuItems: h.doc.menuItems });
  // An open chat redraws for its own row only.
  for (const id of ['sidebar', ...Object.keys(map(rows))]) changed(id);
}
onBus('open', () => { held.get('').newest = 0; loadSidebar(); });
onBus('reconcile', () => loadSidebar());
onBus('state', (on) => { rev++; if (!on) { const h = held.get(''); h.reading = h.again = false; } });
onBus('event', (ev) => {
  const key = ev.hub || '';
  if (ev.type === 'sidebar.changed' && machineKey(key) === key && ev.data) take(key, ev.data);
});
onBus('other', (m) => {
  if (!machines.has(m.key)) held.delete(m.key);
  else if (!held.has(m.key)) held.set(m.key, { doc: null, newest: 0, reading: false, again: false });
  else if (!m.connected) { const h = held.get(m.key); h.reading = h.again = false; }
  rev++;
  changed();
});
onBus('other-open', (m) => { held.get(m.key).newest = 0; loadSidebar(m.key); });
onBus('other-reconcile', (m) => loadSidebar(m.key));

// ── several machines, one list ────────────────────────────────────────────
// Each machine's list keeps its own order and words. A session is taken from
// the machine that tells of it (store.js `tells`), so one reached two ways is
// drawn once. The sections are those of this page's own view; a machine that
// shows the other view has its rows put where they belong in this one.
const SECTIONS = {
  status: [['needsYou', 'NEEDS YOU'], ['working', 'WORKING'], ['inactive', 'INACTIVE']],
  triage: [['pinned', 'PINNED'], ['open', ''], ['later', 'LATER'], ['done', 'DONE']],
};
function placeIn(view, id, rows) {
  const { row: root } = rows[0], marks = rows.map(({ row }) => toldMark(row));
  if (view === 'triage') return id === 'pinned' || id === 'later' || id === 'done' ? id : id === 'inactive' && root.later ? 'later' : id === 'inactive' && root.done ? 'done' : 'open';
  if (id === 'needsYou' || id === 'working') return id;
  // The one list, pins, or another hub's word: by what its rows are at.
  return id !== 'pinned' && id !== 'open' ? 'inactive' : marks.some((m) => m && m !== 'working') ? 'needsYou' : marks.includes('working') ? 'working' : 'inactive';
}
const time = (v) => (typeof v === 'number' ? v : Date.parse(v || '') || 0);
/** When something last happened on a session of a machine whose list does not
 *  say (the kernel's `event_at`): never its output, so it holds still. */
function eventAt(s, row) {
  const made = time(s.startedAt || s.started_at || s.createdAt || s.created_at);
  return Math.max(made, time(s.surfacedAt) || time((s.lastTurn || {}).at) || (row.working ? 0 : time(s.lastActivity || s.updatedAt)));
}
/** What a lineage is sorted by among those of other machines, newest first. */
function sortedBy(section, { lineage, rows }) {
  if (section === 'later') return -(lineage.until ?? Infinity);
  const session = (r) => sessions.get(r.id) || {}, root = session(rows[0]);
  if (section === 'working') return time(root.startedAt || root.started_at || root.createdAt || root.created_at);
  return lineage.at || Math.max(0, ...rows.map((r) => eventAt(session(r), r.row)));
}
/** What a machine reached as `hub` is called: by its own name where it is known
 *  to be one of the phone's, '' for this page's own. */
const hostOf = (hub, name) => (!linkedAs.has(hub) ? name : linkedAs.get(hub) ? machines.get(linkedAs.get(hub))?.name ?? name : '');
let one = null, oneAt = '';
/** `{view, sections, total, rows}`: this page's own list, or all as one. */
function merged() {
  if (!machines.size) return sidebar;
  const at = `${rev}/${ownersMoved}/${sessions.size}`;
  if (at === oneAt) return one;
  oneAt = at;
  const docs = [...held].filter(([, h]) => h.doc), from = new Map();
  if (!docs.length) return (one = null);
  const hubOfRow = (key, row) => (!key ? row.host || '' : row.host ? `${key}:${row.host}` : key);
  for (const [key, { doc }] of docs) {
    for (const [id, row] of Object.entries(doc.rows)) {
      const hub = hubOfRow(key, row), owner = sessions.has(id) ? sessionHub.get(id) || '' : null, by = owner === null ? '' : machineKey(owner);
      // One its own machine leaves out (archived there) is not listed for it.
      if (owner !== null && hub !== owner && held.get(by)?.doc && linkFor(by).connected) continue;
      const far = (owner === null || hub === owner ? 0 : 10) + distance(hub) + (linkFor(key).connected ? 0 : 5);
      if (!from.has(id) || far < from.get(id).far) from.set(id, { key, hub, far });
    }
  }
  const view = (sidebar || docs[0][1].doc).view === 'triage' ? 'triage' : 'status';
  const rows = {}, places = new Map(SECTIONS[view].map(([id, label]) => [id, { id, label, collapsible: id === 'later' || id === 'done', lineages: [] }]));
  let total = 0;
  for (const [key, { doc }] of docs) {
    const mine = new Map();
    for (const sec of doc.sections) {
      for (const lineage of sec.lineages) {
        const own = lineage.rows.filter(({ id }) => from.get(id)?.key === key && doc.rows[id]);
        if (!own.length) continue;
        const top = own[0].depth;
        const kin = own.map(({ id, depth }) => ({ id, depth: Math.max(0, depth - top), row: { ...doc.rows[id], at: key, linked: doc.rows[id].host || '',
          host: hostOf(hubOfRow(key, doc.rows[id]), doc.rows[id].host || (key ? machines.get(key).name : '')) } }));
        for (const r of kin) rows[r.id] = r.row;
        total += kin.length;
        const place = placeIn(view, sec.id, kin);
        if (!places.has(place)) places.set(place, { ...sec, lineages: [] });
        if (!mine.has(place)) mine.set(place, []);
        mine.get(place).push({ lineage: { ...lineage, rows: kin.map(({ id, depth }) => ({ id, depth })) }, rows: kin });
      }
    }
    // Each list is in its own order already: put together, neither moves.
    for (const [place, more] of mine) {
      // An older hub's parts of the one list are each in an order of their own.
      if (place === 'open') more.sort((a, b) => sortedBy(place, b) - sortedBy(place, a));
      const had = places.get(place).lineages, out = [];
      while (had.length && more.length) out.push(place === 'pinned' || sortedBy(place, had[0]) >= sortedBy(place, more[0]) ? had.shift() : more.shift());
      places.get(place).lineages = [...out, ...had, ...more];
    }
  }
  const sections = [...places.values()].filter((s) => s.lineages.length).map((s) => ({ ...s, lineages: s.lineages.map((l) => l.lineage) }));
  return (one = { view, sections, total, rows });
}
/** The machines to choose between: this page's linked ones, those the phone is
 *  paired with, and theirs; one known two ways, once. */
export function hosts() {
  const out = new Map();
  for (const m of machines.values()) out.set(m.name, m.connected);
  for (const [key, { doc }] of held) {
    for (const h of list(doc && doc.hosts)) if (!linkedAs.has(key ? `${key}:${h.name}` : h.name) && !out.has(h.name)) out.set(h.name, h.reachable);
  }
  return [...out].map(([name, reachable]) => ({ name, reachable }));
}

export const rowOf = (id) => { const all = merged(); return all && Object.prototype.hasOwnProperty.call(all.rows, id) ? all.rows[id] : null; };
/** Every mark a row can carry, in the order the counts are shown. */
export const MARKS = [['waiting', 'warning'], ['failed', 'error'], ['finished', 'success'], ['working', 'accent']];
/** What its machine last said `row` is at. An older one does not say; its
 *  row's flags and colour do. */
function toldMark(row) {
  if ('mark' in row) return row.mark || '';
  if (row.asks) return 'waiting';
  if (row.tone === 'error' && (row.unseen || row.status === 'Failed')) return 'failed';
  if (row.unseen && row.tone === 'warning') return 'waiting';
  return row.working ? 'working' : row.unseen ? 'finished' : '';
}
/** What `row` is at: one of MARKS, or '' when it asks nothing or its machine
 *  cannot be reached. */
export const markOf = (row) => (linkFor(row.at).connected ? toldMark(row) : '');
export const triageShown = () => (merged() || {}).view === 'triage';
/** The words of `row`'s menu, as its own machine has them. */
export const menuWords = (row) => ((held.get((row && row.at) || '') || {}).doc || {}).menuItems || {};

// ── what the clients share ────────────────────────────────────────────────
const shared = (params) => call('sidebar.set', params).then(() => '', errText);
/** Status or Triage, for every client of this hub. */
export const setView = (view) => shared({ view });
export const canSetView = () => !!sidebar && can('sidebar.set');
/** Hide finished children everywhere, by the keys their rows carry; `id`: the
 *  session's, whose machine lists them. */
export const clearChildren = (keys, id = '') => call(ownMethod((rowOf(id) || {}).at, 'sidebar.clear'), { keys }).then(() => '', errText);

/** This phone used to keep these for itself. Its choices go to the hub once:
 *  a view only where no client has chosen one. */
const OLD_VIEW = 'wks.mnext.sidebarView', OLD_TIDY = 'wks.mnext.firstTidy', OLD_CLEARED = 'wks.mnext.clearedChildren';
function handOver() {
  const give = (key, method, params) => call(method, params).then(() => localStorage.removeItem(key), () => {});
  const view = localStorage.getItem(OLD_VIEW), cleared = localStorage.getItem(OLD_CLEARED);
  if (can('sidebar.set')) {
    if (view) give(OLD_VIEW, 'sidebar.set', { view: view === 'triage' ? 'triage' : 'status', ifUnset: true });
    if (localStorage.getItem(OLD_TIDY)) give(OLD_TIDY, 'sidebar.set', { firstTidyDecided: true });
  }
  if (cleared && can('sidebar.clear')) {
    let ids = [];
    try { ids = list(JSON.parse(cleared)); } catch { /* nothing to give */ }
    const keys = ids.map((id) => {
      const at = String(id).indexOf('/'), parent = String(id).slice(0, at), hub = sessionHub.get(parent);
      return at > 0 ? `agent:["${hub ? `hub:${hub}/` : ''}${parent}","${String(id).slice(at + 1)}"]` : '';
    }).filter(Boolean);
    if (keys.length) give(OLD_CLEARED, 'sidebar.clear', { keys }); else localStorage.removeItem(OLD_CLEARED);
  }
}

/** Opening a chat is what marks its finished turn read, for every client. */
const marking = new Set();
export function markSeen(id) {
  const row = rowOf(id);
  if (!row || !row.unseen || marking.has(id) || !can('sessionSeen.mark', row.at)) return;
  const linked = row.linked ?? row.host;
  marking.add(id);
  call(ownMethod(row.at, 'sessionSeen.mark'), { sessionId: linked ? `hub:${linked}/${id}` : id }).catch(() => {}).finally(() => marking.delete(id));
}

// ── the list as drawn ─────────────────────────────────────────────────────
export const DONE_PAGE = 10, DONE_MORE = 25;
/** The rows of one lineage that match, with the rows above and below them: a
 *  filter hides rows and never parts a worker from its manager. */
function kept(rows, matches) {
  const keep = rows.map(() => false), path = [];
  rows.forEach((r, i) => {
    path.length = Math.min(path.length, r.depth);
    if (matches(r) || path.some((at) => at.hit)) { keep[i] = true; for (const at of path) keep[at.i] = true; }
    path.push({ i, hit: matches(r) });
  });
  return rows.filter((_, i) => keep[i]);
}
const folderKey = (path) => {
  const key = String(path || '').trim().replace(/\\/g, '/').replace(/(.)\/+$/, '$1');
  return /^(\/\/|[a-z]:)/i.test(key) ? key.toLowerCase() : key;
};
/** `{sections, listed, total, filtered, counts, only}` under these filters: `query`,
 *  `host` ('' all, 'local', or a machine), `folder` and `only` (a mark);
 *  `counts` says how many show each mark, whichever is picked. `open` names the unfolded
 *  sections and `done` is how many Done lineages are paged in. A section is
 *  `{id, label, count, collapsed (null when it does not fold), rows, more}`,
 *  a row `{id, row, depth, lineage}`. */
export function shownList({ query = '', host = '', folder = '', only = '', open = new Set(), done = DONE_PAGE } = {}) {
  // With no machine in reach no row has a mark, and the last list seen stays.
  if (!bus.connected && ![...machines.values()].some((m) => m.connected)) only = '';
  const q = query.toLowerCase(), dir = folderKey(folder);
  const filtered = !!(q || host || folder || only), counts = {};
  const place = ({ row }) => (!dir || folderKey(row.cwd) === dir) && (!host || (host === 'local' ? !row.host : row.host === host));
  const text = ({ row }) => !q || row.title.toLowerCase().includes(q) || String(row.cwd || '').toLowerCase().includes(q);
  const sections = [], all = merged();
  let listed = 0;
  for (const sec of all ? all.sections : []) {
    const lineages = [];
    for (const lineage of sec.lineages) {
      // Archived here a moment ago: gone before the hub's list says so.
      let rows = lineage.rows.map((r) => ({ id: r.id, depth: r.depth, row: rowOf(r.id), lineage })).filter((r) => r.row && !(isArchived(r.id) && (r.row.at || !r.row.host)));
      if (filtered) rows = kept(kept(rows, place), text);
      // What is set aside asks nothing, so it is not counted.
      if (!sec.collapsible) for (const { row } of rows) { const m = markOf(row); if (m) counts[m] = (counts[m] || 0) + 1; }
      if (only) rows = sec.collapsible ? [] : kept(rows, ({ row }) => markOf(row) === only);
      if (rows.length) lineages.push(rows);
    }
    if (!lineages.length) continue;
    // A match in Later or Done is shown, not only counted.
    const collapsed = sec.collapsible ? !q && !open.has(sec.id) : null;
    const page = collapsed ? 0 : sec.id === 'done' && !q ? done : Infinity;
    const count = lineages.reduce((n, rows) => n + rows.length, 0);
    listed += count;
    sections.push({ id: sec.id, label: sec.label, count, collapsed, rows: lineages.slice(0, page).flat(), more: collapsed ? 0 : Math.max(0, lineages.length - page) });
  }
  return { sections, listed, total: all ? all.total : 0, filtered, counts, only };
}
/** The listed pins' roots, in order. */
export const listedPins = () => {
  const pinned = sidebar && sidebar.sections.find((s) => s.id === 'pinned');
  return pinned ? pinned.lineages.map((l) => l.rows[0].id) : [];
};

// ── words for time (native sessions/triage.rs) ────────────────────────────
const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const dayStart = (d) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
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
/** When a Later comes back: its time today, its weekday within a week, else
 *  its date. */
function wake(until, now) {
  const then = new Date(until), days = Math.round((dayStart(then) - dayStart(new Date(now))) / 86400000);
  if (days === 0) return then.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
  return days < 7 ? DAYS[then.getDay()] : dateLabel(then);
}
const unset = (until) => until === null || until === undefined;
/** "until 9:00", "until Tue", or "until brought back". */
export const untilLabel = (until, now = Date.now()) => 'until ' + (unset(until) ? 'brought back' : wake(until, now));
/** The Status view's tag for a lineage set aside: "Later · 9:00". */
export const laterTag = (until, now = Date.now()) => (unset(until) ? 'Later' : 'Later · ' + wake(until, now));
/** When a menu's Do later choice comes due by this clock: ms, null for until
 *  brought back, undefined once its time has passed. */
export function laterUntil(item, now = Date.now()) {
  const d = new Date(now);
  const at = (days, hour) => new Date(d.getFullYear(), d.getMonth(), d.getDate() + days, hour).getTime();
  const until = { 'later-hour': now + 3600000, 'later-evening': at(0, 18), 'later-tomorrow': at(1, 9),
    'later-next-week': at(7 - ((d.getDay() + 6) % 7), 9), 'later-open': null }[item];
  return until === null || until > now ? until : undefined;
}

// ── first tidy ────────────────────────────────────────────────────────────
// The hub offers it (`tidy`: the roots idle for more than a week) until some
// client answers; moving them can be undone for a moment.
const TIDY_UNDO_MS = 10000;
export let tidyUndo = null;             // {ids, skipped}
let tidyTimer = null, tidyBusy = false;
export const tidyOffer = () =>
  (sidebar && triageShown() && bus.connected && !tidyBusy && !tidyUndo && can('sessionTriage.doneMany') && list(sidebar.tidy).length ? sidebar.tidy : null);
export const dismissTidy = () => shared({ firstTidyDecided: true });
/** Move the offered roots to Done. Resolves `{err, applied, skipped}`. */
export async function runTidy(roots) {
  tidyBusy = true;
  changed();
  try {
    const r = await triageMany('doneMany', roots);
    const applied = list(r.applied).filter((id) => typeof id === 'string' && id), skipped = list(r.skipped).length;
    await shared({ firstTidyDecided: true });
    if (applied.length && can('sessionTriage.restoreMany')) {
      tidyUndo = { ids: applied, skipped };
      clearTimeout(tidyTimer);
      tidyTimer = setTimeout(() => { tidyUndo = null; changed(); }, TIDY_UNDO_MS);
    }
    return { err: '', applied, skipped };
  } catch (e) {
    return { err: errText(e), applied: [], skipped: 0 };
  } finally { tidyBusy = false; changed(); }
}
/** Bring back exactly what the last tidy moved. Resolves an error text or ''. */
export async function undoTidy() {
  const undo = tidyUndo;
  clearTimeout(tidyTimer);
  tidyUndo = null;
  changed();
  return undo ? triageMany('restoreMany', undo.ids).then(() => '', errText) : '';
}
/** "Moved 6 to Done", or "Moved 6 (2 skipped)". */
export const movedText = (n, skipped) => (skipped ? `Moved ${n} (${skipped} skipped)` : `Moved ${n} to Done`);
