// One pull request (native ui/workspace/pull_request.rs): how it stands, its
// failed checks and their logs, its description, reviews and comments, with
// replies posted as the user. Its text is other people's: it is drawn as
// text, and the files it names open nothing here.
import { bus, can } from '../bus.js';
import { sessions, isLive, canResume, readOnlyLookout, drafts } from '../store.js';
import { esc, ic, errText, spinner, when, copyText } from '../util.js';
import { renderMarkdown } from '../markdown.js';
import { sheet, setHtml, notice } from '../ui.js';
import * as pulls from '../pulls.js';
import * as fin from '../finish.js';
import * as sites from '../sites.js';
import { mergeHtml, mergeClick, reviewHtml, reviewClick, openFiles } from './finish.js';
import { settler } from './tickets.js';

const VERDICT = { approved: ['Approved', 'success'], 'changes-requested': ['Requested changes', 'warning'], commented: ['Commented', 'muted'], dismissed: ['Dismissed', 'muted'] };
/** As its page shows it: without the comments that bots leave in the source. */
function drawn(body) {
  let out = '', at = 0;
  for (;;) {
    const from = body.indexOf('<!--', at), to = from < 0 ? -1 : body.indexOf('-->', from);
    if (to < 0) break;
    out += body.slice(at, from); at = to + 3;
  }
  out += body.slice(at);
  // Whatever a stranger wrote, the rest of the page is still drawn.
  try { return renderMarkdown(out); } catch { return `<p>${esc(out)}</p>`; }
}
const noted = ([tone, words]) => `<div class="small t-${tone} says" role="${tone === 'error' ? 'alert' : 'status'}">${esc(words)}</div>`;
const at = (iso) => { const ms = Date.parse(iso || ''); return ms ? when(ms) : ''; };

