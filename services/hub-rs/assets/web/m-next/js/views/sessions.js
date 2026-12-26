// Sessions: native's sidebar as the phone's home screen. What is listed, where
// and in which words is the hub's (sidebar.js); this draws it. What differs
// from the sidebar is touch: a row's hover buttons sit behind a swipe, and its
// right-click menu opens on a long press.
import { bus, can, reconnectNow, offlineLabel, awayText } from '../bus.js';
import {
  peers, usage, loadUsage, proposals, cleanupOffer, cleanupUndo, runCleanup, snoozeCleanup, undoCleanup,
  lookoutRow, canOpenLookout, openLookout, canTriage, doneRoot, seesJobs,
} from '../store.js';
import {
  sidebar, rowOf, shownList, triageShown, clearChildren, ageLabel, untilLabel, laterTag, DONE_PAGE, DONE_MORE,
  tidyOffer, tidyUndo, runTidy, dismissTidy, undoTidy, movedText,
} from '../sidebar.js';
import { projectList, sameDir } from '../projects.js';
import * as tickets from '../tickets.js';
import { archiveSession } from '../actions.js';
import { esc, ic, mark, spinner, brand, basename, resetsIn } from '../util.js';
import { notice, patchRows, setHtml } from '../ui.js';
import { pushOk, permission, ensurePush } from '../push.js';
import { nodesHtml, bindNodes } from './nodes.js';
import { openSessionMenu } from './sessionmenu.js';

// Kept while the app is open, like a sidebar left as it was.
let query = '';
let host = '';      // '' every machine, 'local', or a linked one's name
let folder = '';    // "Show only this project"
const opened = new Set();   // Later and Done, once unfolded
let doneShown = DONE_PAGE;
let leftAt = 0;   // how far down the list was, for the way back from a chat
const DAY_MS = 86400000;
const plural = (n, one) => `${n} ${one}${n === 1 ? '' : 's'}`;

/** The hub's cleanup prompt, or the Undo that follows a cleanup. */
function cleanupHtml() {
  if (cleanupUndo) {
    return `<div class="card banner">${ic('circle-check', 's16 t-success')}<div class="tx"><span>Hid ${plural(cleanupUndo.ids.length, 'ended session')}</span></div><button class="btn sm" data-undo-cleanup>${ic('undo', 's14')}Undo</button></div>`;
  }
  const offer = cleanupOffer();
  if (!offer || !bus.connected) return '';
  return `<div class="card banner cleanup">${ic('info', 's16 t-accent')}<div class="tx"><span>${plural(offer.ended, 'ended session')} on your sidebar</span>` +
    `<span class="acts-inline"><button class="btn sm" data-cleanup="all">${ic('eye-off', 's14')}Hide all ended</button><button class="btn sm" data-cleanup="old">${ic('calendar', 's14')}Hide ended older than a day</button><button class="btn sm" data-snooze>${ic('x', 's14')}Not now</button></span></div></div>`;
}
/** The first tidy's one-time offer, or the Undo after it. */
function firstTidyHtml() {
  if (tidyUndo) {
    return `<div class="card banner" data-first-tidy-undo>${ic('circle-check', 's16 t-success')}<div class="tx"><span>${esc(movedText(tidyUndo.ids.length, tidyUndo.skipped))}</span></div><button class="btn sm" data-undo-tidy>${ic('undo', 's14')}Undo</button></div>`;
  }
  const roots = tidyOffer();
  if (!roots) return '';
  return `<div class="card banner" data-first-tidy>${ic('info', 's16 t-accent')}<div class="tx"><span>${roots.length} sessions have been idle for more than a week. Move them to Done?</span>` +
    `<span class="acts-inline"><button class="btn sm" data-tidy>${ic('check', 's14')}Move to Done</button><button class="btn sm" data-tidy-not-now>${ic('x', 's14')}Not now</button></span></div></div>`;
}

