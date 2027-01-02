// Shared chrome: bottom sheets, confirmations, pickers and island notices.
// Native has no toasts; a notice drops out of the top of the screen (the
// title island on a phone) and leaves on its own.
import { esc, ic } from './util.js';

const layer = () => document.getElementById('overlay');

// ── Back closes what is on top ────────────────────────────────────────────
// Opening a sheet or the session menu puts one entry of the same address in
// the history, so the phone's Back takes that off and not the screen. Closed
// any other way the entry stays, for the next sheet to use; Back passes over
// it (`history.back()` on close would race the navigation a sheet can end in).
let closeTop = null;
let onSpare = !!(globalThis.history && history.state && history.state.overlay);
let address = globalThis.location ? location.href : '';
/** What is on top now, by the function that closes it. */
export function overlayOpened(close) {
  closeTop = close;
  if (!onSpare) { history.pushState({ overlay: true }, ''); onSpare = true; address = location.href; }
}
export function overlayClosed(close) { if (closeTop === close) closeTop = null; }
export function closeOverlay() { if (closeTop) closeTop(); }
/** How many entries Back has to pass to leave this screen. */
export const backSteps = () => (onSpare ? 2 : 1);
export function popped() {
  const left = onSpare, here = location.href === address;
  onSpare = !!(history.state && history.state.overlay);
  address = location.href;
  if (!left || onSpare || !here) return;
  if (closeTop) closeTop(); else history.back();
}

/** Go to a screen, for what is opened without the router's `ctx`. */
export const nav = { go() {} };

let sheetSeq = 0;
let openSheet = null;
/** Present a bottom sheet. `html` is its content (after the grab handle);
 *  `bind(root, close)` wires it. Returns close(). Only one sheet at a time. */
export function sheet(html, { bind, onClose, cls = '', label = 'Sheet' } = {}) {
  closeSheet();
  const id = ++sheetSeq;
  const root = layer();
  root.innerHTML = `<div class="scrim" data-scrim></div>
    <div class="sheet ${cls}" role="dialog" aria-modal="true" aria-label="${esc(label)}"><div class="grab"></div>${html}</div>`;
  root.hidden = false;
  requestAnimationFrame(() => root.classList.add('show'));
  const el = root.querySelector('.sheet');
  const close = () => {
    if (!openSheet || openSheet.id !== id) return;
    openSheet = null;
    overlayClosed(close);
    root.classList.remove('show');
    root.hidden = true;
    root.innerHTML = '';
    if (onClose) onClose();
  };
  openSheet = { id, close, el };
  overlayOpened(close);
  root.querySelector('[data-scrim]').onclick = close;
  for (const b of el.querySelectorAll('[data-close]')) b.onclick = close;
  if (bind) bind(el, close);
  return close;
}
export function closeSheet() { if (openSheet) openSheet.close(); }
export const sheetOpen = () => !!openSheet;
/** Re-render the open sheet's body in place (keeps it open). */
export function sheetRoot() { return openSheet ? openSheet.el : null; }

/** An in-app confirmation: resolves true on confirm. */
export function ask({ title, body = '', confirm = 'Continue', cancel = 'Cancel', danger = false }) {
  return new Promise((resolve) => {
    let answered = false;
    sheet(`<div class="sh"><h3>${esc(title)}</h3></div>
      ${body ? `<p class="sheet-body">${esc(body)}</p>` : ''}
      <div class="row2"><button class="btn block" data-no>${esc(cancel)}</button>
      <button class="btn block ${danger ? 'danger' : 'primary'}" data-yes>${esc(confirm)}</button></div>`, {
      label: title,
      bind(el, close) {
        el.querySelector('[data-yes]').onclick = () => { answered = true; close(); resolve(true); };
        el.querySelector('[data-no]').onclick = close;
      },
      onClose: () => { if (!answered) resolve(false); },
    });
  });
}

