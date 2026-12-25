// The session list, as every client of this hub shows it: sections, order,
// nesting, words, icons and menus all come from the hub (`sidebar.get`, then
// `sidebar.changed`), worked out by the rules the native app runs itself
// (crates/workspacer-kernel/src/sidebar). This module holds that document,
// hides rows (filters, folded sections, an archive on its way) and says the
// times by this phone's clock. It decides nothing else about the list.
import { bus, call, can, on as onBus } from './bus.js';
import { changed, isArchived, sessionHub, triageMany } from './store.js';
import { errText } from './util.js';

/** `{version, view, sections, total, hosts, tidy?, assistant?, rows, menuItems}`;
 *  null until first read. Kept through a disconnect, drawn as offline. */
export let sidebar = null;
/** The newest version an event named: a read that is older is read again. */
let newest = 0, reading = false, again = false;

const list = (v) => (Array.isArray(v) ? v : []);
const map = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? v : {});

/** The read a dial can carry ahead of the socket. */
export const sidebarRead = () => ['sidebar.get', sidebar && !sidebar.loading ? { known: sidebar.version } : {}];
export async function loadSidebar() {
  if (!can('sidebar.get')) return;
  if (reading) { again = true; return; }
  reading = true;
  try {
    const doc = await call(...sidebarRead());
    if (doc && !doc.same && Array.isArray(doc.sections)) { sidebar = { ...doc, rows: map(doc.rows) }; changed(); }
    if (sidebar && (sidebar.loading || sidebar.version < newest)) again = true;
    if (sidebar && !sidebar.loading) handOver();
  } catch { /* the next connect or reconcile reads it */ }
  reading = false;
  if (again && bus.connected) { again = false; setTimeout(loadSidebar, 250); }
}
function take(change) {
  if (typeof change.version !== 'number') return;
  newest = Math.max(newest, change.version);
  // Before the first read answers, that read says it all.
  if (!sidebar || sidebar.version >= change.version) return;
  if (sidebar.version !== change.base) { loadSidebar(); return; }
  const { base, rows, gone, ...head } = change;
  const next = { ...sidebar.rows, ...map(rows) };
  for (const id of list(gone)) delete next[id];
  sidebar = { ...head, rows: next, menuItems: sidebar.menuItems };
  // An open chat redraws for its own row only.
  for (const id of ['sidebar', ...Object.keys(map(rows))]) changed(id);
}
onBus('open', () => { newest = 0; loadSidebar(); });
onBus('reconcile', loadSidebar);
onBus('state', (on) => { if (!on) { reading = again = false; } });
onBus('event', (ev) => { if (ev.type === 'sidebar.changed' && !ev.hub && ev.data) take(ev.data); });

export const rowOf = (id) => (sidebar && Object.prototype.hasOwnProperty.call(sidebar.rows, id) ? sidebar.rows[id] : null);
export const triageShown = () => !!sidebar && sidebar.view === 'triage';

// ── what the clients share ────────────────────────────────────────────────
const shared = (params) => call('sidebar.set', params).then(() => '', errText);
/** Status or Triage, for every client of this hub. */
export const setView = (view) => shared({ view });
export const canSetView = () => !!sidebar && can('sidebar.set');
/** Hide finished children everywhere, by the keys their rows carry. */
export const clearChildren = (keys) => call('sidebar.clear', { keys }).then(() => '', errText);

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
  if (!row || !row.unseen || marking.has(id) || !can('sessionSeen.mark')) return;
  marking.add(id);
  call('sessionSeen.mark', { sessionId: row.host ? `hub:${row.host}/${id}` : id }).catch(() => {}).finally(() => marking.delete(id));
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
/** `{sections, listed, total, filtered}` under these filters: `query`, `host`
 *  ('' all, 'local', or a machine), `folder`; `open` names the unfolded
 *  sections and `done` is how many Done lineages are paged in. A section is
 *  `{id, label, count, collapsed (null when it does not fold), rows, more}`,
 *  a row `{id, row, depth, lineage}`. */
export function shownList({ query = '', host = '', folder = '', open = new Set(), done = DONE_PAGE } = {}) {
  const q = query.toLowerCase(), dir = folderKey(folder);
  const filtered = !!(q || host || folder);
  const place = ({ row }) => (!dir || folderKey(row.cwd) === dir) && (!host || (host === 'local' ? !row.host : row.host === host));
  const text = ({ row }) => !q || row.title.toLowerCase().includes(q) || String(row.cwd || '').toLowerCase().includes(q);
  const sections = [];
  let listed = 0;
  for (const sec of sidebar ? sidebar.sections : []) {
    const lineages = [];
    for (const lineage of sec.lineages) {
      // Archived here a moment ago: gone before the hub's list says so.
      let rows = lineage.rows.map((r) => ({ id: r.id, depth: r.depth, row: rowOf(r.id), lineage })).filter((r) => r.row && !(isArchived(r.id) && !r.row.host));
      if (filtered) rows = kept(kept(rows, place), text);
      if (rows.length) lineages.push(rows);
    }
    if (!lineages.length) continue;
    const collapsed = sec.collapsible ? !open.has(sec.id) : null;
    const page = collapsed ? 0 : sec.id === 'done' ? done : Infinity;
    const count = lineages.reduce((n, rows) => n + rows.length, 0);
    listed += count;
    sections.push({ id: sec.id, label: sec.label, count, collapsed, rows: lineages.slice(0, page).flat(), more: collapsed ? 0 : Math.max(0, lineages.length - page) });
  }
  return { sections, listed, total: sidebar ? sidebar.total : 0, filtered };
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
  (triageShown() && bus.connected && !tidyBusy && !tidyUndo && can('sessionTriage.doneMany') && list(sidebar.tidy).length ? sidebar.tidy : null);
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
