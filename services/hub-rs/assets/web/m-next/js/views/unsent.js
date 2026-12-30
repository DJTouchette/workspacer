// Messages that have not reached the hub (outbox.js), over the composer and at
// the top of the list: what waits, why, and the way to change or cancel it.
import { linkFor, machineName } from '../bus.js';
import { sessions, titleOf, hubOf, drafts, upToDate, seeded } from '../store.js';
import { unsent, awaits, heldBy, isBusy, sendNow, take, isStale, repeatable } from '../outbox.js';
import { esc, ic, oneLine, when } from '../util.js';
import { homeName } from '../machines.js';
import { notice } from '../ui.js';
import { askText } from './transcript.js';

const iPhone = /iPhone|iPad|iPod/.test(navigator.userAgent) || (/Macintosh/.test(navigator.userAgent) && navigator.maxTouchPoints > 1);
const plural = (n) => `${n} message${n === 1 ? '' : 's'}`;

/** Why the waiting ones wait, and what will send them. */
function why(s, list) {
  const open = iPhone ? 'On iPhone, keep this page open: nothing is sent while it is closed or in the background.' : 'Keep this page open: nothing is sent while it is closed or in the background.';
  const held = heldBy(s);
  if (held === 'hub') return `Goes out when ${machineName(hubOf(s))} is back. ${open}`;
  if (held === 'asks') return 'Goes out once what the agent asks is settled. A waiting message never answers for you.';
  if (held === 'scope') return 'This phone can’t send messages any more. Pair it again with Triage or Full control.';
  if (!list.length) return 'Written more than a day ago, so it is sent only when you say so.';
  // Connected, and what the agent does now is still being read.
  if (held === 'offline' && linkFor(s).connected) return `Goes out as soon as this phone has read how the session is. ${open}`;
  return linkFor(s).connected ? 'Sending…' : `Goes out when this phone reaches your computer again. ${open}`;
}
export function unsentHtml(s, now = Date.now()) {
  const list = unsent(s.sessionId);
  if (!list.length) return '';
  const button = (act, e, icon, label) => `<button class="ibtn sm" data-unsent="${act}" data-id="${esc(e.id)}" aria-label="${label}">${ic(icon, 's16')}</button>`;
  const rows = list.map((e) => {
    const stale = isStale(e, now);
    const said = e.state === 'failed' ? `<span class="t-error">Not sent: ${esc(e.why || 'the hub refused it')}</span>`
      : e.state === 'unsure' ? `<span class="t-warning">${e.why ? esc(e.why) + '. ' : ''}It may have arrived: check the conversation first.</span>`
        : e.tried && stale ? `<span class="muted">Written ${esc(when(e.at))}. No answer came to it then.</span>`
        : awaits(e) ? `<span class="muted">It may have arrived. ${esc(e.hub ? machineName(e.hub) : homeName())} is asked about it once it is back.</span>`
        : e.tried ? `<span class="muted">No answer to it yet.${repeatable(e) ? ' It is asked about again, never said twice.' : ''}</span>` : stale ? `<span class="muted">Written ${esc(when(e.at))}</span>` : '';
    const again = e.state === 'failed' ? 'Try again' : e.state === 'unsure' ? 'Send again' : stale ? 'Send' : '';
    return `<div class="qm"><div class="grow"><div class="qt">${esc(oneLine(askText({ content: e.text }), 300))}</div>${said ? `<div class="small">${said}</div>` : ''}</div>` +
      (isBusy(e.id) ? '' : `${again ? `<button class="btn sm" data-unsent="send" data-id="${esc(e.id)}"${linkFor(s).connected ? '' : ' disabled'}>${again}</button>` : ''}${button('edit', e, 'pencil', 'Edit this message')}${button('cancel', e, 'x', 'Cancel this message')}`) + '</div>';
  }).join('');
  const waits = list.filter((e) => e.state === 'wait'), going = waits.filter((e) => !awaits(e));
  const head = waits.length === list.length ? ' not sent yet' : list.every((e) => e.state === 'unsure') ? ' may have been sent' : ' not sent';
  return `<div class="note stack queue" data-unsentbox><div class="qh"><div class="grow"><div class="nt">${plural(list.length)}${head}</div>` +
    `${going.length ? `<div class="nb">${esc(why(s, going.filter((e) => !isStale(e, now))))}</div>` : ''}</div></div>${rows}</div>`;
}
/** Do what a button says. `compose(text)`: put it back in the composer. */
export function unsentClick(b, compose) {
  const { unsent: does, id } = b.dataset;
  if (does === 'send') { sendNow(id); return; }
  const e = take(id);
  if (!e) { notice('That message is already on its way.'); return; }
  if (does === 'edit') compose(e.text);
  if (e.tried) notice(does === 'edit' ? 'It may have been sent as it was: check the conversation before sending it again.' : 'Cancelled here, but it may have been sent already.', 'warning');
}

/** The list's own lines: which sessions still have some, and how many. */
export function unsentListHtml() {
  const by = new Map();
  for (const e of unsent()) by.set(e.s, [...(by.get(e.s) || []), e]);
  if (!by.size) return '';
  const rows = [...by].map(([id, list]) => {
    // A linked machine's rows are not here while it is away.
    const hub = list[0].hub, away = hub && !upToDate(hub), read = seeded && upToDate();
    const s = sessions.get(id), first = oneLine(askText({ content: list[0].text }), 80);
    // Its session may only not have been read yet.
    if (!s && !read) return '';
    return s ? `<button class="qm" data-unsent-open="${esc(id)}">${ic('clock', 's16 t-warning')}<span class="grow"><span class="nt">${plural(list.length)} not sent to ${esc(titleOf(s))}</span><span class="qt">${esc(first)}</span></span>${ic('chevron-right', 's14 muted')}</button>`
      : `<div class="qm">${ic('clock', 's16 t-warning')}<span class="grow"><span class="nt">${plural(list.length)} not sent: ${away ? `waits for ${esc(machineName(hub))}` : 'that session is gone'}</span><span class="qt">${esc(first)}</span></span><button class="btn sm" data-unsent-drop="${esc(id)}">${away ? 'Cancel' : 'Remove'}</button></div>`;
  }).join('');
  return rows && `<div class="note stack unsentlist">${rows}</div>`;
}
/** Back into the composer of `id`, over what is written there. */
export function backToDraft(id, text) {
  const now = (drafts.get(id) || '').trim();
  return now ? `${text}\n\n${now}` : text;
}