export function mount(root, ctx, params) {
  // Drawn once each: the page is, with every change of any session.
  const texts = new Map();
  const text = (raw) => {
    const body = String(raw || '');
    if (!texts.has(body)) texts.set(body, `<div class="prose prtext nofiles nopics">${drawn(body)}</div>`);
    return texts.get(body);
  };
  const url = pulls.web(params.get('u')), sessionId = params.get('s') || '';
  root.innerHTML = `<div class="screen page-screen">
    <div class="pagehead"><button class="ibtn" data-back aria-label="Back">${ic('chevron-left', 's20')}</button><span class="grow"></span>
      <span data-busy></span><button class="ibtn" data-refresh aria-label="Refresh">${ic('refresh-cw', 's18')}</button></div>
    <div class="page scrolly"><div data-head></div><div data-merge></div><div data-about></div><div data-reviews></div><div data-threads></div><div data-say></div>
      <div class="card prcard" data-review data-tk-key="review" hidden><div data-rtop></div>
        <textarea class="input" data-rbody rows="5" maxlength="20000" placeholder="What you think of it" aria-label="Your review"></textarea><div data-runder></div></div></div>
  </div>`;
  const $ = (s) => root.querySelector(s);
  $('[data-back]').onclick = () => ctx.back();
  const nothing = (head, why) => {
    $('.page').innerHTML = `<div class="empty">${ic('git-pull-request', 's20 muted')}<b>${head}</b><p>${why}</p></div>`;
    $('[data-refresh]').hidden = true;
  };
  if (!url) { nothing('No pull request', 'This link names none.'); return {}; }
  const p = pulls.pullOf(url, params.get('p') || '');
  const show = { about: null, resolved: false };
  /** What the hub read, or what the session's row says until then. */
  const now = () => p.details || pulls.linkOf(sessionId, url) || { url };
  /** The session whose own work this is: its agent can be asked about it. */
  const owner = () => {
    const s = sessions.get(sessionId), link = pulls.linkOf(sessionId, url);
    return s && link && link.role !== 'review' && !readOnlyLookout(s) && (isLive(s) || canResume(s)) ? s : null;
  };

  /** Somebody else's, to review: the session that opened it does not. */
  const toReview = () => {
    const link = pulls.linkOf(sessionId, url);
    return (params.get('r') === '1' || (!!link && link.role === 'review')) && !!p.details && !pulls.over(p.details) && sites.mayFinish && can('pr.submitReview');
  };
  const mergeable = () => sites.mayFinish && can('pr.merge') && can('pr.markReady') && fin.offers(p.details);

  // ── parts ───────────────────────────────────────────────────────────────
  function headHtml() {
    const pr = now(), [state, tone] = pulls.stateOf(pr), s = owner();
    const checks = pr.checks || {}, failing = checks.failing || [], hidden = Math.max(0, (checks.failed || 0) - failing.length);
    const branches = [pr.sourceBranch, pr.targetBranch].filter(Boolean).join(' → ');
    const facts = pulls.standing(pr, !!p.error).map(([label, words, t]) => `<div class="kv"><span class="muted">${label}</span><span class="t-${t}">${esc(words)}</span></div>`).join('');
    return `<div class="ptitle"><span class="overline">${esc([pr.provider && pulls.provider(pr), pr.repo].filter(Boolean).join(' · ') || 'Pull request')}</span>
        <h1 class="prtitle">${pr.number ? `<span class="muted">${esc(pulls.short(pr))}</span> ` : ''}${esc(pr.title || (p.loading ? 'Loading…' : 'Pull request'))}</h1>
        <p><span class="badge ${tone}">${state}</span> ${esc([pr.author, branches].filter(Boolean).join(' · '))}</p></div>
      ${p.error ? noted(['error', `Couldn’t read its reviews and checks: ${p.error}`]) : ''}
      ${facts ? `<div class="card prcard">${facts}
        ${failing.length ? `<div class="prchecks">${failing.map((c) => `<button class="mi" data-check="${esc(c.id || c.name)}">${ic('circle-x', 't-error')}<span class="tx">${esc(c.name)}</span>${ic(c.id ? 'chevron-right' : 'external-link', 's14 muted')}</button>`).join('')}</div>` : ''}
        ${hidden && failing.length ? `<div class="muted small">and ${hidden} more</div>` : ''}</div>` : ''}
      ${s && !pulls.over(pr) ? asksHtml(pr) : ''}
      ${can('pr.diff') && p.details ? `<button class="btn block" data-files>${ic('file-text', 's16')}See its changes</button>` : ''}
      <a class="btn block" href="${esc(url)}" target="_blank" rel="noopener noreferrer">${ic('external-link', 's16')}Open in the browser</a>`;
  }
  const asksHtml = (pr) => {
    const asks = [pr.checks && pr.checks.state === 'failing' && '<button class="btn block" data-ask="checks">Ask the agent to fix the checks</button>',
      pr.mergeable === 'conflicts' && '<button class="btn block" data-ask="conflicts">Ask the agent to resolve the conflicts</button>'].filter(Boolean);
    return asks.join('');
  };
  function aboutHtml() {
    const body = String((p.details || {}).body || '').trim();
    if (!body) return '';
    const open = show.about === null ? body.length <= 600 && body.split('\n').length <= 12 : show.about;
    return `<div class="card prcard"><button class="prfold" data-about-toggle aria-expanded="${open}">Description${ic(open ? 'chevron-up' : 'chevron-down', 's16 muted')}</button>${open ? text(body) : ''}</div>`;
  }
  function reviewsHtml() {
    const d = p.details || {}, list = Array.isArray(d.reviews) ? d.reviews : [];
    if (!list.length) return '';
    return `<div class="glabel">Reviews</div><div class="card prcard">${d.reviewsTruncated ? '<div class="muted small">Older reviews are on its page.</div>' : ''}
      ${list.map((r) => { const [words, tone] = VERDICT[r.verdict] || VERDICT.commented; return `<div class="prsaid"><div class="prby"><b>${esc(r.author || 'Someone')}</b><span class="t-${tone}">${words}</span><span class="muted r">${esc(at(r.submittedAt))}</span></div>${String(r.body || '').trim() ? text(r.body) : ''}</div>`; }).join('')}</div>`;
  }
  function threadHtml(t) {
    const busy = p.busy.has(t.id), off = busy || !bus.connected ? ' disabled' : '', note = p.said.get(t.id), begun = drafts.has(pulls.replyDraft(p, t.id));
    return `<div class="card prcard prthread${t.resolved ? ' done' : ''}">
      <div class="prby"><span class="mono small prplace">${esc(pulls.place(t))}</span>${t.outdated ? '<span class="badge warning">Outdated</span>' : ''}${t.resolved ? '<span class="badge success">Resolved</span>' : ''}</div>
      ${(t.comments || []).map((c) => `<div class="prsaid"><div class="prby"><b>${esc(c.author || 'Someone')}</b><span class="muted r">${esc(at(c.createdAt))}</span></div>${text(c.body)}</div>`).join('')}
      ${note ? noted(note) : ''}
      <div class="prdo">${busy ? `<span class="muted small">${spinner()} Posting…</span>` : ''}
        ${owner() && !t.resolved ? `<button class="btn sm quiet" data-hand="${esc(t.id)}">Send to agent</button>` : ''}
        <button class="btn sm" data-reply="${esc(t.id)}"${off}>${begun ? 'Finish reply' : 'Reply'}</button>
        ${t.resolvable ? `<button class="btn sm" data-resolve="${esc(t.id)}" data-to="${!t.resolved}"${off}>${t.resolved ? 'Reopen' : 'Resolve'}</button>` : ''}</div></div>`;
  }
  function threadsHtml() {
    if (!p.threads) return p.threadsError ? noted(['error', `Couldn’t read its comments: ${p.threadsError}`]) : '<div class="muted small">Loading comments…</div>';
    const { list, truncated } = p.threads, open = list.filter(pulls.openThread), done = list.filter((t) => t.resolved);
    const shown = list.filter((t) => show.resolved || !t.resolved);
    return `<div class="prline"><span class="glabel grow">${open.length} unresolved · ${done.length} resolved</span>
        ${done.length ? `<button class="btn sm quiet" data-show-resolved>${show.resolved ? 'Hide resolved' : 'Show resolved'}</button>` : ''}</div>
      ${p.threadsError ? noted(['error', `Couldn’t read its comments again: ${p.threadsError}`]) : ''}
      ${truncated ? '<div class="muted small">Not every comment could be read. The rest are on its page.</div>' : ''}
      ${owner() && open.length ? '<button class="btn block" data-hand-all>Send unresolved to the agent</button>' : ''}
      ${shown.map(threadHtml).join('') || '<div class="muted small">No open review comments.</div>'}`;
  }
  function sayHtml() {
    const busy = p.busy.has('comment'), note = p.said.get('comment');
    return `${note ? noted(note) : ''}<button class="btn block" data-comment${busy || !bus.connected ? ' disabled' : ''}>${busy ? `${spinner()}Posting…` : drafts.has(pulls.commentDraft(p)) ? 'Finish your comment' : 'Add a comment'}</button>`;
  }
  const parts = { head: headHtml, about: aboutHtml, reviews: reviewsHtml, threads: threadsHtml, say: sayHtml, merge: () => (mergeable() ? mergeHtml(p) : '') };
  const settle = settler(root), rbody = $('[data-rbody]'), rkey = fin.reviewDraft(p);
  rbody.oninput = () => { drafts.set(rkey, rbody.value); drawReview(); };
  function drawReview() {
    const shown = toReview(), kept = drafts.get(rkey) || '';
    $('[data-review]').hidden = !shown;
    if (!shown) return;
    if (rbody.value !== kept && (rbody.value.trim() !== kept.trim() || document.activeElement !== rbody)) rbody.value = kept;
    const [top, under] = reviewHtml(p);
    setHtml($('[data-rtop]'), top);
    setHtml($('[data-runder]'), under);
  }
  function draw() {
    for (const [name, html] of Object.entries(parts)) setHtml($(`[data-${name}]`), html());
    drawReview();
    setHtml($('[data-busy]'), p.loading ? spinner() : '');
    settle.after();
  }

  // ── sheets ──────────────────────────────────────────────────────────────
  /** Write `draft` and post it. What is typed is kept until it is there. */
  function write(title, draft, label, send) {
    const offline = 'Not connected to the hub. What you wrote is kept.';
    sheet(`<div class="sh"><h3>${esc(title)}</h3><button class="ibtn" data-close aria-label="Close">${ic('x', 's18')}</button></div>
      <textarea class="input" rows="5" maxlength="20000" placeholder="${esc(label)}" aria-label="${esc(label)}">${esc(drafts.get(draft) || '')}</textarea>
      <div class="muted small">Posted to ${esc(pulls.provider({ provider: p.provider }))} as you.</div>
      <div class="small t-warning says" data-why role="status"></div>
      <button class="btn block primary" data-post>Post</button>`, {
      label: title,
      onClose: draw,
      bind(el, close) {
        const box = el.querySelector('textarea');
        box.oninput = () => drafts.set(draft, box.value);
        el.querySelector('[data-post]').onclick = () => {
          const body = box.value.trim();
          if (!body) { box.focus(); return; }
          if (!bus.connected) { el.querySelector('[data-why]').textContent = offline; return; }
          close(); send(body);
        };
        box.focus();
      },
    });
  }
  function openCheck(check) {
    if (!check.id) { const to = pulls.web(check.url); if (to) window.open(to, '_blank', 'noopener,noreferrer'); return; }
    let lines = [], from = 0, earlier = false, busy = true, error = '', step = '', up = true;
    const body = () => (busy && !lines.length ? '<div class="empty"><p>Reading its log…</p></div>' : `
      ${step ? `<div class="muted small">Failed in ${esc(step)}</div>` : ''}${error ? noted(['error', error]) : ''}
      ${lines.length || !error ? `<pre class="log prlog" data-lines>${esc(lines.join('\n')) || '<span class="dim2">The log is empty.</span>'}</pre>` : ''}
      ${earlier ? `<button class="btn block" data-earlier${busy ? ' disabled' : ''}>${busy ? 'Reading…' : 'Earlier lines'}</button>` : ''}`);
    sheet(`<div class="sh"><h3 class="small">${esc(check.name)}</h3><button class="ibtn" data-close aria-label="Close">${ic('x', 's18')}</button></div>
      <div class="prlogbox" data-body>${body()}</div>
      ${pulls.web(check.url) ? `<a class="btn block" href="${esc(pulls.web(check.url))}" target="_blank" rel="noopener noreferrer">${ic('external-link', 's16')}Open the run</a>` : ''}`, {
      label: check.name, cls: 'tall',
      onClose() { up = false; },
      async bind(el) {
        const box = el.querySelector('[data-body]');
        const drawLog = () => { if (!up) return; box.innerHTML = body(); const b = box.querySelector('[data-earlier]'); if (b) b.onclick = () => read(from); };
        const read = async (before) => {
          busy = true; error = ''; drawLog();
          try {
            const r = await pulls.checkLog(p, check, before);
            lines = [...String(r.text || '').split('\n'), ...lines]; from = r.from; earlier = r.earlier === true; step = r.failedStep || '';
          } catch (e) { error = `Couldn’t read its log: ${errText(e)}`; }
          busy = false; drawLog();
          if (!before && up) { const pre = box.querySelector('[data-lines]'); if (pre) pre.scrollTop = pre.scrollHeight; }
        };
        read();
      },
    });
  }
  const hand = (words) => { pulls.handOver(sessionId, words); ctx.go('#/s/' + encodeURIComponent(sessionId)); };

  // ── taps ────────────────────────────────────────────────────────────────
  $('[data-refresh]').onclick = () => pulls.load(p);
  $('.page').onclick = (e) => {
    const t = e.target.closest('button');
    if (!t) return;
    if (t.closest('[data-merge]')) { mergeClick(p, t); return; }
    if (t.closest('[data-review]')) { reviewClick(p, t); return; }
    const thread = (id) => ((p.threads || {}).list || []).find((x) => x.id === id);
    if (t.dataset.check) { const check = ((now().checks || {}).failing || []).find((c) => (c.id || c.name) === t.dataset.check); if (check) openCheck(check); }
    else if (t.hasAttribute('data-files')) openFiles(p);
    else if (t.hasAttribute('data-about-toggle')) { show.about = t.getAttribute('aria-expanded') !== 'true'; draw(); }
    else if (t.hasAttribute('data-show-resolved')) { show.resolved = !show.resolved; draw(); }
    else if (t.dataset.ask) hand(t.dataset.ask === 'checks' ? pulls.fixChecks(now()) : pulls.resolveConflicts(now()));
    else if (t.hasAttribute('data-hand-all')) hand(pulls.brief(now(), p.threads.list.filter(pulls.openThread)));
    else if (t.dataset.hand && thread(t.dataset.hand)) hand(pulls.brief(now(), [thread(t.dataset.hand)]));
    else if (t.dataset.reply && thread(t.dataset.reply)) { const id = t.dataset.reply; write(`Reply on ${pulls.place(thread(id))}`, pulls.replyDraft(p, id), 'Reply', (body) => pulls.reply(p, id, body)); }
    else if (t.dataset.resolve) pulls.resolve(p, t.dataset.resolve, t.dataset.to === 'true');
    else if (t.hasAttribute('data-copy-code')) copyText(t.closest('.codeblock').querySelector('code').textContent).then((ok) => notice(ok ? 'Copied' : 'Copy failed'));
    else if (t.hasAttribute('data-comment')) write('Comment on the pull request', pulls.commentDraft(p), 'Comment', (body) => pulls.comment(p, body));
  };

  let row = '', stale = true, refused = false;
  function update() {
    // What this pairing may do is known once the hub has said it.
    if (refused || (bus.connected && !pulls.mayRead())) {
      if (!refused) { refused = true; p.redraw = () => {}; nothing('Pull requests need Full control', 'Pair this phone again with Full control, or see it on your computer.'); }
      return;
    }
    // The hub's own watch says that it moved on, or the connection is back.
    const link = pulls.linkOf(sessionId, url), key = link ? pulls.standingKey(link) : '';
    if (key !== row) { if (row) stale = true; row = key; }
    if (!bus.connected) stale = true;
    if (stale && bus.connected) { stale = false; pulls.load(p); } else draw();
  }
  p.redraw = draw;
  update();
  return { update, destroy() { settle.stop(); if (p.redraw === draw) p.redraw = () => {}; } };
}