// ── filters ───────────────────────────────────────────────────────────────
/** "All hosts · This machine · <machine>…", once the hub links to another. */
function hostFilterHtml() {
  const hosts = (sidebar && sidebar.hosts) || [];
  if (!hosts.length && !host) return '';
  const options = [['', 'All hosts'], ['local', 'This machine'], ...hosts.map((h) => [h.name, h.reachable ? h.name : `${h.name} · unreachable`])];
  return `<div class="segrow" data-hosts><div class="seg" role="radiogroup" aria-label="Machine">${options.map(([v, label]) =>
    `<button role="radio" aria-checked="${host === v}" class="${host === v ? 'on' : ''}" data-host="${esc(v)}">${esc(label)}</button>`).join('')}</div></div>`;
}
/** The filtered project: its mark, its name, a new session in it, and All. */
function projectFilterHtml() {
  if (!folder) return '';
  const p = projectList().find((x) => sameDir(x.path, folder)) || { name: basename(folder) || folder, tag: '', tint: '' };
  const tag = p.tag ? `<span class="ptag sm" style="color:${p.tint};background:color-mix(in srgb, ${p.tint} 22%, transparent)">${esc(p.tag)}</span>` : ic('folder', 's16 muted');
  return `<div class="pfilter" data-project-filter>${tag}<b>${esc(p.name)}</b>` +
    `<button class="ibtn" data-new-in="${esc(folder)}" aria-label="New session in this project"${can('launch.spawn') && bus.connected ? '' : ' disabled'}>${ic('plus', 's18')}</button><button class="btn sm" data-all-projects>All</button></div>`;
}

// ── rows ──────────────────────────────────────────────────────────────────
const badge = (provider, model) =>
  `${mark(provider, 's12')}<span class="${provider === 'claude' ? 't-clay' : 'mdl'}">${esc(model || 'Provider default')}</span>`;
// On the wrapper: a swipe moves the row through its own style.
const depthOf = (depth) => `style="--d:${Math.min(depth, 6)}"`;
/** `r` is one of `shownList`'s rows. */
function sessionRow(r, now) {
  const { id, row, depth, lineage } = r, root = depth === 0, triage = triageShown();
  const off = !bus.connected, gone = !!row.host && row.tone === 'disabled';
  const [word, tone] = off ? ['Offline', 'muted'] : [row.status, row.tone];
  const when = !triage || !root ? '' : 'until' in lineage ? untilLabel(lineage.until, now) : ageLabel(lineage.at, now);
  const tag = triage ? (root && row.by ? `by ${row.by}` : '') : row.later ? laterTag(row.later.until, now) : row.done ? 'Done' : '';
  // The sidebar's hover buttons, in its order.
  const acts = [];
  if (row.clearChildren && can('sidebar.clear')) acts.push(`<button class="clear" data-clear="${esc(JSON.stringify(row.clearChildren))}">${ic('eye-off', 's18')}Clear finished</button>`);
  if (root && row.menu.includes('done') && canTriage(row.root, 'sessionTriage.done')) acts.push(`<button class="tdone" data-tdone="${esc(row.root)}">${ic('circle-check', 's18')}Done</button>`);
  if (row.clear) { if (can('sidebar.clear')) acts.push(`<button class="clear" data-clear="${esc(JSON.stringify([row.clear]))}">${ic('eye-off', 's18')}Clear</button>`); }
  else if (row.menu.includes('archive') && can('sessionArchive.set')) acts.push(`<button class="arch" data-archive="${esc(id)}">${ic('inbox', 's18')}Archive</button>`);
  const said = [row.title, word, row.why, tag].filter(Boolean).join(', ');
  return `<div class="rowwrap" data-swipe data-id="${esc(id)}" ${depthOf(depth)}>
    <div class="acts${acts.length > 1 ? ' many' : ''}">${off ? '' : acts.join('')}</div>
    <button class="row${gone ? ' gone' : ''}" data-open="${esc(id)}" aria-haspopup="menu" aria-label="${esc(said)}">
      <span class="l1"><span class="title">${esc(row.title)}</span>${when ? `<span class="when">${esc(when)}</span>` : ''}${row.working && !off ? spinner() : ''}${row.asks ? '<span class="dot t-warning"></span>' : ''}</span>
      <span class="l2">${badge(row.provider, row.model)}${row.host ? `<span class="host${gone ? ' off' : ''}">${ic('globe', 's12')}${esc(row.host)}</span>` : ''}${row.job ? `<span class="job">${ic('calendar', 's12')}Job</span>` : ''}` +
      `<span class="sep">·</span>${ic('folder', 's12')}<span class="pj">${esc(row.project)}</span>${row.coldAt && row.coldAt <= now ? `<span class="cold" title="Prompt cache expired">${ic('snowflake', 's12')}</span>` : ''}${tag ? `<span class="tag">${esc(tag)}</span>` : ''}` +
      `${row.midTurn && !off ? '' : `<span class="st t-${tone}">${esc(word)}${row.note ? ` · ${esc(row.note)}` : ''}</span>`}</span>
    </button>
  </div>`;
}
function subagentRow(c, parent, depth) {
  const off = !bus.connected, [word, tone] = off ? ['Offline', 'muted'] : [c.status, c.tone];
  return `<div class="rowwrap" data-swipe data-id="${esc(parent)}/${esc(c.id)}" ${depthOf(depth)}>
    <div class="acts">${c.clear && !off && can('sidebar.clear') ? `<button class="clear" data-clear="${esc(JSON.stringify([c.clear]))}">${ic('eye-off', 's18')}Clear</button>` : ''}</div>
    <button class="row child" data-child-open="${esc(parent)}" data-agent="${esc(c.id)}" aria-label="${esc(c.title)}, ${esc(word)}">
      <span class="l1"><span class="title">${esc(c.title)}</span>${c.working && !off ? spinner() : ''}</span>
      <span class="l2">${badge(c.provider, c.model)}${c.working && !off ? '' : `<span class="st t-${tone}">${esc(word)}</span>`}</span>
    </button>
  </div>`;
}
/** The assistant's row: the Triage view, unfiltered. A tap opens its chat, or
 *  starts it where this token may. */
