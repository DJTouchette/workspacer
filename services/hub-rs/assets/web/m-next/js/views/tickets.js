// Ticket changes agents propose: the card (the chat's dock shows it too),
// the list, and one proposal on its own page. Everything an agent wrote is
// shown as plain text, whole, with invisible characters spelled out.
import { bus, isOperator } from '../bus.js';
import { sessions } from '../store.js';
import * as tickets from '../tickets.js';
import { esc, ic, spinner } from '../util.js';
import { sheet } from '../ui.js';

const { plain } = tickets;
/** How long a decision button must sit still before it takes a tap. */
const SETTLE_MS = 700;

/** Why this device cannot decide, and where that is done. */
export function whereHtml() {
  const n = tickets.waiting();
  const how = isOperator()
    ? 'Decide in the desktop app. To decide on this phone too, allow it there: Settings → Remote → Paired devices.'
    : 'Decide in the desktop app. A phone can only be allowed to decide when it is paired with Full control.';
  return `<div class="note" data-ticket-where>${ic('ticket', 's16 muted')}<div><div class="nt">${n} ticket change${n === 1 ? '' : 's'} wait${n === 1 ? 's' : ''} for a decision</div><div class="nb">${esc(how)}</div></div></div>`;
}

const block = (label, text) => `<div class="tk-f">${label ? `<div class="tk-l">${esc(plain(label))}</div>` : ''}<div class="tk-data">${esc(plain(text))}</div></div>`;
/** Everything that would be sent, in words. */
function changeHtml(p) {
  const w = p.write, shown = p.shown || {};
  const rows = [];
  if (w.op === 'comment') rows.push(block('', w.body));
  if (w.op === 'transition') rows.push(`<div class="tk-move"><span class="muted">${esc(plain(shown.from))}</span>${ic('arrow-right', 's16 muted')}<b>${esc(plain(shown.to))}</b></div>`);
  if (w.op === 'create') {
    rows.push(block('Title', w.title));
    if (w.parent) rows.push(block('Parent', w.parent));
    if (w.description) rows.push(block('Description', w.description));
  }
  for (const f of shown.fields || []) rows.push(block(f.name, f.value));
  return rows.join('');
}

function actionsHtml(p, { more }) {
  const off = tickets.stale || tickets.sending.size || !bus.connected ? ' disabled' : '';
  const id = esc(p.id), kind = tickets.sending.get(p.id);
  if (kind) return `<div class="tk-wait">${spinner()}<span>${kind === 'approve' ? `Sending to ${esc(tickets.tracker(p))}…` : 'Sending…'}</span></div>`;
  if (p.state === 'uncertain') {
    return `<div class="row2"><button class="btn block" data-tk-resolve="no" data-id="${id}" data-tk-settle${off}>Put away</button>
      <button class="btn block" data-tk-resolve="yes" data-id="${id}" data-tk-settle${off}>It is in ${esc(tickets.tracker(p))}</button></div>`;
  }
  if (tickets.waits(p)) {
    return `<div class="row2 ratio"><button class="btn block" data-tk-reject data-id="${id}"${off}>Reject…</button>
      <button class="btn block primary" data-tk-approve="${esc(p.revision)}" data-id="${id}" data-tk-settle${off}>${esc(tickets.approveLabel(p))}</button></div>
      ${p.state === 'failed' ? '<div class="faint small">To change it first, edit it in the desktop app.</div>' : ''}`;
  }
  return more ? `<button class="btn block" data-tk-next>${more === 1 ? 'Show the next ticket change' : `Show the next of ${more} ticket changes`}</button>` : '';
}

/** One line for a dock that something more urgent already fills. */
export const lineHtml = (p) => `<div class="note"><button class="tk-line" data-tk-open="${esc(p.id)}">${ic('ticket', 's16 muted')}<span class="tx">Ticket change: ${esc(tickets.headline(p))}</span><span class="go">Review</span></button></div>`;

/** One proposal. `chat`: in the session's dock, where long text scrolls and
 *  the session is known. `more`: how many others wait. */
