#!/usr/bin/env node
// /m-next where an agent cannot go on by itself, in a real browser against a
// scripted bus: a usage limit, an interrupt it did not answer and minutes of
// silence each have a card with what can be done, on this hub and a linked
// one, and none on a phone that may only read. Also the agent's task list and
// every usage window.
//
// Needs Playwright with a Chromium it can launch; without one it says so and
// exits 0, so it is not part of `make` targets that run everywhere.
// WKS_SHOTS=<dir> also keeps what each step looks like.
import fs from 'node:fs';
import http from 'node:http';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { sidebarOf } from './mobile-next-sidebar.mjs';
import { SCOPES } from './mobile-next-scopes.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const WEB = path.resolve(process.env.WKS_WEB_DIR || path.join(ROOT, 'services/hub-rs/assets/web'));
const SHOTS = process.env.WKS_SHOTS || '';
let chromium;
try { ({ chromium } = createRequire(import.meta.url)('playwright')); }
catch { console.log('test-mobile-next-stuck: playwright is not installed; skipped'); process.exit(0); }

const failures = [];
let checks = 0;
const check = (ok, what, detail = '') => { checks++; if (!ok) failures.push(what + (detail === '' ? '' : ': ' + detail)); };

function fakeBus([source, scope, methods]) {
  const sidebarOf = new Function('return ' + source)();
  const now = Date.now(), sec = Math.floor(now / 1000), min = 60000;
  const row = (id, over) => ({ sessionId: id, cwd: '/w/a', label: id, provider: 'claude', transport: 'stream', status: 'active', mode: 'idle', ambientState: 'idle', compacting: false, sparse: true, lastActivity: now, subagents: [], ...over });
  const limit = (at, reason) => ({ lastTurn: { outcome: 'limit', reason, at } });
  const line = (pct, resets) => ({ statusLine: { fiveHourPct: pct, fiveHourResetsAt: resets, sevenDayPct: 40, sevenDayResetsAt: sec + 4 * 86400 } });
  const work = { mode: 'responding', ambientState: 'responding' };
  const rows = [
    row('limited', { ...limit(now - min), ...line(100, sec + 7500) }),
    row('over', { ...limit(now - 90 * min), ...line(100, sec - 600) }),
    row('said', limit(now - min, 'You’ve hit your usage limit. Try again in 10 minutes.')),
    row('credits', limit(now - min, 'Credit balance is too low')),
    row('ended', { ...limit(now - min), ...line(100, sec + 7500), status: 'ended', mode: 'stopped', ambientState: 'stopped', continuesAt: now + 7515000, queuedMessages: [{ id: 'q', text: 'Later' }], queuePaused: true }),
    row('spent', line(100, sec + 7500)),
    row('quiet', { ...work, quietSince: now - 12 * min }),
    row('deaf', { ...work, quietSince: now - 7 * min, interruptUnanswered: now - min }),
    row('other', { ...work, provider: 'opencode', quietSince: now - 7 * min }),
    row('busy', { ...work, plan: { steps: [{ content: 'Read the code', status: 'completed' }, { content: 'Fix the parser', status: 'in_progress', activeForm: 'Fixing the parser' }, { content: 'Run the tests', status: 'pending' }], updatedAt: new Date(now).toISOString() } }),
  ];
  const far = [row('far', { ...limit(now - min), ...line(100, sec + 7500), hub: 'desk' })];
  const w = window;
  const ok = (value, resets_at) => ({ used_percent: { state: 'ok', value }, resets_at, is_current: true });
  w.__calls = []; w.__fail = {};
  const answer = (method, p) => {
    const fail = w.__fail[method];
    if (fail) { delete w.__fail[method]; throw new Error(fail); }
    if (method === 'sessions.snapshots') return { rows, same: [], hashes: {} };
    if (method === 'hub:desk/sessions.snapshots') return { rows: far, same: [], hashes: {} };
    if (/sessions.conversation$/.test(method)) return { seq: 1, first_seq: 1, window_first_seq: 1, items: p.sinceSeq ? [] : [{ seq: 1, kind: 'user_message', text: 'Fix the parser', timestamp: new Date(now - 3600000).toISOString() }] };
    if (/sessions.continueAtReset$/.test(method)) return p.cancel ? { queue: [] } : { at: now + 7515000, queue: [] };
    if (method === 'sidebar.get') return sidebarOf(rows);
    if (method === 'sessionTriage.get') return { version: 1, pinned: {}, later: {}, done: {}, resurfaced: {} };
    if (method === 'sessionArchive.get') return { version: 1, archived: {} };
    if (method === 'sessionOpen.get') return { version: 1, open: Object.fromEntries(rows.map((r) => [r.sessionId, now])), ended: { ended: now } };
    if (method === 'federation.peers') return [{ name: 'desk', state: 'connected', connected: true }];
    if (method === 'nodes.list' || method === 'launch.providers' || method === 'jobs.list') return [];
    if (method === 'usage.report') return { providers: [{ provider: 'claude', accounts: [
      { label: 'default', is_default: true, fresh: true, windows: { five_hour: ok(100, sec + 7500), seven_day: ok(62, sec + 4 * 86400) }, model_windows: [{ name: 'Fable', ...ok(81, sec + 4 * 86400) }] },
      { label: 'work', fresh: true, windows: { five_hour: ok(12, sec + 1200) } }] },
    { provider: 'codex', accounts: [{ label: 'default', is_default: true, windows: {}, failure: { kind: 'needs_reauth', detail: 'x' } }] }] };
    return {};
  };
  class FakeSocket {
    static CONNECTING = 0; static OPEN = 1; static CLOSED = 3;
    constructor() {
      this.readyState = 0;
      setTimeout(() => { w.__socket = this; this.readyState = 1; this.onopen && this.onopen(); this.frame({ op: 'hello', scope, methods }); }, 0);
    }
    frame(f) { if (this.readyState === 1) this.onmessage && this.onmessage({ data: JSON.stringify(f) }); }
    send(text) {
      const f = JSON.parse(text);
      if (f.op === 'subscribe') this.frame({ op: 'subscribed', topics: f.topics });
      if (f.op !== 'call') return;
      w.__calls.push({ method: f.method, params: f.params });
      const say = () => { try { this.frame({ op: 'result', id: f.id, result: answer(f.method, f.params) }); } catch (e) { this.frame({ op: 'error', id: f.id, error: e.message }); } };
      if (w.__hold === f.method) { w.__hold = ''; w.__release = say; } else setTimeout(say, 0);
    }
    close() { this.readyState = 3; }
  }
  w.WebSocket = FakeSocket;
  /** The row as the hub now has it: `over` on what it had, without `gone`. */
  w.__row = (id, over, gone = []) => { const r = Object.assign(rows.find((x) => x.sessionId === id), over); for (const k of gone) delete r[k]; w.__socket.frame({ op: 'event', event: { type: 'sessions.snapshot', data: { ...r } } }); };
}

