// Session history (native ui/recent.rs): every session this hub has ever
// seen — the live fleet plus sessions.history (docs/session-roster.md §5) —
// grouped by project and searchable. Hidden sessions stay here with a badge
// and their own tab; Delete removes a stopped one for good. An older hub's
// sessions.recent still works, without paging or delete.
import { bus, call, can, machineName, SPAWN_ANSWER_MS } from '../bus.js';
import {
  sessions, recents, loadRecents, holdRecents, loadOlderHistory, searchHistory, forgetSession,
  historyAvailable, historyNext, historySearch, historyMissing, archiveReady,
  isArchived, setArchived, status, isLive, titleOf, modelOf, providerOf, seed,
} from '../store.js';
import { esc, ic, mark, spinner, when, basename, modelName, errText } from '../util.js';
import { notice, setHtml } from '../ui.js';
import { searchable, tooShort, searchMessages, speaker, marked, matchHash, chatHash, queryOf } from '../search.js';

let tab = 'all';
let query = '';
let found = null;   // what the search in messages came to: {query, hits, next, missing, going} or {query, error}
const SEARCH_DEBOUNCE_MS = 300;
const IMPORT_LOOK_MS = 3000;

export function mount(root, ctx, params) {
  // The list's search goes on here, once: Back to here finds what the box had.
  if (params && params.has('q')) {
    query = params.get('q').trim().toLowerCase();
    history.replaceState(history.state, '', '#/history');
  }
  root.innerHTML = `<div class="screen page-screen">
    <div class="pagehead"><button class="ibtn" data-back aria-label="Back">${ic('chevron-left', 's20')}</button><span class="grow"></span>
      <button class="ibtn" data-refresh aria-label="Refresh">${ic('refresh-cw', 's18')}</button></div>
    <div class="page scrolly">
      <div class="ptitle"><h1>Session history</h1><p>Every session this hub and its linked machines have seen, hidden ones included.</p></div>
      <label class="search inpage">${ic('search', 's18')}<input type="search" placeholder="Search sessions and messages…" aria-label="Search sessions and messages"></label>
      <div class="seg self-start" role="tablist"><button role="tab" data-tab="all">All sessions</button><button role="tab" data-tab="hidden">Hidden</button></div>
      <div data-import></div>
      <div data-list></div>
      <div data-without></div>
      <div data-found></div>
      <div data-more></div>
      <p class="muted small">Archiving a session ends its agent and takes it off every sidebar on this hub; it stays here, and sending it a message brings it back. Delete removes a stopped session from history for good; the agent's own copy, Claude's or Codex's for example, stays where that program keeps it.</p>
    </div>
  </div>`;
  const $ = (s) => root.querySelector(s);
  let searchTimer = 0;
  let loadingMore = false;
  $('[data-back]').onclick = () => ctx.back();
  $('[data-refresh]').onclick = () => { loadRecents(); seed(); readImport(); if (query) search(); };
  const input = $('input');
  input.value = query;
  input.oninput = () => {
    query = input.value.trim().toLowerCase();
    update();
    clearTimeout(searchTimer);
    searchTimer = query ? setTimeout(() => { searchTimer = 0; search(); }, SEARCH_DEBOUNCE_MS) : 0;
  };
  let searched = '';
  // What was found before may be told more of since; no hits is no answer now.
  if (found && !(found.hits && found.hits.length)) found = null;
  async function search() {
    const asked = query;
    // Asked again once there is a hub to ask (update).
    if (!bus.connected) return;
    if (historyAvailable) searchHistory(asked);
    if (!searchable(asked) || searched === asked) return;
    searched = asked;
    let got;
    // What this hub has is shown while the other machines look.
    const first = (some) => { if (searched === asked && query === asked) { found = { query: asked, ...some, going: true }; if (root.isConnected) update(); } };
    try { got = await searchMessages(asked, { first }); } catch (e) { got = e.message === 'offline' ? null : { error: errText(e) }; }
    // Typed on since, or another answer is awaited.
    if (searched !== asked) return;
    searched = '';
    if (query !== asked || !got) return;
    found = { query: asked, ...got };
    if (root.isConnected) update();
  }
  /** The next matches of the search shown. */
  async function moreHits() {
    const held = found;
    if (!held || !held.next || held.loading) return;
    held.loading = true; update();
    try {
      const got = await searchMessages(held.query, { next: held.next });
      const had = new Set(held.hits.map((h) => h.key));
      held.hits = held.hits.concat(got.hits.filter((h) => !had.has(h.key)));
      held.next = got.next; held.missing = got.missing;
    } catch (e) { notice('Could not load more matches: ' + errText(e), 'error'); }
    held.loading = false;
    if (found === held && root.isConnected) update();
  }
  function foundHtml() {
    if (tab === 'hidden' || !searchable(query)) return tab === 'hidden' || !tooShort(query) ? '' : `<div class="hnote">${esc(tooShort(query))}</div>`;
    const done = found && found.query === query;
    const missed = done && found.missing ? `<div class="hnote" data-missing>${esc(found.missing)}</div>` : '';
    const body = !done ? `<div class="hnote">${spinner()}Searching messages…</div>`
      : found.error ? `<div class="hnote">Could not search messages: ${esc(found.error)}<button class="btn sm" data-search-again>Try again</button></div>`
        : !found.hits.length ? `${found.going ? `<div class="hnote">${spinner()}Searching the other machines…</div>` : tooShort(query) ? '' : '<div class="hnote">Not said in any message.</div>'}${missed}`
          : `<div class="group">${found.hits.map((h, i) => {
            const s = sessions.get(h.id), title = (s && titleOf(s)) || h.title || basename(h.cwd) || h.id.slice(0, 8);
            return `<button class="hhit" data-hit="${i}"><span class="n">${marked(h.snippet, queryOf(query)).map(([text, on]) => (on ? `<mark>${esc(text)}</mark>` : esc(text))).join('')}</span>` +
              `<span class="m">${[speaker(h.kind), h.agent ? 'Subagent of ' + title : title, h.hub ? 'on ' + machineName(h.hub) : '', h.at ? when(h.at) : '', h.more ? 'more in this chat' : ''].filter(Boolean).map(esc).join(' · ')}</span></button>`;
          }).join('')}</div>${found.going ? `<div class="hnote">${spinner()}Searching the other machines…</div>` : ''}${missed}${found.next ? `<button class="btn sm self-start" data-more-hits${found.loading ? ' disabled' : ''}>${found.loading ? 'Loading more matches…' : 'More matches'}</button>` : ''}`;
    return `<div class="hgroup"><div class="hh">${ic('message-square-plus', 's14 muted')}Messages</div>${body}</div>`;
  }
  $('[data-found]').onclick = (e) => {
    if (e.target.closest('[data-more-hits]')) { moreHits(); return; }
    if (e.target.closest('[data-search-again]')) { found = null; update(); search(); return; }
    const b = e.target.closest('[data-hit]'), h = b && found && found.hits && found.hits[Number(b.dataset.hit)];
    if (h) ctx.go(matchHash(h, query));
  };
  // How far the hub is with saving the chats of earlier sessions from their
  // transcripts: {summary, running, waiting, gone, failed, problem}.
  let saving = null, importTimer = 0, importRead = false;
  const goesOn = () => !!saving && !saving.problem && (saving.running || saving.waiting > 0);
  async function readImport(again) {
    clearTimeout(importTimer); importTimer = 0;
    const method = again ? 'sessions.importChats' : 'sessions.chatImport';
    // Asked again once there is a hub to ask (update).
    importRead = bus.connected && can(method);
    if (!importRead) return;
    try { saving = await call(method, {}); } catch (e) {
      if (again) { notice('Could not save the chats: ' + errText(e), 'error'); return; }
      saving = null;   // an older hub
      importRead = e.message !== 'offline';
    }
    if (!root.isConnected) return;
    update();
    if (goesOn()) importTimer = setTimeout(readImport, IMPORT_LOOK_MS);
  }
  function importHtml() {
    if (!saving || !saving.summary) return '';
    const failed = Array.isArray(saving.failed) ? saving.failed : [];
    const again = !goesOn() && can('sessions.importChats')
      ? `<button class="btn sm" data-import-again>${failed.length || saving.gone ? 'Try again' : 'Check again'}</button>` : '';
    return `<div class="hnote">${goesOn() ? spinner() : ''}<span>${esc(saving.summary)}${failed.slice(0, 5).map((f) => `<br>${esc(f.title || '')}: ${esc(f.why || '')}`).join('')}${failed.length > 5 ? `<br>and ${failed.length - 5} more` : ''}</span>${again}</div>`;
  }
  $('[data-import]').onclick = (e) => {
    const b = e.target.closest('[data-import-again]');
    if (b) { b.disabled = true; readImport(true); }
  };
  root.querySelector('.seg').onclick = (e) => { const b = e.target.closest('[data-tab]'); if (b) { tab = b.dataset.tab; update(); } };
  $('[data-more]').onclick = async (e) => {
    if (!e.target.closest('[data-load-more]') || loadingMore) return;
    loadingMore = true; update();
    const err = await loadOlderHistory();
    loadingMore = false; update();
    if (err) notice('Could not load older sessions: ' + err, 'error');
  };
  $('[data-list]').onclick = async (e) => {
    const b = e.target.closest('button');
    if (!b) return;
    if (b.dataset.open) ctx.go(chatHash(b.dataset.open, sessions.has(b.dataset.open) ? '' : b.dataset.hub));
    else if (b.dataset.unhide) {
      const err = await setArchived(b.dataset.unhide, false);
      notice(err ? 'Unhide failed: ' + err : 'Back on the sidebar', err ? 'error' : 'success');
    } else if (b.dataset.forget) {
      const id = b.dataset.forget;
      if (!confirm("Delete this session from history for good? Its chat here is removed too. The agent's own copy, Claude's or Codex's for example, stays where that program keeps it. This cannot be undone.")) return;
      b.disabled = true;
      const err = await forgetSession(id, b.dataset.hub);
      // One that is deleted all the same says so itself.
      const gone = /^This session is deleted from History/.test(err || '');
      notice(gone ? err : err ? 'Delete failed: ' + err : 'Deleted from history', gone ? 'warning' : err ? 'error' : 'success');
      if (err) update();
    } else if (b.dataset.resume) {
      const r = findRow(b.dataset.resume);
      if (!r) return;
      if (!can('launch.spawn')) { notice('Resuming needs an operator token', 'warning'); return; }
      b.disabled = true; b.textContent = 'Resuming…';
      try {
        const out = await call('launch.spawn', { cwd: r.cwd, provider: r.provider || 'claude', transport: 'stream', resumeSessionId: r.sessionId }, SPAWN_ANSWER_MS);
        await seed();
        if (root.isConnected) ctx.go('#/s/' + encodeURIComponent((out && out.sessionId) || r.sessionId));
      } catch (err) { notice('Could not resume: ' + errText(err), 'error'); update(); }
    }
  };

  function findRow(id) {
    return (recents || []).find((x) => x && x.sessionId === id)
      || (historySearch ? historySearch.rows.find((x) => x && x.sessionId === id) : null);
  }
  // Hidden = the shared archive once known (with clicks on their way), else
  // what the history row itself said.
  const hidden = (id, row) => isArchived(id) || (!archiveReady && !!(row && row.hidden));

  function rows() {
    const out = new Map();
    for (const s of sessions.values()) {
      const st = status(s);
      out.set(s.sessionId, { id: s.sessionId, title: titleOf(s), cwd: s.cwd, provider: providerOf(s), model: modelOf(s), at: s.lastActivity || 0, st, live: true, running: isLive(s), hub: s.hub, row: null });
    }
    const add = (r, matched) => {
      if (!r || !r.sessionId) return;
      const have = out.get(r.sessionId);
      if (have) { if (matched) have.matched = true; if (!have.row) have.row = r; return; }
      out.set(r.sessionId, { id: r.sessionId, title: r.title || r.name || basename(r.cwd) || r.sessionId.slice(0, 8), cwd: r.cwd, provider: r.provider || 'claude',
        model: r.model || '', at: r.updatedAt || r.startedAt || 0, st: { label: 'Ended', tone: 'muted' }, live: false, hub: r.hub, row: r, matched });
    };
    for (const r of recents || []) add(r, false);
    if (query && historySearch && historySearch.query === query) for (const r of historySearch.rows) add(r, true);
    return [...out.values()]
      .filter((r) => tab !== 'hidden' || hidden(r.id, r.row))
      .filter((r) => !query || r.matched || [r.title, r.cwd, r.model, r.provider].some((v) => String(v || '').toLowerCase().includes(query)))
      .sort((a, b) => b.at - a.at);
  }
  function update() {
    for (const b of root.querySelectorAll('[data-tab]')) { b.classList.toggle('on', b.dataset.tab === tab); b.setAttribute('aria-selected', b.dataset.tab === tab); }
    const groups = new Map();
    for (const r of rows()) {
      const key = r.hub ? `${machineName(r.hub)} · ${basename(r.cwd)}` : basename(r.cwd) || 'Other';
      if (!groups.has(key)) groups.set(key, []);
      groups.get(key).push(r);
    }
    const html = [...groups].map(([name, list]) => `<div class="hgroup"><div class="hh">${ic('folder', 's14 muted')}${esc(name)}<span class="faint">${list.length}</span></div>
      <div class="group">${list.map((r) => {
        const isHidden = hidden(r.id, r.row);
        const actions = [];
        // One that only its own machine hides is unhidden there.
        if (isHidden && (!r.hub || isArchived(r.id))) actions.push(`<button class="btn sm" data-unhide="${esc(r.id)}">Unhide</button>`);
        // A message in the open chat resumes it. An older hub cannot say enough
        // of one that is in no list to open it.
        if (r.live || historyAvailable) actions.push(`<button class="btn sm${r.running ? ' primary' : ''}" data-open="${esc(r.id)}" data-hub="${esc(r.hub || '')}">Open</button>`);
        else actions.push(`<button class="btn sm" data-resume="${esc(r.id)}"${can('launch.spawn') ? '' : ' disabled'}>Resume…</button>`);
        if (historyAvailable && (!r.hub || r.row)) {
          actions.push(`<button class="btn sm danger-text" data-forget="${esc(r.id)}" data-hub="${esc(r.hub || '')}"${r.running ? ' disabled title="Stop the session before deleting it from history"' : ''}>Delete…</button>`);
        }
        return `<div class="hrow"><div class="tx"><div class="n">${esc(r.title)}${isHidden ? ' <span class="badge muted">Hidden</span>' : ''}</div>
          <div class="m"><span class="dot t-${r.st.tone}"></span><span class="t-${r.st.tone} w5">${esc(r.st.label)}</span><span class="faint">·</span>${mark(r.provider, 's12')}<span>${esc(modelName(r.model) || r.provider)}</span><span class="faint">·</span><span>${esc(when(r.at))}</span></div></div>${actions.join('')}</div>`;
      }).join('')}</div></div>`).join('');
    $('[data-list]').innerHTML = html || (searchable(query) && tab !== 'hidden' ? '<div class="hnote">No session is called that.</div>' : `<div class="empty">${ic('history', 's20 muted')}<b>${tab === 'hidden' ? 'Nothing hidden' : query ? 'No matches' : 'No history yet'}</b></div>`);
    // Not asked yet, or the connection was lost while it was.
    if (bus.connected && !searchTimer && !searched && searchable(query) && !(found && found.query === query)) search();
    if (!importRead) readImport();
    setHtml($('[data-import]'), importHtml());
    setHtml($('[data-found]'), foundHtml());
    const without = query ? (historySearch && historySearch.query === query && historySearch.missing) || '' : historyMissing;
    $('[data-without]').innerHTML = without && !(searchable(query) && found && found.missing) ? `<div class="hnote">${esc(without)}</div>` : '';
    $('[data-more]').innerHTML = !query && historyAvailable && historyNext
      ? `<button class="btn sm self-start" data-load-more${loadingMore ? ' disabled' : ''}>${loadingMore ? 'Loading older sessions…' : 'Load older sessions'}</button>`
      : '';
  }
  // History is on screen: a reconnect reads it again while this is open.
  const release = holdRecents();
  loadRecents();
  readImport();
  update();
  if (query) search();
  return { update, destroy() { clearTimeout(searchTimer); clearTimeout(importTimer); release(); } };
}
