// Chat: native's conversation in a phone. A title island at the top (tap it
// for the session menu), the transcript ending in whatever needs you (question
// / approval), and a dock with the paused + cache-cold note and the composer.
import { bus, can, call, offlineLabel } from '../bus.js';
import {
  sessions, status, isLive, isWorking, isPaused, canResume, hubDown, hubOf, offlineHubs, readOnlyLookout, readOnlyLine, titleOf, modelOf,
  providerOf, permissionOf, context, gaugeTone, coldCache, LARGE_CONTEXT, turnsOf, convOf, watchConversation,
  resolved, questionSig, cardId, runningTasks, isArchived, isBlocked, drafts, loadOlder, restingLeft,
} from '../store.js';
import { esc, ic, mark, spinner, fmtElapsed, fmtTokens, fmtUSD, ago, modelName, errText, copyText } from '../util.js';
import { transcriptBlocks, askText, sentHtml, tickWorked } from './transcript.js';
import { renderMarkdown } from '../markdown.js';
import { mountTurnNav } from './turnnav.js';
import { simpleChat } from '../simple.js';
import { byMessage } from '../reactions.js';
import * as act from '../actions.js';
import { notice, stickToBottom, sheet, pick, patchBlocks } from '../ui.js';
import { openMenu, openModelPicker, openHandoff, openChanges, openDiff } from './island.js';
import { openTasks } from './tasks.js';
import * as tickets from '../tickets.js';
import { cardHtml, lineHtml, whereHtml, cardClick, settler, markCut } from './tickets.js';

const pendingSends = new Map();   // sessionId -> [{text, at, steered}]
const CARD_SETTLE_MS = 700;       // as the ticket cards' (tickets.js)
const dismissedCold = new Set();  // sessionId@expiresAt
const qstate = new Map();         // sessionId -> {sig, page, picks: Map<qi, Set<oi>>, text: Map<qi, string>}
const workingSince = new Map();   // sessionId -> first seen working (for "Working · 18s")
// The transcript is windowed: the newest WINDOW blocks render first and older
// ones join, STEP at a time, as you scroll toward them — from memory while the
// store holds them, then a page at a time from the hub.
const WINDOW = 60;
const STEP = 40;

function summarizeInput(input) {
  if (input == null) return '';
  if (typeof input === 'string') return input;
  if (input.command) return Array.isArray(input.command) ? input.command.join(' ') : String(input.command);
  if (input.file_path) return input.file_path + (typeof input.content === 'string' ? '\n' + input.content.slice(0, 400) : '');
  if (input.path) return String(input.path);
  if (input.url) return String(input.url);
  if (input.pattern) return String(input.pattern);
  try { return JSON.stringify(input, null, 2).slice(0, 600); } catch { return String(input); }
}

