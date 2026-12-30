// A session's menu: native's right-click menu, on a long press. The hub says
// which rows a session offers, and what each says (sidebar.js `menuItems`);
// this runs them, and leaves out what this token may not do.
import { can, isOperator, call, linkFor } from '../bus.js';
import { canTriage, pinRoot, unpinRoot, doneRoot, restoreRoot, laterRoot, movePin, qualify } from '../store.js';
import { menuWords, rowOf, rootKey, listedPins, clearChildren, laterUntil, untilLabel } from '../sidebar.js';
import * as act from '../actions.js';
import { esc, ic, copyText, errText } from '../util.js';
import { notice, sheet } from '../ui.js';
import * as push from '../push.js';

const TRIAGE = { pin: 'pin', unpin: 'unpin', 'move-up': 'reorder', 'move-down': 'reorder', done: 'done', 'bring-back': 'restore' };
/** Whether this phone can do `item` for the row now. */
function offered(item, row) {
  const { at } = row, up = linkFor(at).connected;
  if (item.startsWith('later-')) return canTriage(rootKey(row), 'sessionTriage.later') && laterUntil(item) !== undefined;
  if (TRIAGE[item]) return canTriage(rootKey(row), 'sessionTriage.' + TRIAGE[item]);
  switch (item) {
    case 'open': case 'filter-project': case 'copy-folder': case 'copy-id': return true;
    case 'rename': return up && isOperator(at) && can('sessions.rename', at);
    case 'stop': return up && can('sessions.signal', at);
    case 'resume': return up && can('sessions.sendMessage', at);
    // New agent starts them on this page's own machine.
    case 'new-here': return !at && up && can('launch.spawn');
    case 'clear': return up && can('sidebar.clear', at);
    case 'archive': case 'restore': return up && can('sessionArchive.set', at);
    // Its folder is on another computer.
    default: return false;
  }
}
/** The menu's rows in their groups; `only` keeps the items it returns true for. */
export function menuGroups(id, only = () => true) {
  const row = rowOf(id), words = menuWords(row);
  if (!row) return '';
  const groups = [];
  for (const item of row.menu) {
    const w = words[item];
    if (!w || !offered(item, row) || !only(item, w)) continue;
    (groups[w.group] ||= []).push(`<button class="mi${w.danger ? ' danger' : ''}" data-item="${esc(item)}">${ic(esc(w.icon))}${esc(w.label)}</button>`);
  }
  // This phone's own: the hub's other clients keep theirs.
  if (push.permission() === 'granted') {
    const on = push.isMuted(id);
    groups.push([`<button class="mi" data-item="${on ? 'unmute' : 'mute'}">${ic('bell')}${on ? 'Unmute notifications' : 'Mute notifications'}</button>`]);
  }
  return groups.filter(Boolean).map((rows) => `<div class="group menu">${rows.join('')}</div>`).join('');
}
export function openSessionMenu(id, ctx) {
  const row = rowOf(id);
  if (!row) return;
  sheet(`<div class="sh"><h3>${esc(row.title)}</h3><button class="ibtn" data-close aria-label="Close">${ic('x', 's18')}</button></div>
    <div class="menus scrolly">${menuGroups(id)}</div>`, {
    label: 'Session menu',
    bind(el, close) {
      for (const b of el.querySelectorAll('[data-item]')) b.onclick = () => { close(); runItem(id, b.dataset.item, ctx); };
    },
  });
}

/** Do one menu row for session `id`. `ctx`: `go`, and `filter(folder)`. */
export async function runItem(id, item, ctx) {
  const row = rowOf(id);
  if (!row) return;
  const root = rootKey(row);
  const say = (err, what, done = '') => { if (err) notice(`Could not ${what}: ${err}`, 'error'); else if (done) notice(done); };
  if (item.startsWith('later-')) {
    const until = laterUntil(item);
    if (until === undefined) { notice('That time has passed', 'warning'); return; }
    say(await laterRoot(root, until), 'set the session aside', `Later · ${untilLabel(until)}`);
    return;
  }
  switch (item) {
    case 'open': case 'resume':   // a message sent there picks it up where it stopped
      ctx.go('#/s/' + encodeURIComponent(id)); return;
    case 'rename': rename(id, row); return;
    case 'stop': act.interrupt(id); return;
    case 'new-here': ctx.go('#/new?cwd=' + encodeURIComponent(row.cwd)); return;
    case 'filter-project': ctx.filter(row.cwd); return;
    case 'copy-folder': case 'copy-id': notice(await copyText(item === 'copy-id' ? id : row.cwd) ? 'Copied' : 'Copy failed'); return;
    case 'mute': case 'unmute':
      push.setMuted(id, item === 'mute');
      notice(item === 'mute' ? 'Muted — this phone gets no notifications about it' : 'Notifications on for this session');
      return;
    case 'pin': say(await pinRoot(root), 'pin the session'); return;
    case 'unpin': say(await unpinRoot(root), 'unpin the session'); return;
    case 'move-up': case 'move-down': say(await movePin(root, item === 'move-up' ? -1 : 1, (x) => listedPins().includes(x)), 'move the pin'); return;
    case 'done': say(await doneRoot(root), 'mark the session done', 'Done — it comes back when it needs you'); return;
    case 'bring-back': say(await restoreRoot(root), 'bring the session back', 'Brought back'); return;
    case 'clear': say(await clearChildren([row.clear], id), 'clear the session'); return;
    case 'archive': case 'restore': {
      const on = item === 'archive';
      say(await act.archiveSession(id, on), on ? 'archive the session' : 'restore the session', on ? 'Archived — find it in History' : 'Restored');
    }
  }
}

function rename(id, row) {
  sheet(`<div class="sh"><h3>Rename session</h3><button class="ibtn" data-close aria-label="Close">${ic('x', 's18')}</button></div>
    <input class="input" data-in maxlength="80" value="${esc(row.title)}" aria-label="Session name" enterkeyhint="done">
    <p class="sheet-body small muted">Shown on every client of this hub.</p>
    <button class="btn block primary" data-ok>Rename</button>`, {
    label: 'Rename session',
    bind(el, close) {
      const input = el.querySelector('[data-in]'), ok = el.querySelector('[data-ok]');
      ok.onclick = async () => {
        const name = input.value.trim();
        if (!name) { notice('Type a name to save.', 'warning'); return; }
        close();
        try { await call(qualify(id, 'sessions.rename'), { sessionId: id, name }); }
        catch (e) { notice('Could not rename the session: ' + errText(e), 'error'); }
      };
      input.onkeydown = (e) => { if (e.key === 'Enter') ok.click(); };
      input.focus();
      input.select();
    },
  });
}