const TYPES = { html: 'text/html; charset=utf-8', js: 'application/javascript', css: 'text/css', svg: 'image/svg+xml', woff2: 'font/woff2', webmanifest: 'application/manifest+json' };
const server = http.createServer((req, res) => {
  let p = new URL(req.url, 'http://x').pathname;
  if (p === '/auth/pair') { res.setHeader('content-type', 'application/json'); return res.end('{"paired":true}'); }
  if (p.endsWith('/')) p += 'index.html';
  const file = path.join(WEB, path.normalize(p));
  if (!file.startsWith(WEB) || !fs.existsSync(file)) { res.statusCode = 404; return res.end(); }
  res.setHeader('content-type', TYPES[file.split('.').pop()] || 'application/octet-stream');
  res.end(fs.readFileSync(file));
});
await new Promise((r) => server.listen(0, '127.0.0.1', r));
const base = `http://127.0.0.1:${server.address().port}/m-next/`;
const browser = await chromium.launch({ args: ['--no-sandbox'] });
const errors = [];
async function phone(scope) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: SHOTS ? 2 : 1, isMobile: true, hasTouch: true, serviceWorkers: 'block', locale: 'en-US' });
  const page = await context.newPage();
  page.setDefaultTimeout(8000);
  page.on('pageerror', (e) => errors.push(e.message));
  await page.addInitScript(fakeBus, [sidebarOf.toString(), scope, SCOPES[scope]]);
  await page.goto(base);
  await page.waitForSelector('[data-open="busy"]');
  return page;
}
const page = await phone('operator');
const shot = async (name, on = page) => { if (SHOTS) { await on.waitForTimeout(350); await on.screenshot({ path: path.join(SHOTS, name + '.png') }); } };
const chat = async (id, on = page) => { await on.evaluate((h) => { location.hash = h; }, '#/s/' + id); await on.waitForFunction((t) => document.querySelector('.island .tt')?.textContent.includes(t), id); await on.waitForTimeout(60); };
const card = (on = page) => on.evaluate(() => document.querySelector('[data-stuck]')?.textContent.replace(/\s+/g, ' ') || '');
const does = (on = page) => on.evaluate(() => [...document.querySelectorAll('[data-stuck-do]')].filter((b) => !b.disabled).map((b) => b.textContent));
const calls = (method) => page.evaluate((m) => window.__calls.filter((c) => c.method === m), method);
const waits = (fn, arg) => page.waitForFunction(fn, arg);
const said = () => page.evaluate(() => document.getElementById('notice').textContent);

