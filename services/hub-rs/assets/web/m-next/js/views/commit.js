// Changes, "Not committed", for a phone with Full control: what git.status
// lists with a box to stage each file, the commit message, and Commit, Push
// and Pull under it. What they do is in js/work.js.
import { onChange, drafts, sessions } from '../store.js';
import { esc, ic, spinner } from '../util.js';
import { sheet, setHtml, nav, notice } from '../ui.js';
import { mayRead, mayOpen, over, web, short, pageOf, newPageOf } from '../pulls.js';
import * as work from '../work.js';

/** The agent goes on working while this is open. */
const REREAD_MS = 10000;
const CONFLICT = { markers: 'conflict markers left', undecided: 'in conflict: choose a side', resolved: 'conflict resolved: stage it' };
const DOING = { stage: 'Staging…', unstage: 'Unstaging…', commit: 'Committing…', push: 'Pushing…', pull: 'Pulling…' };
const plural = (n, word) => `${n} ${word}${n === 1 ? '' : 's'}`;

/** Where the branch stands. */
function whereText(w) {
  const st = w.st || {};
  if (w.error) return `Could not read the folder: ${w.error}`;
  if (!w.st) return 'Reading the folder…';
  const base = st.base && st.base.behind > 0 ? `${st.base.behind} behind ${st.base.name}` : '';
  return [st.branch ? `On ${st.branch}` : st.head ? 'No branch checked out' : 'Nothing committed yet', work.unpublished(w) && 'not published', st.ahead > 0 && `${plural(st.ahead, 'commit')} to push`,
    st.behind > 0 && `${st.behind} behind ${st.upstream}`, base].filter(Boolean).join(' · ');
}

function rowsHtml(w, empty) {
  const off = work.ready(w) ? '' : ' disabled';
  const files = work.files(w);
  if (!files.length) return `<div class="empty"><p>${esc(w.error ? 'Nothing to show.' : empty)}</p></div>`;
  return files.map((f, i) => {
    const staged = work.hasStaged(f), part = staged && work.hasUnstaged(f);
    return `<div class="tk chg"><button class="stagebox" role="checkbox" aria-checked="${part ? 'mixed' : staged}" data-stage="${i}" aria-label="Stage ${esc(f.path)}"${off}><i>${staged && !part ? ic('check', 's14') : ''}</i></button>
      <button class="chgfile" data-i="${i}"><span class="tx"><span class="n mono">${esc(f.path)}</span><span class="m${f.conflict ? ' t-warning' : ''}">${esc(f.conflict ? CONFLICT[f.conflict] || 'in conflict' : work.statusText(f))}</span></span>${ic('chevron-right', 's16 muted')}</button></div>`;
  }).join('');
}

function bulkHtml(w) {
  const files = work.files(w), staged = work.stagedCount(w), rest = work.stageable(w), ok = work.ready(w);
  if (!files.length) return '';
  return `<span class="muted small grow">${staged} of ${plural(files.length, 'file')} staged</span>
    <button class="btn sm" data-stage-all${ok && rest ? '' : ' disabled'}>Stage all</button><button class="btn sm" data-unstage-all${ok && staged ? '' : ' disabled'}>Unstage all</button>`;
}

/** `listed`: with what commits them; without, only what pushes and pulls. */
function actionsHtml(w, listed = true) {
  const st = w.st || {}, ok = work.ready(w), staged = work.stagedCount(w), files = listed ? work.files(w) : [];
  const conflict = listed && work.conflictReason(w), fresh = work.unpublished(w), doing = DOING[w.busy];
  const push = fresh || st.ahead > 0, pull = st.behind > 0, both = st.ahead > 0 && pull;
  const says = [];
  if (!work.reaches(w)) says.push(['muted', 'Reconnecting…']);
  if (w.said) says.push(w.said);
  if (!listed && w.error && work.reaches(w)) says.push(['error', `Could not read the folder: ${w.error}`]);
  if (conflict) says.push(['warning', conflict]);
  else if (files.length && !staged) says.push(['muted', 'Stage files to commit them.']);
  if (both) says.push(['warning', 'This branch and its upstream have both moved. Rebase or merge on your computer, or ask the agent to.']);
  return `${files.length ? `<button class="btn block primary" data-commit${ok && staged && !conflict ? '' : ' disabled'}>${w.busy === 'commit' ? `${spinner()}Committing…` : staged ? `Commit ${staged} staged` : 'Commit'}</button>` : ''}
    ${listed && w.markers ? `<button class="btn block" data-anyway${ok ? '' : ' disabled'}>Commit anyway, markers and all</button>` : ''}
    ${push || pull ? `<div class="${push && pull ? 'row2' : ''}">
      ${pull ? `<button class="btn block" data-pull${ok && !both ? '' : ' disabled'}>${w.busy === 'pull' ? `${spinner()}Pulling…` : `Pull ↓${Number(st.behind)}`}</button>` : ''}
      ${push ? `<button class="btn block" data-push${ok ? '' : ' disabled'}>${w.busy === 'push' ? `${spinner()}Pushing…` : fresh ? 'Publish branch' : `Push ↑${Number(st.ahead)}`}</button>` : ''}</div>` : ''}
    ${doing && !['commit', 'push', 'pull'].includes(w.busy) ? `<div class="muted small" role="status">${doing}</div>` : ''}
    ${says.map(([tone, words]) => `<div class="small t-${tone} says" role="${tone === 'error' ? 'alert' : 'status'}">${esc(words)}</div>`).join('')}`;
}

/** The sheet. `top` goes above the files and `bind` wires it; `open(row)`
 *  shows a file's diff; `empty`: what an unchanged folder says. */
