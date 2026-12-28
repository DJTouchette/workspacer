// Account usage windows as the hub's `usage.report` lists them (native
// usage/accounts.rs), and which one stops a session's work (kernel usage.rs).
import { providerName } from './util.js';

const WINDOWS = [['five_hour', '5h', '5-hour window'], ['seven_day', 'Week', 'Week'], ['monthly', 'Month', 'Month']];

/** A window with a measured percentage and a reset still to come, else null. */
function reading(w, now) {
  const resets = w && w.resets_at > 0 ? w.resets_at : 0, used = w && w.used_percent;
  if (!resets || w.is_current === false || resets <= now || !used || used.state !== 'ok') return null;
  const pct = used.value;
  if (typeof pct !== 'number' || !(pct >= 0 && pct <= 100)) return null;
  const pace = w.pace && w.pace.known === true ? w.pace.expectedPct : null;
  return { pct, resets, expected: typeof pace === 'number' ? pace : null };
}

/** Each listed account with every window that has a reading: its own, the
 *  shortest first, then the weekly ones its plan meters per model. `label` is
 *  the short name, `name` the long one. `now` in seconds. */
export function accounts(report, now = Math.floor(Date.now() / 1000)) {
  const out = [];
  for (const p of (report && report.providers) || []) {
    for (const a of p.accounts || []) {
      if (a.source === 'transcript' || a.label === 'unattributed') continue;
      const windows = [], own = a.windows || {};
      for (const [key, label, name] of WINDOWS) {
        const read = reading(own[key], now);
        if (read) windows.push({ label, name, ...read });
      }
      for (const w of Array.isArray(a.model_windows) ? a.model_windows : []) {
        const model = w && typeof w.name === 'string' ? w.name.trim().slice(0, 24) : '', read = model && reading(w, now);
        if (read) windows.push({ label: model, name: `Week · ${model}`, ...read, expected: null });
      }
      const failure = a.failure && a.failure.detail;
      let unmeasured = null;
      if (!windows.length) {
        const states = WINDOWS.map(([k]) => own[k] && own[k].used_percent).filter(Boolean);
        if (!failure && states.every((w) => w.state === 'unavailable')) continue;
        unmeasured = a.failure && a.failure.kind === 'needs_reauth' ? 'Sign in again' : failure ? 'Refresh failed' : 'No reading yet';
      }
      const name = p.provider === 'copilot' ? 'Copilot' : providerName(p.provider);
      const title = a.is_default || !a.label || a.label === 'default' ? name : `${name} · ${a.label}`;
      out.push({ provider: p.provider, title, windows, unmeasured, stale: a.fresh === false });
    }
  }
  return out;
}

const UNIT = { day: 86400, hour: 3600, minute: 60, second: 1 };
/** When a limit lifts (seconds) by the provider's own words, said at `said`;
 *  0 when they name no time, or one of day, which is for people to read
 *  (kernel turn.rs `resets_at`). */
export function saidReset(reason, said) {
  const text = String(reason || ''), epoch = /usage limit reached\|(\d+)\s*$/i.exec(text);
  if (epoch) return Number(epoch[1]);
  const words = /(?:try again|resets|reset) in ([^.]*)/i.exec(text);
  let wait = 0;
  for (const [, n, unit] of words ? words[1].matchAll(/(\d+)\s+(day|hour|minute|second)s?\b/gi) : []) wait += n * UNIT[unit.toLowerCase()];
  return wait ? said + wait : 0;
}

/** The spent window of a session's status line that lasts longest, as
 *  `{name, resets}` (seconds, 0 when unknown): work goes on when that one is
 *  over. `null` when none is spent at `now` (seconds). */
export function exhausted(line, now) {
  let last = null;
  for (const [name, key] of [['weekly', 'sevenDay'], ['5-hour', 'fiveHour']]) {
    const pct = line && line[key + 'Pct'], resets = Math.max(0, Number(line && line[key + 'ResetsAt']) || 0);
    if (typeof pct !== 'number' || pct < 99.5 || (resets && resets <= now)) continue;
    if (!last || resets >= last.resets) last = { name, resets };
  }
  return last;
}
