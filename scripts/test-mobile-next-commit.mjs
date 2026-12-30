#!/usr/bin/env node
// Commit, push and pull from the phone (/m-next's js/work.js) against a
// scripted hub: they name the branch and commit that were shown, stop when the
// folder moved, are never sent twice, and a lost answer is not called a failure.
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const JS = path.join(ROOT, 'services/hub-rs/assets/web/m-next/js');
const calls = [], replies = new Map();
let socket = null;
class FakeSocket {
  static CONNECTING = 0; static OPEN = 1; static CLOSED = 3;
  constructor() {
    this.readyState = 0; socket = this;
    setTimeout(() => { this.readyState = 1; this.onopen && this.onopen(); this.frame({ op: 'hello', scope: 'operator', methods: ['*'] }); }, 0);
  }
  frame(f) { this.onmessage && this.onmessage({ data: JSON.stringify(f) }); }
  send(text) {
    const f = JSON.parse(text);
    if (f.op !== 'call') return;
    calls.push({ method: f.method, params: f.params });
    const fn = replies.get(f.method);
    if (fn === null) return;
    setTimeout(() => { try { this.frame({ op: 'result', id: f.id, result: fn ? fn(f.params) : null }); } catch (e) { this.frame({ op: 'error', id: f.id, error: e.message }); } }, 0);
  }
  close() { this.readyState = 3; }
}
const target = () => ({ addEventListener() {} });
const kept = new Map();
globalThis.WebSocket = FakeSocket;
globalThis.location = { search: '', hash: '', protocol: 'https:', host: 'hub.example', hostname: 'hub.example', pathname: '/m-next/' };
globalThis.history = { state: null, pushState() {}, back() {} };
globalThis.localStorage = { getItem: (k) => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, v), removeItem: (k) => kept.delete(k) };
globalThis.document = Object.assign(target(), { visibilityState: 'visible', getElementById: () => null, createElement: () => ({}) });
globalThis.window = target();
globalThis.requestAnimationFrame = (fn) => setTimeout(fn, 0);

const settle = () => new Promise((r) => setTimeout(r, 30));
const failures = [];
let checks = 0;
const check = (name, ok, detail = '') => { checks++; if (!ok) failures.push(name + (detail ? ': ' + (typeof detail === 'string' ? detail : JSON.stringify(detail)) : '')); };
const of = (method) => calls.filter((c) => c.method === method).map((c) => c.params);
const load = (name) => import(pathToFileURL(path.join(JS, name)).href);

const { connect, bus } = await load('bus.js');
const { drafts, sessionHub } = await load('store.js');
const work = await load('work.js');
const { remoteBar } = await load('views/commit.js');
connect(); await settle();

let folder;
const reset = async (over = {}) => {
  folder = { branch: 'fix', head: 'h1', upstream: 'origin/fix', ahead: 1, behind: 0, root: '/r', files: [{ path: 'a.js', staged: 'M', unstaged: ' ' }], ...over };
  for (const m of ['git.stage', 'git.unstage', 'git.commit', 'git.push', 'git.pull']) replies.set(m, () => ({ ok: true }));
  replies.set('git.status', () => JSON.parse(JSON.stringify(folder)));
  const w = work.workOf(s);
  w.shown = true; w.busy = '';
  await work.read(w);
  calls.length = 0;
  return w;
};
const s = { sessionId: 's1', cwd: '/r/web' };

let w = await reset();
drafts.set(w.key, 'Fix it');
replies.set('git.commit', () => { Object.assign(folder, { head: 'h2', files: [], ahead: 2 }); return { ok: true }; });
check('a commit goes through', await work.commit(w, 'Fix it') && of('git.commit').length === 1);
check('naming what was shown', JSON.stringify(of('git.commit')[0]) === JSON.stringify({ cwd: '/r/web', message: 'Fix it', branch: 'fix', head: 'h1' }), of('git.commit'));
check('and the draft is done with', !drafts.has(w.key) && w.said[1] === 'Committed.' && w.st.head === 'h2');

// ── the folder moved ──────────────────────────────────────────────────────
for (const [name, change, words] of [
  ['another commit', { head: 'h9' }, /branch has moved.*Nothing was committed/],
  ['another branch', { branch: 'main' }, /branch has moved/],
  ['another file staged', { files: [{ path: 'a.js', staged: 'M', unstaged: ' ' }, { path: '.env', staged: 'A', unstaged: ' ' }] }, /What is staged has changed.*Nothing was committed/],
]) {
  w = await reset(); drafts.set(w.key, 'Mine');
  Object.assign(folder, change);
  const ok = await work.commit(w, 'Mine');
  check(`${name}: not committed`, !ok && !of('git.commit').length && words.test(w.said[1]) && drafts.get(w.key) === 'Mine', w.said);
  check(`${name}: shown now`, w.st.head === folder.head && w.st.files.length === folder.files.length);
}
w = await reset(); Object.assign(folder, { files: [...folder.files, { path: 'b.js', staged: ' ', unstaged: 'M' }] });
check('a file changed but not staged is no reason to stop', await work.commit(w, 'Mine') && of('git.commit').length === 1, w.said);
w = await reset(); folder.head = 'h9';
check('nor is a moved branch pushed', !await work.push(w) && !of('git.push').length && /Nothing was pushed/.test(w.said[1]), w.said);
w = await reset(); replies.set('git.push', () => ({ ok: true, tracking: 'origin/fix' }));
check('a push names its commit', await work.push(w) && JSON.stringify(of('git.push')[0]) === JSON.stringify({ cwd: '/r/web', branch: 'fix', head: 'h1' }) && /tracking origin\/fix/.test(w.said[1]), of('git.push'));