function lookoutHtml() {
  const row = triageShown() && !host && !folder ? lookoutRow() : null;
  const q = query.toLowerCase();
  if (!row || (q && !'lookout'.includes(q) && !row.name.toLowerCase().includes(q))) return '';
  const own = (sidebar && sidebar.assistant) || {};
  const starting = row.state === 'starting';
  const inner = `${starting ? spinner() : `<span class="ldot ${row.state}"></span>`}<span class="tx"><b>${esc(row.name)}</b><span${row.state === 'needsYou' ? ' class="t-warning"' : ''}>${esc(row.text)}</span></span>` +
    `${bus.connected && own.working ? spinner() : bus.connected && own.unseen ? '<span class="dot t-success"></span>' : ''}`;
  return row.id || (!starting && canOpenLookout())
    ? `<button class="lookout" data-lookout="${esc(row.id)}" aria-label="${esc(row.name)}, ${esc(row.text)}">${inner}</button>`
    : `<div class="lookout off" aria-label="${esc(row.name)}, ${esc(row.text)}">${inner}</div>`;
}
function emptyHtml(filtered) {
  const [what, why] = !bus.connected ? [offlineLabel(), awayText() ? '' : 'Sessions appear here once the hub answers.']
    : !sidebar || sidebar.loading ? ['Loading sessions…', 'Checking your workspace for sessions.']
    : filtered ? ['No matching sessions', 'Try another search or clear the filters.']
    : ['No sessions yet', 'Start a new session to begin.'];
  return `<div class="empty"><b>${esc(what)}</b><p>${esc(why)}</p>${filtered ? '<button class="btn sm" data-clear-filters>Clear filters</button>' : ''}</div>`;
}
/** One block per row. */
function listBlocks(now = Date.now()) {
  const shown = shownList({ query, host, folder, open: opened, done: doneShown });
  const parts = [
    `<div class="listhead"><span class="overline">Sessions</span><span class="overline" data-count>${shown.filtered ? `${shown.listed} / ${shown.total}` : shown.listed}</span></div>`,
    hostFilterHtml(), projectFilterHtml(), lookoutHtml(), firstTidyHtml(),
  ];
  if (!shown.sections.length) parts.push(emptyHtml(shown.filtered));
  for (const sec of shown.sections) {
    const words = `${esc(sec.label)}<span class="n">${sec.count}</span>`;
    parts.push(sec.collapsed === null
      ? `<div class="secthead${sec.id === 'needsYou' ? ' needs' : ''}" data-section="${sec.id}"><span class="overline">${words}</span></div>`
      : `<button class="secthead fold" data-fold="${sec.id}" aria-expanded="${!sec.collapsed}"><span class="overline">${ic(sec.collapsed ? 'chevron-right' : 'chevron-down', 's12')}${words}</span></button>`);
    for (const r of sec.rows) {
      parts.push(sessionRow(r, now));
      for (const c of r.row.subagents || []) parts.push(subagentRow(c, r.id, r.depth + 1));
    }
    if (sec.more) parts.push(`<button class="more" data-more-done>Show more · ${sec.more}</button>`);
  }
  return parts;
}

