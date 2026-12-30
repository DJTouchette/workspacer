// Ticket changes agents propose (docs/tickets.md): what waits, whether the
// owner lets this device decide it, and the decisions it sends. Views render
// from here; js/views/tickets.js draws the card.
//
// A decision is sent once. When its answer is lost (a timeout, the socket
// gone), nothing is sent again: the list is read and says what became of it.
import { bus, call, can, on as onBus } from './bus.js';
import { changed } from './store.js';
import { errText } from './util.js';

/** `{waiting, sessions, mayDecide}`; null: not known (offline, or a hub
 *  without tickets). */
export let status = null;
/** The proposals, oldest first; null while this device may not read them. */
export let list = null;
/** What is shown may be behind the hub: read again before deciding. */
export let stale = true;
/** id -> 'approve' | 'reject' | 'resolve': sent, and not answered. */
export const sending = new Map();
/** id -> what went wrong with the last decision about it. */
export const notes = new Map();

/** The tracker is read, then written: the hub itself allows 150 s. */
const ANSWER_MS = 155000;
const WAITS = ['pending', 'failed', 'uncertain'];
export const waits = (p) => WAITS.includes(p.state);
export const waiting = () => (status ? Number(status.waiting) || 0 : 0);
export const waitingIn = (sessionId) => (status && status.sessions && Number(status.sessions[sessionId])) || 0;
export const mayDecide = () => !!status && status.mayDecide === true;
export const find = (id) => (list || []).find((p) => p.id === id);
/** What to decide next: the oldest that waits, of `sessionId` or of all. */
export const next = (sessionId, except) =>
  (list || []).find((p) => waits(p) && p.id !== except && (!sessionId || (p.session || {}).id === sessionId));

let reads = 0;
export async function loadTickets() {
  const read = ++reads;
  let now = null, rows = null;
  if (can('tickets.proposalStatus')) {
    try {
      now = await call('tickets.proposalStatus', {});
      if (now && now.mayDecide === true) {
        const answer = await call('tickets.proposals', {});
        rows = Array.isArray(answer && answer.proposals) ? answer.proposals.filter(readable).reverse() : [];
      }
    } catch (e) {
      // What was read last stays in view, and undecidable, until a read says
      // how it stands.
      if (!bus.connected || errText(e) === 'timeout') return;
      // A right taken away between the two reads leaves only the count.
      if (now) now = { ...now, mayDecide: false };
    }
  }
  if (read !== reads) return;
  stale = false;
  status = now && typeof now === 'object' ? now : null;
  list = rows;
  // Settled: what went wrong on the way is no longer news.
  for (const p of rows || []) if (!waits(p) && p.state !== 'applying') notes.delete(p.id);
  changed();
  if (rows) forgetDecided(new Set(rows.filter(waits).map((p) => p.id)));
}
/** One made in a way this client cannot show whole must not be approved here. */
function readable(p) {
  return !!p && typeof p.id === 'string' && typeof p.revision === 'string' && !!p.write
    && ['comment', 'transition', 'create'].includes(p.write.op);
}

/** Send one decision about the proposal as it was shown. Resolves to whether
 *  the hub took it. */
async function decide(id, kind, method, params, timeoutMs) {
  if (sending.size || stale || !bus.connected) return false;
  sending.set(id, kind);
  notes.delete(id);
  changed();
  let taken = false;
  try {
    const row = await call(method, params, timeoutMs);
    taken = true;
    if (list && readable(row)) list = list.map((p) => (p.id === row.id ? row : p));
  } catch (e) {
    const text = errText(e);
    const lost = text === 'offline' || text === 'timeout';
    if (lost) stale = true;
    notes.set(id, lost
      ? 'The connection went before an answer came. Nothing is sent again; what became of it shows here.'
      : text.charAt(0).toUpperCase() + text.slice(1));
  }
  await loadTickets();
  sending.delete(id);
  changed();
  return taken;
}
/** `revision` is the one on screen, never one read since. */
export const approve = (id, revision) => decide(id, 'approve', 'tickets.approveProposal', { id, revision }, ANSWER_MS);
export const reject = (id, reason) => decide(id, 'reject', 'tickets.rejectProposal', { id, reason });
export const resolve = (id, done) => decide(id, 'resolve', 'tickets.resolveProposal', { id, done });

