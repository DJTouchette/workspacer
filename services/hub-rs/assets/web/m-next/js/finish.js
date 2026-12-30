// Reviewing and finishing a pull request (native pr_merge.rs, pr_review.rs):
// the merge, the end of a draft and the review the user sends. All three speak
// for the user to other people, so the hub takes them only from the owner and
// from their device with Full control (`sites.js` `mayFinish`), for the commit
// that was on screen, and carries each request id out once.
//
// Nothing here is sent twice by itself. A review whose answer was lost is
// remembered on this phone, also when the page is closed, until the hub or the
// user says what became of it.
import { bus, call } from './bus.js';
import { drafts } from './store.js';
import { newId } from './outbox.js';
import { errText } from './util.js';
import { named, load, lost, over, keyOf } from './pulls.js';

/** What the hub allows each (protocol.rs), and a little more. */
const FINISH_MS = 125000, REVIEW_MS = 185000, DIFF_MS = 125000;
export const commitName = (c) => String(c || '').slice(0, 7);
const ended = (t) => String(t || '').trim().replace(/\.+$/, '');

// ── the merge ───────────────────────────────────────────────────────────
export const METHOD = { merge: ['Merge commit', 'Merge'], squash: ['Squash', 'Squash and merge'], rebase: ['Rebase', 'Rebase and merge'] };
const DOING = { now: 'Merging…', 'when-ready': 'Leaving it to be merged…', cancel: 'Taking it back…', ready: 'Marking it ready for review…' };
const OBSTACLE = {
  blocked: 'The target branch still asks for something: a required check or a review.', behind: 'Its branch has to be brought up to date with the target first.',
  conflicts: 'It conflicts with the target branch.', draft: 'It is a draft: nobody can merge it yet.',
};
/** Why it cannot be merged right now; '' when it can. */
export const obstacle = (m) => (['ready', 'checks', 'ended'].includes(m.state) ? '' : OBSTACLE[m.state] || 'The provider is still working out whether it can be merged.');
export const methodsOf = (m) => (Array.isArray(m.methods) ? m.methods.filter((x) => METHOD[x]) : []);
/** Something about merging it is for this user to do, or to know. */
export const offers = (pr) => !!pr && !!pr.merge && !over(pr) && (methodsOf(pr.merge).length > 0 || !!pr.merge.canMarkReady || !!pr.merge.scheduled || !!pr.merge.problem);

/** `method`: the way picked; `asked`: the merge waiting for its second press;
 *  `busy`: what is being sent; `note`: [tone, words] about the last thing sent,
 *  and `reads`: the reads there were then, as a later one knows better;
 *  `unsure`: it may have been done, and nobody has looked since. */
export function finishOf(p) {
  if (!p.finish) p.finish = { method: '', asked: null, busy: '', note: null, reads: 0, unsure: false };
  const f = p.finish;
  if (f.note && !f.busy && !f.unsure && p.reads > f.reads) f.note = null;
  return f;
}
/** What the merge button would do with it as it is known now. */
export function mergeNow(p) {
  const pr = p.details || {}, m = pr.merge || {}, all = methodsOf(m), f = finishOf(p);
  if (!all.length || obstacle(m) || m.queue || m.scheduled) return null;
  return { action: 'now', method: all.includes(f.method) ? f.method : all[0], overChecks: m.state === 'checks', commit: pr.headCommit, target: m.target || '' };
}
/** The merge asked about, while it is still exactly what would be offered. */
export const askedStill = (p) => { const { asked } = finishOf(p); return asked && JSON.stringify(asked) === JSON.stringify(mergeNow(p)) ? asked : null; };
/** One thing at a time, about what was read since the last one. The hub
 *  refuses it all the same when the commit is no longer the one named. */
export const mayAct = (p) => { const f = finishOf(p); return bus.connected && !f.busy && !f.unsure && !p.error && !!p.details && !!p.details.headCommit; };

/** Send one order: {action: now|when-ready|cancel|ready, method, overChecks,
 *  commit, target}. */
export async function finish(p, order) {
  const f = finishOf(p);
  if (!mayAct(p)) return;
  const { action, commit } = order;
  f.busy = action; f.asked = null; f.note = ['muted', DOING[action]];
  p.redraw();
  const params = { commit, requestId: newId() };
  if (action !== 'ready') params.action = action;
  if (action === 'now' || action === 'when-ready') Object.assign(params, { method: order.method, target: order.target });
  if (action === 'now') params.overChecks = order.overChecks;
  try {
    const r = (await call(action === 'ready' ? 'pr.markReady' : 'pr.merge', named(p, params), FINISH_MS)) || {};
    const done = { merged: 'Merged.', scheduled: 'It will be merged by itself when it may be.', cancelled: 'It will not be merged by itself any more.', ready: 'Ready for review.' }[r.status];
    if (done) f.note = ['success', done];
    else if (r.status === 'moved') f.note = ['warning', `Nothing was done: new commits arrived, and its head is ${commitName(r.head)} now. Look at them first.`];
    else if (r.status === 'blocked') f.note = ['warning', `Nothing was done. ${r.message || ''}`.trim()];
    // An answer this page does not know is no proof either way.
    else doubt(f, r.message);
  } catch (e) {
    if (lost(e)) doubt(f, ''); else f.note = ['error', `Nothing was done: ${errText(e)}`];
  }
  await load(p);
  f.reads = p.reads; f.busy = '';
  p.redraw();
}
function doubt(f, message) {
  f.unsure = true;
  f.note = ['warning', `It is not certain that this was done${ended(message) ? ` (${ended(message)})` : ''}. Look at the pull request before trying again.`];
}
export async function lookAgain(p) {
  await load(p);
  if (p.error || p.loading) return;
  Object.assign(finishOf(p), { unsure: false, note: null });
  p.redraw();
}