export function workSheet(w, { head, top = '', bind, open, empty }) {
  const parts = { where: () => esc(whereText(w)), list: () => rowsHtml(w, empty), bulk: () => bulkHtml(w), actions: () => actionsHtml(w) };
  let stop = () => {};
  sheet(`${head}${top}
    <div class="muted small" data-where>${parts.where()}</div>
    <div class="group tasklist scrolly chglist" data-list>${parts.list()}</div>
    <div class="chgbulk" data-bulk>${parts.bulk()}</div>
    <textarea class="input" data-message rows="2" maxlength="20000" placeholder="Commit message" aria-label="Commit message">${esc(drafts.get(w.key) || '')}</textarea>
    <div class="chgdo" data-actions>${parts.actions()}</div>`, {
    label: 'Changes', cls: 'tall',
    onClose: () => stop(),
    bind(el, close) {
      if (bind) bind(el, close);
      const at = (name) => el.querySelector(`[data-${name}]`), message = at('message');
      const wire = () => { for (const b of el.querySelectorAll('[data-i]')) b.onclick = () => { const f = work.files(w)[Number(b.dataset.i)]; close(); open(f); }; };
      const draw = () => {
        for (const name of Object.keys(parts)) setHtml(at(name), parts[name]());
        // Nothing to commit has no message to write, but one already begun stays.
        message.hidden = !work.files(w).length && !drafts.has(w.key);
        // Committed: the next one starts empty.
        if (w.taken && message.value.trim() === w.taken) message.value = '';
        w.taken = '';
        wire();
      };
      const send = (markers) => {
        const text = message.value.trim();
        if (!text) { w.said = ['warning', 'Write a commit message first.']; draw(); message.focus(); return; }
        work.commit(w, text, { markers });
      };
      message.oninput = () => { drafts.set(w.key, message.value); };
      at('list').onclick = (e) => {
        const b = e.target.closest('[data-stage]'), f = b && work.files(w)[Number(b.dataset.stage)];
        // As native: a file with anything not staged is staged, else unstaged.
        if (f) work.stage(w, f, work.hasUnstaged(f));
      };
      at('bulk').onclick = (e) => {
        if (e.target.closest('[data-stage-all]')) work.stage(w, null, true);
        else if (e.target.closest('[data-unstage-all]')) work.stage(w, null, false);
      };
      at('actions').onclick = (e) => {
        const t = e.target.closest('button');
        if (!t) return;
        if (t.hasAttribute('data-commit')) send(false);
        else if (t.hasAttribute('data-anyway')) send(true);
        else remote(w, t);
      };
      stop = follow(w, draw);
      draw();
    },
  });
}

function remote(w, t) {
  if (t.hasAttribute('data-push')) return work.push(w);
  if (t.hasAttribute('data-pull')) return work.pull(w);
  return null;
}
/** Keep what is drawn up to date: the folder is read again now and then, and
 *  its server asked once. Returns the end of it. */
function follow(w, draw) {
  w.redraw = draw; w.shown = true;
  let on = work.reaches(w);
  const unsubscribe = onChange(() => {
    const back = work.reaches(w) && !on;
    on = work.reaches(w);
    if (back && !w.busy) work.read(w); else draw();
  });
  const timer = setInterval(() => { if (!w.busy && work.reaches(w) && document.visibilityState === 'visible') work.read(w); }, REREAD_MS);
  work.look(w);
  return () => { if (w.redraw === draw) { w.redraw = () => {}; w.shown = false; } clearInterval(timer); unsubscribe(); };
}

/** To the branch's pull request, or to opening one. */
function pullHtml(w) {
  const s = sessions.get(w.s.sessionId) || w.s, st = w.st || {}, pr = s.pullRequest;
  if (!mayRead() || !st.branch) return '';
  const its = pr && pr.role !== 'review' && web(pr.url) && pr.sourceBranch === st.branch && !over(pr);
  if (!its && !mayOpen(s)) return '';
  return `<button class="btn block" data-pull-page="${esc(its ? pageOf(pr, s.sessionId) : newPageOf(s.sessionId))}">${ic('git-pull-request', 's16')}${its ? `Pull request ${esc(short(pr))}` : 'Open a pull request…'}</button>`;
}

/** Push and Pull for the Branch view, whose files are those of `branch` at
 *  `head`. Once another branch or commit is checked out, `again` reads it anew
 *  first: what is pushed is the branch the sheet names. */
export function remoteBar(w, { branch, head }, again) {
  let stop = () => {};
  const html = () => (w.busy || !w.st || work.isAt(w, branch, head) ? actionsHtml(w, false)
    : `${w.said ? actionsHtml({ ...w, st: {} }, false) : ''}<button class="btn block" data-again>What is checked out has moved. Look again</button>`);
  return {
    html: `<div class="chgdo" data-actions>${html()}</div>${pullHtml(w)}`,
    bind(el, close) {
      const bar = el.querySelector('[data-actions]'), draw = () => setHtml(bar, html());
      bar.onclick = (e) => {
        const t = e.target.closest('button');
        if (!t) return;
        if (t.hasAttribute('data-again')) { close(); again(); return; }
        const done = remote(w, t);
        // This phone's own pull moved it: that is no news to be asked about.
        if (done && t.hasAttribute('data-pull')) done.then(async (ok) => {
          if (!ok || w.redraw !== draw || !w.st || w.st.branch !== branch || work.isAt(w, branch, head)) return;
          const said = w.said;
          close();
          await again();
          if (!said || w.busy || w.said) return;
          if (w.shown) { w.said = said; w.redraw(); } else notice(said[1], said[0]);
        });
      };
      const pr = el.querySelector('[data-pull-page]');
      if (pr) pr.onclick = () => { close(); nav.go(pr.dataset.pullPage); };
      stop = follow(w, draw);
      draw();
    },
    stop: () => stop(),
  };
}
