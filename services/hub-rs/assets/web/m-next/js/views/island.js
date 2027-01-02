// The title island, expanded: the phone's session menu (native island.rs
// reveal + features.rs Session details). Also the sheets it opens: model,
// effort and access pickers, "Continue with…" / "Start fresh from a
// summary" (native handoff.rs), Changes and a file's diff.
import { loadTickets } from '../tickets.js';
import { call, can, isOperator, linkFor, machineName } from '../bus.js';
import {
  sessions, status, isLive, isWorking, siteAsk, canResume, titleOf, modelOf, effortOf, providerOf, permissionOf, accessOf, context, gaugeTone,
  costOf, turnsOf, runningTasks, tasksOf, childrenOf, childStatus, isArchived, hubDown, online, readOnlyLookout, readOnlyLine, qualify, hubOf, drafts,
  refreshConversation, refresh,
} from '../store.js';
import { esc, ic, mark, fmtTokens, fmtUSD, fmtElapsed, modelName, errText, providerName } from '../util.js';
import * as act from '../actions.js';
import { notice, ask, pick, sheet, closeSheet, overlayOpened, overlayClosed } from '../ui.js';
import { openTasks } from './tasks.js';
import { filePatch, changeWords, noteOf, duringNote } from '../changes.js';
import { menuGroups, runItem } from './sessionmenu.js';
import { isNew, column, WORDS, statusText, readStatus, workOf, mayWork, isAt } from '../work.js';
import { workSheet, remoteBar } from './commit.js';
import * as pulls from '../pulls.js';

/** What the session's menu in the list offers and this one does not have in
 *  its own words. */
const FROM_LIST = (item, words) => words.group === 1 || ['rename', 'new-here', 'copy-id'].includes(item);

const PR_STATE = { open: 'open', draft: 'draft', merged: 'merged', closed: 'closed' };
/** What a pull request is in now: its state, and its checks while it is open. */
function prText(pr) {
  const c = pr.checks || {};
  const checks = { failing: 'checks failing', pending: c.truncated ? '' : 'checks running', passing: 'checks passed', stopped: 'checks unfinished' }[c.state] || '';
  const over = pr.state === 'merged' || pr.state === 'closed';
  const review = { approved: 'approved', 'changes-requested': 'changes requested' }[pr.reviewDecision];
  return [PR_STATE[pr.state], ...(over ? [] : [checks, review, pr.mergeable === 'conflicts' && 'conflicts'])].filter(Boolean).join(', ');
}
/** The session's pull requests: the one the hub watches, then others that were
 *  attached to it. Each opens here, or on the web where this phone may not
 *  read it. */
