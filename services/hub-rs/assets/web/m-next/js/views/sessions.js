// Sessions: native's sidebar as the phone's home screen. Rows nest children
// (sessions this one started, and provider subagents) by depth; the filter
// adds the phone's one difference — "Needs you" — since a phone is opened
// because a push said something needs you.
import { bus, can, reconnectNow, offlineLabel } from '../bus.js';
import {
  sessions, archiveReady, isArchived, status, isWorking, isPaused, needsYou, titleOf, projectOf, modelOf, providerOf,
  hubOf, hubDown, peers, coldCache, childrenOf, childActive, childStatus, isCleared, clearChild,
  parentOf, lineageFilter, createdAt,
  keptSupported, canResume, usage, loadUsage, proposals, seeded,
  cleanupOffer, cleanupUndo, runCleanup, snoozeCleanup, undoCleanup,
  triageView, triageSections, lookoutRow, lookoutSession, ageLabel, untilLabel, canTriage, isPinned,
  pinRoot, unpinRoot, doneRoot, restoreRoot, laterRoot, laterPresets, laterOf, lookoutNote,
  firstTidyOffer, runFirstTidy, dismissFirstTidy, undoFirstTidy, tidyUndo, movedText,
} from '../store.js';
import * as tickets from '../tickets.js';
import { archiveSession } from '../actions.js';
import { esc, ic, mark, spinner, brand, modelName, resetsIn } from '../util.js';
import { notice, pick, patchRows, setHtml } from '../ui.js';
import { pushOk, permission, ensurePush } from '../push.js';
import { nodesHtml, bindNodes } from './nodes.js';

const FILTERS = [
  { id: 'all', label: 'All' },
  { id: 'needs', label: 'Needs you' },
  { id: 'working', label: 'Working' },
  { id: 'paused', label: 'Paused' },
];
let filter = 'all';
let query = '';
let leftAt = 0;   // how far down the list was, for the way back from a chat
const DAY_MS = 86400000;

/** The hub's cleanup prompt, or the Undo that follows a cleanup. */
function cleanupHtml() {
  if (cleanupUndo) {
    const n = cleanupUndo.ids.length;
    return `<div class="card banner">${ic('inbox', 's18 t-accent')}<div class="tx"><b>Hid ${n} ended session${n === 1 ? '' : 's'}</b><span>They are still in History.</span></div><button class="btn sm" data-undo-cleanup>Undo</button></div>`;
  }
  const offer = cleanupOffer();
  if (!offer || !bus.connected) return '';
  const n = offer.ended;
  return `<div class="card banner cleanup">${ic('inbox', 's18 t-accent')}<div class="tx"><b>${n} ended session${n === 1 ? '' : 's'} on your sidebar</b><span>Hidden sessions stay in History.</span>` +
    `<span class="acts-inline"><button class="btn sm primary" data-cleanup="all">Hide all ended</button><button class="btn sm" data-cleanup="old">Hide ended older than a day</button><button class="btn sm" data-snooze>Not now</button></span></div></div>`;
}

const pausedNow = (s) => (keptSupported ? isPaused(s) : canResume(s));
function matches(s) {
  if (filter === 'needs') return needsYou(s);
  if (filter === 'working') return isWorking(s);
  if (filter === 'paused') return pausedNow(s);
  return true;
}
function matchesQuery(s) {
  if (!query) return true;
  const q = query.toLowerCase();
  return [titleOf(s), s.cwd, modelOf(s), hubOf(s), providerOf(s)].some((v) => String(v || '').toLowerCase().includes(q));
}
const childMatches = (c, flt = filter) => {
  if (flt === 'needs') return /approval|question|waiting/.test(c.status || '');
  if (flt === 'working') return childActive(c) && !/approval|question|waiting/.test(c.status || '');
  if (flt === 'paused') return false;
  return true;
};

/** Parent-first tree, as native's session_tree: missing/filtered parents
 *  become roots (the filter keeps ancestors, so that is only a parent that is
 *  archived or gone); children newest made first; a visited set keeps
 *  malformed cycles visible. */
