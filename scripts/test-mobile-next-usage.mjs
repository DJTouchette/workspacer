#!/usr/bin/env node
// What /m-next makes of an agent's task list and of usage windows, with no
// page: js/plan.js (native conversation/plan.rs) and js/usage.js (native
// usage/accounts.rs, kernel usage.rs).
import assert from 'node:assert/strict';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const JS = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../services/hub-rs/assets/web/m-next/js');
const load = (f) => import(pathToFileURL(path.join(JS, f)).href);
const { stepsOf, currentPlan } = await load('plan.js');
const { accounts, exhausted, saidReset } = await load('usage.js');
const { whenNext } = await load('util.js');

// ── task lists ────────────────────────────────────────────────────────────
const steps = [{ content: 'Explore', status: 'completed' }, { content: 'Build', status: 'in_progress', activeForm: 'Building' }, { content: '  ', status: 'pending' }, { step: 'Ship', status: 'done' }, { content: 'Later', status: 'constructor' }];
assert.deepEqual(stepsOf({ steps }), [{ label: 'Explore', status: 'done' }, { label: 'Building', status: 'running' }, { label: 'Ship', status: 'done' }, { label: 'Later', status: 'pending' }]);
assert.equal(stepsOf(Array.from({ length: 90 }, () => ({ content: 'x' }))).length, 64, 'a long list is cut');
for (const odd of [null, undefined, 'x', {}, { steps: 'x' }, { steps: [null, 3, {}] }]) assert.equal(currentPlan(null, odd), null);
const at = (iso) => Date.parse(iso), one = (content) => ({ steps: [{ content, status: 'pending' }] });
const row = { ...one('row'), updatedAt: '2026-12-01T10:00:00Z' };
const shows = (held, r) => (currentPlan(held, r) || { steps: [{ label: '' }] }).steps[0].label;
assert.equal(shows(null, row), 'row');
assert.equal(shows({ ...one('held'), at: at('2026-12-01T10:00:00Z') }, row), 'held', 'a tie goes to the transcript');
assert.equal(shows({ ...one('held'), at: at('2026-12-01T09:00:00Z') }, row), 'row', 'a newer row wins');
assert.equal(shows({ ...one('held'), at: 0 }, row), 'held');
assert.equal(shows({ steps: [], at: at('2026-12-01T11:00:00Z') }, row), '', 'an emptied list is no list');

// ── usage windows ─────────────────────────────────────────────────────────
const now = 1000000, ok = (value, resets_at, more) => ({ used_percent: { state: 'ok', value }, resets_at, is_current: true, ...more });
const report = { providers: [
  { provider: 'claude', accounts: [
    { label: 'default', is_default: true, fresh: true, windows: { five_hour: ok(42, now + 3600, { pace: { known: true, expectedPct: 40 } }), seven_day: ok(18, now + 86400), monthly: { used_percent: { state: 'unavailable' } } },
      model_windows: [ok(61.5, now + 86400, { name: 'Fable' }), ok(9, now - 5, { name: 'Opus' }), { name: 'Sonnet', used_percent: { state: 'unknown' }, resets_at: now + 60 }, ok(5, now + 60)] },
    { label: 'work', windows: { five_hour: ok(3, now - 1) }, failure: { kind: 'needs_reauth', detail: 'expired' } },
    { label: 'unattributed', windows: { five_hour: ok(3, now + 60) } }] },
  { provider: 'copilot', accounts: [{ label: 'default', windows: { monthly: { used_percent: { state: 'unavailable' } } } }] }] };
const list = accounts(report, now);
assert.deepEqual(list.map((a) => [a.title, a.windows.map((w) => w.name), a.unmeasured]),
  [['Claude', ['5-hour window', 'Week', 'Week · Fable'], null], ['Claude · work', [], 'Sign in again']]);
assert.deepEqual([list[0].windows[0].label, list[0].windows[0].expected, list[0].windows[2].label], ['5h', 40, 'Fable']);
assert.deepEqual(accounts(null), []);

// The kernel's own cases (crates/workspacer-kernel/src/usage.rs).
const of = (five, week) => exhausted({ fiveHourPct: five && five[0], fiveHourResetsAt: five && five[1], sevenDayPct: week && week[0], sevenDayResetsAt: week && week[1] }, 1000);
assert.equal(of(), null); assert.equal(exhausted(undefined, 1000), null); assert.equal(of([99.4, 2000]), null);
assert.deepEqual(of([99.6, 2000]), { name: '5-hour', resets: 2000 });
assert.deepEqual(of([99.6, 2000], [100, 9000]), { name: 'weekly', resets: 9000 });
assert.deepEqual(of([99.6, 2000], [100]), { name: '5-hour', resets: 2000 });
assert.deepEqual(of([100], [100]), { name: '5-hour', resets: 0 });
assert.equal(of([100, 1000]), null); assert.deepEqual(of([100, 900], [100, 9000]), { name: 'weekly', resets: 9000 });

assert.equal(saidReset('You’ve hit your usage limit. Upgrade to Pro or try again in 2 hours 5 minutes.', 1000), 1000 + 7500);
assert.equal(saidReset('Claude AI usage limit reached|1752159600', 1000), 1752159600);
for (const none of [null, '', 'You’ve hit your limit · resets 3pm', 'Credit balance is too low', 'try again in a while']) assert.equal(saidReset(none, 1000), 0, String(none));

// ── when it resets ────────────────────────────────────────────────────────
const noon = new Date(2026, 11, 28, 12).getTime(), hour = 3600000, plain = (ms) => whenNext(noon + ms, noon).replace(/\u202f/g, ' ');
assert.match(plain(3 * hour), /^3:00 PM$|^15:00$/);
assert.match(plain(20 * hour), /^tomorrow /);
assert.match(plain(72 * hour), /^Thu\S* /);
assert.match(plain(24 * 9 * hour), /6/);
console.log('test-mobile-next-usage: ok');
