// The open pull requests that wait for the user's review, and their own
// (native ui/workspace/pr_inbox.rs). Read when it is opened or refreshed.
import { bus, call, can } from '../bus.js';
import { sessions } from '../store.js';
import { esc, ic, errText, spinner, when } from '../util.js';
import { setHtml } from '../ui.js';
import * as pulls from '../pulls.js';

const READ_MS = 65000, MAX_FOLDERS = 100;
let last = null;   // the last answer, shown while it is read again

export function mount(root, ctx) {
  root.innerHTML = `<div class="screen page-screen">
    <div class="pagehead"><button class="ibtn" data-back aria-label="Back">${ic('chevron-left', 's20')}</button><span class="grow"></span>
      <span data-busy></span><button class="ibtn" data-refresh aria-label="Refresh">${ic('refresh-cw', 's18')}</button></div>
    <div class="page scrolly"><div class="ptitle"><span class="overline">Workspace</span><h1>Pull requests</h1><p>Open ones in your projects.</p></div><div data-state></div></div>
  </div>`;
  const $ = (s) => root.querySelector(s);
  let error = '', reads = 0, busy = false, asked = false, gone = false;
  async function read() {
    const mine = ++reads;
    busy = true; asked = true; error = '';
    draw();
    // The hub adds the projects of its own settings.
    const folders = [...new Set([...sessions.values()].filter((s) => !s.hub && s.cwd).map((s) => s.projectCwd || s.cwd))].slice(0, MAX_FOLDERS);
    let got = null, why = '';
    try { got = await call('pr.inbox', { projects: folders }, READ_MS); } catch (e) { why = errText(e); }
    if (gone || mine !== reads) return;
    if (got) last = got;
    error = why; busy = false;
    draw();
  }
  const row = (pr, r) => {
    const [state, tone] = pulls.stateOf(pr), stand = pulls.standing(pr).filter(([, , t]) => t === 'error' || t === 'warning').map(([, words]) => words);
    const at = Date.parse(pr.createdAt || '');
    return `<button class="gi" data-pr="${esc(pulls.pageOf(pr, '', r))}"><span class="tx">${esc(pr.title || pulls.short(pr))}<span class="s">${esc([`${pr.repo || ''} ${pulls.short(pr)}`.trim(), r ? pr.author : '', at ? when(at) : ''].filter(Boolean).join(' · '))}</span>
      ${stand.length ? `<span class="s t-warning">${esc(stand.join(' · '))}</span>` : ''}</span>${pr.state === 'draft' ? `<span class="badge ${tone}">${state}</span>` : ''}<span class="v">${ic('chevron-right', 's14')}</span></button>`;
  };
  const list = (title, rows, r, none) => `<div class="glabel">${title}</div>${rows.length ? `<div class="group">${rows.map((pr) => row(pr, r)).join('')}</div>` : `<div class="muted small">${none}</div>`}`;
  function draw() {
    const off = bus.connected && (!can('pr.inbox') || !pulls.mayRead()), of = (key) => ((last && last[key]) || []).filter((pr) => pr && pulls.web(pr.url));
    // What could not be read is not called empty.
    const all = (last && last.sources) || [], unread = all.filter((s) => s.error || s.problem).length;
    const none = (words) => (!unread ? words : unread === all.length ? 'Not known: nothing could be read.' : 'None in the projects that could be read.');
    const problems = ((last && last.sources) || []).flatMap((s) => [s.error && `${s.name}: ${s.error}`, s.problem && `${s.name}: ${s.problem}`, s.truncated && `${s.name} has more than are listed.`]).filter(Boolean);
    setHtml($('[data-busy]'), busy ? spinner() : '');
    $('[data-refresh]').hidden = off;
    setHtml($('[data-state]'), off ? `<div class="empty">${ic('git-pull-request', 's20 muted')}<b>Pull requests need Full control</b><p>Pair this phone again with Full control, or see them on your computer.</p></div>`
      : `${error ? `<div class="small t-error says" role="alert">Couldn’t read them: ${esc(error)}</div>` : ''}
        ${last && !all.length ? '<div class="muted small">None of your projects has a remote on a pull request provider.</div>' : !last ? (error ? '' : `<div class="muted small">${bus.connected ? 'Asking your providers…' : 'Offline'}</div>`) : `
        ${list('Waiting for your review', of('review'), true, none('Nothing waits for you.'))}${list('Yours', of('mine'), false, none('None open.'))}
        ${problems.map((x) => `<div class="small t-warning says">${esc(x)}</div>`).join('')}`}`);
  }
  $('[data-back]').onclick = () => ctx.back();
  $('[data-refresh]').onclick = () => read();
  $('.page').onclick = (e) => { const t = e.target.closest('[data-pr]'); if (t) ctx.go(t.dataset.pr); };
  function update() { if (!asked && bus.connected && can('pr.inbox') && bus.scope.methods.length) read(); else draw(); }
  update();
  return { update, destroy() { gone = true; } };
}