// ── in words ──────────────────────────────────────────────────────────────
// Characters that change how text looks without being seen: a proposal could
// read as one thing and say another. The same set native spells out.
const UNSEEN = /[\u0000-\u0008\u000b-\u001f\u007f-\u009f\u00ad\u200b\u200e\u200f\u2028-\u202e\u2060-\u206f\ufeff]|\udb40[\udc00-\udc7f]/g;
/** Agent text as data, with what would not be seen spelled out. */
export const plain = (text) => String(text ?? '').replace(/\r\n/g, '\n')
  .replace(UNSEEN, (c) => `[U+${c.codePointAt(0).toString(16).toUpperCase().padStart(4, '0')}]`);

export function headline(p) {
  const w = p.write || {}, shown = p.shown || {};
  if (w.op === 'comment') return `Comment on ${plain(w.key)}`;
  if (w.op === 'transition') return `Move ${plain(w.key)} to ${plain(shown.to)}`;
  const type = plain(shown.issueType) || 'ticket';
  return `Create ${/^[aeio]/i.test(type) ? 'an' : 'a'} ${type} in ${plain(w.project)}`;
}
export const asker = (p) => plain((p.session || {}).name || (p.session || {}).project || 'An agent');
export const approveLabel = (p) => (p.state === 'failed' ? 'Approve again'
  : { comment: 'Approve and post', transition: 'Approve and move', create: 'Approve and create' }[(p.write || {}).op]);
/** What the tracker it would change is called; a hub that knows only Jira
 *  does not say. */
export const tracker = (p) => plain((p.shown || {}).tracker) || 'Jira';
/** [tone, words] for how it stands. */
export function standing(p) {
  switch (p.state) {
    case 'pending': return ['warning', 'Wants your approval'];
    case 'applying': return ['accent', `Being sent to ${tracker(p)}`];
    case 'failed': return ['error', `Not done: ${tracker(p)} refused it`];
    case 'uncertain': return ['warning', `May be in ${tracker(p)}: look before you decide`];
    case 'applied': return ['success', p.outcome ? 'Done' : `Done, as you found in ${tracker(p)}`];
    case 'rejected': return ['muted', 'Rejected'];
    case 'dismissed': return ['muted', `Put away without an answer from ${tracker(p)}`];
    case 'withdrawn': return ['muted', 'Taken back by the agent'];
    default: return ['muted', plain(p.state)];
  }
}
/** [tone, words] for what came of a decision; null when there is nothing. */
export function outcome(p) {
  const o = p.outcome;
  if (p.state === 'applying') return ['', `${tracker(p)} has not answered yet.`];
  if (p.state === 'rejected') return p.rejection ? ['', `The agent is told: ${plain(p.rejection)}`] : null;
  if (!o) return null;
  if (o.outcome === 'done') {
    const w = p.write || {};
    return ['success', w.op === 'comment' ? `Posted on ${plain(o.key)}.`
      : w.op === 'transition' ? `${plain(o.key)} is now in ${plain((p.shown || {}).to)}.` : `Created ${plain(o.key)}.`];
  }
  return [o.outcome === 'uncertain' ? 'warning' : 'error', plain(o.message)];
}
export function decidedBy(p) {
  const by = p.decidedBy;
  if (!by || waits(p)) return '';
  return by.by === 'device' ? `Decided from ${plain(by.name)}` : 'Decided on the computer';
}
/** The ticket's page; '' unless it is a web address. */
export function page(p) {
  const url = (p.outcome && p.outcome.url) || (p.shown || {}).url || '';
  try { const u = new URL(url); return u.protocol === 'https:' || u.protocol === 'http:' ? u.href : ''; } catch { return ''; }
}

// ── bus and notifications ─────────────────────────────────────────────────
/** Notifications about what no longer waits (decided at the computer, taken
 *  back) leave this phone's screen when the page learns of it. */
async function forgetDecided(pending) {
  try {
    // Every worker of this origin: /m's shows them too.
    for (const reg of await navigator.serviceWorker.getRegistrations()) {
      for (const n of await reg.getNotifications()) {
        const id = n.data && n.data.proposalId;
        if (id && !pending.has(id)) n.close();
      }
    }
  } catch { /* no worker, or it cannot say */ }
}
onBus('hello', loadTickets);
onBus('reconcile', () => { if (stale || waiting()) loadTickets(); });
onBus('state', (on) => { if (!on) { reads++; stale = true; changed(); } });
onBus('event', (ev) => { if (ev.type === 'tickets.proposalsChanged' && !ev.hub) loadTickets(); });