/** A list picker. options: [{value, label, detail?, on?, disabled?}]. */
export function pick(title, options, { footer = '' } = {}) {
  return new Promise((resolve) => {
    let chosen = false;
    const rows = options.map((o, i) => `<button class="mi${o.on ? ' on' : ''}" data-i="${i}"${o.disabled ? ' disabled' : ''}>
        <span class="tx">${esc(o.label)}${o.detail ? `<span class="s">${esc(o.detail)}</span>` : ''}</span>
        ${o.on ? ic('check', 's16 t-accent') : ''}</button>`).join('');
    sheet(`<div class="sh"><h3>${esc(title)}</h3><button class="ibtn" data-close aria-label="Close">${ic('x', 's18')}</button></div>
      <div class="group menu scrolly">${rows || '<div class="mi" disabled>Nothing to choose</div>'}</div>${footer}`, {
      label: title,
      bind(el, close) {
        for (const b of el.querySelectorAll('[data-i]')) {
          b.onclick = () => { chosen = true; close(); resolve(options[Number(b.dataset.i)].value); };
        }
      },
      onClose: () => { if (!chosen) resolve(undefined); },
    });
  });
}

let noticeTimer = null;
/** Drop a notice from the top. tone: '', 'error', 'warning', 'success'. */
export function notice(text, tone = '') {
  const el = document.getElementById('notice');
  if (!el) return;
  el.className = 'notice show' + (tone ? ' ' + tone : '');
  el.innerHTML = `${ic(tone === 'error' ? 'circle-x' : tone === 'warning' ? 'triangle-alert' : tone === 'success' ? 'circle-check' : 'info', 's16')}<span>${esc(text)}</span>`;
  el.setAttribute('role', tone === 'error' ? 'alert' : 'status');
  clearTimeout(noticeTimer);
  noticeTimer = setTimeout(() => el.classList.remove('show'), tone === 'error' ? 5000 : 3000);
  el.onclick = () => el.classList.remove('show');
}

/** Set markup only when it changed: a tap under way, focus and a running
 *  animation outlive an update that says the same. */
export function setHtml(el, html) { if (el.__html !== html) { el.__html = html; el.innerHTML = html; } }

/** Keep a scroll container pinned to the bottom while the user is there. */
export function stickToBottom(scroller) {
  let pinned = true;
  const atEnd = () => scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 80;
  scroller.addEventListener('scroll', () => { pinned = atEnd(); }, { passive: true });
  return {
    get pinned() { return pinned; },
    pin() { pinned = true; scroller.scrollTop = scroller.scrollHeight; },
    /** The view was scrolled from code: whether it is still at the end. */
    sync() { pinned = atEnd(); },
    after() { if (pinned) scroller.scrollTop = scroller.scrollHeight; },
  };
}

/** Make `parent`'s children the blocks in `htmls`, in order, reusing every
 *  element whose markup did not change. A live transcript update then touches
 *  only the turn that moved: nothing above it is rebuilt, so the scroll
 *  position, an iOS momentum fling and a text selection all survive it. A block
 *  whose markup holds more than one element is wrapped in a `display: contents`
 *  run, so it still lays out as siblings. */
export function patchBlocks(parent, htmls) {
  const had = [];
  for (const el of [...parent.children]) if (el.__html === undefined) el.remove(); else had.push(el);
  const kept = sameBlocks(had, htmls), used = new Set(kept);
  for (const el of had) if (!used.has(el)) el.remove();
  let at = parent.firstElementChild;
  htmls.forEach((html, i) => {
    const el = kept[i] || blockEl(html);
    if (el === at) at = at.nextElementSibling;
    else parent.insertBefore(el, at);
  });
}
/** Which of the elements `had` stays for each of `htmls`. Of several that read
 *  the same ("Worked for 10 sec") it is the one between the same neighbours:
 *  the blocks that are there once, both before and now, say where that is. */