// ── the review ──────────────────────────────────────────────────────────
export const VERDICT = { comment: ['Comment', 'Submit comment'], approve: ['Approve', 'Submit approval'], 'request-changes': ['Request changes', 'Submit change request'] };
export const reviewDraft = (p) => `prreview:${keyOf(p.url)}`;
const SENT_KEY = 'wks.m-next.reviews-sent';
const readSent = () => { try { const v = JSON.parse(localStorage.getItem(SENT_KEY) || '{}'); return v && typeof v === 'object' ? v : {}; } catch { return {}; } };
/** The id of a review of `p` that was sent and not answered; '' if none. */
export const unanswered = (p) => { const e = readSent()[keyOf(p.url)]; return e && typeof e.id === 'string' ? e.id : ''; };
function remember(p, id, body = '') {
  const all = readSent(), key = keyOf(p.url);
  delete all[key];
  if (id) all[key] = { id, body, at: Date.now() };
  try { localStorage.setItem(SENT_KEY, JSON.stringify(Object.fromEntries(Object.entries(all).slice(-30)))); return true; } catch { return false; }
}
/** `commit`: the one being reviewed, the head when the page was first read;
 *  `head`: where the hub said it moved to; `ask`: the hub cannot say what
 *  became of the last one, so the user has to. */
export function reviewOf(p) {
  if (!p.review) p.review = { verdict: 'comment', commit: '', head: '', busy: '', note: null, ask: false };
  const r = p.review, now = (p.details || {}).headCommit || '';
  if (!r.commit) r.commit = now;
  return r;
}
/** The commit it is at now, when that is not the one being reviewed. */
export const movedTo = (p) => { const r = reviewOf(p), now = r.head || (p.details || {}).headCommit || ''; return now && now.toLowerCase() !== r.commit.toLowerCase() ? now : ''; };
/** Review the commit it is at now; the user is shown its changes. */
export function reviewNewest(p) { const r = reviewOf(p); r.commit = movedTo(p) || r.commit; r.head = ''; r.note = null; p.redraw(); }
export function maySubmit(p) {
  const r = reviewOf(p);
  return bus.connected && !r.busy && !!r.commit && !movedTo(p) && !unanswered(p) && (r.verdict === 'approve' || !!(drafts.get(reviewDraft(p)) || '').trim());
}
export async function submitReview(p) {
  if (!maySubmit(p)) return;
  const r = reviewOf(p), id = newId(), body = (drafts.get(reviewDraft(p)) || '').trim();
  r.ask = false; r.note = null;
  // Written down first: the page may be gone when the answer comes.
  if (!remember(p, id, body)) { r.note = ['error', 'Not submitted: this phone cannot store what it sends.']; p.redraw(); return; }
  await settle(p, 'submit', { verdict: r.verdict, body, commit: r.commit, requestId: id });
}
/** Send nothing: ask the hub what became of the last one. */
export async function checkReview(p) {
  const id = unanswered(p);
  if (id && !reviewOf(p).busy) await settle(p, 'check', { verdict: 'comment', body: '', commit: '', requestId: id, check: true });
}
/** It is there: its words go, unless the user wrote others since, and the next
 *  review is a comment again, so that one more tap is not a second approval.
 *  The commit stays: a newer one is still to be looked at first. */
function arrived(p) {
  const key = reviewDraft(p), sent = readSent()[keyOf(p.url)] || {};
  if ((drafts.get(key) || '').trim() === (sent.body || '')) drafts.delete(key);
  remember(p, '');
  Object.assign(p.review, { verdict: 'comment', ask: false });
}
/** The user looked: it is `there`, or it is not and may be sent again. */
export function settledByUser(p, there) {
  const r = reviewOf(p);
  if (there) arrived(p); else remember(p, '');
  Object.assign(r, { ask: false, note: null });
  p.redraw();
}
async function settle(p, kind, params) {
  const r = reviewOf(p);
  r.busy = kind;
  p.redraw();
  try {
    const a = (await call('pr.submitReview', named(p, params), REVIEW_MS)) || {};
    if (a.status === 'submitted') { arrived(p); r.note = ['success', 'Your review was submitted.']; }
    else if (a.status === 'comment-only') { arrived(p); r.note = ['warning', a.message || 'Your comment was posted, but not the verdict.']; }
    else if (a.status === 'moved') { remember(p, ''); r.ask = false; r.head = String(a.head || ''); r.note = ['muted', 'Nothing was submitted; your text is still here.']; }
    else if (a.status === 'sending') r.note = ['muted', 'It is still being sent. Check again in a moment.'];
    else if (a.status === 'unknown') { r.ask = true; r.note = ['warning', 'The hub does not know whether your review arrived. Look at the pull request.']; }
    else { r.ask = kind === 'check'; r.note = ['warning', `It is not certain that your review arrived${ended(a.message) ? `: ${ended(a.message)}` : ''}.${r.ask ? ' Look at the pull request before submitting it again.' : ''}`]; }
  } catch (e) {
    const why = errText(e);
    if (kind === 'check') r.note = ['warning', `The hub could not say whether it arrived: ${why}`];
    else if (lost(e)) r.note = ['warning', 'No answer came, so your review may have been submitted. Check before you send it again.'];
    else { remember(p, ''); r.note = ['error', `Not submitted: ${why}`]; }
  }
  await load(p);
  r.busy = '';
  p.redraw();
}

// ── its changes ─────────────────────────────────────────────────────────
export const MISSING = { large: 'Too large to show here.', noText: 'Not a text file.', unread: 'Its changes could not be read.' };
export const readDiff = (p) => call('pr.diff', named(p), DIFF_MS);
