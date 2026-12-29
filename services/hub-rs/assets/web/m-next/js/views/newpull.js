// Open a pull request for the branch in a session's folder (native
// review/create_pr.rs): a title and description from its commits, or written
// by a model, the base, and whether it is a draft.
import { bus } from '../bus.js';
import { sessions, seeded, drafts, hubDown, readOnlyLookout } from '../store.js';
import { esc, ic, errText, spinner } from '../util.js';
import { notice, setHtml, sheetOpen } from '../ui.js';
import * as pulls from '../pulls.js';
import { openChanges } from './island.js';

export function mount(root, ctx, params) {
  const sessionId = params.get('s') || '';
  root.innerHTML = `<div class="screen page-screen">
    <div class="pagehead"><button class="ibtn" data-back aria-label="Back">${ic('chevron-left', 's20')}</button><span class="grow"></span></div>
    <div class="page scrolly">
      <div class="ptitle"><span class="overline">Pull request</span><h1>Open a pull request</h1><p data-from></p></div>
      <div data-state></div>
      <div data-form hidden>
        <label class="field"><span class="fl">Title</span><input class="input" data-title maxlength="256" autocomplete="off"></label>
        <label class="field"><span class="fl">Description</span><textarea class="input" data-body rows="10" maxlength="60000"></textarea></label>
        <div class="row2"><button class="btn" data-write></button><button class="btn quiet" data-undo hidden>Undo</button></div>
        <label class="field"><span class="fl">Base branch</span><input class="input" data-base autocomplete="off" autocapitalize="off" autocorrect="off" spellcheck="false"></label>
        <div class="group"><button class="gi" data-draft role="switch" aria-checked="false"><span class="tx">Open as a draft</span><span class="toggle"></span></button></div>
        <div data-left></div>
        <div data-note></div>
        <button class="btn block primary" data-create></button>
      </div>
    </div>
  </div>`;
  const $ = (s) => root.querySelector(s);
  const title = $('[data-title]'), body = $('[data-body]'), base = $('[data-base]');
  $('[data-back]').onclick = () => ctx.back();
  /** `draft`: `pr.draft`; `found`: the branch's open pull request; `made`: what
   *  was put in the boxes, so anything else in them is the user's own; `lost`:
 *  no answer came to opening it, and nobody has looked since. */
  const st = { draft: null, found: null, error: '', loading: false, asked: false, made: ['', ''], isDraft: false, busy: '', replaced: null, note: null, lost: false, gone: false };
  const session = () => sessions.get(sessionId);
  const words = () => [title.value, body.value];
  const put = ([t, b]) => { title.value = t; body.value = b; };
  const same = (a, b) => a[0] === b[0] && a[1] === b[1];
  const key = () => `prnew:${(session() || {}).hub || ''}:${(session() || {}).cwd}:${(st.draft || {}).branch}`;
  /** What the user wrote is kept until it is opened. */
  const keep = () => { if (same(words(), st.made)) drafts.delete(key()); else drafts.set(key(), JSON.stringify(words())); };
  title.oninput = body.oninput = () => { keep(); draw(); };

  /** Read the branch, its draft and its pull request. What the user wrote
   *  stays, as long as it is the same branch. */
  async function read() {
    const s = session();
    if (!s || st.loading) return;
    st.loading = true; st.asked = true; st.error = '';
    draw();
    const [draft, found] = await Promise.all([pulls.proposal(s).catch((e) => ({ failed: errText(e) })), pulls.forBranch(s).catch((e) => ({ failed: errText(e) }))]);
    st.loading = false;
    if (st.gone) return;
    const looked = !!found && !found.failed && !found.problem;
    if (st.lost && !looked) st.note = ['warning', 'No answer came, so it may have been opened, and looking for it failed. Look again before you open another.'];
    if (st.lost && looked) {
      st.lost = false;
      st.note = found.pullRequest ? null : ['warning', 'No answer came. There is no open pull request for this branch yet, so you can try again.'];
    }
    st.found = found && found.pullRequest && pulls.web(found.pullRequest.url) ? found.pullRequest : null;
    if (!draft || draft.failed) { st.error = (draft && draft.failed) || 'The hub sent nothing.'; draw(); return; }
    const first = !st.draft || st.draft.branch !== draft.branch || !!st.draft.problem;
    if (st.draft && st.draft.branch !== draft.branch) st.lost = false;
    const own = !first && !same(words(), st.made);
    st.draft = draft;
    if (!first && !own && !draft.problem) { put([draft.title || '', draft.body || '']); st.made = words(); }
    if (first && !draft.problem) {
      st.replaced = null;
      st.made = [draft.title || '', draft.body || ''];
      put(st.made);
      // As the boxes hold it, which may differ in its line ends.
      st.made = words();
      try { const kept = JSON.parse(drafts.get(key()) || 'null'); if (Array.isArray(kept) && kept.length === 2) put(kept.map(String)); } catch { /* none, or not ours */ }
      base.placeholder = draft.defaultBranch || draft.base || '';
    }
    draw();
  }

  function draw() {
    const s = session(), d = st.draft;
    const ready = !!s && bus.connected && !hubDown(s) && !st.busy;
    const problem = d && d.problem;
    $('[data-from]').textContent = d && d.branch ? `From ${d.branch}${d.ahead ? `, ${d.ahead} commit${d.ahead === 1 ? '' : 's'}` : ''}${d.repo ? `, on ${d.repo}` : ''}.` : '';
    const empty = (head, text) => `<div class="empty">${ic('git-pull-request', 's20 muted')}<b>${esc(head)}</b><p>${esc(text)}</p></div>`;
    setHtml($('[data-state]'), !s ? empty(seeded ? 'No such session' : 'Loading…', seeded ? 'It may have been removed.' : '')
      : !pulls.mayOpen(s) || readOnlyLookout(s) ? empty('Opening one needs Full control', 'Pair this phone again with Full control, or open it on your computer.')
        : st.found ? `${empty(`${pulls.short(st.found)} is already open for this branch`, st.found.title || '')}<button class="btn block primary" data-open>Show it</button>`
          : st.error ? `${empty('Could not read the branch', st.error)}<button class="btn block" data-again>Try again</button>`
            : problem ? `${empty('Nothing to open yet', problem)}<button class="btn block" data-again>Look again</button>`
              : !d ? empty(bus.connected ? 'Reading the branch…' : 'Offline', bus.connected ? '' : 'It is read once the hub answers.') : '');
    $('[data-form]').hidden = !d || !!problem || !!st.found || !!st.error || !s;
    for (const el of [title, body, base, $('[data-draft]')]) el.disabled = st.busy === 'create';
    setHtml($('[data-write]'), st.busy === 'write' ? `${spinner()}Writing…` : `${ic('sparkles', 's16')}Write with AI`);
    // Not while the branch is read: what is asked would be about the old one.
    $('[data-write]').disabled = !ready || st.loading;
    $('[data-undo]').hidden = !st.replaced; $('[data-undo]').disabled = !!st.busy;
    $('[data-draft]').setAttribute('aria-checked', String(st.isDraft));
    $('[data-draft] .toggle').classList.toggle('on', st.isDraft);
    const left = Number(d && d.uncommitted) || 0;
    setHtml($('[data-left]'), left ? `<div class="small t-warning says">${left === 1 ? '1 uncommitted file' : `${left} uncommitted files`} will not be included.</div><button class="btn block" data-commit-first>Commit first</button>` : '');
    setHtml($('[data-note]'), st.note ? `<div class="small t-${st.note[0]} says" role="${st.note[0] === 'error' ? 'alert' : 'status'}">${esc(st.note[1])}</div>${st.lost && !st.loading && bus.connected ? '<button class="btn block" data-again>Look again</button>' : ''}` : '');
    setHtml($('[data-create]'), st.busy === 'create' ? `${spinner()}Opening…` : st.isDraft ? 'Open as a draft' : 'Open pull request');
    $('[data-create]').disabled = !ready || st.loading;
  }

  async function write() {
    const asked = words(), branch = st.draft.branch;
    st.busy = 'write'; st.note = null; draw();
    try {
      const r = await pulls.proposal(session(), base.value.trim(), true);
      // Left meanwhile: another visit may have the words by now.
      if (st.gone) return;
      const why = r.modelError || r.problem;
      if (why) st.note = ['error', `The description could not be written: ${why}`];
      else if (r.branch !== branch) st.note = ['error', 'The description could not be written: another branch is checked out.'];
      else if (!same(words(), asked)) st.note = ['muted', 'Your edits were kept, so the AI’s text was not used.'];
      else { put([r.title || '', r.body || '']); st.replaced = asked; keep(); }
    } catch (e) { if (st.gone) return; st.note = ['error', `The description could not be written: ${errText(e)}`]; }
    st.busy = ''; draw();
  }

  async function create() {
    const s = session(), kept = key();
    if (!title.value.trim()) { st.note = ['warning', 'Write a title first.']; draw(); title.focus(); return; }
    st.busy = 'create'; st.note = null; draw();
    try {
      const r = await pulls.create(s, { branch: st.draft.branch, title: title.value.trim(), body: body.value, base: base.value.trim(), draft: st.isDraft });
      const pr = r && r.pullRequest;
      drafts.delete(kept);
      const extra = [r && r.pushError && `New commits were not pushed: ${r.pushError}`, r && r.linkError && `It was not linked to the session: ${r.linkError}`].filter(Boolean).join(' ');
      if (!pr || !pulls.web(pr.url)) { st.note = ['warning', 'The hub opened the pull request but did not say which.']; st.busy = ''; draw(); return; }
      notice(`${r.created === false ? `Pull request ${pulls.short(pr)} was already open for this branch.` : `Opened pull request ${pulls.short(pr)}.`} ${extra}`.trim(), extra ? 'warning' : 'success');
      if (!st.gone) ctx.go(pulls.pageOf(pr, sessionId), true);
      return;
    } catch (e) {
      st.busy = '';
      if (!pulls.lost(e)) {
        st.note = ['error', errText(e)];
        if (st.gone) { notice(`The pull request was not opened: ${errText(e)}`, 'error'); return; }
        // The hub refuses when another branch is checked out by now.
        draw(); read();
        return;
      }
      if (st.gone) { notice('No answer came, so the pull request may have been opened. Look at the branch before you open another.', 'warning'); return; }
      // Until somebody has looked, that is all there is to say.
      st.lost = true; st.tried = bus.connected;
      st.note = ['warning', 'No answer came, so it may have been opened. Looking for it once the hub answers.'];
      draw();
      if (bus.connected) read();
    }
  }

  $('.page').onclick = (e) => {
    const t = e.target.closest('button');
    if (!t) return;
    if (t.hasAttribute('data-write')) write();
    else if (t.hasAttribute('data-undo')) { put(st.replaced); st.replaced = null; keep(); draw(); }
    else if (t.hasAttribute('data-draft')) { st.isDraft = !st.isDraft; draw(); }
    else if (t.hasAttribute('data-create')) create();
    else if (t.hasAttribute('data-again')) read();
    else if (t.hasAttribute('data-open')) ctx.go(pulls.pageOf(st.found, sessionId), true);
    else if (t.hasAttribute('data-commit-first')) {
      openChanges(session(), null, undefined, 'now');
      // Once it is closed the branch may have another commit.
      const timer = setInterval(() => { if (sheetOpen()) return; clearInterval(timer); if (!st.gone) read(); }, 400);
    }
  };
  function update() {
    const s = session();
    if (st.lost && bus.connected && !st.busy && !st.loading && !st.tried) { st.tried = true; read(); return; }
    if (!bus.connected) st.tried = false;
    if (s && !st.asked && bus.connected && pulls.mayOpen(s) && !readOnlyLookout(s)) read(); else draw();
  }
  update();
  return { update, destroy() { st.gone = true; } };
}