function tree(list, flt = filter) {
  const ids = new Map(list.map((s) => [s.sessionId, s]));
  const kids = new Map(), roots = [];
  for (const s of list) {
    const p = parentOf(s);
    if (p && p !== s.sessionId && ids.has(p)) { if (!kids.has(p)) kids.set(p, []); kids.get(p).push(s); }
    else roots.push(s);
  }
  // Stable: equal or unknown times keep the list's order.
  for (const list of kids.values()) list.sort((a, b) => createdAt(b) - createdAt(a));
  const out = [], seen = new Set();
  const visit = (s, depth) => {
    if (seen.has(s.sessionId)) return;
    seen.add(s.sessionId);
    out.push({ s, depth });
    for (const c of childrenOf(s)) {
      const active = childActive(c);
      if (!active && isCleared(s.sessionId, c.id)) continue;
      if (!childMatches(c, flt) && !(flt === 'all')) continue;
      out.push({ child: c, parent: s, depth: depth + 1 });
    }
    for (const k of kids.get(s.sessionId) || []) visit(k, depth + 1);
  };
  for (const r of roots) visit(r, 0);
  for (const s of list) visit(s, 0);
  return out;
}

/** `extra` (the Triage view only): `when`, line 1's time, `acts`, the
 *  swipe actions in place of Archive, and `note`, a muted third line (why
 *  the Lookout put the lineage here). Without it the row is the Status
 *  view's, unchanged. */
function sessionRow(s, depth, extra) {
  const st = status(s);
  const cold = coldCache(s);
  const lead = isWorking(s) ? spinner() : st.tone === 'warning' ? '<span class="dot t-warning"></span>' : '';
  const model = modelName(modelOf(s));
  const clay = providerOf(s) === 'claude';
  const peer = hubOf(s) ? `<span class="peer${hubDown(s) ? ' off' : ''}">${ic('server', 's12')}${esc(hubOf(s))}</span>` : '';
  const proj = projectOf(s) && depth === 0 ? `<span class="sep">·</span>${ic('folder', 's12')}<span class="pj">${esc(projectOf(s))}</span>` : '';
  const archive = can('sessionArchive.set') ? `<button class="arch" data-archive="${esc(s.sessionId)}">${ic('inbox', 's18')}Archive</button>` : '';
  const acts = extra && extra.acts ? extra.acts + archive : archive;
  const when = extra && extra.when ? `<span class="when">${esc(extra.when)}</span>` : '';
  return `<div class="rowwrap" data-swipe data-id="${esc(s.sessionId)}">
    <div class="acts${extra && extra.acts ? ' many' : ''}">${acts}</div>
    <button class="row d${Math.min(depth, 3)}" data-open="${esc(s.sessionId)}" aria-label="${esc(titleOf(s))}, ${esc(st.label)}">
      <span class="l1"><span class="title">${esc(titleOf(s))}</span>${cold ? `<span class="cold">${ic('snowflake', 's12')}cold</span>` : ''}${lead}${when}</span>
      <span class="l2">${mark(providerOf(s))}<span class="${clay ? 't-clay' : 'mdl'}">${esc(model || (clay ? 'Claude' : providerOf(s)))}</span>${proj}${peer}
        <span class="st t-${st.tone}">${esc(st.label)}</span></span>${extra && extra.note ? `<span class="l3" data-lookout-note>${esc(extra.note)}</span>` : ''}
    </button>
  </div>`;
}
function childRow(c, parent, depth) {
  const st = childStatus(c);
  const active = childActive(c);
  const name = c.description || c.type || 'Subagent';
  return `<div class="rowwrap" data-swipe data-id="${esc(parent.sessionId)}/${esc(c.id)}">
    <div class="acts">${!active ? `<button class="clear" data-clear="${esc(parent.sessionId)}" data-child="${esc(c.id)}">${ic('eye-off', 's18')}Clear</button>` : ''}</div>
    <button class="row child d${Math.min(depth, 3)}" data-child-open="${esc(parent.sessionId)}" data-agent="${esc(c.id)}" aria-label="${esc(name)}, ${esc(st.label)}">
      <span class="l1"><span class="title">${esc(name)}</span>${st.label === 'Working' ? spinner() : st.tone === 'warning' ? '<span class="dot t-warning"></span>' : ''}</span>
      <span class="l2">${ic('bot', 's12')}<span>${esc(c.type || 'Subagent')}</span>${c.model ? `<span class="sep">·</span><span>${esc(modelName(c.model))}</span>` : ''}
        <span class="st t-${st.tone}">${esc(st.label)}</span></span>
    </button>
  </div>`;
}