// ── usage meters (native usage.rs `accounts`) ────────────────────────────
const WINDOWS = [['five_hour', '5h'], ['seven_day', 'Week'], ['monthly', 'Month']];
function accounts(report) {
  const out = [];
  const now = Math.floor(Date.now() / 1000);
  for (const p of (report && report.providers) || []) {
    for (const a of p.accounts || []) {
      if (a.source === 'transcript' || a.label === 'unattributed') continue;
      const windows = [];
      for (const [key, label] of WINDOWS) {
        const w = a.windows && a.windows[key];
        if (!w || (w.used_percent && w.used_percent.state === 'unavailable')) continue;
        const resets = w.resets_at > 0 ? w.resets_at : null;
        if (w.is_current === false || (resets && resets <= now)) continue;
        const pct = w.used_percent && w.used_percent.state === 'ok' && resets ? w.used_percent.value : null;
        if (typeof pct !== 'number' || !Number.isFinite(pct) || pct < 0 || pct > 100) continue;
        const pace = w.pace && w.pace.known === true ? w.pace : null;
        windows.push({ label, pct, resets, expected: pace && typeof pace.expectedPct === 'number' ? pace.expectedPct : null });
      }
      const failure = a.failure && a.failure.detail;
      let unmeasured = null;
      if (!windows.length) {
        const states = WINDOWS.map(([k]) => a.windows && a.windows[k] && a.windows[k].used_percent).filter(Boolean);
        if (!failure && states.every((w) => w.state === 'unavailable')) continue;
        const reauth = (a.failure && a.failure.kind === 'needs_reauth');
        unmeasured = reauth ? 'Sign in again' : failure ? 'Refresh failed' : 'No reading yet';
      }
      const name = { claude: 'Claude', codex: 'Codex', copilot: 'Copilot' }[p.provider] || p.provider;
      const title = a.is_default || !a.label || a.label === 'default' ? name : `${name} · ${a.label}`;
      out.push({ provider: p.provider, title, windows, unmeasured, stale: a.fresh === false });
    }
  }
  return out;
}
/** One line per measured account with its shortest window, then who has
 *  to sign in again (on the computer: this page cannot). */
function usageHtml() {
  const list = accounts(usage);
  const rows = list.filter((a) => a.windows.length).map((a) => {
    const w = a.windows[0];
    const tone = w.pct >= 90 ? 'error' : w.pct >= 70 ? 'warning' : 'success';
    return `<div class="u">
      <span class="nm">${mark(a.provider)}<span class="${a.provider === 'claude' ? 't-clay' : ''}">${esc(a.title)}</span></span>
      <span class="muted" title="Resets in ${esc(resetsIn(w.resets))}">${esc(w.label)}</span>
        <span class="meter"><i style="width:${w.pct}%;background:var(--wks-${tone})"></i>${w.expected != null ? `<b style="left:${Math.min(100, w.expected)}%"></b>` : ''}</span>
        <span class="t-${tone} pct">${Math.round(w.pct)}%</span>
    </div>`;
  }).concat(list.filter((a) => a.unmeasured === 'Sign in again').map((a) =>
    `<div class="u muted">${ic('user-round', 's14 t-accent')}Sign in to ${esc(a.title)}</div>`));
  return rows.length ? `<div class="card usage" aria-label="Usage">${rows.join('')}</div>` : '';
}