function sameBlocks(had, htmls) {
  const count = (all) => { const n = new Map(); for (const html of all) n.set(html, (n.get(html) || 0) + 1); return n; };
  const before = count(had.map((el) => el.__html)), now = count(htmls);
  const placeOf = new Map(had.map((el, i) => [el.__html, i]));
  const places = htmls.map((html) => (before.get(html) === 1 && now.get(html) === 1 ? placeOf.get(html) : -1));
  const used = new Set(places);
  const take = (i, from, to) => {
    for (let at = from, step = from < to ? 1 : -1; at !== to; at += step) {
      if (!used.has(at) && had[at].__html === htmls[i]) { used.add(at); places[i] = at; return at; }
    }
    return -1;
  };
  // Above the first of those, from there up: blocks join and leave at the top.
  const first = places.findIndex((at) => at >= 0);
  for (let i = first - 1, end = places[first]; i >= 0 && end > 0; i--) {
    const at = take(i, end - 1, -1);
    if (at >= 0) end = at;
  }
  const next = [];
  for (let i = htmls.length - 1, end = had.length; i >= Math.max(first, 0); i--) { next[i] = end; if (places[i] >= 0) end = places[i]; }
  for (let i = Math.max(first, 0), last = -1; i < htmls.length; i++) {
    const at = places[i] >= 0 ? places[i] : last + 1 < next[i] ? take(i, last + 1, next[i]) : -1;
    if (at >= 0) last = at;
  }
  return places.map((at) => had[at]);
}
/** `patchBlocks` for a list of rows: an element `keyOf` still names keeps its
 *  place in the page and only what differs inside it is changed. What a finger
 *  or the keyboard holds (a swiped row, focus, a press under way) then outlives
 *  the update, and a spinner that is still there does not start again. */
export function patchRows(parent, htmls, keyOf) {
  const shown = new Set(), stale = new Map();
  const wanted = new Set(htmls);
  for (const el of parent.children) {
    shown.add(el.__html);
    const key = !wanted.has(el.__html) && keyOf(el);
    if (key) stale.set(key, el);
  }
  for (const html of stale.size ? htmls : []) {
    if (shown.has(html)) continue;
    const next = blockEl(html), el = stale.get(keyOf(next));
    if (el && el.nodeName === next.nodeName) { morph(el, next); el.__html = html; }
  }
  const focused = document.activeElement;
  patchBlocks(parent, htmls);
  // Moving a row takes the focus off it.
  if (focused && focused !== document.activeElement && parent.contains(focused)) focused.focus({ preventScroll: true });
}
/** Make `el` read as `next`. Inline styles are the page's own (a swipe under
 *  way) and stay, as do the classes the page put on a row for it. */
function morph(el, next) {
  if (!el.hasAttribute('data-swipe')) {
    for (const { name } of [...el.attributes]) if (name !== 'style' && !next.hasAttribute(name)) el.removeAttribute(name);
    for (const { name, value } of [...next.attributes]) if (el.getAttribute(name) !== value) el.setAttribute(name, value);
  }
  const have = [...el.childNodes], want = [...next.childNodes];
  want.forEach((w, i) => {
    const h = have[i];
    if (!h) el.append(w);
    else if (h.nodeName !== w.nodeName) h.replaceWith(w);
    else if (h.nodeType !== 1) { if (h.data !== w.data) h.data = w.data; }
    else if (!h.isEqualNode(w)) morph(h, w);
  });
  for (const h of have.slice(want.length)) h.remove();
}
const tpl = document.createElement('template');
function blockEl(html) {
  tpl.innerHTML = html;
  const frag = tpl.content;
  let el = frag.firstElementChild;
  if (!el || frag.childElementCount !== 1 || [...frag.childNodes].some((n) => n.nodeType === 3 && n.textContent.trim())) {
    el = document.createElement('div');
    el.className = 'blockrun';
    el.append(frag);
  } else {
    el.remove();
  }
  tpl.innerHTML = '';
  el.__html = html;
  return el;
}
