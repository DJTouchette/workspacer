// Usage on the phone: one line per account under the list, and on a tap every
// window with when it resets.
import { usage } from '../store.js';
import { accounts } from '../usage.js';
import { esc, ic, mark, resetsIn, whenNext } from '../util.js';
import { sheet } from '../ui.js';

const toneOf = (pct) => (pct >= 90 ? 'error' : pct >= 70 ? 'warning' : 'success');
const meter = (w) => `<span class="meter"><i style="width:${w.pct}%;background:var(--wks-${toneOf(w.pct)})"></i>${w.expected != null ? `<b style="left:${Math.min(100, w.expected)}%"></b>` : ''}</span>
  <span class="t-${toneOf(w.pct)} pct">${Math.round(w.pct)}%</span>`;
const nameOf = (a) => `<span class="nm">${mark(a.provider)}<span class="${a.provider === 'claude' ? 't-clay' : ''}">${esc(a.title)}</span></span>`;

/** One line per measured account with its shortest window, then who has to
 *  sign in again (on the computer: this page cannot). */
export function usageHtml() {
  const list = accounts(usage);
  const rows = list.filter((a) => a.windows.length)
    .map((a) => `<span class="u">${nameOf(a)}<span class="muted">${esc(a.windows[0].label)}</span>${meter(a.windows[0])}</span>`)
    .concat(list.filter((a) => a.unmeasured === 'Sign in again').map((a) => `<span class="u muted">${ic('user-round', 's14 t-accent')}Sign in to ${esc(a.title)}</span>`));
  return rows.length ? `<button class="card usage" data-usage>${rows.join('')}</button>` : '';
}

const REST = { 'Sign in again': 'Sign in again on your computer.', 'Refresh failed': 'The last reading failed.', 'No reading yet': 'No reading yet.' };
export function openUsage() {
  const rows = accounts(usage).map((a) => `<section class="uacc"><div class="u">${nameOf(a)}${a.stale && a.windows.length ? '<span class="muted small">Older reading</span>' : ''}</div>` +
    (a.windows.map((w) => `<div class="uwin"><div class="u"><span class="nm">${esc(w.name)}</span>${meter(w)}</div>
      <div class="muted small">Resets in ${esc(resetsIn(w.resets))} · ${esc(whenNext(w.resets * 1000))}</div></div>`).join('') ||
      `<div class="muted small">${esc(REST[a.unmeasured])}</div>`) + '</section>').join('');
  sheet(`<div class="sh"><h3>Usage</h3><button class="ibtn" data-close aria-label="Close">${ic('x', 's18')}</button></div>
    <div class="usagelist scrolly">${rows || '<div class="empty"><p>No usage to show.</p></div>'}</div>`, { label: 'Usage' });
}