export function mount(root, ctx, sessionId) {
  root.innerHTML = `<div class="screen chat">
    <div class="chattop">
      <button class="ibtn round" data-back aria-label="Back">${ic('chevron-left', 's20')}</button>
      <div class="island" data-island role="button" tabindex="0" aria-label="Session menu"></div>
      <span data-right></span>
    </div>
    <div class="transcript scrolly" data-scroll><div class="thread" data-tx></div><div class="asking" data-ask></div></div>
    <div class="dock" data-dock>
      <button class="waiting" data-waiting hidden></button>
      <div data-ticket></div>
      <div data-cards></div>
      <div class="composer" data-composer>
        <div class="atts" data-atts></div>
        <textarea rows="1" data-input aria-label="Message" enterkeyhint="enter"></textarea>
        <div class="cr"><button class="ibtn" data-plus aria-label="Attach">${ic('plus', 's18')}</button><span class="grow"></span><span data-send></span></div>
      </div>
      <div class="dockline" data-line></div>
    </div>
    <input type="file" accept="image/*" multiple hidden data-file>
  </div>`;
  const $ = (s) => root.querySelector(s);
  const scroll = $('[data-scroll]'), tx = $('[data-tx]'), dock = $('[data-dock]'), input = $('[data-input]');
  const pin = stickToBottom(scroll);
  const open = new Set();
  const editedByKey = new Map();
  let attach = [], attachSeq = 0;
  let sending = false;
  let shown = WINDOW, hiddenBlocks = 0, growOnLoad = false, drawn = false;
  let total = 0, lead = 0;   // blocks in the whole transcript; elements drawn above the window's first
  const nav = mountTurnNav({
    dock, scroll, pin,
    elementOf: (ask) => (ask.block < hiddenBlocks ? null : tx.children[ask.block - hiddenBlocks + lead]),
    // With a few blocks above it, so arriving does not itself load more.
    reveal: (ask) => { if (ask.block < hiddenBlocks) { shown = total - ask.block + STEP; renderTranscript(); } },
    older: () => convOf(sessionId),
    loadOlder: () => loadOlder(sessionId),
  });

  input.value = drafts.get(sessionId) || '';
  const autosize = () => { input.style.height = 'auto'; input.style.height = Math.min(input.scrollHeight, 160) + 'px'; };
  input.addEventListener('input', () => { drafts.set(sessionId, input.value); autosize(); renderDock(); });
  autosize();

  // The transcript scrolls under the dock; keep its bottom clear of it.
  const ro = new ResizeObserver(() => { scroll.style.setProperty('--dock-h', dock.offsetHeight + 'px'); pin.after(); });
  ro.observe(dock);

  $('[data-back]').onclick = () => ctx.back();
  const island = $('[data-island]');
  island.onclick = (e) => {
    if (e.target.closest('[data-model]')) return;
    const s = sessions.get(sessionId);
    if (s) openMenu(s, { go: ctx.go, onDraft: setDraft });
  };
  island.onkeydown = (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); island.click(); } };
  $('[data-file]').onchange = (e) => { const files = [...(e.target.files || [])]; e.target.value = ''; attachFiles(files); };

  function setDraft(text) { drafts.set(sessionId, text); input.value = text; autosize(); input.focus(); renderDock(); }

  // ── delegated clicks (transcript + dock) ───────────────────────────────
  root.addEventListener('click', async (e) => {
    const t = e.target.closest('button, [data-toggle]');
    if (!t || !root.contains(t)) return;
    const s = sessions.get(sessionId);
    if (cardClick(t, (id) => { ticketShown = id; })) return;
    if (t.dataset.tkOpen) { ctx.go('#/tickets/' + encodeURIComponent(t.dataset.tkOpen)); return; }
    if (t.hasAttribute('data-tk-next')) { const p = tickets.next(sessionId, ticketShown); ticketShown = p ? p.id : ''; renderDock(); return; }
    if (t.hasAttribute('data-tk-hide')) { ticketShown = ''; renderDock(); return; }
    if (t.dataset.toggle && t.closest('.workline')) { toggleTurn(t); return; }
    if (t.dataset.toggle) { open.has(t.dataset.toggle) ? open.delete(t.dataset.toggle) : open.add(t.dataset.toggle); renderTranscript(); return; }
    if (t.dataset.reactPick) { picking = picking === t.dataset.reactPick ? '' : t.dataset.reactPick; renderTranscript(); return; }
    if (t.dataset.react) {
      picking = '';
      renderTranscript();
      await act.react(sessionId, t.dataset.react, t.dataset.emoji);
      return;
    }
    if (t.dataset.open) { ctx.go('#/s/' + encodeURIComponent(t.dataset.open)); return; }
    if (t.dataset.childOpen) { ctx.go(`#/s/${encodeURIComponent(t.dataset.childOpen)}/a/${encodeURIComponent(t.dataset.agent)}`); return; }
    if (t.dataset.mention) { setDraft((input.value ? input.value + ' ' : '') + `session:${t.dataset.mention} `); return; }
    if (t.dataset.copy !== undefined && t.dataset.copy) { notice((await copyText(t.dataset.copy)) ? 'Copied' : 'Copy failed'); return; }
    if (t.hasAttribute('data-copy-code')) { const code = t.closest('.codeblock').querySelector('code').textContent; notice((await copyText(code)) ? 'Copied' : 'Copy failed'); return; }
    if (t.dataset.cardAction !== undefined && t.dataset.kind) {
      const v = t.dataset.value;
      if (t.dataset.kind === 'fill_composer') setDraft(v);   // never sends
      else if (t.dataset.kind === 'open_worker') { if (sessions.has(v)) ctx.go('#/s/' + encodeURIComponent(v)); else notice('That worker is not on this hub', 'warning'); }
      else if (t.dataset.kind === 'view_diff' && s) openDiff(s, v);
      return;
    }
    if (t.dataset.changes && s) { openChanges(s, editedByKey.get(t.dataset.changes)); return; }
    if (t.dataset.model !== undefined && s) { openModelPicker(s); return; }
    if (t.hasAttribute('data-tasks') && s) { openTasks(s, { go: ctx.go }); return; }
    if (t.hasAttribute('data-menu') && s) { openMenu(s, { go: ctx.go, onDraft: setDraft }); return; }
    if (t.hasAttribute('data-plus')) { plusSheet(); return; }
    if (t.hasAttribute('data-waiting')) { toAsk(); return; }
    if (t.hasAttribute('data-send')) { submit(); return; }
    if (t.hasAttribute('data-stop') && s) { act.interrupt(sessionId); return; }
    if (t.dataset.rmAtt) { attach = attach.filter((a) => a.id !== t.dataset.rmAtt); renderAtts(); renderDock(); return; }
    if (t.dataset.approve && s) {
      if (Date.now() - cardSince < CARD_SETTLE_MS) { notice('A new request just appeared. Check it, then tap again.', 'warning'); return; }
      t.disabled = true;
      if (!await act.approve(sessionId, t.dataset.approve, shownCard(t))) t.disabled = false;
      return;
    }
    if (t.hasAttribute('data-details')) { open.has('approval') ? open.delete('approval') : open.add('approval'); renderDock(); return; }
    if (t.dataset.opt !== undefined && s) { pickOption(s, Number(t.dataset.q), Number(t.dataset.opt)); return; }
    if (t.hasAttribute('data-qnext')) { const q = qs(sessions.get(sessionId)); q.page++; renderDock(); return; }
    if (t.hasAttribute('data-qprev')) { const q = qs(sessions.get(sessionId)); q.page = Math.max(0, q.page - 1); renderDock(); return; }
    if (t.hasAttribute('data-qsend') && s) { sendAnswers(s, shownCard(t)); return; }
    if (t.hasAttribute('data-decline') && s) { act.declineQuestion(sessionId); return; }
    if (t.hasAttribute('data-fresh') && s) { openHandoff(s, { fresh: true, go: ctx.go }); return; }
    if (t.hasAttribute('data-cold-x') && s) { dismissedCold.add(sessionId + '@' + s.promptCache.expiresAt); renderDock(); return; }
    if (t.hasAttribute('data-open-parent')) { ctx.back(); return; }
  });
  root.addEventListener('input', (e) => {
    const el = e.target.closest('[data-qtext]');
    if (!el) return;
    const q = qs(sessions.get(sessionId));
    const qi = Number(el.dataset.qtext);
    q.text.set(qi, el.value);
    if (el.value.trim()) q.picks.set(qi, new Set());
    renderDockFooter();
  });
  input.addEventListener('keydown', (e) => {
    // Enter is a newline on a phone; Ctrl/Cmd+Enter sends from a keyboard.
    if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) { e.preventDefault(); submit(); }
  });
  input.addEventListener('paste', (e) => {
    const imgs = [...((e.clipboardData && e.clipboardData.items) || [])].filter((i) => i.kind === 'file' && /^image\//.test(i.type)).map((i) => i.getAsFile()).filter(Boolean);
    if (imgs.length) { e.preventDefault(); attachFiles(imgs); }
  });

  // ── questions ──────────────────────────────────────────────────────────
  function qs(s) {
    const sig = questionSig(s);
    let q = qstate.get(sessionId);
    if (!q || q.sig !== sig) { q = { sig, page: 0, picks: new Map(), text: new Map() }; qstate.set(sessionId, q); }
    return q;
  }
  const answeredQ = (q, qi) => (q.picks.get(qi) && q.picks.get(qi).size > 0) || !!(q.text.get(qi) || '').trim();
  function pickOption(s, qi, oi) {
    const q = qs(s);
    const question = s.pendingQuestions[qi];
    const set = new Set(question.multiSelect ? q.picks.get(qi) || [] : []);
    if (question.multiSelect && set.has(oi)) set.delete(oi); else set.add(oi);
    q.picks.set(qi, set);
    q.text.delete(qi);
    renderDock();
  }
  async function sendAnswers(s, card) {
    const q = qs(s);
    const questions = s.pendingQuestions || [];
    if (!questions.every((_, qi) => answeredQ(q, qi))) { notice('Answer every question first', 'warning'); return; }
    // Native sends each answer as its label text (answerKinds "text").
    const labels = questions.map((question, qi) => {
      const typed = (q.text.get(qi) || '').trim();
      if (typed) return typed;
      return [...q.picks.get(qi)].sort((a, b) => a - b).map((oi) => (question.options[oi] || {}).label).filter(Boolean).join(', ');
    });
    const ok = await act.answer(sessionId, labels, labels, card);
    if (ok) qstate.delete(sessionId);
  }

  // ── attachments ────────────────────────────────────────────────────────
  async function attachFiles(files) {
    if (!can('files.upload')) { notice('Attaching needs a token that can upload files', 'warning'); return; }
    for (const file of files) {
      if (!file || !/^image\//.test(file.type || '')) continue;
      const entry = { id: 'a' + (++attachSeq), name: file.name || 'photo', path: '', thumb: '', uploading: true };
      attach.push(entry); renderAtts(); renderDock();
      try {
        const { name, dataUrl, thumb } = await act.normalizeImage(file);
        entry.thumb = thumb; renderAtts();
        entry.path = await act.upload(sessionId, name, dataUrl);
        entry.name = name; entry.uploading = false;
      } catch (e) {
        attach = attach.filter((a) => a.id !== entry.id);
        notice('Attach failed: ' + errText(e), 'error');
      }
      renderAtts(); renderDock();
    }
  }
  function renderAtts() {
    $('[data-atts]').innerHTML = attach.map((a) => `<span class="att${a.uploading ? ' up' : ''}">${a.thumb ? `<img src="${a.thumb}" alt="">` : ic('image', 's14')}` +
      `<span>${esc(a.uploading ? 'Uploading…' : a.name)}</span><button data-rm-att="${a.id}" aria-label="Remove">${ic('x', 's12')}</button></span>`).join('');
  }
  function plusSheet() {
    const s = sessions.get(sessionId);
    sheet(`<div class="sh"><h3>Add to message</h3><button class="ibtn" data-close aria-label="Close">${ic('x', 's18')}</button></div>
      <div class="group menu">
        <button class="mi" data-photo${can('files.upload') ? '' : ' disabled'}>${ic('image')}Photo or screenshot</button>
        <button class="mi" data-lib${can('library.list') ? '' : ' disabled'}>${ic('book-open')}Saved prompt</button>
      </div>`, {
      label: 'Add to message',
      bind(el, close) {
        el.querySelector('[data-photo]').onclick = () => { close(); $('[data-file]').click(); };
        el.querySelector('[data-lib]').onclick = async () => {
          close();
          try {
            const prompts = ((await call('library.list', { cwd: s && s.cwd })) || []).filter((i) => !i.kind || i.kind === 'prompt').slice(0, 30);
            const chosen = await pick('Saved prompts', prompts.map((p) => ({ value: p.body || p.title || '', label: p.title || p.id })));
            if (chosen) setDraft(chosen);
          } catch (err) { notice(errText(err), 'error'); }
        };
      },
    });
  }

  // ── send / resume ──────────────────────────────────────────────────────
  async function submit() {
    const s = sessions.get(sessionId);
    if (!s || sending) return;
    if (attach.some((a) => a.uploading)) { notice('Still uploading…'); return; }
    const typed = input.value.trim();
    const prefix = attach.filter((a) => a.path).map((a) => `[Image: ${a.path}]`).join(' ');
    const text = prefix ? prefix + (typed ? ' ' + typed : '') : typed;
    if (!text) return;
    sending = true; renderDock();
    let ok;
    if (!isLive(s) && canResume(s)) {
      ok = await act.resumeWith(sessionId, text);
      if (ok && ok !== sessionId) { clearComposer(); sending = false; ctx.go('#/s/' + encodeURIComponent(ok), true); return; }
    } else {
      ok = await act.send(sessionId, text);
      // The hub started the assistant afresh: follow the message there.
      if (typeof ok === 'string' && ok !== sessionId) {
        const list = pendingSends.get(ok) || [];
        list.push({ text, at: Date.now(), steered: false });
        pendingSends.set(ok, list);
        clearComposer(); sending = false; ctx.go('#/s/' + encodeURIComponent(ok), true); return;
      }
    }
    sending = false;
    if (ok) {
      const list = pendingSends.get(sessionId) || [];
      list.push({ text, at: Date.now(), steered: isWorking(s) });
      pendingSends.set(sessionId, list);
      clearComposer();
      nav.letGo();
      pin.pin();
    }
    render();
  }
  function clearComposer() { input.value = ''; drafts.delete(sessionId); attach = []; renderAtts(); autosize(); }

  // ── render ─────────────────────────────────────────────────────────────
  function renderIsland(s) {
    const st = status(s);
    const c = context(s);
    const model = modelName(modelOf(s)) || (providerOf(s) === 'codex' ? 'Codex' : 'Claude');
    const dot = isWorking(s) ? 'busy' : st.tone;
    island.innerHTML = `<span class="dot t-${dot}"></span><span class="tt">${esc(titleOf(s))}</span>` +
      `<button class="mchip ${providerOf(s) === 'claude' ? '' : 'other'}" data-model aria-label="Model ${esc(model)}">${mark(providerOf(s), 's12')}${esc(model.split(' ').slice(0, 2).join(' '))}${act.canSwitch() && isLive(s) && !readOnlyLookout(s) ? ic('chevron-down', 's12') : ''}</button>` +
      (c ? `<span class="gauge" aria-label="Context ${Math.round(c.pct)}%"><i style="width:${Math.min(100, c.pct)}%;background:var(--wks-${gaugeTone(c.pct)})"></i></span>` : '');
    const n = runningTasks(s);
    $('[data-right]').innerHTML = n
      ? `<button class="tchip" data-tasks aria-label="${n} background task${n === 1 ? '' : 's'}">${ic('square-terminal', 's14')}${n}</button>`
      : `<button class="ibtn round" data-menu aria-label="More">${ic('ellipsis', 's18')}</button>`;
  }

  // When this page saw the session start working, for a turn's running time;
  // 0 when it was already at it.
  let since = 0, rested = false;
  // The message whose reactions are being picked from.
  let picking = '';
  function renderTranscript() {
    const s = sessions.get(sessionId);
    if (!s) return;
    if (!isWorking(s)) { since = 0; rested = !isBlocked(s); }
    else if (rested) { since = Date.now(); rested = false; }
    const turns = turnsOf(s);
    const st = convOf(sessionId);
    editedByKey.clear();
    const asks = [];
    const blocks = transcriptBlocks(turns, { s, asks, open, resolved: resolved.get(sessionId), editedByKey, working: isWorking(s), waiting: isBlocked(s), simple: simpleChat(), partial: st.hasOlder, since,
      reactions: byMessage(st.reactions), picking,
      canReact: s.lookout === true && !readOnlyLookout(s) && !hubDown(s) && can('sessions.react') });
    // Sent messages wait here until the transcript acknowledges them.
    const pend = (pendingSends.get(sessionId) || []).filter((p) => {
      const seen = turns.slice(-8).some((t) => t.role === 'user' && String(t.content || '').trim() === p.text);
      return !seen && Date.now() - p.at < 120000;
    });
    pendingSends.set(sessionId, pend);
    for (const p of pend) {
      asks.push({ block: blocks.length, text: askText({ content: p.text }), answer: '' });
      blocks.push(sentHtml(p.text, p.steered ? 'Sent · the agent reads it at its next step' : 'Sent', true));
    }
    if (!blocks.length) {
      blocks.push(!st.loaded && !(s.conversation && s.conversation.length)
        ? `<div class="empty">${spinner()}<p>Loading the conversation…</p></div>`
        : `<div class="empty">${ic('message-square-plus', 's20 muted')}<b>No messages yet</b><p>${isLive(s) ? 'Say what you want done.' : 'This session has no conversation to show.'}</p></div>`);
    }
    if (st.error && !turns.length) blocks.push(`<div class="empty"><p class="t-error">${esc(st.error)}</p></div>`);
    if (growOnLoad && !st.loadingOlder) { growOnLoad = false; shown += STEP; }
    hiddenBlocks = Math.max(0, blocks.length - shown);
    const visible = blocks.slice(hiddenBlocks);
    total = blocks.length; lead = 0;
    if (hiddenBlocks || st.hasOlder || st.loadingOlder) {
      lead = 1;
      visible.unshift(`<div class="earlier" role="status">${spinner()}<span>Loading earlier messages…</span></div>`);
    }
    // Keep what you are reading where it is when blocks land above it.
    const anchor = pin.pinned ? null : firstVisible();
    patchBlocks(tx, visible);
    tickWorked(tx);
    drawn = true;
    if (pin.pinned) pin.after();
    else if (anchor && anchor.el.isConnected) {
      const moved = anchor.el.offsetTop - anchor.top;
      if (moved) scroll.scrollTop += moved;
    }
    nav.update(asks);
    // A short transcript cannot be scrolled toward its top: fill the screen.
    if ((hiddenBlocks || st.hasOlder) && scroll.scrollHeight <= scroll.clientHeight * 1.5) setTimeout(backfill);
  }
  /** Open or close a turn's work, with its line held where it was tapped. */
  function toggleTurn(button) {
    const key = button.dataset.toggle, top = button.getBoundingClientRect().top, was = total;
    open.has(key) ? open.delete(key) : open.add(key);
    renderTranscript();
    // What opened must not push its own line out of the window of blocks.
    if (hiddenBlocks && total > was) { shown += total - was; renderTranscript(); }
    const line = [...tx.querySelectorAll('.workline > button')].find((b) => b.dataset.toggle === key);
    if (line) { scroll.scrollTop += line.getBoundingClientRect().top - top; pin.sync(); }
    lookAsk();
  }
  function firstVisible() {
    const top = scroll.scrollTop;
    for (const el of tx.children) {
      if (!el.offsetParent || el.classList.contains('earlier')) continue;
      if (el.offsetTop + el.offsetHeight > top) return { el, top: el.offsetTop };
    }
    return null;
  }
  function backfill() {
    if (scroll.scrollTop > scroll.clientHeight * 1.5) return;
    if (hiddenBlocks) { shown += STEP; renderTranscript(); }
    else if (loadOlder(sessionId)) growOnLoad = true;
  }
  let settle = 0;
  scroll.addEventListener('scroll', () => {
    clearTimeout(settle);
    // Moving content under an iOS momentum fling stops the fling: wait for the
    // scroll to settle, unless the top is about to come into view.
    if (scroll.scrollTop < scroll.clientHeight * 0.5) backfill();
    else settle = setTimeout(backfill, 120);
  }, { passive: true });

  function cardsHtml(s) {
    // A linked machine's assistant: read here, controlled only there. What
    // it waits on is named; the controls are not offered.
    if (readOnlyLookout(s)) {
      const waits = s.pendingApproval ? `It is waiting for approval of ${s.pendingApproval.toolName || 'a tool'}.`
        : s.pendingQuestions && s.pendingQuestions.length ? 'It is waiting for an answer.' : '';
      return `<div class="note" data-readonly>${ic('info', 's16 muted')}<div><div class="nt">Read-only here</div><div class="nb">${esc(readOnlyLine(s))}${waits ? ' ' + esc(waits) : ''}</div></div></div>`;
    }
    if (hubDown(s)) {
      return `<div class="note">${ic('wifi-off', 's16 muted')}<div><div class="nt">${esc(hubOf(s))} is offline</div><div class="nb">Last seen ${esc(ago(Date.now() - (offlineHubs.get(hubOf(s)) || Date.now())))}. This session is read-only until its hub reconnects.</div></div></div>`;
    }
    if (isBlocked(s)) return '';
    const notes = [];
    if (!isLive(s) && canResume(s)) {
      const access = act.accessLabel(act.accessWire(providerOf(s) === 'codex' ? 'codex' : 'claude', permissionOf(s)));
      const model = modelName(modelOf(s));
      notes.push(isPaused(s)
        ? `<div class="ns">${ic('pause', 's16')}<div><div class="nt">Paused when the app closed</div><div class="nb">Send a message to pick up where it left off: same conversation${model ? ', ' + esc(model) : ''}, ${esc(access)}.</div></div></div>`
        : `<div class="ns">${ic('circle-stop', 's16')}<div><div class="nt">This session ended</div><div class="nb">Send a message to resume it: same conversation${model ? ', ' + esc(model) : ''}, ${esc(access)}.</div></div></div>`);
    }
    const cold = coldCache(s);
    if (cold && (cold.contextTokens || 0) >= LARGE_CONTEXT && !dismissedCold.has(sessionId + '@' + cold.expiresAt)) {
      const when = ago(Date.now() - cold.expiresAt);
      const head = cold.estimated ? `Cache likely expired ${when} (estimate)` : `Cache expired ${when}`;
      const cost = cold.coldCostUSD != null ? ` (≈${fmtUSD(cold.coldCostUSD)}${cold.warmCostUSD != null ? `, vs ${fmtUSD(cold.warmCostUSD)} warm` : ''})` : '';
      const fresh = ['claude', 'codex'].includes(providerOf(s)) && !s.isWakeTarget && can('launch.spawn');
      notes.push(`<div class="ns cold" data-cold>${ic('snowflake', 's16')}<div class="grow"><div class="nt">${esc(head)}</div>` +
        `<div class="nb">Your next message re-sends ~${esc(fmtTokens(cold.contextTokens))} tokens${esc(cost)}.</div>` +
        (fresh ? `<div class="na"><button class="btn sm" data-fresh>${ic('sparkles', 's14')}Start fresh from a summary</button></div>` : '') +
        `</div><button class="ibtn sm" data-cold-x aria-label="Dismiss">${ic('x', 's14')}</button></div>`);
    }
    if (notes.length) return `<div class="note stack${isPaused(s) ? ' paused' : ''}">${notes.join('<div class="hair"></div>')}</div>`;
    return '';
  }

  // What the agent waits on is the last thing in the chat (native
  // conversation/decisions.rs), and what it becomes once settled is drawn by
  // the transcript in its place.
  function askHtml(s) {
    if (readOnlyLookout(s) || hubDown(s)) return '';
    if (s.pendingQuestions && s.pendingQuestions.length) return questionHtml(s);
    return s.pendingApproval ? approvalHtml(s) : '';
  }
  const askBox = $('[data-ask]'), waiting = $('[data-waiting]');
  const reading = () => ({ top: root.querySelector('.chattop').getBoundingClientRect().bottom, bottom: dock.getBoundingClientRect().top });
  /** Bring the card into view: whole at the end of the chat, or from its first
   *  line when it is taller than the room there is. */
  function toAsk() {
    nav.letGo();
    pin.pin();
    const card = askBox.firstElementChild;
    if (!card) return;
    const box = card.getBoundingClientRect(), room = reading();
    if (box.height > room.bottom - room.top) { scroll.scrollTop += box.top - room.top - 8; pin.sync(); }
    lookAsk();
  }
  /** "Waiting on you" while the card is scrolled out of view. */
  function lookAsk() {
    const card = askBox.firstElementChild, s = sessions.get(sessionId);
    let away = false;
    if (card && s) {
      const box = card.getBoundingClientRect(), room = reading(), shown = Math.min(box.height / 2, 96);
      away = box.top + shown > room.bottom || box.bottom - shown < room.top;
    }
    if (away) {
      const n = (s.pendingQuestions || []).length;
      const html = `<span class="dot"></span><span class="tx">Waiting on you · ${esc(n > 1 ? n + ' questions' : n ? 'Question' : 'Permission · ' + (s.pendingApproval.toolName || 'Tool'))}</span>${ic('arrow-right', 's14')}`;
      if (waiting.innerHTML !== html) waiting.innerHTML = html;
    }
    waiting.hidden = !away;
  }
  scroll.addEventListener('scroll', lookAsk, { passive: true });
  function drawAsk(s) {
    const html = askHtml(s);
    // Rebuilding a card under a focused field would drop the typing.
    const typing = document.activeElement && document.activeElement.matches('[data-qtext]');
    if (!typing) {
      const was = drawnCard;
      if (html !== lastAsk) { askBox.innerHTML = html; lastAsk = html; }
      cardDrawn(s);
      if (drawnCard !== was && drawnCard && pin.pinned) toAsk();
      else if (pin.pinned) pin.after();
    }
    lookAsk();
  }

  // The ticket change this session proposes. The one shown stays until it is
  // put away, decided or not: another in its place would sit under the thumb.
  let ticketShown = '', lastTicket = '';
  const settle_ = settler($('[data-ticket]'));
  function ticketHtml(s) {
    if (hubOf(s) || readOnlyLookout(s)) return '';
    const urgent = !!s.pendingApproval || !!(s.pendingQuestions && s.pendingQuestions.length);
    if (!tickets.mayDecide()) { ticketShown = ''; return tickets.waitingIn(sessionId) && !urgent ? whereHtml() : ''; }
    const p = tickets.find(ticketShown) || tickets.next(sessionId);
    if (!p) return '';
    ticketShown = p.id;
    if (urgent) return tickets.waits(p) ? lineHtml(p) : '';
    const more = (tickets.list || []).filter((o) => o.id !== p.id && tickets.waits(o) && (o.session || {}).id === sessionId).length;
    return cardHtml(p, { chat: true, more });
  }

  // A decision names the card as DRAWN, never the newest state: a request that
  // has already been replaced must not lend its tap to the next one.
  const shownCard = (el) => (el.closest('[data-card]') || { dataset: {} }).dataset.card || '';
  // And a card that has just taken another's place may be under a thumb that
  // was aiming at that one: Allow and Deny wait until it has been up a moment.
  let cardSince = 0, drawnCard = null;
  function cardDrawn(s) {
    const ask = $('[data-ask] [data-card]');
    const now = ask ? cardId(s) || JSON.stringify(s.pendingApproval || s.pendingQuestions) : '';
    if (now && drawnCard !== null && now !== drawnCard) cardSince = Date.now();
    drawnCard = now;
  }

  function approvalHtml(s) {
    const a = s.pendingApproval;
    const input = a.toolInput || {};
    const desc = typeof input.description === 'string' ? input.description : '';
    const body = summarizeInput(input);
    const details = open.has('approval');
    const allowed = can('sessions.approve');
    // Claude finished planning: the plan itself, readable (native
    // `render_plan_card`).
    const plan = a.toolName === 'ExitPlanMode' && typeof input.plan === 'string' ? input.plan.trim() : '';
    if (plan) {
      return `<div class="ask plan" data-card="${esc(cardId(s))}" role="region" aria-label="Plan ready">
      <div class="ah"><span class="dot"></span>Plan ready · review it before Claude starts</div>
      <div class="planbody prose">${renderMarkdown(plan)}</div>
      <div class="row2 ratio"><button class="btn block" data-approve="no"${allowed ? '' : ' disabled'}>Keep planning</button><button class="btn block primary" data-approve="yes"${allowed ? '' : ' disabled'}>Approve plan</button></div>
      ${allowed ? '' : '<div class="faint small">This device’s token cannot approve tools.</div>'}
    </div>`;
    }
    return `<div class="ask" data-card="${esc(cardId(s))}" role="region" aria-label="Needs approval">
      <div class="ah"><span class="dot"></span>Needs approval</div>
      <div class="ap">${ic(/bash|shell|command/i.test(a.toolName || '') ? 'square-terminal' : 'shield-check', 's18 t-accent')}<div><div class="tn">${esc(a.toolName || 'Tool')}</div>${desc ? `<div class="td muted">${esc(desc)}</div>` : ''}</div></div>
      ${body ? `<div class="codeblock"><pre>${esc(body)}</pre></div>` : ''}
      <button class="disc" data-details>${ic(details ? 'chevron-down' : 'chevron-right', 's14')}Details</button>
      ${details ? `<pre class="tout">${esc(JSON.stringify(input, null, 2))}</pre>` : ''}
      <div class="row2 ratio"><button class="btn block" data-approve="no"${allowed ? '' : ' disabled'}>Deny</button><button class="btn block primary" data-approve="yes"${allowed ? '' : ' disabled'}>Allow once</button></div>
      ${allowed ? '' : '<div class="faint small">This device’s token cannot approve tools.</div>'}
    </div>`;
  }

  function questionHtml(s) {
    const questions = s.pendingQuestions;
    const q = qs(s);
    q.page = Math.min(q.page, questions.length - 1);
    const qi = q.page;
    const question = questions[qi];
    const picks = q.picks.get(qi) || new Set();
    const n = questions.length;
    const done = questions.filter((_, i) => answeredQ(q, i)).length;
    const opts = (question.options || []).map((o, oi) => `<button class="opt${picks.has(oi) ? ' on' : ''}" data-q="${qi}" data-opt="${oi}" aria-pressed="${picks.has(oi)}">
        <span class="num">${oi + 1}</span><span><span class="ot">${esc(o.label)}</span>${o.description ? `<span class="od">${esc(o.description)}</span>` : ''}</span></button>`).join('');
    const can_ = can('sessions.answer');
    return `<div class="ask" data-card="${esc(cardId(s))}" role="region" aria-label="Needs your input">
      <div class="ah"><span class="dot"></span>Needs your input${n > 1 ? ` · ${n} questions` : ''}${n > 1 ? `<span class="r">${done} of ${n} answered</span>` : ''}</div>
      <div class="qh">${n > 1 ? `<span class="overline">${qi + 1} of ${n}${question.header ? ' · ' + esc(question.header) : ''}</span>` : question.header ? `<span class="overline">${esc(question.header)}</span>` : ''}
        <span class="muted small">${question.multiSelect ? 'Choose any' : 'Choose one'}</span></div>
      <div class="q">${esc(question.question)}</div>
      <div class="opts">${opts}</div>
      <input class="qother" data-qtext="${qi}" placeholder="Or type a different answer" value="${esc(q.text.get(qi) || '')}" aria-label="Or type a different answer">
      <div class="af" data-qfooter>${footerHtml(s, q, can_)}</div>
    </div>`;
  }
  function footerHtml(s, q, allowed) {
    const n = s.pendingQuestions.length, qi = q.page;
    const left = s.pendingQuestions.filter((_, i) => !answeredQ(q, i)).length;
    const pager = n > 1 ? `<span class="pager">${s.pendingQuestions.map((_, i) => `<i class="${i === qi ? 'on' : answeredQ(q, i) ? 'done' : ''}"></i>`).join('')}</span>` : '';
    const hint = left ? `Answer ${left} more question${left === 1 ? '' : 's'} to send` : 'Ready to send';
    const last = qi === n - 1 || (left === 0);
    const btn = !allowed ? '<button class="btn sm" disabled>Read only</button>'
      : !last ? `<button class="btn sm primary" data-qnext${answeredQ(q, qi) ? '' : ' disabled'}>Next ${ic('arrow-right', 's14')}</button>`
      : `<button class="btn sm primary" data-qsend${left ? ' disabled' : ''}>${n > 1 ? 'Send answers' : 'Send answer'}</button>`;
    return `${qi > 0 ? `<button class="ibtn sm" data-qprev aria-label="Previous question">${ic('chevron-left', 's16')}</button>` : ''}${pager}<span class="grow">${esc(hint)}</span>` +
      `${allowed && can('sessions.signal') ? '<button class="btn sm quiet" data-decline>Decline</button>' : ''}${btn}`;
  }
  function renderDockFooter() {
    const s = sessions.get(sessionId);
    const f = root.querySelector('[data-qfooter]');
    if (s && f && s.pendingQuestions) f.innerHTML = footerHtml(s, qs(s), can('sessions.answer'));
  }

  let lastCards = '', lastAsk = '';
  function renderDock() {
    const s = sessions.get(sessionId);
    if (!s) return;
    const cards = cardsHtml(s);
    if (cards !== lastCards) { $('[data-cards]').innerHTML = cards; lastCards = cards; }
    drawAsk(s);
    const ticket = ticketHtml(s);
    if (ticket !== lastTicket) {
      const box = $('[data-ticket]'), read = box.querySelector('.tk-body');
      const at = read ? read.scrollTop : 0, of = read && read.closest('[data-tk-key]').dataset.tkKey;
      box.innerHTML = ticket; lastTicket = ticket;
      const body = box.querySelector('.tk-body');
      if (body && body.closest('[data-tk-key]').dataset.tkKey === of) body.scrollTop = at;
    }
    const live = isLive(s), working = isWorking(s), resumable = !live && canResume(s);
    const lookoutHere = readOnlyLookout(s);
    $('[data-composer]').hidden = lookoutHere;
    const readOnly = lookoutHere || hubDown(s) || (!live && !resumable) || !can(resumable ? 'launch.spawn' : 'sessions.sendMessage');
    input.disabled = readOnly;
    input.placeholder = hubDown(s) ? 'Hub offline' : !live && !resumable ? 'This session has ended' : resumable ? 'Send a message to resume…' : working ? 'Add to the queue…' : 'Ask anything, or describe a task…';
    const hasText = !!input.value.trim() || attach.some((a) => a.path);
    $('[data-send]').innerHTML = lookoutHere ? ''
      : working && !hasText
      ? `<button class="send stop" data-stop aria-label="Stop">${ic('square', 's14')}</button>`
      : `<button class="send${hasText && !sending && !readOnly ? '' : ' off'}" data-send aria-label="${resumable ? 'Resume and send' : 'Send'}"${hasText && !sending && !readOnly ? '' : ' disabled'}>${sending ? spinner() : ic('arrow-up', 's18')}</button>`;
    // status line
    let line = '';
    if (!bus.connected) line = `<span class="t-warning">${offlineLabel()}</span>`;
    else if (working) {
      // The turn started at the last message you sent, when the transcript
      // has it; otherwise when this phone first saw it working.
      if (!workingSince.has(sessionId)) workingSince.set(sessionId, Date.now());
      const lastUser = [...turnsOf(s)].reverse().find((t) => t.role === 'user' && t.timestamp);
      const since = lastUser && Date.now() - lastUser.timestamp < 6 * 3600000 ? lastUser.timestamp : workingSince.get(sessionId);
      const rest = restingLeft(s);
      line = rest
        ? `${spinner()}<span>Resting · next check in ${esc(fmtElapsed(rest))}</span>${hasText ? '<span class="r">Sending wakes it</span>' : ''}`
        : `${spinner()}<span>Working · ${esc(fmtElapsed(Date.now() - since))}</span>${hasText ? '<span class="r">Queues until this turn ends</span>' : ''}`;
    } else if (s.pendingApproval) line = '<span>Waiting for approval…</span>';
    else if (s.pendingQuestions && s.pendingQuestions.length) line = '<span>Waiting for your answer…</span>';
    else if (resumable) line = isPaused(s) ? '<span class="t-accent">Paused</span><span>· sending resumes this session</span>' : '<span>Ended · sending resumes this session</span>';
    else if (!live) line = '<span>Ended</span>';
    if (!working) workingSince.delete(sessionId);
    $('[data-line]').innerHTML = line;
    markCut($('[data-ticket]'));
    settle_.after();
  }

  function render() {
    const s = sessions.get(sessionId);
    if (!s) {
      // A reseed can drop the row for a moment: keep what is already drawn.
      if (!drawn) patchBlocks(tx, [`<div class="empty">${spinner()}<p>Looking for this session…</p></div>`]);
      return;
    }
    if (isArchived(sessionId)) island.classList.add('archived'); else island.classList.remove('archived');
    renderIsland(s);
    renderTranscript();
    renderDock();
  }

  watchConversation(sessionId);
  renderAtts();
  render();
  pin.pin();
  const tick = setInterval(() => { if (document.visibilityState === 'visible') { renderDock(); tickWorked(tx); } }, 1000);
  return {
    update(ids) {
      if (ids.has('*') || ids.has(sessionId)) render();
      else renderDock();
    },
    destroy() { clearInterval(tick); settle_.stop(); clearTimeout(settle); nav.destroy(); ro.disconnect(); watchConversation(''); },
    sessionId,
  };
}