/** The same row across updates: a session's (or subagent's), a section that
 *  folds, the Lookout's. Anything else is redrawn whole when it changes. */
const rowKey = ({ dataset: d }) => (d.id ? 'row ' + d.id : d.fold ? 'fold ' + d.fold : d.lookout !== undefined ? 'lookout' : '');

function hubName() {
  const h = location.hostname;
  return /^[\d.]+$|^\[|^localhost$/.test(h) ? h : h.split('.')[0];
}

export function mount(root, ctx) {
  root.innerHTML = `<div class="screen sessions">
    <header class="top">${brand}
      <button class="hubline" data-hub></button>
      <span class="grow"></span>
      <button class="ibtn" data-go="#/projects" aria-label="Projects">${ic('folder', 's18')}</button>
      <button class="ibtn" data-go="#/history" aria-label="History">${ic('book-open', 's18')}</button>
      <button class="ibtn" data-go="#/jobs" aria-label="Jobs" data-jobs>${ic('calendar', 's18')}</button>
      <button class="ibtn" data-go="#/settings" aria-label="Settings">${ic('settings', 's18')}</button>
    </header>
    <label class="search">${ic('search', 's18')}<input type="search" placeholder="Search sessions…" aria-label="Search sessions" autocomplete="off" enterkeyhint="search"></label>
    <button class="tk-banner" data-go="#/tickets" data-tickets hidden></button>
    <div class="note row away" data-away hidden></div>
    <div class="list scrolly" data-list></div>
    <div class="fade-b"></div>
    <button class="fab" data-go="#/new">${ic('plus', 's18')}New session</button>
  </div>`;
  const $ = (sel) => root.querySelector(sel);
  const input = $('input');
  input.value = query;
  input.oninput = () => { query = input.value.trim(); update(); };
  const show = (dir) => { folder = dir; query = input.value = ''; update(); list.scrollTop = 0; };
  for (const b of root.querySelectorAll('[data-go]')) b.onclick = () => ctx.go(b.dataset.go);
  $('[data-away]').onclick = (e) => { if (e.target.closest('[data-retry]')) { reconnectNow(); notice('Trying again…'); } };
  $('[data-hub]').onclick = () => { if (!bus.connected) { reconnectNow(); notice('Reconnecting…'); } else ctx.go('#/settings'); };
  const list = $('[data-list]');
  let openSwipe = null;
  /** Say how an action ended: its error, or `done`. */
  const say = (err, what, done = '', tone = '') => { if (err) notice(`Could not ${what}: ${err}`, 'error'); else if (done) notice(done, tone); };
  const failed = (e) => String((e && e.message) || e);

  list.addEventListener('click', async (e) => {
    const t = e.target.closest('button');
    if (!t) return;
    const d = t.dataset;
    if (openSwipe && !t.closest('.acts')) {
      const was = openSwipe; closeSwipe();
      if (t.closest('.rowwrap') === was) return;
    }
    if (d.open) ctx.go('#/s/' + encodeURIComponent(d.open));
    else if (d.childOpen) ctx.go(`#/s/${encodeURIComponent(d.childOpen)}/a/${encodeURIComponent(d.agent)}`);
    else if (d.archive) { closeSwipe(); say(await archiveSession(d.archive, true), 'archive the session', 'Archived — find it in History'); }
    else if (d.clear) { closeSwipe(); say(await clearChildren(JSON.parse(d.clear)), 'clear it'); }
    else if (d.tdone) { closeSwipe(); say(await doneRoot(d.tdone), 'mark the session done', 'Done — it comes back when it needs you'); }
    else if (d.push) { notice(await ensurePush(false) || 'Notifications on'); update(); }
    else if (d.cleanup) {
      try { if (!(await runCleanup(d.cleanup === 'old' ? DAY_MS : 0)).length) notice('Nothing to hide'); } catch (err) { say(failed(err), 'clean up'); }
    } else if (d.snooze !== undefined) await snoozeCleanup().catch((err) => say(failed(err), 'snooze'));
    else if (d.undoCleanup !== undefined) {
      try { const n = await undoCleanup(); if (n) notice(`Restored ${plural(n, 'session')}`, 'success'); } catch (err) { say(failed(err), 'undo'); }
    } else if (d.tidy !== undefined) {
      const roots = tidyOffer(), r = roots && await runTidy(roots);
      if (r) say(r.err, 'move the sessions to Done', r.applied.length ? '' : movedText(0, r.skipped));
    } else if (d.tidyNotNow !== undefined) say(await dismissTidy(), 'dismiss it');
    else if (d.undoTidy !== undefined) say(await undoTidy(), 'bring the sessions back');
    else if (d.host !== undefined) { host = d.host; update(); }
    else if (d.newIn) ctx.go('#/new?cwd=' + encodeURIComponent(d.newIn));
    else if (d.allProjects !== undefined) { folder = ''; update(); }
    else if (d.clearFilters !== undefined) { host = ''; show(''); }
    else if (d.lookout) ctx.go('#/s/' + encodeURIComponent(d.lookout));
    else if (d.lookout !== undefined) {
      const r = await openLookout();
      if (r.err) say(r.err, 'start it'); else if (r.id && root.isConnected) ctx.go('#/s/' + encodeURIComponent(r.id));
    } else if (d.fold) { if (!opened.delete(d.fold)) opened.add(d.fold); if (d.fold === 'done') doneShown = DONE_PAGE; update(); }
    else if (d.moreDone !== undefined) { doneShown += DONE_MORE; update(); }
  });
  bindNodes(list);

  // ── long press → the session's menu ─────────────────────────────────────
  let press = null;
  const endPress = () => { if (press) clearTimeout(press.timer); press = null; };
  function menuFor(wrap) {
    endPress();
    if (drag && drag.active) return;
    drag = null;
    if (!rowOf(wrap.dataset.id)) return;   // a subagent has none, as on native
    closeSwipe();
    swallowClick(wrap, 700);
    openSessionMenu(wrap.dataset.id, { go: ctx.go, filter: show });
  }
  list.addEventListener('pointerdown', (e) => {
    endPress();
    const wrap = e.isPrimary !== false && e.button !== 2 && e.target.closest('[data-swipe]');
    if (!wrap || e.target.closest('.acts')) return;
    press = { x: e.clientX, y: e.clientY, timer: setTimeout(() => menuFor(wrap), 480) };
  });
  list.addEventListener('pointermove', (e) => { if (press && Math.hypot(e.clientX - press.x, e.clientY - press.y) > 9) endPress(); });
  for (const type of ['pointerup', 'pointercancel']) list.addEventListener(type, endPress);
  list.addEventListener('scroll', endPress, { passive: true });
  // A mouse, a keyboard's menu key, and Android's own long press.
  list.addEventListener('contextmenu', (e) => {
    const wrap = e.target.closest('[data-swipe]');
    if (!wrap) return;
    e.preventDefault();
    if (document.querySelector('#overlay .sheet')) return;
    menuFor(wrap);
  });

  // ── swipe → the sidebar's hover buttons ─────────────────────────────────
  function closeSwipe() {
    if (!openSwipe) return;
    const row = openSwipe.querySelector('.row');
    row.style.transform = '';
    openSwipe.classList.remove('open');
    openSwipe = null;
  }
  let drag = null;
  /** Swallow the click that ends a drag or a long press. It comes at once or,
   *  from a finger, not at all: then the next tap on the row is meant. */
  function swallowClick(wrap, ms) {
    const swallow = (ev) => { ev.stopPropagation(); ev.preventDefault(); };
    wrap.addEventListener('click', swallow, { capture: true, once: true });
    setTimeout(() => wrap.removeEventListener('click', swallow, { capture: true }), ms);
  }
  list.addEventListener('pointerdown', (e) => {
    const wrap = e.target.closest('[data-swipe]');
    if (!wrap || e.target.closest('.acts')) return;
    drag = { wrap, x: e.clientX, y: e.clientY, dx: 0, active: false, width: wrap.querySelector('.acts').offsetWidth };
  });
  list.addEventListener('pointermove', (e) => {
    if (!drag) return;
    const dx = e.clientX - drag.x, dy = e.clientY - drag.y;
    if (!drag.active) {
      if (Math.abs(dx) < 10 || Math.abs(dx) < Math.abs(dy) * 1.2 || !drag.width) { if (Math.abs(dy) > 12) drag = null; return; }
      drag.active = true;
      if (openSwipe && openSwipe !== drag.wrap) closeSwipe();
      drag.wrap.classList.add('dragging');
    }
    const base = drag.wrap.classList.contains('open') ? -drag.width : 0;
    drag.dx = Math.max(-drag.width - 24, Math.min(0, base + dx));
    drag.wrap.querySelector('.row').style.transform = `translateX(${drag.dx}px)`;
  });
  const end = () => {
    if (!drag) return;
    const d = drag; drag = null;
    if (!d.active) return;
    d.wrap.classList.remove('dragging');
    const row = d.wrap.querySelector('.row');
    if (d.dx < -d.width / 2) { row.style.transform = `translateX(${-d.width}px)`; d.wrap.classList.add('open'); openSwipe = d.wrap; }
    else { row.style.transform = ''; d.wrap.classList.remove('open'); if (openSwipe === d.wrap) openSwipe = null; }
    swallowClick(d.wrap, 50);
  };
  list.addEventListener('pointerup', end);
  list.addEventListener('pointercancel', end);

  function update() {
    // header
    const hub = $('[data-hub]');
    const n = peers.length;
    setHtml(hub, bus.connected
      ? `<span class="dot t-success"></span>${esc(hubName())}${n ? `<span class="faint">· +${n} peer${n === 1 ? '' : 's'}</span>` : ''}`
      : `<span class="dot t-warning"></span><span class="t-warning">${offlineLabel()}</span>`);
    const why = awayText(), away = $('[data-away]');
    away.hidden = !why;
    if (why) setHtml(away, `${ic('wifi-off', 's16 muted')}<div class="grow"><div class="nb">${esc(why)}</div></div><button class="btn sm" data-retry>Try again</button>`);
    const jb = $('[data-jobs]');
    jb.hidden = !seesJobs();
    jb.classList.toggle('pip', proposals().length > 0);

    const tk = $('[data-tickets]'), waits = tickets.waiting();
    tk.hidden = !waits;
    if (waits) setHtml(tk, `${ic('ticket', 's16 t-warning')}<span>${waits} ticket change${waits === 1 ? '' : 's'} wait${waits === 1 ? 's' : ''} for ${tickets.mayDecide() ? 'you' : 'a decision'}</span>${ic('chevron-right', 's14 muted')}`);

    // A machine unlinked since, or a project left behind, filters nothing.
    if (host && host !== 'local' && sidebar && !sidebar.hosts.some((h) => h.name === host)) host = '';
    const parts = [nodesHtml(), cleanupHtml()];
    if (pushOk && permission() === 'default' && bus.connected) {
      parts.push(`<div class="card banner">${ic('bell', 's18 t-accent')}<div class="tx"><b>Get a notification when an agent needs you</b><span>Approvals and questions reach this phone even when the app is closed.</span></div><button class="btn sm primary" data-push="1">Turn on</button></div>`);
    }
    parts.push(...listBlocks(), usageHtml());
    patchRows(list, parts.filter(Boolean), rowKey);
    // A row being swiped can have gone, or have other actions now.
    if (drag && !drag.wrap.isConnected) drag = null;
    if (openSwipe && !openSwipe.isConnected) openSwipe = null;
    if (openSwipe && !drag) {
      const width = openSwipe.querySelector('.acts').offsetWidth;
      if (width) openSwipe.querySelector('.row').style.transform = `translateX(${-width}px)`;
      else closeSwipe();
    }
  }
  loadUsage();
  const usageTimer = setInterval(() => { if (document.visibilityState === 'visible') loadUsage(); }, 60000);
  // Clock-driven state (cache going cold, elapsed) redraws on a slow tick.
  const tick = setInterval(() => { if (document.visibilityState === 'visible' && !drag) update(); }, 15000);
  update();
  // Back from a chat finds the list where it was left.
  list.scrollTop = leftAt;
  return { update, destroy() { endPress(); leftAt = list.scrollTop; clearInterval(usageTimer); clearInterval(tick); } };
}