// The Branch view names the branch it read; another one at the same commit is
// not pushed from under its name.
w = await reset();
const bar = () => remoteBar(w, { branch: 'fix', head: 'h1' }, () => {}).html;
check('the Branch view pushes the branch it names', /data-push/.test(bar()));
folder.branch = 'main'; await work.read(w);
check('and no other at the same commit', !/data-push/.test(bar()) && /Look again/.test(bar()), bar());

// Its own pull moves the branch: the sheet is read again by itself.
const pulled = async (after) => {
  w = await reset({ ahead: 0, behind: 1 });
  const bar = { set innerHTML(_) {}, querySelector: () => null, querySelectorAll: () => [], childNodes: [] };
  let again = 0, closed = 0;
  const view = remoteBar(w, { branch: 'fix', head: 'h1' }, async () => { again++; });
  view.bind({ querySelector: (q) => (q === '[data-actions]' ? bar : null) }, () => { closed++; });
  replies.set('git.pull', () => { Object.assign(folder, after); return { ok: true }; });
  bar.onclick({ target: { closest: () => ({ hasAttribute: (name) => name === 'data-pull' }) } });
  await settle(); view.stop();
  return [again, closed];
};
check('after its own pull the branch is read again', (await pulled({ head: 'h2', behind: 0 })).join() === '1,1');
check('not when there was nothing new', (await pulled({ behind: 0 })).join() === '0,0');
check('nor when another branch is checked out by now', (await pulled({ branch: 'main', head: 'h2' })).join() === '0,0');

w = await reset({ branch: null, head: null, upstream: null, ahead: 0 });
check('a repository without a commit has not moved', !/Look again/.test(remoteBar(w, { branch: 'main', head: null }, () => {}).html));

// ── refusals and lost answers ─────────────────────────────────────────────
w = await reset(); replies.set('git.push', () => { throw new Error('Push was rejected because the remote has changes this branch does not have.'); });
check('a refused push says why', !await work.push(w) && w.said[0] === 'error' && /rejected/.test(w.said[1]) && of('git.push').length === 1);
// As the hub words it: its own summary, then all that git said.
const REFUSED = 'Push was rejected because the remote has changes this branch does not have. Pull or rebase, resolve anything needed, then retry.\n\nTo example.com:o/r.git\n';
const HINTS = "\nerror: failed to push some refs to 'example.com:o/r.git'\nhint: Updates were rejected because the remote contains work that you do not\nhint: have locally. See 'git push --help'.";
w = await reset();
replies.set('git.push', () => { throw new Error(`${REFUSED} ! [rejected]        fix -> fix (fetch first)${HINTS}`); });
replies.set('git.fetch', () => { folder.behind = 2; return { remote: 'origin' }; });
check('a push the server is ahead of says so, without git’s hints', !await work.push(w) && w.said[0] === 'error' && w.said[1] === 'Nothing was pushed: the server has commits this branch does not have.', w.said);
check('and the server is asked at once', JSON.stringify(of('git.fetch')) === '[{"cwd":"/r/web","refresh":true}]' && w.st.behind === 2 && of('git.push').length === 1, calls);
const both = remoteBar(w, { branch: 'fix', head: 'h1' }, () => {}).html;
check('so Pull is there, off, with what to do instead', /data-pull disabled>Pull ↓2</.test(both) && /both moved\. Rebase or merge/.test(both), both);
folder.ahead = 0; await work.read(w);
check('and on once there is nothing to push', /data-pull>Pull ↓2</.test(remoteBar(w, { branch: 'fix', head: 'h1' }, () => {}).html));
w = await reset(); replies.set('git.push', () => { throw new Error(`${REFUSED} ! [rejected]        fix -> fix (non-fast-forward)${HINTS}`); });
replies.set('git.fetch', () => { throw new Error('could not resolve host'); });
check('a server that cannot be asked changes nothing of that, and what to do is said', !await work.push(w) && /^Nothing was pushed: the server has.*ask the agent to\.$/.test(w.said[1]) && !w.busy, w.said);
w = await reset(); replies.set('git.push', () => { throw new Error(`${REFUSED} ! [remote rejected] fix -> fix (protected branch hook declined)${HINTS}`); });
check('a rule of the server’s is not that, and is told', !await work.push(w) && /protected branch hook declined/.test(w.said[1]) && !/hint:|has changes/.test(w.said[1]) && !of('git.fetch').length, w.said);
w = await reset({ upstream: null, ahead: 0 }); replies.set('git.fetch', () => ({ remote: 'origin' })); replies.set('git.push', () => { throw new Error(`${REFUSED} ! [rejected]        h1 -> fix (fetch first)${HINTS}`); });
check('nor is a branch that tracks none left without', !await work.push(w) && /ask the agent to\.$/.test(w.said[1]), w.said);
w = await reset(); replies.set('git.push', () => { throw new Error(`${REFUSED}remote: hint: run make fmt, then push\nremote: fetch first\n ! [remote rejected] h1 -> fix/non-fast-forward (pre-receive hook declined)${HINTS}`); });
check('a hook’s own words are kept, whatever they are', !await work.push(w) && /run make fmt/.test(w.said[1]) && /hook declined/.test(w.said[1]) && !/^hint:/m.test(w.said[1]), w.said);
w = await reset({ ahead: 0, behind: 1 }); replies.set('git.pull', () => { throw new Error('This branch and its upstream have both moved, so it cannot be fast-forwarded. Rebase or merge in a terminal, then retry.\n\nhint: Diverging branches can\'t be fast-forwarded\nfatal: Not possible to fast-forward, aborting.'); });
check('a refused pull is short too', !await work.pull(w) && w.said[1] === 'This branch and its upstream have both moved, so nothing was pulled.', w.said);

