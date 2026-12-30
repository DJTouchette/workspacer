// A folder's work, from what changed to pushed: stage, commit, push and pull,
// as native Review does them. The views draw what is here
// (js/views/commit.js); it outlives the sheet, so one opened again finds the
// message, and the commit still under way.
//
// Agents work in the same folder. So a commit and a push name the branch and
// the commit this phone showed, and the hub refuses when they have moved
// (`git.commit` and `git.push`, `branch` and `head`). Nothing is sent twice:
// when an answer is lost, the folder is read again and says what became of it.
import { call, can } from './bus.js';
import { qualify, hubOf, linkedAs, online, readOnlyLookout, drafts, sessions } from './store.js';
import { sendUnknown } from './actions.js';
import { errText } from './util.js';
import { notice } from './ui.js';

/** What the hub allows each (protocol.rs), and a little more: hooks run in a
 *  commit and in a push. */
const COMMIT_MS = 605000, REMOTE_MS = 305000, FETCH_MS = 65000, STAGE_MS = 60000;

// ── a file, as `git.status` gives it ────────────────────────────────────
// Both columns are " " when unchanged; "??" is new.
export const isNew = (f) => String(f.unstaged || '').startsWith('?') || String(f.staged || '').startsWith('?');
export const column = (c) => { const v = String(c || '').trim(); return v === '?' || v === '??' ? '' : v; };
export const WORDS = { M: 'modified', A: 'added', D: 'deleted', R: 'renamed', C: 'copied', T: 'type changed', U: 'conflicted' };
export const statusText = (f) => isNew(f) ? 'new' : [column(f.staged) && `staged: ${WORDS[column(f.staged)] || 'changed'}`,
  column(f.unstaged) && (WORDS[column(f.unstaged)] || 'changed')].filter(Boolean).join(' · ') || 'changed';
/** Git gives a file in conflict a letter in both columns, and has neither side. */
export const hasStaged = (f) => !f.conflict && !isNew(f) && !!column(f.staged);
export const hasUnstaged = (f) => !!f.conflict || isNew(f) || !!column(f.unstaged);
export const readStatus = (s) => call(qualify(s.sessionId, 'git.status'), { cwd: s.cwd });

// ── the folder ──────────────────────────────────────────────────────────
const works = new Map();
/** The work of `s`'s folder. `st`: its last `git.status`; `error`: why it could
 *  not be read; `busy`: '' or what is being done; `said`: [tone, words] about
 *  the last thing done; `markers`: the hub refused a commit for the conflict
 *  markers in it; `taken`: the message of the last commit made;
 *  `shown`: a sheet draws it now. */
export function workOf(s) {
  const hub = hubOf(s), key = `commit:${linkedAs.get(hub) ?? hub}:${s.cwd}`;
  let w = works.get(key);
  if (!w) works.set(key, w = { key, s, st: null, error: '', busy: '', said: null, markers: false, reads: 0, taken: '', shown: false, redraw() {} });
  w.s = s;
  return w;
}
export const mayWork = (s) => !!s && !!s.cwd && !readOnlyLookout(s) && ['stage', 'unstage', 'commit', 'push', 'pull'].every((what) => can('git.' + what, s));
/** Whether something can be done now: one thing at a time, on a machine that
 *  answers, about a folder as it was just read. */
export const ready = (w) => !w.busy && !w.error && !!w.st && reaches(w);
/** `w.s` is the row its sheet was opened with; another machine may tell of it by now. */
export const reaches = (w) => online(sessions.get(w.s.sessionId) || w.s);
export const files = (w) => (w.st && w.st.files) || [];
export const stagedCount = (w) => files(w).filter(hasStaged).length;
/** What Stage all would take: not a conflict nobody resolved. */
export const stageable = (w) => files(w).filter((f) => hasUnstaged(f) && (!f.conflict || f.conflict === 'resolved')).length;
/** Whether `branch`'s `head` is what is checked out as last read. Before the
 *  first commit the status names no branch, and there is only the one. */