// ── a usage limit ─────────────────────────────────────────────────────────
await chat('limited');
check(/^Claude’s 5-hour usage limit is reached · resets in 2h [45]m/.test(await card()), 'the limit names its window and its reset', await card());
check(String(await does()) === 'Continue at the reset', 'and offers to go on then', String(await does()));
await shot('limit');
await page.click('[data-stuck-do="continue"]');
await waits(() => /continues when it resets/.test(document.querySelector('[data-stuck]').textContent));
check(JSON.stringify((await calls('sessions.continueAtReset')).map((c) => c.params)) === '[{"sessionId":"limited"}]', 'asked once, for this session');
check(String(await does()) === 'Don’t continue', 'and can be taken back');
check(await page.evaluate(() => !document.querySelector('[data-stuck-x]')), 'a promise is not hidden');
await page.evaluate(() => window.__row('limited', { queuedMessages: [{ id: 'q', text: 'And the docs' }], queuePaused: true, continuesAt: Date.now() + 7515000 }));
await waits(() => /Sent when the usage limit resets/.test(document.querySelector('.queue')?.textContent || ''));
await shot('limit-continues');
await page.click('[data-stuck-do="stay"]');
await waits(() => document.querySelector('[data-stuck-do="continue"]:not([disabled])'));
check((await calls('sessions.continueAtReset')).at(-1).params.cancel === true, 'taking it back cancels');
await page.evaluate(() => window.__row('limited', { queuedMessages: [], queuePaused: false }, ['continuesAt']));
await page.click('[data-stuck-x]');
await waits(() => !document.querySelector('[data-stuck]'));
check(true, 'the card can be put away');

await chat('over');
check(/has reset Send a message/.test((await card()).replace('reset', 'reset ').replace(/\s+/g, ' ')) && String(await does()) === 'Continue now', 'a limit that is over says so', `${await card()} / ${await does()}`);
await chat('said');
check(/usage limit is reached · resets in [89]m.*Try again in 10 minutes/.test(await card()) && String(await does()) === 'Continue at the reset', 'without a reading, the provider’s words', await card());
await page.evaluate(() => { window.__fail['sessions.continueAtReset'] = 'its provider did not say when the limit resets'; });
await page.click('[data-stuck-do]');
await waits(() => /did not say when/.test(document.getElementById('notice').textContent));
check(String(await does()) === 'Continue at the reset', 'a refusal is said, and the button stays', await said());
await chat('credits');
check(/Stopped by a usage limit.*Credit balance/.test(await card()) && !(await does()).length, 'with no reset known, no button that could only fail', `${await card()} / ${await does()}`);
await chat('ended');
check(!/continues/.test(await card()) && !(await does()).length && !/when the usage limit resets/.test(await page.evaluate(() => document.querySelector('.queue').textContent)), 'an ended session is not said to go on', await card());
await chat('limited');
await page.evaluate(() => window.__row('limited', { queuedMessages: [{ id: 'q', text: 'And the docs' }], queuePaused: true, continuesAt: Date.now() + 7515000 }));
await waits(() => document.querySelector('.queue'));
await page.evaluate(() => window.__row('limited', {}, ['queuedMessages', 'queuePaused', 'continuesAt']));
await page.waitForTimeout(80);
check(await page.evaluate(() => !!document.querySelector('.queue')), 'an event that says nothing of the queue does not empty it');
await page.evaluate(() => { document.dispatchEvent(new Event('visibilitychange')); window.__socket.readyState = 3; window.__socket.onclose({}); });
await waits(() => !document.querySelector('.queue') && !/continues/.test(document.querySelector('[data-stuck]')?.textContent || ''));
check(true, 'a queue the hub no longer has does not stay');
await chat('spent');
check(/Messages may fail/.test(await card()) && !(await does()).length, 'a spent account with nothing cut short only warns', await card());
await chat('far');
await page.click('[data-stuck-do="continue"]');
await waits(() => window.__calls.some((c) => c.method === 'hub:desk/sessions.continueAtReset'));
check(!(await calls('sessions.continueAtReset')).some((c) => c.params.sessionId === 'far'), 'a linked machine’s session is asked of its own hub');