export function prRows(s) {
  const web = (u) => (/^https?:\/\//i.test(String(u || '')) ? String(u) : '');
  const same = (u) => web(u).toLowerCase().replace(/\/+$/, '');
  const pr = s.pullRequest && web(s.pullRequest.url) ? s.pullRequest : null;
  const rows = pr ? [{ url: pr.url, provider: pr.provider, name: `Pull request${pr.number ? ` ${['azure-devops', 'gitlab'].includes(pr.provider) ? '!' : '#'}${pr.number}` : ''}`, text: prText(pr), title: pr.title, bad: pr.state !== 'merged' && pr.state !== 'closed' && !!pr.checks && pr.checks.state === 'failing' }] : [];
  for (const r of Array.isArray(s.references) ? s.references : []) {
    if (!r || r.kind !== 'pullRequest' || !web(r.url) || rows.some((x) => same(x.url) === same(r.url))) continue;
    const n = (/(\d+)$/.exec(String(r.key || '')) || /\/(\d+)\/?$/.exec(r.url) || [])[1];
    rows.push({ url: r.url, name: `Pull request${n ? ` #${n}` : ''}`, text: '', title: r.title });
  }
  const here = pulls.mayRead();
  return rows.slice(0, 5).map((r) => {
    const text = `${ic('git-pull-request', r.bad ? 't-error' : '')}<span class="tx">${esc([r.name, r.text].filter(Boolean).join(', '))}${r.title ? `<span class="s">${esc(r.title)}</span>` : ''}</span><span class="v">${ic(here ? 'chevron-right' : 'external-link', 's14')}</span>`;
    return here ? `<button class="mi" data-pr="${esc(pulls.pageOf(r, s.sessionId))}">${text}</button>` : `<a class="mi" href="${esc(r.url)}" target="_blank" rel="noopener noreferrer" data-pr>${text}</a>`;
  }).join('');
}
const prRead = new Map();   // session id -> when its pull request was last asked for
/** Have the hub look at the pull request now, not at its next round; the
 *  session's row then says what it found. Only Full control may ask. */
function readPr(s) {
  const pr = s.pullRequest;
  if (!pr || !pr.url || !online(s) || !can('pr.get', s) || Date.now() - (prRead.get(s.sessionId) || 0) < 60000) return;
  prRead.set(s.sessionId, Date.now());
  call(qualify(s.sessionId, 'pr.get'), { url: pr.url }, 30000).catch(() => { /* the row keeps what was known */ });
}

const overlay = () => document.getElementById('overlay');

export function openMenu(s, { go }) {
  closeSheet();
  const id = s.sessionId;
  const root = overlay();
  const render = () => {
    const cur = sessions.get(id) || s;
    const st = status(cur);
    const c = context(cur);
    // A linked machine's assistant is only read here: no controls.
    const ro = readOnlyLookout(cur);
    const live = isLive(cur), working = isWorking(cur), op = isOperator(cur) && !hubDown(cur) && !ro;
    const turns = turnsOf(cur);
    const userTurns = turns.filter((t) => t.role === 'user').length;
    const first = turns.find((t) => t.timestamp);
    const last = [...turns].reverse().find((t) => t.timestamp);
    const tasks = tasksOf(cur), kids = childrenOf(cur);
    const model = modelName(modelOf(cur)) || 'Provider default';
    const provider = providerOf(cur);
    const handoffOk = act.canHandOff(cur);
    const cost = costOf(cur);
    return `<div class="scrim" data-x></div>
    <div class="islandx" role="dialog" aria-modal="true" aria-label="Session menu">
      <div class="ixh"><span class="dot t-${working && !siteAsk(cur) ? 'busy' : st.tone}"></span><span class="tt">${esc(titleOf(cur))}</span>
        <span class="badge ${st.tone === 'muted' ? 'neutral' : st.tone}">${esc(st.label)}</span><button class="ibtn sm" data-x aria-label="Close">${ic('x', 's18')}</button></div>
      <div class="ctx">
        <div class="cl muted"><span>Context · ${esc(model)}</span><span class="r">${c ? `<b>${Math.round(c.pct)}%</b>${c.tokens && c.window ? ` · ${esc(fmtTokens(c.tokens))} / ${esc(fmtTokens(c.window))}` : ''}` : 'unknown'}</span></div>
        <div class="ctxbar">${c ? `<i style="width:${Math.min(100, c.pct)}%;background:var(--wks-${gaugeTone(c.pct)})"></i>` : ''}</div>
        <div class="path muted">${ic('folder', 's12')}<span class="mono">${esc(cur.cwd || '—')}</span>${cur.hub ? `<span class="faint">·</span>${ic('server', 's12')}${esc(machineName(cur.hub))}` : ''}</div>
      </div>
      <div class="stats"><div><div class="k">Cost</div><div class="v">${cost.usd != null ? esc(fmtUSD(cost.usd)) + (cost.unpriced ? ' + unpriced' : '') : cost.unpriced ? 'Unpriced' : '—'}</div></div>
        <div><div class="k">Turns</div><div class="v">${userTurns || '—'}</div></div>
        <div><div class="k">Time</div><div class="v">${first && last && last.timestamp > first.timestamp ? esc(fmtElapsed(last.timestamp - first.timestamp).replace(/ \d+s$/, '')) : '—'}</div></div></div>
      <div class="qa">
        <button data-tasks${tasks.length ? '' : ' disabled'}>${ic('square-terminal', 's18')}${runningTasks(cur) ? `${runningTasks(cur)} running` : `${tasks.length} task${tasks.length === 1 ? '' : 's'}`}</button>
        <button data-children${kids.length ? '' : ' disabled'}>${ic('bot', 's18')}${kids.length} child${kids.length === 1 ? '' : 'ren'}</button>
        <button data-changes>${ic('file-diff', 's18')}Changes</button>
        ${working && !ro && can('sessions.signal', cur) ? `<button data-interrupt>${ic('square', 's18')}Interrupt</button>` : `<button data-copy-path>${ic('copy', 's18')}Copy path</button>`}
      </div>
      ${prRows(cur) && `<div class="group menu">${prRows(cur)}</div>`}
      <div class="group menu">
        ${(live || canResume(cur)) && op ? `<button class="mi" data-model-pick>${ic('sparkles')}Model<span class="v">${esc(model)} ${ic('chevron-right', 's14')}</span></button>` : ''}
        ${(live || canResume(cur)) && op && act.effortsFor(provider).length ? `<button class="mi" data-effort>${ic('zap')}Effort<span class="v">${esc(act.effortLabel(effortOf(cur)) || 'Default')} ${ic('chevron-right', 's14')}</span></button>` : ''}
        ${live && op ? `<button class="mi" data-access>${ic('shield-check')}Access<span class="v">${esc(act.accessLabel(accessOf(cur), provider))} ${ic('chevron-right', 's14')}</span></button>` : ''}
        ${handoffOk ? `<button class="mi" data-handoff>${ic('reply')}Continue with another agent…<span class="v">${ic('chevron-right', 's14')}</span></button>
          ${act.sameAgent(cur) ? `<button class="mi" data-fresh>${ic('sparkles')}Start fresh from a summary<span class="v">${ic('chevron-right', 's14')}</span></button>` : ''}` : ''}
        <button class="mi" data-refresh>${ic('refresh-cw')}Refresh conversation</button>
        ${can('sessionArchive.set', cur) ? `<button class="mi" data-archive>${ic('inbox')}${isArchived(id) ? 'Restore from archive' : 'Archive'}</button>` : ''}
        ${live && !ro && can('sessions.signal', cur) && !hubDown(cur) ? `<button class="mi danger" data-end>${ic('circle-stop')}End session…</button>` : ''}
      </div>
      ${menuGroups(id, FROM_LIST)}
    </div>`;
  };
  root.innerHTML = render();
  root.hidden = false;
  requestAnimationFrame(() => root.classList.add('show', 'menu'));
  const close = () => { overlayClosed(close); root.classList.remove('show', 'menu'); root.hidden = true; root.innerHTML = ''; root.onclick = null; clearInterval(timer); };
  const timer = setInterval(() => { if (!root.hidden && root.querySelector('.islandx')) root.innerHTML = render(); }, 2000);
  overlayOpened(close);
  readPr(s);
  root.onclick = async (e) => {
    const b = e.target.closest('[data-x], button');
    if (!b) return;
    const cur = sessions.get(id) || s;
    if (b.hasAttribute('data-x')) { close(); return; }
    if (b.hasAttribute('data-tasks')) { close(); openTasks(cur, { go }); return; }
    if (b.hasAttribute('data-refresh')) { close(); refreshConversation(id); refresh(); loadTickets(); return; }
    if (b.hasAttribute('data-children')) { close(); openChildren(cur, go); return; }
    if (b.dataset.pr) { close(); go(b.dataset.pr); return; }
    if (b.hasAttribute('data-changes')) { close(); openChanges(cur); return; }
    if (b.hasAttribute('data-interrupt')) { close(); act.interrupt(id); return; }
    if (b.hasAttribute('data-copy-path')) { close(); try { await navigator.clipboard.writeText(cur.cwd || ''); notice('Copied'); } catch { notice('Copy failed', 'error'); } return; }
    if (b.hasAttribute('data-model-pick')) { close(); openModelPicker(cur); return; }
    if (b.hasAttribute('data-effort')) {
      close();
      const levels = await act.liveEffortsFor(cur);
      const v = await pick('Effort', levels.map((x) => ({ value: x, label: act.effortLabel(x), on: effortOf(cur) === x })));
      if (v) act.setEffort(id, v);
      return;
    }
    if (b.hasAttribute('data-access')) {
      close();
      const modes = act.modesFor(providerOf(cur));
      const now = providerOf(cur) === 'codex' ? act.accessWire('codex', accessOf(cur)) : accessOf(cur);
      const v = await pick('Access', modes.map((m) => ({
        value: m.id, label: m.label, detail: m.detail, on: now === m.id,
        disabled: act.fullAccess(m.id) && !linkFor(cur).scope.fullAccess,
      })));
      if (v) act.setAccess(id, v);
      return;
    }
    if (b.hasAttribute('data-handoff')) { close(); openHandoff(cur, { fresh: false, go }); return; }
    if (b.hasAttribute('data-fresh')) { close(); openHandoff(cur, { fresh: true, go }); return; }
    if (b.hasAttribute('data-archive')) {
      close();
      const on = !isArchived(id);
      const err = await act.archiveSession(id, on);
      notice(err ? 'Failed: ' + err : on ? 'Archived — it stays in History' : 'Restored', err ? 'error' : '');
      return;
    }
    if (b.dataset.item) { close(); runItem(id, b.dataset.item, { go }); return; }
    if (b.hasAttribute('data-end')) {
      close();
      if (await ask({ title: 'End this session?', body: 'Unlike Interrupt, this ends the agent’s process — the current turn is lost. The conversation stays, and you can resume it later.', confirm: 'End session', danger: true })) act.endSession(id);
    }
  };
  return close;
}

export async function openModelPicker(s) {
  // A linked machine's Lookout: its hub refuses a model switch from here.
  if (readOnlyLookout(s)) { notice(readOnlyLine(s), 'warning'); return; }
  // A stopped session keeps the choice for when it is resumed.
  if (!(isLive(s) || canResume(s)) || !isOperator(s) || !act.canSwitch(s)) {
    notice(isLive(s) || canResume(s) ? 'This token cannot switch models' : 'This session cannot be resumed', 'warning');
    return;
  }
  const provider = providerOf(s);
  const close = sheet(`<div class="sh"><h3>Model</h3></div><div class="empty"><p>Loading models…</p></div>`, { label: 'Model' });
  let models;
  try { models = await act.listModels(provider === 'claude' ? 'claude' : provider, s.cwd, s.sessionId); }
  catch (e) { close(); notice('Could not load models: ' + errText(e), 'error'); return; }
  const current = modelOf(s), size = (context(s) || {}).window || s.resolvedContextWindow;
  // One model may be listed at two context sizes; only one of them runs.
  const same = models.filter((m) => m.id === current || m.legacy === current);
  const running = same.find((m) => size && m.contextWindow === size) || same.find((m) => m.legacy === current) || same[0];
  const v = await pick('Model', models.map((m) => ({ value: m, label: m.label, detail: m.contextWindow ? `${fmtTokens(m.contextWindow)} context` : '', on: m === running })));
  if (v) act.setModel(s.sessionId, v.legacy, v.id, v.contextWindow);
}

function openChildren(s, go) {
  const kids = childrenOf(s);
  sheet(`<div class="sh"><h3>Subagents</h3><button class="ibtn" data-close aria-label="Close">${ic('x', 's18')}</button></div>
    <div class="group tasklist scrolly">${kids.map((c) => {
      const st = childStatus(c);
      return `<button class="tk" data-agent="${esc(c.id)}">${ic('bot', `s18 t-${st.tone}`)}<span class="tx"><span class="n">${esc(c.description || c.type || 'Subagent')}</span><span class="m">${esc([c.type, st.label].filter(Boolean).join(' · '))}</span></span>${ic('arrow-right', 's16 muted')}</button>`;
    }).join('') || '<div class="empty"><p>No subagents.</p></div>'}</div>`, {
    label: 'Subagents',
    bind(el, close) {
      for (const b of el.querySelectorAll('[data-agent]')) b.onclick = () => { close(); go(`#/s/${encodeURIComponent(s.sessionId)}/a/${encodeURIComponent(b.dataset.agent)}`); };
    },
  });
}

// ── changed files and their diffs ────────────────────────────────────────
/** The status row of `path`, which a card or a tool call may give in full or
 *  relative to the session's folder; git's are relative to the root. */
function statusRow(s, st, path) {
  const root = String((st && st.root) || s.cwd || '').replace(/\/+$/, '');
  const full = path.startsWith('/') ? path : `${String(s.cwd || '').replace(/\/+$/, '')}/${path.replace(/^\.\//, '')}`;
  return ((st && st.files) || []).find((f) => `${root}/${f.path}` === full);
}

const head = (title, back) => `<div class="sh">${back ? `<button class="ibtn" data-return aria-label="Back to the files">${ic('chevron-left', 's18')}</button>` : ''}${title}<button class="ibtn" data-close aria-label="Close">${ic('x', 's18')}</button></div>`;
/** A sheet that waits for the hub. Returns whether it is still up: closed
 *  meanwhile, the answer must not open another. */
export function waiting(title, text, cls = '') {
  let up = true;
  sheet(`${head(title)}<div class="empty"><p>${esc(text)}</p></div>`, { label: 'Changes', cls, onClose() { up = false; } });
  return () => up;
}
/** A sheet of changed files. rows: [{path, status?, note?, added?, removed?}]. `top`
 *  goes above them; `open(row, i)` shows one, or null when this phone may
 *  not; `bind` wires `top`; `bar` ({html, bind, stop}) goes under them. */
export function filesSheet({ title = 'Changes', source, top = '', rows, note = '', empty = 'No changes.', open, bind, bar }) {
  const lines = (r) => (r.added == null ? '' : `<span class="t-success">+${Number(r.added)}</span> <span class="t-error">−${Number(r.removed)}</span>`);
  sheet(`${head(`<h3>${esc(title)}</h3>`)}${top}
    ${source ? `<div class="muted small">${esc(source)}</div>` : ''}
    <div class="group tasklist scrolly">${rows.map((r, i) => `<button class="tk" data-i="${i}">${ic('file-diff', 's16 t-accent')}<span class="tx"><span class="n mono path">${esc(r.path)}</span>
      <span class="m">${[esc(r.status || ''), esc(r.note || ''), lines(r)].filter(Boolean).join(' · ')}</span></span>${open ? ic('chevron-right', 's16 muted') : ''}</button>`).join('') || `<div class="empty"><p>${esc(empty)}</p></div>`}</div>
    ${note ? `<div class="muted small">${esc(note)}</div>` : ''}${bar ? bar.html : ''}`, {
    label: title,
    onClose() { if (bar) bar.stop(); },
    bind(el, close) {
      if (bind) bind(el, close);
      if (bar) bar.bind(el, close);
      if (open) for (const b of el.querySelectorAll('[data-i]')) b.onclick = () => { const i = Number(b.dataset.i); close(); open(rows[i], i); };
    },
  });
}
/** A diff in a sheet. `texts`: its parts; `back`: the way to the files. */
export function diffSheet(path, texts, { cut = false, empty = 'No uncommitted changes in this file.', back } = {}) {
  const all = texts.join('\n').split('\n');
  cut = cut || all.length > 4000;
  const lines = !texts.length ? '' : all.slice(0, 4000).map((l) => {
    const cls = l.startsWith('+') && !l.startsWith('+++') ? 'add' : l.startsWith('-') && !l.startsWith('---') ? 'del' : l.startsWith('@@') ? 'hunk' : '';
    return `<div class="${cls}">${esc(l.length > 2000 ? l.slice(0, 2000) + '… line shortened' : l) || ' '}</div>`;
  }).join('') + (cut ? '<div class="muted">Only the start of this diff is shown.</div>' : '');
  sheet(`${head(`<h3 class="mono small">${esc(path)}</h3>`, back)}
    <div class="diff scrolly">${lines || `<div class="muted">${esc(empty)}</div>`}</div>`, { label: 'Diff', cls: 'tall',
    bind(el, close) { if (back) el.querySelector('[data-return]').onclick = () => { close(); back(); }; } });
}

/** What became of the code a turn pulled, or that commits came or went. */
function pulledNote(r) {
  if (!r) return '';
  if (r.pulledUnknown) return ', with any code it pulled';
  if (r.mixedFiles) return r.pulledFiles ? ', with some of the code it pulled' : ', with the code it pulled';
  if (r.pulledFiles) return ', without the code it pulled';
  return r.headMoved ? ', a commit or another checkout included' : '';
}

/** A turn's files and their diffs, as the engine recorded them
 *  (`sessions.turnDiff`): committed or not, by a tool or a command. `said`:
 *  what the chat says of them. */
export async function openTurn(s, turn, said) {
  const up = waiting('<h3>Changes</h3>', 'Reading what this turn changed…');
  let r;
  try { r = await call(qualify(s.sessionId, 'sessions.turnDiff'), { sessionId: s.sessionId, turn }); }
  catch (e) { if (up()) closeSheet(); notice('Could not read this turn’s changes: ' + errText(e), 'error'); return; }
  if (!up()) return;
  const files = (r && Array.isArray(r.files) && r.files.filter((f) => f && f.path)) || [];
  const told = (said && said.files) || [], root = said && said.root;
  const note = (f) => noteOf(told.find((m) => (root ? m.path === `${root}/${f.path}` : m.path.endsWith('/' + f.path))) || {});
  const show = () => filesSheet({
    source: 'What this turn changed' + pulledNote(r), note: files.some(note) ? duringNote(told) : '',
    rows: files.map((f) => ({ path: f.path, note: note(f), status: f.status === 'modified' ? '' : f.status === 'typechange' ? 'type changed' : f.oldPath ? `${f.status} from ${f.oldPath}` : f.status || '',
      ...(f.binary ? { status: 'binary' } : { added: f.insertions || 0, removed: f.deletions || 0 }) })),
    open(row, i) {
      const text = filePatch(files, r.patch, i);
      diffSheet(row.path, text ? [text.replace(/\n$/, '')] : [], { cut: !!text && !!r.truncated && i === files.length - 1, back: show,
        empty: r.truncated ? 'This turn’s diff is too large to send whole, and this file is past the part that came.' : 'Nothing to show for this file.' });
    },
  });
  show();
}

/** The view picked for a folder: 'branch' or 'now'. Two machines can have a
 *  folder of the same path. */
const picked = new Map(), placeOf = (s) => `${hubOf(s)}:${s.cwd}`;
/** Changes: what is not committed (git.status) and what the branch changes
 *  against its base, committed or not (git.branchChanges), where this phone
 *  may read them; else what the transcript has of one turn: its files
 *  ({ files, more }), or an estimate. */
export async function openChanges(s, estimate, base, tab) {
  if (tab) picked.set(placeOf(s), tab);
  const strip = (p) => { const c = String(s.cwd || '').replace(/\/+$/, ''); return c && p.startsWith(c + '/') ? p.slice(c.length + 1) : p; };
  if (estimate && estimate.files) {
    const { files, more } = estimate;
    const show = () => filesSheet({ source: 'What this turn changed', note: [more && `${more} more file${more === 1 ? ' is' : 's are'} not listed.`, duringNote(files)].filter(Boolean).join(' '),
      rows: files.map((f) => ({ path: strip(f.path), status: changeWords(f, strip), note: noteOf(f), ...f.lines })),
      open: can('git.diff', s) ? (row) => openDiff(s, row.path, null, show) : null });
    show();
    return;
  }
  if (estimate) {
    filesSheet({ source: 'Estimated from the tools this turn used', rows: [...estimate.entries()].map(([p, e]) => ({ path: strip(p), added: e.added, removed: e.removed })),
      open: can('git.diff', s) ? (row) => openDiff(s, row.path) : null });
    return;
  }
  if (!can('git.status', s) || !s.cwd) {
    filesSheet({ source: 'Reading changes from this phone needs Full control', rows: [], empty: 'Pair it again with Full control, or look on your computer.' });
    return;
  }
  const up = waiting('<h3>Changes</h3>', 'Reading the folder…');
  const [now, branch] = await Promise.all([
    readStatus(s).then((st) => ({ st }), (e) => ({ error: errText(e) })),
    // An older hub cannot compare branches: then there is only the one view.
    can('git.branchChanges', s) && can('git.branchDiff', s)
      ? call(qualify(s.sessionId, 'git.branchChanges'), { cwd: s.cwd, ...(base ? { base } : {}) }, 30000).catch(() => null) : null,
  ]);
  if (mayWork(s)) { const w = workOf(s); if (now.st) w.st = now.st; w.error = now.error || ''; if (!w.busy) { w.said = null; w.markers = false; } }
  if (!up()) return;
  showChanges(s, now, branch && (branch.base || branch.problem) ? branch : null, base);
}
const baseName = (b) => b.name || 'where the agent started';
function showChanges(s, now, branch, base) {
  // As native opens it: on the branch when it has commits its base lacks.
  const ahead = !!(branch && branch.base && branch.base.ahead > 0);
  const view = !branch ? 'now' : base ? 'branch' : picked.get(placeOf(s)) || (ahead ? 'branch' : 'now');
  const w = mayWork(s) ? workOf(s) : null;
  const was = JSON.stringify((now.st || {}).files);
  const again = () => showChanges(s, now, branch, base);
  const top = !branch ? '' : `<div class="seg wide" role="tablist"><button role="tab" aria-selected="${view === 'now'}" class="${view === 'now' ? 'on' : ''}" data-view="now">Not committed</button>` +
    `<button role="tab" aria-selected="${view === 'branch'}" class="${view === 'branch' ? 'on' : ''}" data-view="branch">Branch</button></div>` +
    (view === 'branch' && (branch.bases || []).length ? `<button class="link small" data-base>Compared with ${esc(branch.base ? baseName(branch.base) : 'nothing yet')}${ic('chevron-down', 's12')}</button>` : '');
  const bind = (el, close) => {
    for (const b of el.querySelectorAll('[data-view]')) b.onclick = () => {
      picked.set(placeOf(s), b.dataset.view); close();
      // Committed or pulled meanwhile: what the branch changes is read again.
      if (b.dataset.view === 'branch' && w && w.st && (!isAt(w, branch.branch, branch.head) || JSON.stringify(w.st.files) !== was)) openChanges(s);
      else showChanges(s, now, branch);
    };
    for (const b of el.querySelectorAll('[data-base]')) b.onclick = async () => {
      close();
      const v = await pick('Compare with', branch.bases.map((x) => ({ value: x.ref || x.commit, label: x.name || 'Where the agent started', detail: `${x.ahead} commit${x.ahead === 1 ? '' : 's'} on this branch it lacks`,
        on: !!branch.base && (x.ref || x.commit) === (branch.base.ref || branch.base.commit) })));
      if (v) openChanges(s, null, v); else again();
    };
  };
  if (view === 'branch') {
    const commits = branch.base ? branch.base.ahead : 0;
    filesSheet({
      top, bind, bar: w && remoteBar(w, branch, () => openChanges(s, null, base)), source: branch.problem || `${branch.branch ? `On ${branch.branch}` : 'No branch checked out'} · ${commits} commit${commits === 1 ? '' : 's'}`,
      rows: (branch.files || []).map((f) => ({ path: f.path, file: f, status: [f.untracked ? 'new' : f.oldPath ? `renamed from ${f.oldPath}` : f.status === 'M' ? '' : WORDS[f.status] || 'changed', f.uncommitted && 'not committed'].filter(Boolean).join(' · '),
        ...(f.added == null ? {} : { added: f.added, removed: f.deleted || 0 }) })),
      note: branch.truncated ? 'Only the first files are listed.' : '',
      open: branch.base ? (row) => openBranchDiff(s, branch.base.commit, row.file, again) : null,
    });
    return;
  }
  const st = now.st, files = (st && (st.files || st.entries)) || [];
  const empty = now.error ? 'Nothing to show.' : ahead ? 'Everything is committed. See Branch.' : 'No changes.';
  if (w) {
    workSheet(w, { head: head('<h3>Changes</h3>'), top, bind, empty, open: (f) => openDiff(s, f.path, f, again) });
    return;
  }
  filesSheet({
    top, bind, source: now.error ? 'Could not read the folder: ' + now.error : st && st.branch ? `On ${st.branch}` : 'Uncommitted changes in this folder',
    rows: files.map((f) => ({ path: f.path || String(f), status: statusText(f), file: f })),
    empty,
    open: can('git.diff', s) ? (row) => openDiff(s, row.path, row.file, again) : null,
  });
}
async function openBranchDiff(s, commit, file, back) {
  const up = waiting(`<h3 class="mono small">${esc(file.path)}</h3>`, 'Loading the diff…', 'tall');
  try {
    const r = await call(qualify(s.sessionId, 'git.branchDiff'), { cwd: s.cwd, commit, path: file.path, ...(file.oldPath ? { oldPath: file.oldPath } : {}), ...(file.untracked ? { untracked: true } : {}) });
    if (up()) diffSheet(file.path, r && r.diff ? [r.diff] : [], { cut: !!(r && r.truncated), back, empty: 'Nothing to show for this file.' });
  } catch (e) { if (up()) closeSheet(); notice('Could not read the diff: ' + errText(e), 'error'); }
}

/** A file's uncommitted changes. `file` is its git.status row when known. */
export async function openDiff(s, path, file, back) {
  if (!can('git.diff', s)) { notice('Viewing a diff needs Full control', 'warning'); return; }
  const up = waiting(`<h3 class="mono small">${esc(path)}</h3>`, 'Loading the diff…', 'tall');
  try {
    // Without git.status, only what is not staged can be asked for.
    const row = file || (can('git.status', s) ? statusRow(s, await readStatus(s), path) : { unstaged: 'M' });
    const parts = !row ? [] : isNew(row) ? [{ untracked: true }]
      : [column(row.staged) && { staged: true, ...(row.orig_path ? { oldPath: row.orig_path } : {}) }, column(row.unstaged) && {}].filter(Boolean);
    let cut = false;
    const texts = [];
    for (const part of parts) {
      const r = await call(qualify(s.sessionId, 'git.diff'), { cwd: s.cwd, path: row.path || path, staged: false, untracked: false, ...part });
      cut = cut || !!(r && r.truncated);
      const text = typeof r === 'string' ? r : (r && (r.diff || r.patch || r.text)) || '';
      if (text) texts.push((parts.length > 1 ? (part.staged ? 'Staged\n' : 'Not staged\n') : '') + text);
    }
    if (up()) diffSheet(path, texts, { cut, back });
  } catch (e) { if (up()) closeSheet(); notice('Could not read the diff: ' + errText(e), 'error'); }
}

// ── Continue with… / Start fresh from a summary ─────────────────────────
const RANK = { 'read-only': -2, workspace: -1, default: 0, ask: 0, plan: 0, acceptEdits: 1, bypassPermissions: 2, yolo: 2 };

export async function openHandoff(s, { fresh, go }) {
  const source = providerOf(s), own = act.sameAgent(s);
  let others = act.otherAgents(s);
  // Out of usage, neither the agent nor a model on its account answers.
  const limited = !!s.lastTurn && s.lastTurn.outcome === 'limit';
  const st = { target: (fresh && own) || others[0], brief: limited ? 'mechanical' : fresh || !isLive(s) ? 'summary' : 'agent', model: null, effort: '', mode: '', models: null, busy: false };
  const sourceMode = act.accessWire(source, permissionOf(s));
  const accessFor = ({ provider: target }) => {
    const modes = act.modesFor(target);
    // Never wider than the source; full access also needs this token's grant.
    // Only Codex has levels below asking: another agent asks in their place,
    // and they are offered to go on from one of them only.
    const most = target === 'codex' ? RANK[sourceMode] : Math.max(RANK[sourceMode], 0);
    return modes.filter((m) => RANK[m.id] <= most && (!act.sandboxed(m.id) || act.sandboxed(sourceMode)) && (!act.fullAccess(m.id) || linkFor(s).scope.fullAccess));
  };
  const carry = (target) => {
    const ok = accessFor(target).map((m) => m.id);
    const wanted = act.accessWire(target.provider, sourceMode);
    return ok.includes(wanted) ? wanted : ok[0];
  };
  st.mode = carry(st.target);
  const loadModels = async () => {
    const target = st.target;
    st.models = null; draw();
    let models = [];
    try { models = await act.listModels(target.provider, s.cwd, s.sessionId, target.acpAgent); } catch { /* the default one, then */ }
    if (st.target !== target) return;
    st.models = models;
    if (target === own) {
      const cur = modelOf(s);
      st.model = st.models.find((m) => m.id === cur || m.legacy === cur) || null;
      st.effort = effortOf(s);
    }
    draw();
  };
  const sourceName = own ? own.name : providerName(source);
  const choose = (target) => { st.target = target; st.mode = carry(target); st.model = null; st.effort = ''; loadModels(); };
  act.agentsOf(s).then((rows) => {
    others = act.otherAgents(s, rows);
    if (!others.length) others = act.otherAgents(s);
    const held = st.target === own ? own : others.find((a) => a.key === st.target.key);
    if (held) { st.target = held; draw(); } else choose(others[0]);
  }, () => { /* the usual two stay */ });
  const html = () => {
    const tName = st.target.name;
    const title = st.target === own ? 'Start fresh from a summary' : `Continue with ${tName}`;
    const access = accessFor(st.target);
    const efforts = act.effortsFor(st.target.provider);
    return `<div class="sh"><span class="ptile">${mark(st.target.provider)}</span><h3>${esc(title)}</h3><button class="ibtn" data-close aria-label="Close">${ic('x', 's18')}</button></div>
    <p class="sheet-body">${st.target === own
      ? `A fresh ${esc(tName)} agent starts in this session’s folder with a summary of the work so far, so it does not re-read the whole conversation. This session stays as it is.`
      : `A new ${esc(tName)} session starts in this session’s folder with a brief of the work so far. This session stays as it is.`}</p>
    ${own ? `<div class="seg wide" role="tablist"><button class="${st.target === own ? '' : 'on'}" data-target="other">Continue with ${esc((st.target === own ? others[0] : st.target).name)}</button><button class="${st.target === own ? 'on' : ''}" data-target="same">Start a fresh ${esc(sourceName)}</button></div>` : ''}
    ${st.target !== own && others.length > 1 ? `<label class="select"><select data-agent aria-label="Agent">${others.map((a) => `<option value="${esc(a.key)}"${st.target.key === a.key ? ' selected' : ''}>${esc(a.name)}</option>`).join('')}</select>${ic('chevron-down', 's16 muted')}</label>` : ''}
    <div class="glabel">This session</div>
    <div class="group"><div class="gi"><span class="tx muted">Agent</span><span class="v">${mark(source)}${esc(sourceName)} · ${esc(modelName(modelOf(s)) || 'default')}</span></div>
      <div class="gi"><span class="tx muted">Folder</span><span class="v mono small">${esc(s.cwd)}</span></div></div>
    <div class="glabel">${esc(tName)}</div>
    <div class="row2 ratio">
      <label class="select"><select data-model aria-label="Model">${st.models === null ? '<option>Loading…</option>' : `<option value="">Provider default</option>${st.models.map((m, i) => `<option value="${i}"${st.model === m ? ' selected' : ''}>${esc(m.label)}</option>`).join('')}`}</select>${ic('chevron-down', 's16 muted')}</label>
      <label class="select"><select data-effort aria-label="Effort"${efforts.length ? '' : ' disabled'}><option value="">Default</option>${efforts.map((e) => `<option${st.effort === e ? ' selected' : ''}>${e}</option>`).join('')}</select>${ic('chevron-down', 's16 muted')}</label>
    </div>
    <label class="select">${ic('shield-check', 's16 muted')}<select data-mode aria-label="Access">${access.map((m) => `<option value="${m.id}"${st.mode === m.id ? ' selected' : ''}>${esc(m.label)}</option>`).join('')}</select><span class="muted small">${st.target.provider !== source && act.sandboxed(sourceMode) ? `this session: ${esc(act.accessLabel(sourceMode))}` : st.mode === act.accessWire(st.target.provider, sourceMode) ? 'same as this session' : 'narrower than this session'}</span></label>
    <div class="glabel">Brief</div>
    <div class="seg wide col" role="radiogroup">
      <button class="${st.brief === 'agent' ? 'on' : ''}" data-brief="agent"${isLive(s) ? '' : ' disabled'}>Written by ${esc(sourceName)}</button>
      <button class="${st.brief === 'summary' ? 'on' : ''}" data-brief="summary">Summary by a fast model</button>
      <button class="${st.brief === 'mechanical' ? 'on' : ''}" data-brief="mechanical">Quick summary</button>
    </div>
    <p class="muted small">${st.brief === 'agent' ? `${esc(sourceName)} stops its current work and writes the brief, which takes one turn and up to 2½ minutes. If it cannot, the hub uses a quick summary instead and says so.`
      : st.brief === 'summary' ? 'A fast model summarizes the conversation. Nothing is sent to this session, so a cold cache is not re-read.'
      : 'The hub writes a mechanical digest of the conversation right away.'}</p>
    <button class="btn block primary" data-go${st.busy ? ' disabled' : ''}>${st.busy ? (st.brief === 'agent' ? `Asking ${esc(sourceName)} to write the brief…` : st.brief === 'summary' ? 'A fast model is writing the summary…' : 'Summarizing the conversation…') : esc(title)} ${st.busy ? '' : ic('arrow-right', 's16')}</button>`;
  };
  let el = null;
  const draw = () => { if (el && el.isConnected) { el.innerHTML = '<div class="grab"></div>' + html(); bindAll(); } };
  const bindAll = () => {
    for (const b of el.querySelectorAll('[data-close]')) b.onclick = () => closeSheet();
    for (const b of el.querySelectorAll('[data-target]')) b.onclick = () => choose(b.dataset.target === 'same' ? own : st.target === own ? others[0] : st.target);
    const ag = el.querySelector('[data-agent]');
    if (ag) ag.onchange = () => choose(others.find((a) => a.key === ag.value));
    for (const b of el.querySelectorAll('[data-brief]')) b.onclick = () => { st.brief = b.dataset.brief; draw(); };
    const sel = el.querySelector('[data-model]');
    sel.onchange = () => { st.model = sel.value === '' ? null : st.models[Number(sel.value)]; };
    const ef = el.querySelector('[data-effort]');
    ef.onchange = () => { st.effort = ef.value; };
    const md = el.querySelector('[data-mode]');
    md.onchange = () => { st.mode = md.value; draw(); };
    el.querySelector('[data-go]').onclick = async () => {
      if (st.busy) return;
      st.busy = true; draw();
      const from = location.hash;
      const r = await act.handoff(s.sessionId, {
        provider: st.target.provider, acpAgent: st.target.acpAgent, brief: st.brief, model: st.model && st.model.legacy, contextWindow: st.model && st.model.contextWindow,
        effort: st.effort, mode: st.mode,
      });
      st.busy = false;
      if (!r) { draw(); return; }
      drafts.set(r.sessionId, r.prompt);
      // Not off a screen gone to since: its first message waits there as a draft.
      if (!el.isConnected || location.hash !== from) return;
      closeSheet();
      go('#/s/' + encodeURIComponent(r.sessionId));
    };
  };
  sheet(html(), { label: 'Handoff', cls: 'tall', bind(root) { el = root; bindAll(); } });
  loadModels();
}