export const isAt = (w, branch, head) => (w.st.head || null) === (head || null) && (!head || (w.st.branch || null) === (branch || null));
export const unpublished = (w) => !!w.st && !!w.st.branch && !!w.st.head && !w.st.upstream;

/** Why nothing can be committed yet, when a conflict is why. */
export function conflictReason(w) {
  const open = files(w).filter((f) => f.conflict), marked = open.filter((f) => f.conflict === 'markers').length;
  if (!open.length) return '';
  if (marked > 1) return `Can’t commit: ${marked} files still have conflict markers.`;
  if (open.length === 1) return marked ? 'Can’t commit: 1 file still has conflict markers.' : 'Can’t commit: stage the file in conflict once it is resolved.';
  return `Can’t commit: stage the ${open.length} files in conflict once they are resolved.`;
}

/** Read the folder again. Resolves to whether it could be. */
export async function read(w) {
  const mine = ++w.reads;
  try {
    const st = await readStatus(w.s);
    if (mine !== w.reads) return true;
    w.st = st || {}; w.error = '';
  } catch (e) {
    if (mine !== w.reads) return false;
    w.error = errText(e);
  }
  w.redraw();
  return !w.error;
}
/** Ask the server what it has. The hub does so only now and then, unless `refresh`. */
const fetchOf = (w, refresh) => call(qualify(w.s.sessionId, 'git.fetch'), { cwd: w.s.cwd, ...(refresh ? { refresh: true } : {}) }, FETCH_MS);
/** What the server has now, so that "behind" is said of today. */
export async function look(w) {
  if (!can('git.fetch', w.s) || !reaches(w)) return;
  try { await fetchOf(w); } catch { return; }
  if (!w.busy) await read(w);
}

/** Whether the server refused a push because it has commits this branch lacks,
 *  and not for a rule of its own: git says "rejected" of both, and a branch or
 *  a hook can be named anything. */
const behind = (text) => /^\s*! \[rejected\].*\((non-fast-forward|fetch first)\)\s*$/im.test(text);
const BOTH_MOVED = 'This branch and its upstream have both moved';
/** Git's words without its advice for a terminal. The hub puts a summary
 *  before them, which takes every "rejected" for the server being ahead. */
function plain(text) {
  if (text.startsWith(BOTH_MOVED)) return `${BOTH_MOVED}, so nothing was pulled.`;
  text = text.replace(/^Push was rejected because the remote has changes[^\n]*\n\n(?=\S)/, '');
  const kept = text.split('\n').filter((line) => !/^\s*hint:/i.test(line)).join('\n').trim();
  return kept || text;
}

/** Do one thing. `fn(sent)` calls `sent()` as the request that changes
 *  something leaves; only after that can a lost answer mean it was done. */
async function run(w, kind, done, fn) {
  if (!ready(w)) return false;
  w.busy = kind; w.said = null; w.markers = false;
  w.redraw();
  let left = false, ok = false;
  try { ok = (await fn(() => { left = true; })) !== false; } catch (e) {
    const text = errText(e), lost = sendUnknown(e);
    w.said = lost && left ? ['warning', `No answer came, so this may have been ${done}. Look at what is here now before you try again.`]
      : text === 'offline' || text === 'timeout' ? ['error', `The hub did not answer. Nothing was ${done}.`]
        : ['error', plain(text.charAt(0).toUpperCase() + text.slice(1))];
    w.markers = /Conflict markers are still in/.test(text);
  }
  await read(w);
  w.busy = '';
  // Its sheet was closed meanwhile: how it ended is said where it is seen.
  if (!w.shown && w.said) { notice(w.said[1], w.said[0]); w.said = null; w.markers = false; }
  w.redraw();
  return ok;
}

const rows = (st) => ((st && st.files) || []).filter(hasStaged).map((f) => `${f.staged} ${f.orig_path || ''} ${f.path}`).sort().join('\n');
/** `git.commit` and `git.push` about what `shown` says. A linked machine's
 *  older hub would not check it, and none knows which files were listed, so
 *  the folder is read once more first. That sees which files are staged, not
 *  whether one of them was staged again with other contents. */
