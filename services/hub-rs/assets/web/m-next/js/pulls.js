// Pull requests (native workspace/pull_requests.rs): what the hub reads of
// one, its comments and checks, the replies this phone posts, and opening one
// for a session's branch. The views are js/views/pull.js and newpull.js.
//
// One is named by its address, so these calls go to the hub this phone is
// connected to and are made as the user signed in to the provider there. Only
// what is asked of a folder goes to the session's own machine.
import { bus, call, can } from './bus.js';
import { qualify, drafts, sessions } from './store.js';
import { sendUnknown } from './actions.js';
import { errText } from './util.js';

/** Within what the hub allows each (protocol.rs), and a little more. */
const READ_MS = 60000, WRITE_MS = 60000, LOG_MS = 125000, DRAFT_MS = 95000, CREATE_MS = 425000;

export const mayRead = () => can('pr.get') && can('pr.threads');
export const mayOpen = (s) => !!s && !!s.cwd && ['create', 'draft', 'forBranch'].every((what) => can('pr.' + what, s));

// ── one, in words ───────────────────────────────────────────────────────
const PROVIDER = { github: 'GitHub', 'azure-devops': 'Azure DevOps', gitlab: 'GitLab', gitea: 'Gitea' };
export const provider = (pr) => PROVIDER[(pr || {}).provider] || 'the provider';
export const short = (pr) => `${['azure-devops', 'gitlab'].includes(pr.provider) ? '!' : '#'}${pr.number || ''}`;
export const over = (pr) => pr.state === 'merged' || pr.state === 'closed';
export const web = (u) => (/^https?:\/\//i.test(String(u || '')) ? String(u) : '');
export const sameUrl = (a, b) => keyOf(a) === keyOf(b);
const plural = (n, word) => `${n} ${word}${n === 1 ? '' : 's'}`;
/** [words, tone] for its state. */
export const stateOf = (pr) => ({ open: ['Open', 'success'], draft: ['Draft', 'neutral'], merged: ['Merged', 'accent'], closed: ['Closed', 'error'] }[pr.state] || ['Linked', 'neutral']);
export function checksText(c) {
  // The list of open ones says how they went, not how many.
  if (c.state === 'failing' && !c.failed) return ['Checks failed', 'error'];
  if (c.state === 'pending' && !c.pending && !c.truncated) return ['Checks running', 'muted'];
  switch (c.state) {
    case 'none': return ['No checks', 'muted'];
    case 'failing': return [`${c.failed} of ${plural(c.total, 'check')} failed${c.pending ? `, ${c.pending} still running` : ''}`, 'error'];
    case 'pending': return [c.truncated ? 'Some checks could not be read' : `${c.pending} of ${plural(c.total, 'check')} running`, 'muted'];
    case 'passing': return [`${plural(c.total, 'check')} passed`, 'success'];
    default: return ['Not every check finished', 'muted'];
  }
}
/** Checks, reviews and mergeability, a [label, words, tone] each; only what
 *  the hub could read. `unread`: it could not be read just now, and what an
 *  earlier read did not find may be there. */
export function standing(pr, unread = false) {
  const rows = [];
  if (pr.checks && !(unread && pr.checks.state === 'none')) rows.push(['Checks', ...checksText(pr.checks)]);
  const review = { approved: ['Approved', 'success'], 'changes-requested': ['Changes requested', 'warning'], 'review-required': ['Waiting for a review', 'muted'] }[pr.reviewDecision];
  if (review) rows.push(['Reviews', ...review]);
  // Once it has ended, nobody merges it any more.
  if (!over(pr) && ['conflicts', 'clean'].includes(pr.mergeable)) {
    const into = pr.targetBranch || 'the target branch';
    rows.push(pr.mergeable === 'conflicts' ? ['Merge', `Conflicts with ${into}`, 'warning'] : ['Merge', `No conflicts with ${into}`, 'muted']);
  }
  return rows;
}
/** What tells one standing from the next: when a session's row changes in
 *  this, the page is read again. */
export const standingKey = (pr) => JSON.stringify([pr.state, pr.reviewDecision, pr.mergeable, pr.unresolved, pr.checks && [pr.checks.commit, pr.checks.state, pr.checks.total, pr.checks.pending, pr.checks.failed]]);
export const place = (t) => (t.path ? `${t.path}${t.line ? `:${t.line}` : ''}` : 'Conversation');
export const openThread = (t) => t.resolvable === true && t.resolved !== true;

/** One name for an address, however it is spelled. */
export const keyOf = (url) => web(url).toLowerCase().replace(/\/+$/, '');

// ── what is known of each ───────────────────────────────────────────────
const known = new Map();
/** `details`: `pr.get`; `threads`: `pr.threads`; `error` and `threadsError`:
 *  why they could not be read; `loading`; `busy`: what is being posted, by
 *  'comment' or a thread's id; `said`: the same keys to [tone, words]. */
export function pullOf(url, hint = '') {
  const key = keyOf(url);
  let p = known.get(key);
  if (!p) known.set(key, p = { url: web(url), provider: hint, details: null, threads: null, error: '', threadsError: '', loading: 0, reads: 0, busy: new Set(), said: new Map(), redraw() {} });
  if (hint) p.provider = hint;
  return p;
}
export const named = (p, more = {}) => ({ url: p.url, ...(p.provider ? { provider: p.provider } : {}), ...more });

/** Read it again, whole. The newest read is the one shown, each half as it
 *  comes: what is drawn is always what a tap is about. */
export async function load(p) {
  const mine = ++p.reads;
  p.loading++;
  p.redraw();
  await Promise.all([
    call('pr.get', named(p), READ_MS).then((d) => {
      if (mine !== p.reads) return;
      p.details = d && typeof d === 'object' ? d : null; p.error = p.details ? '' : 'the hub sent nothing';
      if (d && d.provider) p.provider = d.provider;
      p.redraw();
    }, (e) => { if (mine === p.reads) { p.error = said(e); p.redraw(); } }),
    call('pr.threads', named(p), READ_MS).then((r) => {
      if (mine !== p.reads) return;
      p.threads = { list: ((r && r.threads) || []).filter((t) => t && t.id), truncated: !!(r && r.truncated) }; p.threadsError = '';
      p.redraw();
    }, (e) => { if (mine === p.reads) { p.threadsError = said(e); p.redraw(); } }),
  ]);
  p.loading--;
  p.redraw();
}
/** An error in words; a call that never got an answer says so. */
const said = (e) => { const t = errText(e); return t === 'offline' ? 'the connection to the hub dropped' : t === 'timeout' ? 'the hub did not answer in time' : t; };
/** It may have been done all the same. */
export const lost = sendUnknown;

/** Post something under `key`, once. `draft`: its text, let go only when it
 *  is there. */
async function post(p, key, method, params, draft) {
  if (p.busy.has(key)) return false;
  if (!bus.connected) { p.said.set(key, ['error', 'Not posted: this phone is not connected to the hub.']); p.redraw(); return false; }
  p.busy.add(key); p.said.delete(key);
  p.redraw();
  let ok = true;
  try {
    await call(method, named(p, params), WRITE_MS);
    if (draft && (drafts.get(draft) || '').trim() === params.body) drafts.delete(draft);
  } catch (e) {
    ok = false;
    p.said.set(key, lost(e) ? ['warning', 'No answer came, so it may have been posted. Look at what is here before you send it again.'] : ['error', `Not posted: ${said(e)}`]);
  }
  p.busy.delete(key);
  await load(p);
  return ok;
}
export const commentDraft = (p) => `pr:${p.url}`;
export const replyDraft = (p, thread) => `pr:${p.url} ${thread}`;
export const comment = (p, body) => post(p, 'comment', 'pr.comment', { body }, commentDraft(p));
export const reply = (p, thread, body) => post(p, thread, 'pr.reply', { threadId: thread, body }, replyDraft(p, thread));
export const resolve = (p, thread, resolved) => post(p, thread, 'pr.resolve', { threadId: thread, resolved });
/** The end of a failed check's log, or the lines before `before`. */
export const checkLog = (p, check, before) => call('pr.checkLog', named(p, { check: check.id || check.name, ...(before ? { before } : {}) }), LOG_MS);

// ── for the session's agent (native pull_requests.rs, asks.rs) ──────────
/** The comments in `threads`, quoted, for the user to edit and send. */
export function brief(pr, threads) {
  let out = `Please address these review comments on ${provider(pr)} ${short(pr)} (${pr.url}):\n`;
  for (const t of threads) {
    out += `\n- ${place(t)} (thread ${t.id})\n`;
    for (const c of t.comments || []) String(c.body || '').split('\n').forEach((line, i) => { out += `  > ${i ? '' : `${c.author || 'someone'}: `}${line}\n`; });
  }
  return out + '\nWhen one is handled, reply on its thread and resolve it with the pull request tools.';
}
const calledFor = (pr) => `pull request ${short(pr)}${pr.title ? ` (${pr.title})` : ''}`;
export function fixChecks(pr) {
  const failing = (pr.checks && pr.checks.failing) || [];
  const names = failing.slice(0, 20).map((c) => `- ${c.name}${web(c.url) ? `: ${c.url}` : ''}`);
  if (failing.length > 20) names.push(`- and ${failing.length - 20} more`);
  return `Checks are failing on ${calledFor(pr)}: ${pr.url}\n\n${names.length ? `These failed:\n${names.join('\n')}\n\n` : ''}Read why, fix the cause rather than the check, run the same checks here where you can, then commit and push. `
    + 'If one fails for a reason this branch did not cause, tell me instead of working around it.';
}
export function resolveConflicts(pr) {
  const into = pr.targetBranch || 'its target branch', name = calledFor(pr);
  return `${name[0].toUpperCase()}${name.slice(1)} conflicts with ${into}: ${pr.url}\n\nFetch ${into}, bring it into this branch the way this project does (merge or rebase), and resolve the conflicts so that both sides' changes still work. `
    + 'Run the tests they touch, push the branch, and tell me how you settled each one.';
}
const added = new Set();
/** Put `text` in the session's message box, under what is written there. */
export function handOver(sessionId, text) {
  const begun = (drafts.get(sessionId) || '').trimEnd();
  if (begun) added.add(sessionId);
  drafts.set(sessionId, begun ? `${begun}\n\n${text}` : text);
}

/** Whether something was just put under a message begun there; said once. */
export const wasAdded = (sessionId) => added.delete(sessionId);

// ── opening one ─────────────────────────────────────────────────────────
const there = (s, method) => qualify(s.sessionId, method);
/** A title and description for the branch checked out in `s`'s folder, from
 *  its commits or (`generate`) written by a model. */
export const proposal = (s, base, generate) => call(there(s, 'pr.draft'), { cwd: s.cwd, ...(base ? { base } : {}), ...(generate ? { generate: true } : {}) }, DRAFT_MS);
/** The open pull request of that branch, if there is one. */
export const forBranch = (s) => call(there(s, 'pr.forBranch'), { cwd: s.cwd }, READ_MS);
/** Publish the branch and open it. `branch` is the one the form was about:
 *  the hub refuses when another is checked out by now. */
export const create = (s, { branch, title, body, base, draft }) =>
  call(there(s, 'pr.create'), { cwd: s.cwd, branch, title, body, ...(base ? { base } : {}), ...(draft ? { draft: true } : {}), sessionId: s.sessionId }, CREATE_MS);

/** `review`: it waits for the user's review, or is another's. */
export const pageOf = (pr, sessionId = '', review = false) => `#/pr?u=${encodeURIComponent(pr.url)}${pr.provider ? `&p=${encodeURIComponent(pr.provider)}` : ''}${sessionId ? `&s=${encodeURIComponent(sessionId)}` : ''}${review ? '&r=1' : ''}`;
export const newPageOf = (sessionId) => `#/pr/new?s=${encodeURIComponent(sessionId)}`;
export const linkOf = (sessionId, url) => { const pr = (sessions.get(sessionId) || {}).pullRequest; return pr && sameUrl(pr.url, url) ? pr : null; };
