// Chat: native's conversation in a phone. A title island at the top (tap it
// for the session menu), the transcript ending in whatever needs you (question
// / approval), and a dock with the paused + cache-cold note and the composer.
import { bus, can, call, isOperator, offlineLabel, awayText, reconnectNow, linkFor, machineKey, machineName, ownMethod } from '../bus.js';
import {
  sessions, status, isLive, isWorking, isPaused, canResume, hubDown, online, hubOf, offlineHubs, readOnlyLookout, readOnlyLine, titleOf, modelOf,
  providerOf, permissionOf, context, gaugeTone, coldCache, LARGE_CONTEXT, turnsOf, convOf, watchConversation, pastMissing, isDeleted, DELETED, emptyChat,
  resolved, questionSig, cardId, runningTasks, isArchived, isBlocked, siteAsk, needsYou, drafts, loadOlder, earlierOf, restingLeft,
} from '../store.js';
import { markSeen } from '../sidebar.js';
import { esc, ic, mark, spinner, fmtElapsed, fmtTokens, fmtUSD, ago, modelName, providerName, errText, copyText } from '../util.js';
import { chatRows, isNewLine, transcriptBlocks, askText, sentHtml, switchHtml, tickWorked } from './transcript.js';
import { chatLines, dayOf, reaches, reading as startReading } from '../lines.js';
import { markRead, readUpTo } from '../readmark.js';
import { mountTurnNav } from './turnnav.js';
import { mountMatch } from './match.js';
import { chatHash, childHash } from '../search.js';
import { unsentHtml, unsentClick, backToDraft } from './unsent.js';
import { submit as post, leaving, onSent, pendingSends, saidTimes } from '../outbox.js';
import { simpleChat } from '../simple.js';
import { wasAdded } from '../pulls.js';
import { byMessage } from '../reactions.js';
import * as act from '../actions.js';
import { notice, stickToBottom, sheet, pick, patchBlocks, setHtml } from '../ui.js';
import { openMenu, openModelPicker, openHandoff, openChanges, openTurn, openDiff } from './island.js';
import { followTurns, askFiles } from '../changes.js';
import { pictures, openFile } from '../files.js';
import { queueHtml, queueClick, canQueue, enqueue } from './queue.js';
import { stuckHtml, stuckClick } from './stuck.js';
import { planFor, planLine, openPlan, refreshPlan } from './plan.js';
import { openTasks } from './tasks.js';
import * as tickets from '../tickets.js';
import * as sites from '../sites.js';
import { approvalBody, planOf } from './approval.js';
import { cardHtml, lineHtml, whereHtml, cardClick, settler, markCut } from './tickets.js';

const CARD_SETTLE_MS = 700;       // as the ticket cards' (tickets.js)
const dismissedCold = new Set();  // sessionId@expiresAt
const qstate = new Map();         // sessionId -> {sig, page, picks: Map<qi, Set<oi>>, text: Map<qi, string>}
const workingSince = new Map();   // sessionId -> first seen working (for "Working · 18s")
// The transcript is windowed: the newest WINDOW blocks render first and older
// ones join, STEP at a time, as you scroll toward them — from memory while the
// store holds them, then a page at a time from the hub.
const WINDOW = 60;
const STEP = 40;
// Pages read to find where the unseen messages start; past them the line goes
// over the oldest message held.
const PAGES_TO_LINE = 5;
// Away for less than this was a glance elsewhere: a line read to the end stays.
const GLANCE_MS = 5 * 60000;
// A connection that dropped for no longer than this missed nothing.
const BLIP_MS = 30000;