async function asShown(w, shown, what) {
  const now = await readStatus(w.s);
  const moved = now.branch !== shown.branch || now.head !== shown.head;
  if (!moved && (what === 'pushed' || rows(now) === rows(shown))) return { ...(shown.branch ? { branch: shown.branch } : {}), ...(shown.head ? { head: shown.head } : {}) };
  w.said = ['warning', `${moved ? 'The branch has moved' : 'What is staged has changed'} since you looked. Nothing was ${what}. Look again, then retry.`];
  return null;
}

/** Stage or unstage `f`, or everything without one. */
export function stage(w, f, on) {
  const method = qualify(w.s.sessionId, on ? 'git.stage' : 'git.unstage'), all = (w.st && w.st.root) || '';
  return run(w, on ? 'stage' : 'unstage', on ? 'staged' : 'unstaged', async (sent) => {
    sent();
    const r = await call(method, { cwd: w.s.cwd, path: f ? f.path : all }, STAGE_MS);
    // A rename is two files to git: the new name, and the old one gone.
    if (!on && f && f.orig_path && column(f.staged) === 'R') {
      // One is done by now, whatever becomes of the other.
      try { await call(method, { cwd: w.s.cwd, path: f.orig_path }, STAGE_MS); } catch (e) {
        if (sendUnknown(e) || errText(e) === 'offline') throw Object.assign(e, { sent: true });
        throw new Error(`The new name was unstaged, the old one was not: ${errText(e)}`);
      }
    }
    const left = r && Array.isArray(r.skipped) ? r.skipped.length : 0;
    if (left) w.said = ['warning', `Staged everything but ${left === 1 ? '1 file whose conflicts' : `${left} files whose conflicts`} are not resolved.`];
  });
}
/** Commit what is staged. `markers`: the conflict markers in it are meant. */
export function commit(w, message, { markers = false } = {}) {
  const shown = w.st;
  return run(w, 'commit', 'committed', async (sent) => {
    const at = await asShown(w, shown, 'committed');
    if (!at) return false;
    sent();
    await call(qualify(w.s.sessionId, 'git.commit'), { cwd: w.s.cwd, message, ...at, ...(markers ? { allowMarkers: true } : {}) }, COMMIT_MS);
    // What was typed since is the next one's.
    if ((drafts.get(w.key) || '').trim() === message) drafts.delete(w.key);
    w.taken = message;
    w.said = ['success', 'Committed.'];
  });
}
/** Push the branch under its own name, never forced. */
export function push(w) {
  const shown = w.st;
  return run(w, 'push', 'pushed', async (sent) => {
    const at = await asShown(w, shown, 'pushed');
    if (!at) return false;
    sent();
    let r;
    try { r = await call(qualify(w.s.sessionId, 'git.push'), { cwd: w.s.cwd, ...at }, REMOTE_MS); } catch (e) {
      if (sendUnknown(e) || !behind(errText(e))) throw e;
      // What it has is counted at once, not when it is next asked.
      if (can('git.fetch', w.s)) await fetchOf(w, true).catch(() => {});
      const now = await readStatus(w.s).catch(() => null);
      // A branch that tracks none, or another, is not counted against what
      // refused it: then nothing else says what to do.
      const counted = now && now.ahead > 0 && now.behind > 0;
      w.said = ['error', `Nothing was pushed: the server has commits this branch does not have.${counted ? '' : ' Rebase or merge on your computer, or ask the agent to.'}`];
      return false;
    }
    w.said = ['success', r && r.tracking ? `Pushed. Now tracking ${r.tracking}.` : 'Pushed.'];
  });
}
/** Take what the server has, as long as this branch has nothing of its own. */
export function pull(w) {
  return run(w, 'pull', 'pulled', async (sent) => {
    sent();
    await call(qualify(w.s.sessionId, 'git.pull'), { cwd: w.s.cwd }, REMOTE_MS);
    w.said = ['success', 'Pulled.'];
  });
}
