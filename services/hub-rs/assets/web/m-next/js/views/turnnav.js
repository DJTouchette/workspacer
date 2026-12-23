// Moving through a long chat by what you asked: a pill over the dock steps to
// the message before or after the one you are reading, and its middle opens a
// list of them all. The phone's counterpart of native's turn_rail.rs.
import { esc, ic, spinner } from '../util.js';
import { sheet, patchRows, notice } from '../ui.js';

/** The start of a message as one run of words, without its Markdown marks and
 *  code blocks, cut at a whole word (native turn_rail.rs `gist`). */
export function gist(text, limit) {
  let out = '', code = false;
  for (const line of String(text ?? '').split('\n')) {
    if (line.trimStart().startsWith('```')) { code = !code; continue; }
    if (code) continue;
    for (const raw of line.split(/\s+/)) {
      const word = raw.replace(/\*\*|^[*`]+|[*`]+$/g, '');
      if (!word || /^[#>-]+$/.test(word)) continue;
      if (out.length + word.length >= limit) return (out || word.slice(0, limit)) + '…';
      out += (out ? ' ' : '') + word;
    }
  }
  return out;
}

/** `asks` below are transcriptBlocks' ({ block, text, answer }).
 *  `elementOf(ask)`: its element, null while the window leaves it out;
 *  `reveal(ask)`: widen the window to it; `older()`: the store's paging state;
 *  `loadOlder()`: ask for a page, false when there is none to ask for. */
export function mountTurnNav({ dock, scroll, pin, elementOf, reveal, older, loadOlder }) {
  const pill = document.createElement('div');
  pill.className = 'turnnav';
  pill.hidden = true;
  pill.setAttribute('role', 'group');
  pill.setAttribute('aria-label', 'Your messages');
  pill.innerHTML = `<button data-up aria-label="Previous message">${ic('chevron-up', 's18')}</button>` +
    `<button data-all aria-haspopup="dialog"></button><button data-down aria-label="Next message">${ic('chevron-down', 's18')}</button>`;
  dock.append(pill);
  const [up, all, down] = pill.children;

  let asks = [], inset = 0, room = 0, frame = 0;
  let picked = null;    // the element last gone to: it may sit too near the end to reach the top
  let seeking = null;   // { had, asked, done(added) }: paging back until a message turns up
  let list = null, listed = '';
  // Where the reader is: the message being read (-1 before the first), whether
  // its start is above the screen, and whether this is the end of the chat.
  let at = { ask: -1, into: false, end: true };

  function locate() {
    const top = scroll.scrollTop + inset;
    const end = scroll.scrollTop + scroll.clientHeight >= scroll.scrollHeight - 4;
    const held = picked && picked.isConnected ? asks.findIndex((a) => elementOf(a) === picked) : -1;
    if (held >= 0) return { ask: held, into: false, end };
    // Messages the window leaves out come first and are all above the screen.
    let lo = 0, hi = asks.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1, el = elementOf(asks[mid]);
      if (!el || el.offsetTop <= top + 8) lo = mid + 1; else hi = mid;
    }
    const ask = end ? asks.length - 1 : lo - 1;
    const el = ask >= 0 && elementOf(asks[ask]);
    return { ask, into: ask >= 0 && (!el || el.offsetTop < top - 8), end };
  }
  const off = (b, no) => { const v = String(no); if (b.getAttribute('aria-disabled') !== v) b.setAttribute('aria-disabled', v); };
  function look() {
    frame = 0;
    if (pill.hidden) return;
    at = locate();
    // Numbers would shift as earlier messages load.
    const label = older().hasOlder ? 'Messages' : `${Math.max(0, at.ask) + 1} of ${asks.length}`;
    if (!seeking && all.textContent !== label) { all.textContent = label; all.setAttribute('aria-label', `Your messages, ${label === 'Messages' ? 'list' : label}`); }
    off(up, !!seeking || (at.ask - (at.into ? 0 : 1) < 0 && !older().hasOlder));
    off(down, at.end && at.ask === asks.length - 1);
  }
  const later = () => { if (!frame) frame = requestAnimationFrame(look); };
  const letGo = () => { picked = null; if (seeking && !list) { seeking = null; later(); } };

  function go(i) {
    if (!asks[i]) return;
    reveal(asks[i]);
    const el = elementOf(asks[i]);
    if (!el) return;
    scroll.scrollTop = el.offsetTop - inset;
    pin.sync();
    picked = el;
    el.classList.remove('found');
    void el.offsetWidth;   // so a second visit plays it again
    el.classList.add('found');
    el.addEventListener('animationend', () => el.classList.remove('found'), { once: true });
    look();
  }
  up.onclick = () => {
    if (up.getAttribute('aria-disabled') === 'true') return;
    const i = at.ask - (at.into ? 0 : 1);
    if (i >= 0) { go(i); return; }
    seek((added) => { if (added) go(added - 1); });
    if (seeking) all.innerHTML = spinner();
  };
  down.onclick = () => {
    if (down.getAttribute('aria-disabled') === 'true') return;
    if (at.ask + 1 < asks.length) go(at.ask + 1); else { picked = null; pin.pin(); look(); }
  };
  all.onclick = openList;

  /** Read older pages until one holds a message of yours: a page can be all
   *  tool calls. */
  function seek(done) { seeking = { had: asks.length, asked: false, done }; pump(); }
  function pump() {
    if (!seeking) return;
    const st = older(), { had, asked, done } = seeking;
    const added = Math.max(0, asks.length - had);
    if (!added) {
      if (st.loadingOlder) return;
      if (asked && st.error) notice('Could not load earlier messages', 'error');
      else { seeking.asked = true; if (st.hasOlder && loadOlder()) return; }
    }
    seeking = null;
    done(added);
    later();
  }

  // ── the list ───────────────────────────────────────────────────────────
  function rows() {
    const st = older(), out = [];
    if (st.hasOlder || seeking) {
      out.push(`<button class="mi more" data-i="more"${seeking ? ' disabled' : ''}>${seeking ? spinner() : ic('history', 's16')}<span class="tx">${seeking ? 'Loading earlier messages…' : 'Show earlier messages'}</span></button>`);
    }
    asks.forEach((a, i) => {
      const said = gist(a.answer, 100), here = i === at.ask;
      out.push(`<button class="mi${here ? ' here' : ''}" data-i="${i}"${here ? ' aria-current="true"' : ''}><span class="tx"><span class="q">${esc(gist(a.text, 140))}</span>${said ? `<span class="s">${esc(said)}</span>` : ''}</span></button>`);
    });
    return out;
  }
  function drawList() {
    if (!list) return;
    const html = rows(), key = html.join('');
    if (key === listed) return;
    listed = key;
    patchRows(list, html, (el) => el.dataset.i);
  }
  function openList() {
    look();
    sheet(`<div class="sh"><h3>Your messages</h3><button class="ibtn" data-close aria-label="Close">${ic('x', 's18')}</button></div>
      <div class="group menu scrolly asks"></div>`, {
      label: 'Your messages',
      bind(el, close) {
        list = el.querySelector('.asks'); listed = '';
        drawList();
        const here = list.querySelector('.here');
        if (here) here.scrollIntoView({ block: 'center' });
        list.onclick = (e) => {
          const b = e.target.closest('[data-i]');
          if (!b) return;
          if (b.dataset.i !== 'more') { const i = Number(b.dataset.i); close(); go(i); return; }
          // Earlier ones land above: stay with the rows being read.
          seek((added) => {
            if (!list) return;
            const below = list.scrollHeight - list.scrollTop;
            drawList();
            if (added) list.scrollTop = list.scrollHeight - below;
          });
          drawList();
        };
      },
      onClose: () => { list = null; seeking = null; later(); },
    });
  }

  scroll.addEventListener('scroll', later, { passive: true });
  for (const type of ['touchstart', 'wheel', 'pointerdown', 'keydown']) scroll.addEventListener(type, letGo, { passive: true });
  return {
    /** The transcript was drawn. */
    update(next) {
      asks = next;
      const st = older();
      // Its own room at the end of the chat is not a reason to show it.
      const long = scroll.scrollHeight - room > scroll.clientHeight + 40;
      const show = long && (asks.length > 1 || (asks.length === 1 && st.hasOlder));
      if (show === pill.hidden) {
        pill.hidden = !show;
        const was = scroll.scrollHeight;
        scroll.classList.toggle('has-nav', show);
        room = show ? scroll.scrollHeight - was : 0;
        pin.after();
      }
      inset = parseFloat(getComputedStyle(scroll).paddingTop) || 0;
      pump();
      look();
      drawList();
    },
    /** The view moved for a reason of its own (a message was sent). */
    letGo,
    destroy() { cancelAnimationFrame(frame); seeking = null; },
  };
}