export function cardHtml(p, { chat = false, more = 0 } = {}) {
  const [tone, words] = tickets.standing(p);
  const url = tickets.page(p), out = tickets.outcome(p), note = tickets.notes.get(p.id), by = tickets.decidedBy(p);
  const title = p.write.op === 'create' ? '' : plain((p.shown || {}).title);
  const s = p.session || {};
  const who = tickets.asker(p) + (s.name && s.project && s.name !== s.project ? ` · ${plain(s.project)}` : '');
  const key = `${p.id} ${p.revision}`;
  return `<div class="ask tk" role="region" aria-label="Proposed ticket change" data-tk="${esc(p.id)}" data-tk-key="${esc(key)}">
    <div class="ah t-${tone}"><span class="dot t-${tone}"></span>${esc(words)}${more && tickets.waits(p) ? `<span class="r">${more} more</span>` : ''}
      ${chat ? `<button class="ibtn sm r" data-tk-open="${esc(p.id)}" aria-label="Open on its own page">${ic('external-link', 's14')}</button>` : ''}
      ${chat && !more && !tickets.waits(p) && !tickets.sending.has(p.id) ? `<button class="ibtn sm" data-tk-hide aria-label="Hide">${ic('x', 's14')}</button>` : ''}</div>
    <div class="tk-body">
      <div><div class="tk-h">${esc(tickets.headline(p))}</div>${title ? `<div class="muted small">${esc(title)}</div>` : ''}</div>
      <div class="tk-f"><div class="tk-l">${chat ? 'Why the agent asks' : `Asked by ${esc(who)}`}</div><div class="tk-why">${esc(plain(p.reason))}</div></div>
      ${changeHtml(p)}
      ${p.edited ? '<div class="faint small">Shown as edited on the computer.</div>' : ''}
    </div>
    ${chat ? `<button class="tk-more" data-tk-open="${esc(p.id)}" hidden>There is more: show all of it</button>` : ''}
    ${out ? `<div class="tk-out${out[0] ? ` t-${out[0]}` : ''}" role="status">${esc(out[1])}</div>` : ''}
    ${by ? `<div class="faint small">${esc(by)}</div>` : ''}
    ${note ? `<div class="tk-out t-error" role="alert">${esc(plain(note))}</div>` : ''}
    ${url ? `<a class="tk-link" href="${esc(url)}" target="_blank" rel="noopener noreferrer">${ic('external-link', 's14')}Open in ${esc(tickets.tracker(p))}</a>` : ''}
    ${actionsHtml(p, { more })}
  </div>`;
}

/** A change longer than the dock shows says so: nobody approves half of it
 *  unaware. Call after every render of `root`. */
export function markCut(root) {
  const body = root.querySelector('.tk-body'), more = root.querySelector('.tk-more');
  if (body && more) more.hidden = body.scrollHeight <= body.clientHeight + 4;
}

// ── taps that were not meant ──────────────────────────────────────────────
/** Buttons that decide take a tap only once they have sat still for a
 *  moment: one that has just appeared, or moved, may be under a finger that
 *  was aiming at something else. Call after every render of `root`; returns
 *  a stop. */
export function settler(root) {
  let places = new Map(), timer = 0;
  const release = () => { for (const b of root.querySelectorAll('[data-tk-held]')) { b.removeAttribute('data-tk-held'); b.classList.remove('held'); } };
  return {
    after() {
      const now = new Map();
      let moved = false;
      for (const b of root.querySelectorAll('[data-tk-settle]')) {
        const card = b.closest('[data-tk-key]');
        const name = `${card && card.dataset.tkKey} ${b.dataset.tkResolve || ''} ${b.disabled}`;
        const { top, left } = b.getBoundingClientRect();
        now.set(name, [top, left]);
        const was = places.get(name);
        if (!was || Math.abs(was[0] - top) > 4 || Math.abs(was[1] - left) > 4) { b.setAttribute('data-tk-held', ''); b.classList.add('held'); moved = true; }
        else if (timer) { b.setAttribute('data-tk-held', ''); b.classList.add('held'); }
      }
      places = now;
      if (moved) { clearTimeout(timer); timer = setTimeout(() => { timer = 0; release(); }, SETTLE_MS); }
    },
    stop() { clearTimeout(timer); timer = 0; },
  };
}

function rejectSheet(p) {
  sheet(`<div class="sh"><h3>Reject this change?</h3></div>
    <p class="sheet-body">${esc(tickets.headline(p))}. It is not made, and the agent hears so.</p>
    <textarea class="input" data-tk-reason rows="3" maxlength="1000" placeholder="Why, for the agent (optional)" aria-label="Reason"></textarea>
    <div class="row2"><button class="btn block" data-close>Cancel</button><button class="btn block danger" data-tk-reject-send>Reject</button></div>`, {
    label: 'Reject this change',
    bind(el, close) {
      el.querySelector('[data-tk-reject-send]').onclick = () => {
        const reason = el.querySelector('[data-tk-reason]').value.trim();
        close();
        tickets.reject(p.id, reason);
      };
    },
  });
}

/** A click on a card. Answers whether it was one of its buttons. `decided(id)`
 *  hears of a decision before it is sent, to keep the card in place. */
