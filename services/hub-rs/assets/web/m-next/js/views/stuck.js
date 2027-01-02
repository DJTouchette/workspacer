// The card over the composer when an agent cannot go on by itself: a usage
// limit, an interrupt it did not answer, or minutes of silence (native
// ui/conversation `render_limit_card` and `render_deaf_card`). The hub's
// notification about a limit opens the chat, so what can be done is here.
import { linkFor, can, call, SEND_ANSWER_MS } from '../bus.js';
import { sessions, qualify, isLive, isPaused, isWorking, isBlocked, readOnlyLookout, hubDown, providerOf, changed, seed } from '../store.js';
import { exhausted, saidReset } from '../usage.js';
import { esc, ic, errText, plainError, providerName, resetsIn, whenNext } from '../util.js';
import { notice, ask } from '../ui.js';
import { sendUnknown } from '../actions.js';

const hidden = new Set();   // "sessionId@what" put away on this phone
const busy = new Map();     // sessionId -> what is under way there
const RESUMABLE = ['claude', 'codex', 'copilot', 'antigravity', 'opencode', 'pi', 'acp'];

const card = (tone, title, body, buttons, hide = '') => `<div class="ns stuck" data-stuck>${ic('triangle-alert', `s16 t-${tone}`)}<div class="grow"><div class="nt">${esc(title)}</div>` +
  `<div class="nb">${esc(body)}</div>${buttons ? `<div class="na">${buttons}</div>` : ''}</div>` +
  `${hide ? `<button class="ibtn sm" data-stuck-x="${esc(hide)}" aria-label="Hide">${ic('x', 's14')}</button>` : ''}</div>`;
const button = (does, label, tone, on) => `<button class="btn sm ${tone}" data-stuck-do="${does}"${on ? '' : ' disabled'}>${esc(label)}</button>`;

/** The card for `s`, or ''. `now` in ms. */
export function stuckHtml(s, now = Date.now()) {
  if (readOnlyLookout(s) || hubDown(s) || isBlocked(s)) return '';
  const id = s.sessionId, doing = busy.get(id), idle = linkFor(s).connected && !doing;
  if (doing === 'end') return card('warning', 'Ending the agent', 'It starts again on the same conversation in a moment.', '');
  if (isLive(s) && isWorking(s)) {
    const deaf = !!s.interruptUnanswered;
    if (!deaf && !s.quietSince) return '';
    const mark = `${id}@${deaf ? 'deaf' : 'quiet'}${deaf ? s.interruptUnanswered : s.quietSince}`;
    if (hidden.has(mark)) return '';
    const minutes = Math.floor((now - s.quietSince) / 60000);
    const may = RESUMABLE.includes(providerOf(s)) && can('sessions.endAndResume', s);
    return card('warning', deaf ? 'The agent has not answered the interrupt'
      : minutes < 1 ? 'No activity' : `No activity for ${minutes < 120 ? `${minutes} min` : `${Math.floor(minutes / 60)} h`}`,
    (deaf ? 'It may still stop by itself.' : 'It may be stuck, or the model is slow.') +
      (may ? ' Ending it stops what it is running; the conversation goes on from here.' : ''),
    may ? button('end', 'End and resume', '', idle) : '', mark);
  }
  if (isWorking(s)) return '';
  const turn = s.lastTurn && s.lastTurn.outcome === 'limit' ? s.lastTurn : null, line = s.statusLine;
  // As of the turn it ended, so a window that is over since still counts.
  const window = exhausted(line, now / 1000) || (turn && exhausted(line, turn.at / 1000));
  const told = turn && !(window && window.resets) ? saidReset(turn.reason, turn.at / 1000) : 0;
  const spent = told ? { name: window ? window.name : '', resets: told } : window;
  if (!turn && !spent) return '';
  const mark = `${id}@limit${turn ? turn.at : spent.resets}`;
  // An ended session is brought back by a message, not by the limit's end.
  const goesOn = isLive(s) || isPaused(s);
  const continues = turn && goesOn && s.continuesAt > 0 ? s.continuesAt : 0;
  if (!continues && hidden.has(mark)) return '';
  const over = !!spent && spent.resets > 0 && spent.resets * 1000 <= now, who = providerName(providerOf(s)), what = `${spent && spent.name ? spent.name + ' ' : ''}usage limit`;
  const title = over ? `${who}’s ${what} has reset`
    : spent ? `${who}’s ${what} is reached${spent.resets ? ` · resets in ${resetsIn(spent.resets, now)}` : ''}`
      : 'Stopped by a usage limit';
  const said = turn && !window ? String(turn.reason || '').trim().slice(0, 300) : '';
  const queued = (s.queuedMessages || []).length;
  // With no reset known the hub has no time to carry on at.
  const may = turn && goesOn && (continues || (spent && spent.resets)) && can('sessions.continueAtReset', s);
  const body = continues ? (continues > now ? `This session continues when it resets, ${whenNext(continues)}.` : 'This session continues in a moment.')
    : [said, over ? 'Send a message to go on.' : !turn ? 'Messages may fail until it resets.' : queued ? 'Queued messages are held.' : ''].filter(Boolean).join(' ') || 'Messages may fail until it resets.';
  return card('warning', title, body, !may ? '' : continues ? button('stay', 'Don’t continue', '', idle)
    : button('continue', over ? 'Continue now' : 'Continue at the reset', 'primary', idle), continues ? '' : mark);
}

/** Do what a button on the card says. */
export async function stuckClick(b, id) {
  if (b.dataset.stuckX) { hidden.add(b.dataset.stuckX); changed(id); return; }
  const does = b.dataset.stuckDo;
  if (busy.has(id)) return;
  if (does === 'end') {
    const { interruptUnanswered: deaf, quietSince: quiet } = sessions.get(id) || {};
    if (!(await ask({ title: 'End and resume?', body: 'This stops the agent and anything it is running, then starts it again on the same conversation. Queued messages stay held.', confirm: 'End and resume', danger: true }))) return;
    // It came back, or went on to another turn, while that was read.
    const s = sessions.get(id) || {};
    if (!(deaf && s.interruptUnanswered === deaf) && !(quiet && s.quietSince === quiet)) { notice('The agent moved on, so it was not ended.'); return; }
  }
  busy.set(id, does);
  changed(id);
  try {
    if (does === 'end') {
      await call(qualify(id, 'sessions.endAndResume'), { sessionId: id }, SEND_ANSWER_MS);
      notice('Ended, and resumed on the same conversation', 'success');
      seed();
    } else {
      const r = await call(qualify(id, 'sessions.continueAtReset'), { sessionId: id, ...(does === 'stay' ? { cancel: true } : {}) });
      const at = does === 'continue' && r && Number(r.at), s = sessions.get(id);
      // Before the row says so, so the button does not come back for a moment.
      if (s) { if (at) s.continuesAt = at; else delete s.continuesAt; }
      notice(does === 'stay' ? 'It stays stopped until you go on' : at > Date.now() + 30000 ? `Continues ${whenNext(at)}` : 'Continuing', 'success');
    }
  } catch (e) {
    notice(sendUnknown(e) ? 'No answer from the hub: that may have gone through. Look at the session before trying again.'
      : `${does === 'end' ? 'Could not end and resume' : 'Not changed'}: ${plainError(e) || errText(e)}`, sendUnknown(e) ? 'warning' : 'error');
  } finally { busy.delete(id); changed(id); }
}