w = await reset(); replies.set('git.commit', () => { throw new Error('Conflict markers are still in a.js. Resolve and stage it again, then commit.'); });
await work.commit(w, 'Docs');
check('markers can be meant', w.markers === true);
replies.set('git.commit', () => ({ ok: true })); await work.commit(w, 'Docs', { markers: true });
check('and are then allowed by name', of('git.commit').at(-1).allowMarkers === true && !w.markers);

w = await reset(); drafts.set(w.key, 'Slow hooks'); replies.set('git.commit', null);
const going = work.commit(w, 'Slow hooks'); await settle();
check('one thing at a time', w.busy === 'commit' && !await work.push(w) && !await work.stage(w, null, true) && of('git.commit').length === 1);
socket.readyState = 3; socket.onclose && socket.onclose({}); await going;
check('an answer that is lost is not called a failure', w.said[0] === 'warning' && /may have been committed/.test(w.said[1]) && drafts.get(w.key) === 'Slow hooks' && !w.busy, w.said);
check('nor sent again', of('git.commit').length === 1);
check('nothing more is done offline', !work.ready(w) && !await work.push(w));
connect(); await settle();
check('connected again', bus.connected);

// ── files ─────────────────────────────────────────────────────────────────
w = await reset({ files: [{ path: 'new.js', orig_path: 'old.js', staged: 'R', unstaged: ' ' }] });
await work.stage(w, w.st.files[0], false);
check('a rename is unstaged by both its names', JSON.stringify(of('git.unstage').map((p) => p.path)) === '["new.js","old.js"]', of('git.unstage'));
replies.set('git.unstage', ({ path: p }) => { if (p === 'old.js') throw new Error('offline'); return { ok: true }; });
await work.stage(w, w.st.files[0], false);
check('half of one is not called nothing', /may have been unstaged/.test(w.said[1]), w.said);
replies.set('git.unstage', ({ path: p }) => { if (p === 'old.js') throw new Error('index.lock: File exists'); return { ok: true }; });
await work.stage(w, w.st.files[0], false);
check('and what git refused of it is said', w.said[0] === 'error' && /old one was not: index.lock/.test(w.said[1]), w.said);
calls.length = 0; await work.stage(w, null, true);
check('all of it is the whole repository', of('git.stage')[0].path === '/r');
replies.set('git.stage', () => ({ ok: true, skipped: ['x', 'y'] })); await work.stage(w, null, true);
check('files left out are said', /everything but 2 files/.test(w.said[1]), w.said);
w = await reset({ files: [{ path: 'c.js', staged: 'U', unstaged: 'U', conflict: 'markers' }, { path: 'a.js', staged: 'M', unstaged: ' ' }] });
check('a conflict is no staged file, and stops a commit', work.stagedCount(w) === 1 && work.stageable(w) === 0 && /1 file still has conflict markers/.test(work.conflictReason(w)));
w = await reset({ branch: null, upstream: null, ahead: 0 }); await work.commit(w, 'Loose');
check('no branch: held to the commit alone', !work.unpublished(w) && !('branch' in of('git.commit')[0]) && of('git.commit')[0].head === 'h1');

// ── a linked machine ──────────────────────────────────────────────────────
sessionHub.set('far', 'studio');
const far = work.workOf({ sessionId: 'far', cwd: '/r/web', hub: 'studio' });
replies.set('hub:studio/git.status', () => folder); far.shown = true;
await work.read(far); calls.length = 0; await work.push(far);
check('its folder is its own', far !== w && calls.every((c) => c.method.startsWith('hub:studio/')) && of('hub:studio/git.push').length === 1, calls);

if (failures.length) { console.error(`test-mobile-next-commit: ${failures.length} of ${checks} checks failed:\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-commit: ${checks} checks: what was shown is committed and pushed or nothing is, refusals, lost answers, conflicts, renames, a linked machine`);
process.exit(0);