// ── Triage view (native navigation.rs triage_sections) ───────────────────
// Sections by the user's own marks and the agents' state; a lineage stays
// together under its root, and every mark is the root's. Later and Done
// start collapsed; Done lists ten, then 25 more at a time.
const DONE_PAGE = 10, DONE_MORE = 25;
const opened = new Set();
let doneShown = DONE_PAGE;

/** A local root's swipe actions: Pin/Unpin, Later, Done/Back. */
function triageActs(rootId, mark) {
  const id = esc(rootId);
  const out = [];
  if (isPinned(rootId) ? canTriage(rootId, 'sessionTriage.unpin') : canTriage(rootId, 'sessionTriage.pin')) {
    out.push(isPinned(rootId)
      ? `<button class="tpin" data-unpin="${id}">${ic('pin', 's18')}Unpin</button>`
      : `<button class="tpin" data-pin="${id}">${ic('pin', 's18')}Pin</button>`);
  }
  if (canTriage(rootId, 'sessionTriage.later')) out.push(`<button class="tlater" data-tlater="${id}">${ic('clock', 's18')}Later</button>`);
  if (mark && (mark.kind === 'done' || mark.kind === 'later')) {
    if (canTriage(rootId, 'sessionTriage.restore')) out.push(`<button class="tdone" data-trestore="${id}">${ic('rotate-ccw', 's18')}Back</button>`);
  } else if (canTriage(rootId, 'sessionTriage.done')) {
    out.push(`<button class="tdone" data-tdone="${id}">${ic('check', 's18')}Done</button>`);
  }
  return out.join('');
}
/** The Lookout row: the hub's summary of the fleet, at the top of the list.
 *  It opens the Lookout's chat; while there is none it only informs (a
 *  phone does not start one). */
function lookoutHtml() {
  const row = lookoutRow();
  if (!row) return '';
  const q = query ? query.toLowerCase() : '';
  if (q && !'lookout'.includes(q) && !row.name.toLowerCase().includes(q)) return '';
  const inner = `<span class="ldot ${row.state}"></span><span class="tx"><b>${esc(row.name)}</b><span>${esc(row.text)}</span></span>`;
  return row.id
    ? `<button class="lookout" data-lookout="${esc(row.id)}" aria-label="${esc(row.name)}, ${esc(row.text)}">${inner}${ic('chevron-right', 's16 muted')}</button>`
    : `<div class="lookout off" aria-label="${esc(row.name)}, ${esc(row.text)}">${inner}</div>`;
}
/** The first tidy's one-time offer, or the Undo after it, below the
 *  Lookout row. `list` is every listed session (whatever the search). */
function firstTidyHtml(list, now) {
  if (tidyUndo) {
    return `<div class="card banner" data-first-tidy-undo>${ic('check', 's18 t-accent')}<div class="tx"><b>${esc(movedText(tidyUndo.ids.length, tidyUndo.skipped))}</b></div><button class="btn sm" data-undo-tidy>Undo</button></div>`;
  }
  const roots = firstTidyOffer(list, now);
  if (!roots) return '';
  return `<div class="card banner" data-first-tidy>${ic('inbox', 's18 t-accent')}<div class="tx"><b>${roots.length} sessions have been idle for more than a week. Move them to Done?</b>` +
    `<span class="acts-inline"><button class="btn sm primary" data-tidy>Move to Done</button><button class="btn sm" data-tidy-not-now>Not now</button></span></div></div>`;
}
/** The Triage view's list, one block per row: `list` is every visible session. */
function triageBlocks(list, now = Date.now()) {
  const own = lookoutSession();
  const mine = list.filter((s) => s.sessionId !== own);
  const shown = lineageFilter(mine, matchesQuery);
  const sections = triageSections(shown, now);
  const parts = [lookoutHtml(), firstTidyHtml(mine, now)];
  if (!sections.length) {
    const msg = query ? ['No matching sessions', 'Try a different search.'] : ['No sessions yet', 'Start an agent with the button below.'];
    parts.push(`<div class="empty">${ic('inbox', 's20 muted')}<b>${esc(msg[0])}</b><p>${esc(msg[1])}</p></div>`);
    return parts;
  }
  for (const sec of sections) {
    const fold = sec.id === 'later' || sec.id === 'done';
    const open = !fold || opened.has(sec.id);
    const n = sec.lineages.length;
    parts.push(fold
      ? `<button class="secthead fold" data-fold="${sec.id}" aria-expanded="${open}"><span class="overline">${ic(open ? 'chevron-down' : 'chevron-right', 's12')}${esc(sec.label)}</span><span class="overline">${n}</span></button>`
      : `<div class="secthead" data-section="${sec.id}"><span class="overline">${esc(sec.label)}</span><span class="overline">${n}</span></div>`);
    if (!open) continue;
    const lineages = sec.id === 'done' ? sec.lineages.slice(0, doneShown) : sec.lineages;
    for (const lin of lineages) {
      const rootId = lin.root;
      const local = canTriage(rootId, 'sessionTriage.get');
      const when = sec.id === 'later' ? untilLabel(lin.mark.until, now) : ageLabel(lin.resurfaced, now);
      for (const r of tree(lin.rows.map((x) => x.s), 'all')) {
        if (r.child) { parts.push(childRow(r.child, r.parent, r.depth)); continue; }
        const isRoot = r.s.sessionId === rootId;
        parts.push(sessionRow(r.s, r.depth, isRoot ? { when, acts: local ? triageActs(rootId, lin.mark) : '', note: lookoutNote(rootId, now) } : undefined));
      }
    }
    if (sec.id === 'done' && sec.lineages.length > doneShown) {
      parts.push(`<button class="more" data-more-done>Show ${Math.min(DONE_MORE, sec.lineages.length - doneShown)} more</button>`);
    }
  }
  return parts;
}

