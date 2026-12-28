// Messages that wait for a session's turn to end (native
// sessions/message_queue.rs). The hub holds and sends them, the same queue on
// every screen; the row says what is in it and this asks for changes.
import { bus, can, call } from '../bus.js';
import { qualify, readOnlyLookout, hubDown, isWorking, isLive, isPaused } from '../store.js';
import { esc, ic, errText, oneLine } from '../util.js';
import { notice, ask } from '../ui.js';
import { askText } from './transcript.js';

const of = (s) => ({
  entries: (Array.isArray(s.queuedMessages) ? s.queuedMessages : []).filter((e) => e && e.id),
  paused: s.queuePaused === true, error: String(s.queueError || '').trim(),
  unsure: s.queueUncertain && s.queueUncertain.id ? s.queueUncertain : null, atReset: s.continuesAt > 0 && !isWorking(s) && (isLive(s) || isPaused(s)),
});
/** What waits above the composer; '' when nothing does. */
export function queueHtml(s) {
  const { entries, paused, error, unsure, atReset } = of(s), n = entries.length;
  if (readOnlyLookout(s) || (!n && !unsure)) return '';
  const may = (m) => bus.connected && !hubDown(s) && can('sessions.queue' + m);
  const button = (act, id, icon, label) => `<button class="ibtn sm" data-queue="${act}" data-id="${esc(id)}" aria-label="${label}">${ic(icon, 's16')}</button>`;
  // One held message has its two buttons in the heading.
  const each = !(paused && n === 1);
  const rows = entries.map((e) => `<div class="qm"><span class="qt">${esc(oneLine(askText({ content: e.text }), 300))}</span>` +
    `${each && may('SendNow') ? button('sendNow', e.id, 'arrow-up', 'Send this now') : ''}${each && may('Remove') ? button('remove', e.id, 'x', 'Remove from the queue') : ''}</div>`).join('');
  const head = n ? `<div class="qh"><div class="grow"><div class="nt">${n} message${n === 1 ? '' : 's'} ${paused ? 'held' : 'queued'}</div>` +
    `<div class="nb">${esc(atReset ? 'Sent when the usage limit resets.' : paused ? error ? `Not sent: ${error}` : 'Not sent until you say so.' : 'Sent when the agent finishes its turn.')}</div></div>` +
    `${may('Clear') ? '<button class="btn sm" data-queue="clear">Clear</button>' : ''}${paused && may('Resume') ? '<button class="btn sm primary" data-queue="resume">Send</button>' : ''}</div>` : '';
  const lost = unsure ? `<div class="qm unsure">${ic('triangle-alert', 's16 t-warning')}<span class="qt">May not have reached the agent: ${esc(oneLine(askText({ content: unsure.text }), 200))}</span>${may('Remove') ? '<button class="btn sm" data-queue="remove" data-id="' + esc(unsure.id) + '">Dismiss</button>' : ''}</div>` : '';
  return `<div class="note stack queue">${head}${rows}${lost}</div>`;
}
/** Do what a queue button says. */
export async function queueClick(button, s) {
  const id = s.sessionId, entry = button.dataset.id;
  const [method, params, what] = {
    remove: ['Remove', { id: entry }, 'remove the message'], sendNow: ['SendNow', { id: entry, delivery: 'now' }, 'send the message'],
    clear: ['Clear', {}, 'clear the queue'], resume: ['Resume', {}, 'send the messages'],
  }[button.dataset.queue];
  const n = of(s).entries.length;
  if (method === 'Clear' && n > 1 && !(await ask({ title: `Clear ${n} messages?`, body: 'They are not sent, and can’t be brought back.', confirm: 'Clear', danger: true }))) return;
  button.disabled = true;
  try { await call(qualify(id, 'sessions.queue' + method), { sessionId: id, ...params }, 60000); }
  catch (e) { button.disabled = false; notice(`Could not ${what}: ${errText(e)}`, 'error'); }
}
export const canQueue = (s) => bus.connected && !hubDown(s) && !readOnlyLookout(s) && can('sessions.queueAdd');
/** Leave `text` for when the turn ends. Resolves true when the hub has it. */
export async function enqueue(id, text) {
  try { await call(qualify(id, 'sessions.queueAdd'), { sessionId: id, text }); return true; }
  catch (e) { notice('Not queued: ' + errText(e), 'error'); return false; }
}