// ── nothing heard from it ─────────────────────────────────────────────────
await chat('quiet');
check(/^No activity for 12 min/.test(await card()) && String(await does()) === 'End and resume', 'silence has a card', await card());
await shot('quiet');
await page.click('[data-stuck-do="end"]'); await page.click('[data-no]');
check((await calls('sessions.endAndResume')).length === 0, 'it asks first');
// It is heard from while the question is read.
await page.click('[data-stuck-do="end"]'); await page.waitForSelector('[data-yes]');
await page.evaluate(() => window.__row('quiet', {}, ['quietSince']));
await waits(() => !document.querySelector('[data-stuck]'));
await page.click('[data-yes]');
await waits(() => /moved on/.test(document.getElementById('notice').textContent));
check((await calls('sessions.endAndResume')).length === 0, 'an agent that came back is not ended');

await chat('deaf');
check(/has not answered the interrupt/.test(await card()), 'an unanswered interrupt comes before the silence', await card());
await page.evaluate(() => { window.__hold = 'sessions.endAndResume'; });
await page.click('[data-stuck-do="end"]'); await page.click('[data-yes]');
await waits(() => /Ending the agent/.test(document.querySelector('[data-stuck]')?.textContent || ''));
check(!(await does()).length, 'under way, nothing more to tap');
await page.evaluate(() => { window.__row('deaf', { mode: 'idle', ambientState: 'idle' }, ['quietSince', 'interruptUnanswered']); window.__release(); });
await waits(() => !document.querySelector('[data-stuck]') && /resumed on the same/.test(document.getElementById('notice').textContent));
check((await calls('sessions.endAndResume')).length === 1, 'ended and resumed once');
await chat('other');
check(/No activity/.test(await card()) && !(await does()).length, 'an agent that cannot be resumed is not offered it', await card());

// ── the task list ─────────────────────────────────────────────────────────
await chat('busy');
const line = () => page.evaluate(() => document.querySelector('[data-plan]')?.textContent.trim() || '');
check(await line() === 'Task list, 1 of 3 done:Fixing the parser1/3', 'one line says where it is', await line());
await page.click('[data-plan]');
await page.waitForSelector('.pstep.running');
await shot('tasks');
const step = { steps: [{ content: 'Read the code', status: 'completed' }, { content: 'Fix the parser', status: 'completed' }, { content: 'Run the tests', status: 'completed' }], updatedAt: new Date(Date.now() + 1000).toISOString() };
await page.evaluate((plan) => window.__row('busy', { plan }), step);
await waits(() => document.querySelectorAll('.pstep.done').length === 3 && /3 of 3/.test(document.querySelector('[data-plan-count]').textContent));
check(await line() === 'Task list, 3 of 3 done:All tasks done3/3', 'an open list follows the agent', await line());
await page.click('[data-close]');
await page.evaluate(() => window.__row('busy', {}, ['plan']));
await waits(() => !document.querySelector('[data-plan]'));
check(true, 'a list that is gone is not kept');

// ── usage ─────────────────────────────────────────────────────────────────
await page.evaluate(() => { location.hash = '#/'; });
await page.click('[data-usage]');
await page.waitForSelector('.uwin');
const uses = await page.evaluate(() => [...document.querySelectorAll('.uwin')].map((w) => w.textContent.replace(/\s+/g, ' ').trim()));
check(uses.length === 4 && /^5-hour window 100% Resets in 2h [45]m · /.test(uses[0]) && /^Week · Fable 81% Resets in [34]d/.test(uses[2]), 'every window, with its reset', JSON.stringify(uses));
check(/Sign in again/.test(await page.evaluate(() => document.querySelector('.usagelist').textContent)), 'and who has none');
await shot('usage');

// ── a phone that may only read ────────────────────────────────────────────
const reader = await phone('view');
await chat('limited', reader);
check(/usage limit is reached/.test(await card(reader)) && !(await does(reader)).length, 'Read-only sees the limit and no button');
await chat('quiet', reader);
check(/No activity/.test(await card(reader)) && !/Ending it/.test(await card(reader)) && !(await does(reader)).length, 'nor one to end it');
const triage = await phone('triage');
await chat('limited', triage);
check(String(await does(triage)) === 'Continue at the reset', 'Triage may continue');
await chat('quiet', triage);
check(String(await does(triage)) === 'End and resume', 'and end and resume');

await browser.close(); server.close();
check(errors.length === 0, 'no page errors', errors.join('; '));
if (failures.length) { console.error(`test-mobile-next-stuck: ${failures.length} of ${checks} checks failed:\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-stuck: ok (${checks} checks)`);