/** Do later's choices for `root`, then send the one picked. */
export async function chooseLater(root) {
  const now = Date.now();
  const cur = laterOf(root, now);
  const options = laterPresets(now).map((p) => ({ value: p.id, label: p.label, detail: p.until ? untilLabel(p.until, now) : '' }));
  if (cur && canTriage(root, 'sessionTriage.restore')) options.push({ value: 'back', label: 'Bring back', detail: 'Now ' + untilLabel(cur.until, now) });
  const v = await pick('Do later', options);
  if (!v) return;
  const preset = laterPresets(Date.now()).find((p) => p.id === v);
  const err = v === 'back' ? await restoreRoot(root) : preset ? await laterRoot(root, preset.until) : 'that time has passed';
  notice(err ? 'Could not set the session aside: ' + err : v === 'back' ? 'Brought back' : `Later · ${untilLabel(preset.until)}`, err ? 'error' : '');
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
function usageHtml() {
  const list = accounts(usage);
  if (!list.length) return '';
  const rows = list.map((a) => {
    const w = a.windows[0];
    const tone = w ? (w.pct >= 90 ? 'error' : w.pct >= 70 ? 'warning' : 'success') : '';
    return `<div class="u">
      <span class="nm">${mark(a.provider)}<span class="${a.provider === 'claude' ? 't-clay' : ''}">${esc(a.title)}</span></span>
      ${w ? `<span class="muted" title="Resets in ${esc(resetsIn(w.resets))}">${esc(w.label)}</span>
        <span class="meter"><i style="width:${w.pct}%;background:var(--wks-${tone})"></i>${w.expected != null ? `<b style="left:${Math.min(100, w.expected)}%"></b>` : ''}</span>
        <span class="t-${tone} pct">${Math.round(w.pct)}%</span>`
        : `<span class="${a.unmeasured === 'No reading yet' ? 'muted' : 't-error'}">${esc(a.unmeasured)}</span>`}
    </div>`;
  }).join('');
  return `<div class="card usage" aria-label="Usage">${rows}</div>`;
}

/** The same row across updates: a session's (or subagent's), a section that
 *  folds, the Lookout's. Anything else is redrawn whole when it changes. */
const rowKey = ({ dataset: d }) => (d.id ? 'row ' + d.id : d.fold ? 'fold ' + d.fold : d.lookout ? 'lookout' : '');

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
    <div class="segrow"><div class="seg" role="tablist" aria-label="Filter sessions"></div></div>
    <button class="tk-banner" data-go="#/tickets" data-tickets hidden></button>
    <div class="list scrolly" data-list></div>
    <div class="fade-b"></div>
    <button class="fab" data-go="#/new">${ic('plus', 's18')}New agent</button>
  </div>`;
  const $ = (sel) => root.querySelector(sel);
  const input = $('input');
  input.value = query;
  input.oninput = () => { query = input.value.trim(); update(); };
  for (const b of root.querySelectorAll('[data-go]')) b.onclick = () => ctx.go(b.dataset.go);
  $('[data-hub]').onclick = () => { if (!bus.connected) { reconnectNow(); notice('Reconnecting…'); } else ctx.go('#/settings'); };
  const list = $('[data-list]');
  let openSwipe = null;

  list.addEventListener('click', async (e) => {
    const t = e.target.closest('button');
    if (!t) return;
    if (openSwipe && !t.closest('.acts')) {
      const was = openSwipe; closeSwipe();
      if (t.closest('.rowwrap') === was) return;
    }
    if (t.dataset.open) ctx.go('#/s/' + encodeURIComponent(t.dataset.open));
    else if (t.dataset.childOpen) ctx.go(`#/s/${encodeURIComponent(t.dataset.childOpen)}/a/${encodeURIComponent(t.dataset.agent)}`);
    else if (t.dataset.archive) {
      closeSwipe();
      const err = await archiveSession(t.dataset.archive, true);
      notice(err ? 'Archive failed: ' + err : 'Archived — find it in History', err ? 'error' : '');
    } else if (t.dataset.clear) { closeSwipe(); clearChild(t.dataset.clear, t.dataset.child); }
    else if (t.dataset.push) { notice(await ensurePush(false) || 'Notifications on'); update(); }
    else if (t.dataset.cleanup) {
      try {
        const hidden = await runCleanup(t.dataset.cleanup === 'old' ? DAY_MS : 0);
        notice(hidden.length ? `Hid ${hidden.length} ended session${hidden.length === 1 ? '' : 's'} — find them in History` : 'Nothing to hide');
      } catch (err) { notice('Cleanup failed: ' + (err && err.message || err), 'error'); }
    } else if (t.dataset.snooze !== undefined) {
      try { await snoozeCleanup(); } catch (err) { notice('Could not snooze: ' + (err && err.message || err), 'error'); }
    } else if (t.dataset.undoCleanup !== undefined) {
      try { const n = await undoCleanup(); if (n) notice(`Restored ${n} session${n === 1 ? '' : 's'}`, 'success'); } catch (err) { notice('Undo failed: ' + (err && err.message || err), 'error'); }
    }
    else if (t.dataset.tidy !== undefined) {
      const own = lookoutSession();
      const roots = firstTidyOffer([...sessions.values()].filter((s) => !isArchived(s.sessionId) && s.sessionId !== own));
      if (roots) {
        const r = await runFirstTidy(roots);
        if (r.err) notice('Could not move the sessions to Done: ' + r.err, 'error');
        else if (!r.applied.length) notice(movedText(0, r.skipped));
      }
    } else if (t.dataset.tidyNotNow !== undefined) dismissFirstTidy();
    else if (t.dataset.undoTidy !== undefined) {
      const err = await undoFirstTidy();
      if (err) notice('Could not bring the sessions back: ' + err, 'error');
    }
    else if (t.dataset.filter) { filter = t.dataset.filter; update(); }
    else if (t.dataset.lookout) ctx.go('#/s/' + encodeURIComponent(t.dataset.lookout));
    else if (t.dataset.fold) { if (!opened.delete(t.dataset.fold)) opened.add(t.dataset.fold); if (t.dataset.fold === 'done') doneShown = DONE_PAGE; update(); }
    else if (t.dataset.moreDone !== undefined) { doneShown += DONE_MORE; update(); }
    else if (t.dataset.pin || t.dataset.unpin || t.dataset.tdone || t.dataset.trestore) {
      closeSwipe();
      const [what, id, run] = t.dataset.pin ? ['pin the session', t.dataset.pin, pinRoot]
        : t.dataset.unpin ? ['unpin the session', t.dataset.unpin, unpinRoot]
        : t.dataset.tdone ? ['mark the session done', t.dataset.tdone, doneRoot]
        : ['bring the session back', t.dataset.trestore, restoreRoot];
      const err = await run(id);
      if (err) notice(`Could not ${what}: ${err}`, 'error');
      else if (t.dataset.tdone) notice('Done — it comes back when it needs you');
    } else if (t.dataset.tlater) { closeSwipe(); chooseLater(t.dataset.tlater); }
  });
  root.querySelector('.seg').addEventListener('click', (e) => {
    const b = e.target.closest('[data-filter]');
    if (b) { filter = b.dataset.filter; update(); list.scrollTop = 0; }
  });
  bindNodes(list);

  // ── swipe → Clear / Archive (native's row hover actions by name) ──────
  function closeSwipe() {
    if (!openSwipe) return;
    const row = openSwipe.querySelector('.row');
    row.style.transform = '';
    openSwipe.classList.remove('open');
    openSwipe = null;
  }
  let drag = null;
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
    // Swallow the click that ends a drag. It comes at once or, from a finger,
    // not at all: then the next tap on the row is meant.
    const swallow = (ev) => { ev.stopPropagation(); ev.preventDefault(); };
    d.wrap.addEventListener('click', swallow, { capture: true, once: true });
    setTimeout(() => d.wrap.removeEventListener('click', swallow, { capture: true }), 50);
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
    const jb = $('[data-jobs]');
    jb.hidden = !can('jobs.list');
    jb.classList.toggle('pip', proposals().length > 0);

    const tk = $('[data-tickets]'), waits = tickets.waiting();
    tk.hidden = !waits;
    if (waits) setHtml(tk, `${ic('ticket', 's16 t-warning')}<span>${waits} ticket change${waits === 1 ? '' : 's'} wait${waits === 1 ? 's' : ''} for ${tickets.mayDecide() ? 'you' : 'a decision'}</span>${ic('chevron-right', 's14 muted')}`);

    const all = [...sessions.values()].filter((s) => !isArchived(s.sessionId));
    const counts = {
      all: all.length,
      needs: all.filter(needsYou).length,
      working: all.filter(isWorking).length,
      paused: all.filter(pausedNow).length,
    };
    setHtml(root.querySelector('.seg'), FILTERS.map((f) =>
      `<button role="tab" aria-selected="${filter === f.id}" class="${filter === f.id ? 'on' : ''}" data-filter="${f.id}">` +
      `${f.id === 'needs' && counts.needs ? '<span class="dot t-warning"></span>' : ''}${esc(f.label)} <span class="n">${counts[f.id]}</span></button>`).join(''));

    const tri = triageView();
    root.querySelector('.segrow').hidden = tri;
    // By lineage, as native: a worker that matches brings its manager as
    // context, and a matching manager keeps its workers under it.
    const shown = tri ? [] : lineageFilter(lineageFilter(all, matches), matchesQuery);
    const rows = tri ? [] : tree(shown);
    const parts = [nodesHtml()];
    parts.push(cleanupHtml());
    if (pushOk && permission() === 'default' && bus.connected) {
      parts.push(`<div class="card banner">${ic('bell', 's18 t-accent')}<div class="tx"><b>Get a notification when an agent needs you</b><span>Approvals and questions reach this phone even when the app is closed.</span></div><button class="btn sm primary" data-push>Turn on</button></div>`);
    }
    if (!archiveReady && sessions.size) {
      parts.push(`<div class="empty">${spinner()}<p>Loading sessions…</p></div>`);
    } else if (tri) {
      parts.push(...triageBlocks(all));
    } else if (!rows.length) {
      const msg = !bus.connected && !seeded ? ['Connecting to your workspace', 'Sessions appear here once the hub answers.']
        : query ? ['No matching sessions', 'Try a different search.']
        : filter === 'needs' ? ['Nothing needs you', 'Approvals and questions show up here, and as notifications.']
        : filter === 'working' ? ['Nothing is working', 'Agents that are mid-turn show up here.']
        : filter === 'paused' ? ['No paused sessions', keptSupported ? 'Sessions still open when their app closed, or idle for a while, show up here.' : 'Stopped sessions you can pick back up show up here.']
        : ['No sessions yet', 'Start an agent with the button below.'];
      parts.push(`<div class="empty">${ic(filter === 'needs' ? 'circle-check' : 'inbox', 's20 muted')}<b>${esc(msg[0])}</b><p>${esc(msg[1])}</p></div>`);
    } else {
      parts.push(`<div class="secthead"><span class="overline">${filter === 'all' ? 'Sessions' : esc(FILTERS.find((f) => f.id === filter).label)}</span><span class="overline">${shown.length}</span></div>`);
      parts.push(...rows.map((r) => (r.child ? childRow(r.child, r.parent, r.depth) : sessionRow(r.s, r.depth))));
    }
    parts.push(usageHtml());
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
  return { update, destroy() { leftAt = list.scrollTop; clearInterval(usageTimer); clearInterval(tick); } };
}