export function cardClick(t, decided) {
  const p = tickets.find(t.dataset.id);
  if (t.hasAttribute('data-tk-held')) return true;
  if (t.dataset.tkApprove !== undefined) {
    // Exactly what this card shows, whatever has been read since.
    if (p) { decided(p.id); tickets.approve(p.id, t.dataset.tkApprove); }
  } else if (t.hasAttribute('data-tk-reject')) {
    if (p) { decided(p.id); rejectSheet(p); }
  } else if (t.dataset.tkResolve !== undefined) {
    if (p) { decided(p.id); tickets.resolve(p.id, t.dataset.tkResolve === 'yes'); }
  } else return false;
  return true;
}

// ── the page: a list, or one proposal ─────────────────────────────────────
export function mount(root, ctx, id) {
  root.innerHTML = `<div class="screen page-screen">
    <div class="pagehead"><button class="ibtn" data-back aria-label="Back">${ic('chevron-left', 's20')}</button><span class="grow"></span></div>
    <div class="page scrolly">
      <div class="ptitle"><span class="overline">Workspace</span><h1>Ticket changes</h1><p data-lead></p></div>
      <div data-list></div>
    </div>
  </div>`;
  const $ = (s) => root.querySelector(s);
  const box = $('[data-list]'), settle = settler(box);
  $('[data-back]').onclick = () => ctx.back();
  box.onclick = (e) => {
    const t = e.target.closest('button');
    if (!t || cardClick(t, () => {})) return;
    if (t.dataset.tkRow) ctx.go('#/tickets/' + encodeURIComponent(t.dataset.tkRow));
    else if (t.dataset.tkSession) ctx.go('#/s/' + encodeURIComponent(t.dataset.tkSession));
    else if (t.hasAttribute('data-tk-next')) {
      const p = tickets.next('', id);
      ctx.go(p ? '#/tickets/' + encodeURIComponent(p.id) : '#/tickets', true);
    }
  };
  const empty = (title, text) => `<div class="empty">${ic('ticket', 's20 muted')}<b>${esc(title)}</b><p>${esc(text)}</p></div>`;
  const row = (p) => {
    const [tone, words] = tickets.standing(p);
    const badge = { warning: 'warning', error: 'error', success: 'success', accent: 'accent' }[tone] || 'neutral';
    return `<button class="gi" data-tk-row="${esc(p.id)}"><span class="ico">${ic('ticket', 's16')}</span>
      <span class="tx">${esc(tickets.headline(p))}<span class="s">${esc(tickets.asker(p))}${tickets.waits(p) ? '' : ` · ${esc(words)}`}</span></span>
      ${tickets.waits(p) ? `<span class="badge ${badge}">${p.state === 'pending' ? 'Waiting' : p.state === 'failed' ? 'Not done' : 'Unclear'}</span>` : ''}
      <span class="v">${ic('chevron-right', 's14')}</span></button>`;
  };
  function html() {
    if (!tickets.status) return empty(bus.connected && tickets.stale ? 'Loading…' : bus.connected ? 'Not available' : 'Offline',
      bus.connected ? (tickets.stale ? 'Reading what waits.' : 'This hub has no ticket changes to show.') : 'What waits is read again once the hub answers.');
    if (!tickets.mayDecide()) return tickets.waiting() ? whereHtml() : empty('Nothing waits', 'When an agent wants to change a ticket, it asks here first.');
    if (id) {
      const p = tickets.find(id);
      if (!p) return empty('No longer there', 'This change was decided or taken back a while ago.');
      const more = (tickets.list || []).filter((o) => o.id !== id && tickets.waits(o)).length;
      const s = (p.session || {}).id;
      return cardHtml(p, { more }) + (s && sessions.has(s) ? `<button class="btn block" data-tk-session="${esc(s)}">Open its session</button>` : '');
    }
    const open = (tickets.list || []).filter((p) => tickets.waits(p) || p.state === 'applying');
    const done = (tickets.list || []).filter((p) => !open.includes(p)).reverse().slice(0, 20);
    return (open.length ? `<div class="glabel">Waiting · ${open.length}</div><div class="group">${open.map(row).join('')}</div>` : empty('Nothing waits', 'When an agent wants to change a ticket, it asks here first.'))
      + (done.length ? `<div class="glabel">Decided</div><div class="group">${done.map(row).join('')}</div>` : '');
  }
  let last = '';
  function update() {
    $('[data-lead]').textContent = 'Agents propose; nothing changes in your tracker until you approve it.' + (bus.connected ? '' : ' Reconnecting…');
    const now = html();
    if (now !== last) { box.innerHTML = now; last = now; }
    settle.after();
  }
  if (tickets.stale) tickets.loadTickets();
  update();
  return { update, destroy: settle.stop };
}