/** `params`: `q` and `at` of a message to open at (search.js). */
export function mount(root, ctx, sessionId, params = new URLSearchParams()) {
  root.innerHTML = `<div class="screen chat">
    <div class="chattop">
      <button class="ibtn round" data-back aria-label="Back">${ic('chevron-left', 's20')}</button>
      <div class="island" data-island role="button" tabindex="0" aria-label="Session menu"></div>
      <span data-right></span>
    </div>
    <div class="transcript scrolly" data-scroll><div class="thread" data-tx></div><div class="asking" data-ask></div></div>
    <div class="dock" data-dock>
      <button class="waiting" data-waiting hidden></button>
      <button class="waiting next" data-next hidden></button>
      <div data-ticket></div>
      <div data-stuckbox></div>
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
  let gone = false;   // left: an answer still on its way moves nothing here
  // `own`: of `total`, those of this session, not of ones it goes on from.
  // `kept`: how many more are drawn because you read further up.
  let own = 0, kept = 0;
  let shown = WINDOW, hiddenBlocks = 0, growOnLoad = false, drawn = false;
  let total = 0, lead = 0;   // blocks in the whole transcript; elements drawn above the window's first
  const elementOf = (ask) => (ask.block < hiddenBlocks ? null : tx.children[ask.block - hiddenBlocks + lead]);
  // With a few blocks above it, so arriving does not itself load more.
  const reveal = (ask) => { if (ask.block < hiddenBlocks) { shown = total - ask.block + STEP; renderTranscript(); } };
  const on = params.get('on') || '';
  const match = mountMatch({ at: Number(params.get('at')) || 0, q: params.get('q') || '', scroll, tx, pin, elementOf, reveal, loadOlder: () => loadOlder(sessionId), connected: () => linkFor(sessions.get(sessionId)).connected, again: () => renderTranscript() });
  // Capturing: before the pill moves the reader itself.
  dock.addEventListener('click', (e) => { if (e.target.closest('.turnnav')) match.stop(); }, true);
  // It opens there once: Back to this chat, or a reload, is not another search.
  if (match.seeking) history.replaceState(history.state, '', chatHash(sessionId, on));
  const nav = mountTurnNav({
    dock, scroll, pin, elementOf, reveal,
    older: () => convOf(sessionId),
    loadOlder: () => loadOlder(sessionId),
  });

  input.value = drafts.get(sessionId) || '';
  const autosize = () => { input.style.height = 'auto'; input.style.height = Math.min(input.scrollHeight, 160) + 'px'; };
  input.addEventListener('input', () => { drafts.set(sessionId, input.value); autosize(); renderDock(); });
  autosize();
  // It is below what was begun, out of the few lines the box shows.
  if (wasAdded(sessionId)) {
    input.setSelectionRange(input.value.length, input.value.length);
    input.scrollTop = input.scrollHeight;
    notice('Added under the message you had begun. Nothing is sent yet.');
  }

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
    // A button on the card is meant now: a field left focused (iOS keeps it so)
    // would hold the card as it was drawn.
    if (askBox.contains(t) && askBox.contains(document.activeElement)) document.activeElement.blur();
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
    if (t.dataset.open) { ctx.go(chatHash(t.dataset.open, t.dataset.on)); return; }
    if (t.dataset.childOpen) { ctx.go(childHash(t.dataset.childOpen, t.dataset.agent, on)); return; }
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
    if (t.dataset.path && s) { openFile(sessionId, t.dataset.path); return; }
    if (t.dataset.unsent) { unsentClick(t, (text) => setDraft(backToDraft(sessionId, text))); return; }
    if (t.dataset.queue && s) { queueClick(t, s); return; }
    if (t.dataset.stuckDo || t.dataset.stuckX) { stuckClick(t, sessionId); return; }
    if (t.hasAttribute('data-plan')) { openPlan(sessionId); return; }
    if (t.hasAttribute('data-retry')) { reconnectNow(); return; }
    if (t.dataset.turn && s) { openTurn(s, Number(t.dataset.turn), editedByKey.get(t.dataset.changes)); return; }
    if (t.dataset.changes && s) { openChanges(s, editedByKey.get(t.dataset.changes)); return; }
    if (t.dataset.model !== undefined && s) { openModelPicker(s); return; }
    if (t.hasAttribute('data-tasks') && s) { openTasks(s, { go: ctx.go }); return; }
    if (t.hasAttribute('data-menu') && s) { openMenu(s, { go: ctx.go, onDraft: setDraft }); return; }
    if (t.hasAttribute('data-plus')) { plusSheet(); return; }
    if (t.hasAttribute('data-waiting')) { toAsk(); return; }
    if (t.hasAttribute('data-next')) { const next = othersWaiting()[0]; if (next) ctx.go('#/s/' + encodeURIComponent(next.sessionId), true); return; }
    if (t.hasAttribute('data-send')) { submit(); return; }
    if (t.hasAttribute('data-later')) { submit(true); return; }
    if (t.hasAttribute('data-stop') && s) { act.interrupt(sessionId); return; }
    if (t.dataset.rmAtt) { attach = attach.filter((a) => a.id !== t.dataset.rmAtt); renderAtts(); renderDock(); return; }
    if (t.dataset.approve && s) {
      if (justSwapped()) return;
      const yes = t.dataset.approve === 'yes', plan = planOf(s.pendingApproval);
      const reason = !yes && note ? note.text.trim() : '';
      t.disabled = true;
      if (await act.approve(sessionId, t.dataset.approve, shownCard(t), { always: t.dataset.always, reason, said: plan && (yes ? 'Plan approved' : 'Kept planning') })) { note = null; decided = true; renderDock(); }
      else t.disabled = false;
      return;
    }
    if (t.dataset.site && s) {
      if (justSwapped()) return;
      t.disabled = true;
      if (await act.decideSite(sessionId, shownCard(t), t.dataset.site === 'yes')) { decided = true; renderDock(); }
      else t.disabled = false;
      return;
    }
    if (t.hasAttribute('data-note-open')) { note = { key: drawnCard, text: '' }; renderDock(); $('[data-note]')?.focus(); return; }
    if (t.hasAttribute('data-note-x')) { note = null; renderDock(); return; }
    if (t.hasAttribute('data-details')) { open.has('approval') ? open.delete('approval') : open.add('approval'); renderDock(); return; }
    if (t.dataset.opt !== undefined && s) { pickOption(s, Number(t.dataset.q), Number(t.dataset.opt)); return; }
    if (t.hasAttribute('data-qnext')) { const q = qs(sessions.get(sessionId)); q.page++; renderDock(); return; }
    if (t.hasAttribute('data-qprev')) { const q = qs(sessions.get(sessionId)); q.page = Math.max(0, q.page - 1); renderDock(); return; }
    if (t.hasAttribute('data-qsend') && s) { sendAnswers(s, shownCard(t)); return; }
    if (t.hasAttribute('data-decline') && s) {
      if (!justSwapped() && await act.declineQuestion(sessionId, shownCard(t))) { decided = true; renderDock(); }
      return;
    }
    if (t.hasAttribute('data-fresh') && s) { openHandoff(s, { fresh: true, go: ctx.go }); return; }
    if (t.hasAttribute('data-cold-x') && s) { dismissedCold.add(sessionId + '@' + s.promptCache.expiresAt); renderDock(); return; }
    if (t.hasAttribute('data-open-parent')) { ctx.back(); return; }
  });
  root.addEventListener('input', (e) => {
    const el = e.target.closest('[data-qtext]');
    if (note && e.target.matches('[data-note]')) note.text = e.target.value;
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
    if (ok) { qstate.delete(sessionId); decided = true; renderDock(); }
  }

  // ── attachments ────────────────────────────────────────────────────────
  async function attachFiles(files) {
    if (!can('files.upload', sessions.get(sessionId))) { notice('Attaching needs a token that can upload files', 'warning'); return; }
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
        <button class="mi" data-photo${can('files.upload', sessions.get(sessionId)) ? '' : ' disabled'}>${ic('image')}Photo or screenshot</button>
        <button class="mi" data-lib${can('library.list', sessions.get(sessionId)) ? '' : ' disabled'}>${ic('book-open')}Saved prompt</button>
      </div>`, {
      label: 'Add to message',
      bind(el, close) {
        el.querySelector('[data-photo]').onclick = () => { close(); $('[data-file]').click(); };
        el.querySelector('[data-lib]').onclick = async () => {
          close();
          try {
            const prompts = ((await call(ownMethod(s, 'library.list'), { cwd: s && s.cwd })) || []).filter((i) => !i.kind || i.kind === 'prompt').slice(0, 30);
            const chosen = await pick('Saved prompts', prompts.map((p) => ({ value: p.body || p.title || '', label: p.title || p.id })));
            // Under what is already written, never over it.
            if (chosen) setDraft((input.value.trim() ? input.value.trimEnd() + '\n\n' : '') + chosen);
          } catch (err) { notice(errText(err), 'error'); }
        };
      },
    });
  }

  // ── send / resume ──────────────────────────────────────────────────────
  /** Send what is written, or (`later`) leave it for when the turn ends. */
  async function submit(later = false) {
    const s = sessions.get(sessionId);
    if (!s || sending) return;
    if (attach.some((a) => a.uploading)) { notice('Still uploading…'); return; }
    const raw = input.value, typed = raw.trim(), went = attach.filter((a) => a.path);
    const prefix = went.map((a) => `[Image: ${a.path}]`).join(' ');
    const text = prefix ? prefix + (typed ? ' ' + typed : '') : typed;
    if (!text) return;
    // What cannot be sent now is kept, and sent when the hub answers.
    if (!later && !(!isLive(s) && !isPaused(s) && canResume(s))) {
      if (!post(sessionId, text)) return;
      clearSent(raw, went);
      ownSend();
      render();
      return;
    }
    sending = true; renderDock();
    let ok;
    if (later) {
      ok = await enqueue(sessionId, text);
      sending = false;
      if (ok) clearSent(raw, went);
      render();
      return;
    }
    const had = saidTimes(turnsOf(s), text);
    const said = {};
    ok = await act.resumeWith(sessionId, text, said);
    // Resumed without it: it stays in the composer (the notice says why).
    if (ok && (said.refused || said.unknown)) {
      sending = false;
      if (ok !== sessionId) { drafts.delete(sessionId); drafts.set(ok, input.value); if (!gone) ctx.go('#/s/' + encodeURIComponent(ok), true); return; }
      render();
      return;
    }
    if (ok && ok !== sessionId) { clearSent(raw, went, ok); sending = false; if (!gone) ctx.go('#/s/' + encodeURIComponent(ok), true); return; }
    sending = false;
    if (ok) {
      const list = pendingSends.get(sessionId) || [];
      list.push({ text, at: Date.now(), steers: false, had });
      pendingSends.set(sessionId, list);
      clearSent(raw, went);
      ownSend();
    }
    render();
  }
  /** You wrote: the end of the chat is where to look. */
  function ownSend() { justSent = true; nav.letGo(); match.stop(); pin.pin(); }
  // The hub started the assistant afresh: follow the message there.
  const unhear = onSent(({ session, to }) => {
    if (session !== sessionId || to === session || gone) return;
    // What was written since goes along.
    if (input.value.trim()) { drafts.set(to, input.value); drafts.delete(sessionId); input.value = ''; }
    ctx.go('#/s/' + encodeURIComponent(to), true);
  });
  /** Take what was sent out of the composer and leave what was written or
   *  attached since. `to`: the session the chat moves on to, if another. */
  function clearSent(raw, went, to = sessionId) {
    const now = input.value;
    const rest = now === raw ? '' : now.startsWith(raw) ? now.slice(raw.length).trimStart() : now;
    drafts.delete(sessionId);
    if (rest) drafts.set(to, rest);
    if (to !== sessionId) return;
    input.value = rest;
    attach = attach.filter((a) => !went.includes(a));
    renderAtts(); autosize();
  }

  // ── render ─────────────────────────────────────────────────────────────
  function renderIsland(s) {
    const st = status(s);
    const c = context(s);
    const model = modelName(modelOf(s)) || providerName(providerOf(s));
    const dot = isWorking(s) && !siteAsk(s) ? 'busy' : st.tone;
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
  let workingFrom = 0, rested = false;
  const recorded = followTurns(sessionId, () => renderTranscript());
  const asked = askFiles(sessionId, () => renderTranscript());
  const pics = pictures(scroll, sessionId, () => pin.after());
  // The message whose reactions are being picked from.
  let picking = '';
  let drawnShown = shown, drawnFirst = 0;

  // ── where a day and the unseen messages start (lines.js) ───────────────
  const read = startReading();
  // `heard`: the hub's mark as last taken in. `since`: a message from before
  // it was not watched arriving. `land`: go to the unseen line when it shows.
  let heard = null, front = false, left = 0, since = 0, connected = false, land = false, justSent = false;
  let pages = 0, marked = '', today = 0;
  /** Follow what has been seen of the chat, and keep the hub's mark of it. */
  function readOn(rows, s) {
    const now = Date.now(), was = front;
    const up = linkFor(s).connected;
    if (!up || !convOf(sessionId).loaded) { connected = connected && up; return; }
    if (!connected) { connected = true; since = Math.max(since, now - BLIP_MS); }
    front = document.visibilityState === 'visible';
    if (front && !was) since = now;
    if (was && !front) left = now;
    const latest = (kind) => rows.reduce((at, r) => (!kind || r.kind === kind ? Math.max(at, r.at) : at), 0);
    const newest = latest(), message = latest('message'), hub = readUpTo(sessionId);
    if (!read.opened) {
      // The hub's mark is read before this page moves it.
      if (!front || hub === undefined || !rows.length) return;
      read.open(hub, newest, message);
      heard = hub; land = true;
    } else {
      if (hub !== undefined && hub !== heard) { heard = hub; if (hub) read.elsewhere(hub); }
      const late = message > read.seen && message < since;
      if (justSent) { read.sent(newest); land = false; } else if (front && (!was || late)) {
        read.look(newest, message, false, false);
        if (read.back(newest, !late && now - left < GLANCE_MS) && pin.pinned) land = true;
      } else read.look(newest, message, front && pin.pinned, front);
    }
    justSent = false;
    const mark = message + (isWorking(s) ? '+' : '');
    if (front && read.seen >= message && mark !== marked) {
      marked = mark;
      markRead(sessionId, newest).catch(() => { if (marked === mark) marked = ''; });
    }
  }
  /** The lines over the session's own turns. */
  function linesFor(rows, st, before) {
    let unseen = read.unseen, some = false;
    if (unseen && st.hasOlder && !reaches(rows, unseen[0])) {
      if (pages < PAGES_TO_LINE) {
        if (!st.loadingOlder) { pages++; setTimeout(() => loadOlder(sessionId)); }
        unseen = null;
      }
      some = true;
    }
    const lines = chatLines(rows, { before, unseen, today });
    // Some are older than what is held, so they are not all counted.
    if (some) for (const l of lines.values()) if (l.unseen) l.unseen = 'some';
    return lines;
  }
  /** Go to the unseen line, once, unless it is on the screen already. */
  function goToNew(ix) {
    if (!land || !read.unseen || match.seeking || match.landed) { land = false; return; }
    if (!pin.pinned) { land = false; return; }
    const el = ix >= 0 && tx.children[ix - hiddenBlocks + lead];
    if (!el) return;   // an older page is on its way
    land = false;
    const top = el.offsetTop - parseFloat(getComputedStyle(scroll).paddingTop);
    if (top < scroll.scrollTop) { scroll.scrollTop = top; pin.sync(); }
  }
  function renderTranscript() {
    const s = sessions.get(sessionId);
    if (!s) return;
    if (!isWorking(s)) { workingFrom = 0; rested = !isBlocked(s); }
    else if (rested) { workingFrom = Date.now(); rested = false; }
    const turns = turnsOf(s);
    const st = convOf(sessionId);
    editedByKey.clear();
    const asks = [], marks = [], unknown = [];
    const shape = { working: isWorking(s), waiting: isBlocked(s), simple: simpleChat(), switched: !!s.continuesFrom };
    const rows = chatRows(turns, shape);
    today = dayOf(Date.now());
    readOn(rows, s);
    // Its first message is in view: what came before the switch goes above it.
    const before = st.loaded && !st.hasOlder && !st.loadingOlder ? earlierOf(s) : null;
    let day = st.hasOlder || (s.continuesFrom && !(before && before.parts.length)) ? 'unread' : undefined;
    const partLines = before ? before.parts.map((part, i) => {
      const partRows = chatRows(part.turns, { simple: simpleChat(), switched: i > 0 });
      const lines = chatLines(partRows, { before: part.cut && day === undefined ? 'unread' : day, today });
      const last = partRows.reduce((at, r) => (r.kind === 'quiet' || !r.at ? at : Math.max(at, dayOf(r.at))), typeof day === 'number' ? day : 0);
      day = last || day;
      return lines;
    }) : [];
    const blocks = transcriptBlocks(turns, { ...shape, lines: linesFor(rows, st, day), today, s, asks, marks, said: match.wanted, open, resolved: resolved.get(sessionId), editedByKey, recorded: recorded.turns, older: asked, unknown, partial: st.hasOlder, since: workingFrom,
      reactions: byMessage(st.reactions), picking,
      canReact: s.lookout === true && !readOnlyLookout(s) && !hubDown(s) && can('sessions.react', s) });
    // Sent messages wait here until the transcript acknowledges them.
    const pend = (pendingSends.get(sessionId) || []).filter((p) => {
      return saidTimes(turns, p.text) <= p.had && Date.now() - p.at < 120000;
    });
    pendingSends.set(sessionId, pend);
    for (const p of pend) {
      asks.push({ block: blocks.length, text: askText({ content: p.text }), answer: '' });
      blocks.push(sentHtml(p.text, p.steers ? 'Sent · the agent reads it at its next step' : 'Sent', true));
    }
    for (const e of leaving(sessionId)) {
      asks.push({ block: blocks.length, text: askText({ content: e.text }), answer: '' });
      blocks.push(sentHtml(e.text, 'Sending…', true));
    }
    // A page of nothing but files that changed says nothing: older ones come.
    if (!blocks.length && !st.hasOlder && !st.loadingOlder) {
      blocks.push(!st.loaded && !(s.conversation && s.conversation.length)
        ? `<div class="empty">${spinner()}<p>Loading the conversation…</p></div>`
        : isDeleted(s) ? `<div class="empty"><p>${DELETED}</p></div>`
        : emptyChat(s) ? `<div class="empty"><p>${emptyChat(s)}</p></div>`
        : `<div class="empty">${ic('message-square-plus', 's20 muted')}<b>No messages yet</b><p>${isLive(s) ? 'Say what you want done.' : 'This session has no conversation to show.'}</p></div>`);
    }
    if (st.error && !turns.length) blocks.push(`<div class="empty"><p class="t-error">${esc(st.error)}</p></div>`);
    const mine = blocks.length;
    if (before) {
      const above = [];
      if (before.error) above.push(`<div class="empty"><p class="t-error">Could not load the earlier part: ${esc(before.error)}</p></div>`);
      before.parts.forEach((part, i) => {
        if (part.cut) above.push('<div class="partcut muted">Older messages of this part are in its History</div>');
        const said = [], began = [], from = above.length;
        above.push(...transcriptBlocks(part.turns, { s: part.s, asks: said, marks: began, said: match.wanted, open, editedByKey, working: false, simple: simpleChat(), partial: part.cut, switched: i > 0, lines: partLines[i], today }));
        for (const a of [...said, ...began]) a.block += from;
        above.marks = [...(above.marks || []), ...began];
        above.asks = [...(above.asks || []), ...said];
        above.push(switchHtml(i + 1 < before.parts.length ? before.parts[i + 1].s : s));
      });
      for (const a of [...asks, ...marks, ...unknown]) a.block += above.length;
      marks.unshift(...(above.marks || []));
      asks.unshift(...(above.asks || []));
      blocks.unshift(...above);
    }
    // Going there, its line has to be drawn, with a few blocks above it.
    const fresh = blocks.findIndex(isNewLine);
    if (land && fresh >= 0) shown = Math.max(shown, blocks.length - fresh + STEP);
    if (growOnLoad && !st.loadingOlder) { growOnLoad = false; shown += STEP; }
    // Who reads further up keeps what is drawn there, whatever comes below.
    const earlier = st.windowFirst > 0 && st.windowFirst < drawnFirst;
    const came = pin.pinned ? -kept : drawn && !earlier ? Math.max(-kept, mine - own) : 0;
    own = mine; kept += came; shown += came; drawnShown += came;
    hiddenBlocks = Math.max(0, blocks.length - shown);
    asked.want(s, st.space, unknown.filter((u) => u.block >= hiddenBlocks));
    const visible = blocks.slice(hiddenBlocks);
    total = blocks.length; lead = 0;
    if (hiddenBlocks || st.hasOlder || st.loadingOlder || (before && before.loading)) {
      lead = 1;
      visible.unshift(`<div class="earlier" role="status">${spinner()}<span>Loading earlier messages…</span></div>`);
    }
    // Keep what you are reading where it is when blocks land above it.
    const anchor = pin.pinned ? null : firstVisible();
    const below = scroll.scrollHeight - scroll.scrollTop;
    const older = shown > drawnShown || earlier;
    drawnShown = shown; drawnFirst = st.windowFirst || 0;
    patchBlocks(tx, visible);
    tickWorked(tx);
    pics.look();
    drawn = true;
    if (pin.pinned) pin.after();
    else if (anchor && anchor.el.isConnected) {
      const moved = anchor.el.offsetTop - anchor.top;
      if (moved) scroll.scrollTop += moved;
    } else if (anchor && older) {
      // The block being read was itself drawn again, as when the earlier part
      // of one long turn joins it: what is below you did not change.
      scroll.scrollTop = scroll.scrollHeight - below;
    }
    goToNew(fresh);
    nav.update(asks);
    if (match.seeking) match.update(marks, st, turns);
    // A short transcript cannot be scrolled toward its top: fill the screen.
    if ((hiddenBlocks || st.hasOlder) && scroll.scrollHeight <= scroll.clientHeight * 1.5) setTimeout(backfill);
  }
  /** Open or close a turn's work, with its line held where it was tapped. */
  function toggleTurn(button) {
    const key = button.dataset.toggle, top = button.getBoundingClientRect().top, hid = hiddenBlocks;
    open.has(key) ? open.delete(key) : open.add(key);
    renderTranscript();
    // What opened must not push its own line out of the window of blocks.
    if (hiddenBlocks > hid) { shown += hiddenBlocks - hid; renderTranscript(); }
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
  let settle = 0, atEnd = true;
  scroll.addEventListener('scroll', () => {
    // Scrolled back to the end: what came meanwhile is seen now.
    if (pin.pinned !== atEnd) { atEnd = pin.pinned; if (atEnd) setTimeout(renderTranscript); }
    clearTimeout(settle);
    // Moving content under an iOS momentum fling stops the fling: wait for the
    // scroll to settle, unless the top is about to come into view.
    if (scroll.scrollTop < scroll.clientHeight * 0.5) backfill();
    else settle = setTimeout(backfill, 120);
  }, { passive: true });

  /** Nothing has answered for a while: why that may be. */
  const awayHtml = () => { const why = awayText(); return why ? `<div class="note row" data-away>${ic('wifi-off', 's16 muted')}<div class="grow"><div class="nb">${esc(why)}</div></div><button class="btn sm" data-retry>Try again</button></div>` : ''; };
  function cardsHtml(s) {
    // A linked machine's assistant: read here, controlled only there. What
    // it waits on is named; the controls are not offered.
    if (readOnlyLookout(s)) {
      const waits = s.pendingApproval ? `It is waiting for approval of ${s.pendingApproval.toolName || 'a tool'}.`
        : s.pendingQuestions && s.pendingQuestions.length ? 'It is waiting for an answer.'
          : siteAsk(s) ? `Its browser is waiting to open ${siteAsk(s).site}.` : '';
      return `<div class="note" data-readonly>${ic('info', 's16 muted')}<div><div class="nt">Read-only here</div><div class="nb">${esc(readOnlyLine(s))}${waits ? ' ' + esc(waits) : ''}</div></div></div>`;
    }
    if (hubDown(s)) {
      return `<div class="note">${ic('wifi-off', 's16 muted')}<div><div class="nt">${esc(machineName(hubOf(s)))} is offline</div><div class="nb">Last seen ${esc(ago(Date.now() - (offlineHubs.get(hubOf(s)) || Date.now())))}. This session is read-only until its hub reconnects.</div></div></div>`;
    }
    if (isBlocked(s)) return '';
    const notes = [];
    if (!isLive(s) && (isPaused(s) || canResume(s))) {
      const refused = act.cannotSend(s);
      const access = act.accessLabel(act.accessWire(providerOf(s) === 'codex' ? 'codex' : 'claude', permissionOf(s)));
      const model = modelName(modelOf(s));
      const same = s.past ? 'same conversation.' : `same conversation${model ? ', ' + esc(model) : ''}, ${esc(access)}.`;
      notes.push(isPaused(s)
        ? `<div class="ns">${ic('pause', 's16')}<div><div class="nt">${(s.stop_reason || s.stopReason) === 'idle' ? 'Paused after a while idle' : 'Paused when the app closed'}</div><div class="nb">${refused ? esc(refused) : `Send a message to pick up where it left off: ${same}`}</div></div></div>`
        : `<div class="ns">${ic('circle-stop', 's16')}<div><div class="nt">This session ended</div><div class="nb">${refused ? esc(refused.replace(/^This session has ended, and this/, 'This')) : `Send a message to resume it: ${same}`}</div></div></div>`);
    }
    const cold = coldCache(s);
    if (cold && (cold.contextTokens || 0) >= LARGE_CONTEXT && !dismissedCold.has(sessionId + '@' + cold.expiresAt)) {
      const when = ago(Date.now() - cold.expiresAt);
      const head = cold.estimated ? `Cache likely expired ${when} (estimate)` : `Cache expired ${when}`;
      const cost = cold.coldCostUSD != null ? ` (≈${fmtUSD(cold.coldCostUSD)}${cold.warmCostUSD != null ? `, vs ${fmtUSD(cold.warmCostUSD)} warm` : ''})` : '';
      const fresh = act.canHandOff(s) && act.sameAgent(s);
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
    if (s.pendingApproval) return approvalHtml(s);
    return isLive(s) && siteAsk(s) ? siteHtml(s) : '';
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
      const html = `<span class="dot"></span><span class="tx">Waiting on you · ${esc(n > 1 ? n + ' questions' : n ? 'Question' : !s.pendingApproval ? 'Allow a site?' : planOf(s.pendingApproval) ? 'Plan ready' : 'Permission · ' + (s.pendingApproval.toolName || 'Tool'))}</span>${ic('arrow-right', 's14')}`;
      if (waiting.innerHTML !== html) waiting.innerHTML = html;
    }
    waiting.hidden = !away;
  }
  scroll.addEventListener('scroll', lookAsk, { passive: true });
  function drawAsk(s) {
    const html = askHtml(s);
    // Rebuilding a card under a focused field would drop the typing.
    // Unless it is another card now: that typing answers nothing.
    const typing = document.activeElement && document.activeElement.matches('[data-qtext], [data-note]') && askKey(s) === drawnCard;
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
    const urgent = needsYou(s);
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
  // A site's card is another one once it has buttons: they come up under the
  // thumb as a new card's do.
  const askKey = (s) => (isBlocked(s) ? cardId(s) || JSON.stringify(s.pendingApproval || s.pendingQuestions)
    : siteAsk(s) ? `site:${siteAsk(s).id}:${maySite()}` : '');
  function justSwapped() {
    if (Date.now() - cardSince >= CARD_SETTLE_MS) return false;
    notice('A new request just appeared. Check it, then tap again.', 'warning');
    return true;
  }
  function cardDrawn(s) {
    const ask = $('[data-ask] [data-card]');
    const now = ask ? askKey(s) : '';
    if (now && drawnCard !== null && now !== drawnCard) cardSince = Date.now();
    drawnCard = now;
  }

  // The note being written for a "no", and the card it is for.
  let note = null;
  // Decided here: the way on to the next session that waits, so clearing a few
  // does not go through the list each time.
  let decided = false;
  const othersWaiting = () => [...sessions.values()]
    .filter((o) => o.sessionId !== sessionId && needsYou(o) && !isArchived(o.sessionId) && !readOnlyLookout(o))
    .sort((a, b) => (a.lastActivity || 0) - (b.lastActivity || 0));
  function drawNext(s) {
    const n = decided && !needsYou(s) ? othersWaiting().length : 0, el = $('[data-next]');
    if (n) setHtml(el, `<span class="dot"></span><span class="tx">${n} more waiting</span>${ic('arrow-right', 's14')}`);
    el.hidden = !n;
  }

  function approvalHtml(s) {
    const a = s.pendingApproval, input = a.toolInput || {};
    const plan = planOf(a), card = cardId(s);
    const desc = !plan && typeof input.description === 'string' ? input.description : '';
    const details = open.has('approval');
    const allowed = can('sessions.approve', s), off = allowed ? '' : ' disabled';
    // The providers that hand the agent a note (native features.rs).
    const notes = allowed && ['claude', 'codex'].includes(providerOf(s));
    if (note && note.key !== askKey(s)) note = null;
    const always = plan || !card || !allowed ? [] : (a.alwaysOptions || []).filter((o) => o && typeof o.id === 'string' && o.id && o.label);
    const no = plan ? 'Keep planning' : 'Deny';
    return `<div class="ask${plan ? ' plan' : ''}" data-card="${esc(card)}" role="region" aria-label="${plan ? 'Plan to approve' : 'Needs approval'}">
      <div class="ah"><span class="dot"></span>${plan ? 'Plan ready · review it before Claude starts' : 'Needs approval'}</div>
      ${plan ? '' : `<div class="ap">${ic(/bash|shell|command/i.test(a.toolName || '') ? 'square-terminal' : 'shield-check', 's18 t-accent')}<div><div class="tn">${esc(a.toolName || 'Tool')}</div>${desc ? `<div class="td muted">${esc(desc)}</div>` : ''}</div></div>`}
      ${approvalBody(a)}
      ${plan ? '' : `<button class="disc" data-details>${ic(details ? 'chevron-down' : 'chevron-right', 's14')}Details</button>
      ${details ? `<pre class="tout">${esc(JSON.stringify(input, null, 2))}</pre>` : ''}`}
      ${note ? `<input class="qother" data-note maxlength="4000" placeholder="${plan ? 'What should change?' : 'What should it do instead?'}" value="${esc(note.text)}" aria-label="Note for the agent">
      <div class="row2 ratio"><button class="btn block" data-note-x>Cancel</button><button class="btn block primary" data-approve="no">${no} with note</button></div>`
      : `<div class="row2 ratio"><button class="btn block" data-approve="no"${off}>${no}</button><button class="btn block primary" data-approve="yes"${off}>${plan ? 'Approve plan' : 'Allow once'}</button></div>
      ${always.map((o) => `<button class="btn block" data-approve="yes" data-always="${esc(o.id)}">${esc(o.label)}</button>`).join('')}
      ${notes ? `<button class="disc" data-note-open>${no} with a note…</button>` : ''}`}
      ${allowed ? '' : '<div class="faint small">This device’s token cannot approve tools.</div>'}
    </div>`;
  }

  // A linked machine asks its own owner: the hub here cannot pass an answer on.
  const maySite = () => sites.mayDecide && !hubOf(sessions.get(sessionId));
  function siteHtml(s) {
    const ask = siteAsk(s), may = maySite();
    const where = hubOf(s) ? `Answer on ${esc(machineName(hubOf(s)))}, the computer it runs on.`
      : `Answer on your computer. ${isOperator() ? 'To answer on this phone too, allow it there: Settings → Remote → Paired devices.'
        : 'A phone can only be allowed to answer when it is paired with Full control.'}`;
    return `<div class="ask" data-card="${esc(ask.id)}" data-site-ask role="region" aria-label="Allow a site?">
      <div class="ah"><span class="dot"></span>Allow a site?</div>
      <div class="ap">${ic('globe', 's18 t-accent')}<div><div class="td muted">The agent wants to open</div><div class="tn">${esc(ask.site)}</div></div></div>
      ${may ? '<div class="row2 ratio"><button class="btn block" data-site="no">Don’t allow</button><button class="btn block primary" data-site="yes">Allow once</button></div>' : ''}
      <div class="${may ? 'faint' : 'muted'} small">${may ? 'Your answer holds until this browser closes. To always allow the site, answer on your computer.' : where}</div>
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
    const can_ = can('sessions.answer', s);
    const opts = (question.options || []).map((o, oi) => `<button class="opt${picks.has(oi) ? ' on' : ''}"${can_ ? '' : ' disabled'} data-q="${qi}" data-opt="${oi}" aria-pressed="${picks.has(oi)}">
        <span class="num">${oi + 1}</span><span><span class="ot">${esc(o.label)}</span>${o.description ? `<span class="od">${esc(o.description)}</span>` : ''}</span></button>`).join('');
    return `<div class="ask" data-card="${esc(cardId(s))}" role="region" aria-label="Needs your input">
      <div class="ah"><span class="dot"></span>Needs your input${n > 1 ? ` · ${n} questions` : ''}${n > 1 ? `<span class="r">${done} of ${n} answered</span>` : ''}</div>
      <div class="qh">${n > 1 ? `<span class="overline">${qi + 1} of ${n}${question.header ? ' · ' + esc(question.header) : ''}</span>` : question.header ? `<span class="overline">${esc(question.header)}</span>` : ''}
        <span class="muted small">${question.multiSelect ? 'Choose any' : 'Choose one'}</span></div>
      <div class="q">${esc(question.question)}</div>
      <div class="opts">${opts}</div>
      ${can_ ? `<input class="qother" data-qtext="${qi}" placeholder="Or type a different answer" value="${esc(q.text.get(qi) || '')}" aria-label="Or type a different answer">` : ''}
      <div class="af" data-qfooter>${footerHtml(s, q, can_)}</div>
    </div>`;
  }
  function footerHtml(s, q, allowed) {
    const n = s.pendingQuestions.length, qi = q.page;
    const left = s.pendingQuestions.filter((_, i) => !answeredQ(q, i)).length;
    const pager = n > 1 ? `<span class="pager">${s.pendingQuestions.map((_, i) => `<i class="${i === qi ? 'on' : answeredQ(q, i) ? 'done' : ''}"></i>`).join('')}</span>` : '';
    const hint = left ? `Answer ${left} more question${left === 1 ? '' : 's'} to send` : 'Ready to send';
    const last = qi === n - 1 || (left === 0);
    if (!allowed) {
      // Read, not answered: the pages can still be turned.
      return (qi > 0 ? `<button class="ibtn sm" data-qprev aria-label="Previous question">${ic('chevron-left', 's16')}</button>` : '') + pager +
        '<span class="grow">This phone can’t answer questions. Pair it again with Full control, or answer on your computer.</span>' +
        (qi < n - 1 ? `<button class="btn sm" data-qnext>Next ${ic('arrow-right', 's14')}</button>` : '');
    }
    const btn = !last ? `<button class="btn sm primary" data-qnext${answeredQ(q, qi) ? '' : ' disabled'}>Next ${ic('arrow-right', 's14')}</button>`
      : `<button class="btn sm primary" data-qsend${left ? ' disabled' : ''}>${n > 1 ? 'Send answers' : 'Send answer'}</button>`;
    return `${qi > 0 ? `<button class="ibtn sm" data-qprev aria-label="Previous question">${ic('chevron-left', 's16')}</button>` : ''}${pager}<span class="grow">${esc(hint)}</span>` +
      `${can('sessions.signal', s) ? '<button class="btn sm quiet" data-decline>Decline</button>' : ''}${btn}`;
  }
  function renderDockFooter() {
    const s = sessions.get(sessionId);
    const f = root.querySelector('[data-qfooter]');
    if (s && f && s.pendingQuestions) f.innerHTML = footerHtml(s, qs(s), can('sessions.answer', s));
  }

  let lastCards = '', lastAsk = '';
  function renderDock() {
    const s = sessions.get(sessionId);
    if (!s) return;
    const asked = turnsOf(s).findLast((t) => t.role === 'user' && t.timestamp);
    const cards = awayHtml() + cardsHtml(s) + unsentHtml(s) + queueHtml(s) + (isBlocked(s) ? '' : planLine(planFor(s), asked ? asked.timestamp : 0));
    refreshPlan(s);
    // Its own box: its times move, and a queue being scrolled must not.
    const stuck = stuckHtml(s);
    setHtml($('[data-stuckbox]'), stuck && `<div class="note stack">${stuck}</div>`);
    if (cards !== lastCards) { $('[data-cards]').innerHTML = cards; lastCards = cards; }
    drawAsk(s);
    drawNext(s);
    const ticket = ticketHtml(s);
    if (ticket !== lastTicket) {
      const box = $('[data-ticket]'), read = box.querySelector('.tk-body');
      const at = read ? read.scrollTop : 0, of = read && read.closest('[data-tk-key]').dataset.tkKey;
      box.innerHTML = ticket; lastTicket = ticket;
      const body = box.querySelector('.tk-body');
      if (body && body.closest('[data-tk-key]').dataset.tkKey === of) body.scrollTop = at;
    }
    const live = isLive(s), working = isWorking(s), paused = isPaused(s), resumable = !live && (paused || canResume(s));
    const lookoutHere = readOnlyLookout(s);
    $('[data-composer]').hidden = lookoutHere;
    const refused = act.cannotSend(s);
    const readOnly = lookoutHere || hubDown(s) || !!refused;
    input.disabled = readOnly;
    input.placeholder = hubDown(s) ? 'Hub offline' : !live && !resumable ? 'This session has ended' : refused ? (live ? 'This phone can only read' : 'Can’t be resumed from this phone') : resumable ? 'Send a message to resume…' : working ? 'Add to this turn…' : 'Ask anything, or describe a task…';
    const hasText = !!input.value.trim() || attach.some((a) => a.path);
    setHtml($('[data-send]'), lookoutHere ? ''
      : working && !hasText
      ? `<button class="send stop" data-stop aria-label="Stop">${ic('square', 's14')}</button>`
      : `${hasText && live && (working || isBlocked(s)) && !readOnly && canQueue(s) ? `<button class="btn sm later" data-later${sending ? ' disabled' : ''}>Queue</button>` : ''}<button class="send${hasText && !sending && !readOnly ? '' : ' off'}" data-send aria-label="${resumable ? 'Resume and send' : 'Send'}"${hasText && !sending && !readOnly ? '' : ' disabled'}>${sending ? spinner() : ic('arrow-up', 's18')}</button>`);
    // status line
    let line = '';
    if (machineKey(s) && !online(s)) line = `<span class="t-warning">${esc(machineName(s.hub))} is not answering</span>`;
    else if (!machineKey(s) && !bus.connected) line = `<span class="t-warning">${offlineLabel()}</span>`;
    else if (siteAsk(s) && live && !isBlocked(s) && !hubDown(s)) line = '<span>A site is waiting to be allowed…</span>';
    else if (working) {
      // The turn started at the last message you sent, when the transcript
      // has it; otherwise when this phone first saw it working.
      if (!workingSince.has(sessionId)) workingSince.set(sessionId, Date.now());
      const lastUser = [...turnsOf(s)].reverse().find((t) => t.role === 'user' && t.timestamp);
      const since = lastUser && Date.now() - lastUser.timestamp < 6 * 3600000 ? lastUser.timestamp : workingSince.get(sessionId);
      const rest = restingLeft(s);
      line = rest
        ? `${spinner()}<span>Resting · next check in ${esc(fmtElapsed(rest))}</span>${hasText ? '<span class="r">Sending wakes it</span>' : ''}`
        : `${spinner()}<span>Working · ${esc(fmtElapsed(Date.now() - since))}</span>${hasText ? '<span class="r">The agent reads it at its next step</span>' : ''}`;
    } else if (s.pendingApproval) line = '<span>Waiting for approval…</span>';
    else if (s.pendingQuestions && s.pendingQuestions.length) line = '<span>Waiting for your answer…</span>';
    else if (resumable && refused) line = paused ? '<span class="t-accent">Paused</span>' : '<span>Ended</span>';
    else if (resumable && (sending || leaving(sessionId).length)) line = `${spinner()}<span>Picking up where it left off…</span>`;
    else if (resumable) line = paused ? '<span class="t-accent">Paused</span><span>· sending resumes this session</span>' : '<span>Ended · sending resumes this session</span>';
    else if (!live) line = '<span>Ended</span>';
    if (!working) workingSince.delete(sessionId);
    setHtml($('[data-line]'), line);
    markCut($('[data-ticket]'));
    settle_.after();
  }

  function render() {
    if (gone) return;
    const s = sessions.get(sessionId);
    if (!s) {
      // A reseed can drop the row for a moment: keep what is already drawn.
      if (!drawn) patchBlocks(tx, [pastMissing === sessionId ? `<div class="empty"><p>${DELETED}</p></div>`
        : `<div class="empty">${spinner()}<p>Looking for this session…</p></div>`]);
      return;
    }
    if (isArchived(sessionId)) island.classList.add('archived'); else island.classList.remove('archived');
    recorded.sync(s);
    renderIsland(s);
    renderTranscript();
    renderDock();
  }

  watchConversation(sessionId, on);
  renderAtts();
  render();
  if (!match.landed) pin.pin();
  const tick = setInterval(() => { if (document.visibilityState === 'visible') { renderDock(); tickWorked(tx); markSeen(sessionId); if (dayOf(Date.now()) !== today) renderTranscript(); } }, 1000);
  document.addEventListener('visibilitychange', renderTranscript);
  return {
    update(ids) {
      if (ids.has('*') || ids.has(sessionId)) render();
      else renderDock();
    },
    destroy() { gone = true; unhear(); clearInterval(tick); document.removeEventListener('visibilitychange', renderTranscript); recorded.stop(); asked.stop(); pics.stop(); settle_.stop(); clearTimeout(settle); nav.destroy(); match.destroy(); ro.disconnect(); watchConversation(''); },
    sessionId,
  };
}

