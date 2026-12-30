#!/usr/bin/env node
// /m-next's Sessions list in a real browser, against a scripted bus, while
// events arrive for its rows: a row that did not change is the same element, a
// row that did keeps its focus, its swipe and a swipe under way, order and
// sections follow the fleet, taps land on the right session, and the working
// indicator runs without laying the page out.
//
// Needs Playwright with a Chromium it can launch; without one it says so and
// exits 0, so it is not part of `make` targets that run everywhere.
import fs from 'node:fs';
import http from 'node:http';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { sidebarOf } from './mobile-next-sidebar.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const WEB = path.resolve(process.env.WKS_WEB_DIR || path.join(ROOT, 'services/hub-rs/assets/web'));
let chromium;
try { ({ chromium } = createRequire(import.meta.url)('playwright')); }
catch { console.log('test-mobile-next-list: playwright is not installed; skipped'); process.exit(0); }

const failures = [];
let checks = 0;
const check = (ok, what, detail = '') => { checks++; if (!ok) failures.push(what + (detail === '' ? '' : ': ' + detail)); };

function fakeBus({ source }) {
  const sidebarOf = new Function('return ' + source)();
  const now = Date.now();
  const row = (id, extra = {}) => ({
    sessionId: id, cwd: '/w/' + id, label: 'Agent ' + id, provider: 'claude', transport: 'stream', status: 'active', mode: 'input',
    ambientState: 'idle', sparse: true, lastActivity: now - 60000, created_at: new Date(now - 3600e3).toISOString(), subagents: [], ...extra,
  });
  window.__fleet = [
    ...Array.from({ length: 24 }, (_, i) => row('s' + i, i % 3 ? {} : { mode: 'responding', ambientState: 'streaming' })),
    row('kid', { parentSessionId: 's1' }),
  ];
  const triage = { version: 1, pinned: { s5: { order: 0, at: now } }, later: {}, done: { s7: { at: now } }, resurfaced: {} };
  window.__calls = [];
  let version = 1;
  const side = () => sidebarOf(window.__fleet, { version, triage });
  const answer = (method, params) => {
    window.__calls.push({ method, params });
    if (method === 'sidebar.get') return side();
    if (method === 'sidebar.clear' || method === 'sidebar.set') return {};
    if (method === 'sessions.snapshots') return { rows: window.__fleet, same: [], hashes: {} };
    if (method === 'sessionTriage.get') return triage;
    if (method === 'sessionArchive.get') return { version: 1, archived: {} };
    if (method === 'sessionOpen.get') return { version: 1, open: Object.fromEntries(window.__fleet.map((r) => [r.sessionId, now])), ended: {} };
    if (method === 'lookout.status') return { state: 'idle', sessionId: 'lk', unread: 0, counts: { needsYou: 0, working: 0 } };
    if (method === 'federation.peers' || method === 'nodes.list') return [];
    if (method === 'usage.report') return { providers: [] };
    return {};
  };
  class FakeSocket {
    static CONNECTING = 0; static OPEN = 1; static CLOSED = 3;
    constructor() {
      this.readyState = 0;
      window.__socket = this;
      setTimeout(() => { this.readyState = 1; this.onopen && this.onopen(); this.frame({ op: 'hello', scope: 'operator', methods: ['*'] }); }, 0);
    }
    frame(f) { this.onmessage && this.onmessage({ data: JSON.stringify(f) }); }
    send(text) {
      const f = JSON.parse(text);
      if (f.op === 'subscribe') this.frame({ op: 'subscribed', topics: f.topics });
      if (f.op === 'call') setTimeout(() => this.frame({ op: 'result', id: f.id, result: answer(f.method, f.params) }), 0);
    }
    close() { this.readyState = 3; }
  }
  window.WebSocket = FakeSocket;
  window.__event = (type, data) => window.__socket.frame({ op: 'event', event: { type, data } });
  /** A session's row changes. */
  window.__row = (id, change) => {
    const at = window.__fleet.findIndex((r) => r.sessionId === id);
    if (at < 0) window.__fleet.push(row(id, change)); else Object.assign(window.__fleet[at], change);
    window.__event('sessions.snapshot', window.__fleet.find((r) => r.sessionId === id));
    const { menuItems, ...next } = side();
    window.__event('sidebar.changed', { ...next, base: version, version: ++version, gone: [] });
  };
  let n = 0;
  /** Every row's changes, for as long as it runs. */
  window.__busy = (on) => {
    clearInterval(window.__busyTimer);
    if (on) window.__busyTimer = setInterval(() => { n++; for (const id of ['s0', 's2', 's3', 's4', 's6']) window.__row(id, { label: `Agent ${id} step ${n}` }); }, 20);
  };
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
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function open() {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, serviceWorkers: 'block' });
  const page = await context.newPage();
  page.setDefaultTimeout(8000);
  page.on('pageerror', (e) => errors.push(e.message));
  await page.addInitScript(fakeBus, { source: sidebarOf.toString() });
  await page.goto(base);
  await page.waitForSelector('[data-open="s1"]');
  await page.waitForSelector('[data-open="s2"]');
  await sleep(100);
  const cdp = await context.newCDPSession(page);
  const touch = (type, x, y) => cdp.send('Input.dispatchTouchEvent', { type, touchPoints: type === 'touchEnd' ? [] : [{ x, y }] });
  const at = (id) => page.evaluate((id) => { const w = document.querySelector(`[data-id="${id}"]`); w.scrollIntoView({ block: 'center' }); const r = w.getBoundingClientRect(); return { x: r.x + r.width / 2, y: r.y + r.height / 2 }; }, id);
  const swipe = async (id, hold) => {
    const { x, y } = await at(id);
    await touch('touchStart', x + 100, y);
    for (let dx = 20; dx <= 240; dx += 20) { await touch('touchMove', x + 100 - dx, y); await sleep(20); }
    if (hold) await hold();
    await touch('touchEnd');
  };
  return { context, page, cdp, swipe, touch, at };
}
const row = (page, id) => page.evaluate((id) => {
  const w = document.querySelector(`[data-id="${id}"]`);
  return w && { open: w.classList.contains('open'), dragging: w.classList.contains('dragging'), moved: w.querySelector('.row').style.transform, acts: w.querySelector('.acts').offsetWidth, title: w.querySelector('.title').textContent, focused: document.activeElement === w.querySelector('.row') };
}, id);
const order = (page) => page.evaluate(() => [...document.querySelectorAll('[data-list] [data-id], [data-list] .secthead')].map((e) => e.dataset.id || e.textContent));

{
  const { context, page, cdp, swipe, touch, at } = await open();

  // ── elements, focus and scroll outlive other rows' and their own changes ──
  await page.evaluate(() => {
    window.__was = new Map([...document.querySelectorAll('[data-list] [data-id]')].map((e) => [e.dataset.id, e]));
    window.__spin = document.querySelector('[data-id="s3"] .mk.bar').getAnimations()[0];
    document.querySelector('[data-open="s2"]').focus();
    document.querySelector('[data-list]').scrollTop = 150;
  });
  const top = await page.evaluate(() => document.querySelector('[data-list]').scrollTop);
  await page.evaluate(() => window.__busy(true));
  await sleep(300);
  await page.evaluate(() => window.__busy(false));
  await sleep(60);
  const kept = await page.evaluate(() => [...document.querySelectorAll('[data-list] [data-id]')].filter((e) => window.__was.get(e.dataset.id) !== e).map((e) => e.dataset.id));
  check(kept.length === 0, 'every row is still the same element', kept.join());
  check((await row(page, 's2')).focused, 'a changed row keeps the focus');
  check(/step \d+/.test((await row(page, 's2')).title), 'and shows its change', (await row(page, 's2')).title);
  check(await page.evaluate(() => document.querySelector('[data-id="s3"] .mk.bar').getAnimations()[0] === window.__spin), 'the fade of its mark did not start again');
  check(await page.evaluate(() => document.querySelector('[data-list]').scrollTop) === top, 'the list did not scroll');

  // ── a row swiped open, and one being swiped, while events arrive ─────────
  await page.evaluate(() => window.__busy(true));
  await swipe('s2', async () => {
    const held = await row(page, 's2');
    check(held.dragging && /translateX\(-\d/.test(held.moved), 'a swipe goes on through updates of its row', JSON.stringify(held));
  });
  await sleep(400);
  const opened = await row(page, 's2');
  check(opened.open && opened.acts > 0 && opened.moved === `translateX(${-opened.acts}px)`, 'the row stays swiped open', JSON.stringify(opened));
  await swipe('s4');
  await sleep(350);
  check((await row(page, 's4')).open && !(await row(page, 's2')).open, 'swiping another closes it');
  // A tap elsewhere closes it and opens what was tapped; its own row only closes.
  await page.evaluate(() => window.__busy(false));
  const edge = await page.evaluate(() => { const r = document.querySelector('[data-id="s4"]').getBoundingClientRect(); return [r.x + 30, r.y + r.height / 2]; });
  await page.touchscreen.tap(...edge);
  await sleep(50);
  check(!(await row(page, 's4')).open && !(await page.evaluate(() => location.hash)).includes('/s/'), 'tapping an open row closes it');
  await sleep(350);
  // The first tap after a swipe is meant.
  await swipe('s4');
  await sleep(350);
  await page.tap('[data-id="s4"] [data-archive]');
  await sleep(100);
  check(await page.evaluate(() => /Archive/.test(document.getElementById('notice').textContent)), 'the first tap on a swiped row\'s action works');

  // ── order, sections, rows that come and go ───────────────────────────────
  const before = await order(page);
  await page.evaluate(() => { window.__row('s8', { pendingApproval: { tool: 'Bash' } }); window.__row('fresh', { mode: 'responding', ambientState: 'streaming' }); });
  await sleep(100);
  const after = await order(page);
  check(after.includes('fresh') && new Set(after).size === after.length && before.every((x) => after.includes(x) || !/^(s\d+|kid)$/.test(x)), 'a new session appears once and nobody is lost', after.join());
  // What patching left is what drawing it from nothing gives.
  const markup = () => page.evaluate(() => document.querySelector('[data-list]').innerHTML.replace(/ style="[^"]*"/g, ''));
  const patched = await markup();
  await page.evaluate(() => { document.querySelector('[data-list]').replaceChildren(); window.__row('s8', {}); });
  await sleep(100);
  check(patched === await markup(), 'the updated list reads as one drawn from nothing');
  const s = after.join('|');
  check(/^PINNED1\|s5\|s\d/.test(s) && !/NEEDS YOU|WORKING|IDLE/.test(s) && /DONE1$/.test(s), 'sections follow the fleet', s);
  const heading = () => page.evaluate(() => document.querySelector('[data-count]').textContent);
  const counts = await page.evaluate(() => [...document.querySelectorAll('[data-only]')].map((b) => b.getAttribute('aria-label').split(',')[0]).join());
  check(counts === '1 waiting,9 working', 'the heading counts what its sessions are at', counts);
  await page.fill('input[type=search]', 'agent s1');
  await sleep(60);
  check((await order(page)).join() === 's1,kid,s10,s11,s12,s13,s14,s15,s16,s17,s18,s19', 'a search finds its rows, with their children', (await order(page)).join());
  check(await heading() === '12 / 26', 'and the heading says how many of them', await heading());
  await page.fill('input[type=search]', 'nothing like it');
  await sleep(60);
  check(await page.evaluate(() => document.querySelector('[data-list]').textContent.includes('No matching sessions') && !document.querySelector('[data-list] [data-id]')), 'a search for nothing says so');
  await page.tap('[data-clear-filters]');
  await sleep(60);
  check((await order(page)).length === after.length && await page.inputValue('input[type=search]') === '', 'Clear filters lists them all again');

  // ── the menu on a long press ───────────────────────────────────────────
  const press = async (id, move = 0) => {
    const { x, y } = await at(id);
    await touch('touchStart', x, y);
    if (move) await touch('touchMove', x, y + move);
    await sleep(600);
    await touch('touchEnd');
    await sleep(300);
  };
  const menu = () => page.evaluate(() => [...document.querySelectorAll('#overlay .sheet [data-item]')].map((b) => b.textContent));
  await press('s2');
  check((await menu()).filter((item) => !/^Do later/.test(item)).join() === 'Open,Rename…,New session in this folder,Show only this project,Copy folder path,Copy session ID,Pin,Mark done,Archive', 'a long press opens the menu the hub gives the row', (await menu()).join());
  check(!(await page.evaluate(() => location.hash)).includes('/s/'), 'and does not open the chat');
  await page.tap('#overlay [data-item="filter-project"]');
  await sleep(400);
  check((await order(page)).join() === 's2' && await page.evaluate(() => document.querySelector('[data-project-filter] b').textContent) === 's2', 'Show only this project filters the list', (await order(page)).join());
  await page.tap('[data-all-projects]');
  await sleep(60);
  check((await order(page)).length === after.length, 'All lists every project again');
  await press('s4', 30);
  check((await menu()).length === 0, 'a finger that moves opens no menu');

  // The held row leaves the list, so the list never hears the finger lift.
  {
    const { x, y } = await at('s4');
    await touch('touchStart', x, y);
    await sleep(600);
    await page.evaluate(() => document.querySelector('[data-id="s4"]').remove());
    await touch('touchEnd');
    await sleep(300);
    await page.keyboard.press('Escape');
    await sleep(400);
    await page.evaluate(() => document.querySelector('[data-id="s2"] button').dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })));
    await sleep(400);
    await page.evaluate(() => document.querySelector('#overlay [data-item="filter-project"]').click());
    await sleep(400);
    check((await order(page)).join() === 's2', 'a menu opened without a finger takes its first choice', (await order(page)).join());
    await page.tap('[data-all-projects]');
    await sleep(60);
  }

  // ── clearing a finished child, for every client ─────────────────────────
  await swipe('kid');
  await sleep(350);
  await page.tap('[data-id="kid"] [data-clear]');
  await sleep(60);
  const clears = await page.evaluate(() => window.__calls.filter((c) => c.method === 'sidebar.clear').map((c) => c.params));
  check(JSON.stringify(clears) === '[{"keys":["session:kid"]}]', 'Clear hides a finished child on the hub', JSON.stringify(clears));
  await page.evaluate(() => document.querySelector('[data-fold="done"]').focus());
  await page.keyboard.press('Enter');
  await sleep(60);
  check((await order(page)).at(-1) === 's7' && await page.evaluate(() => document.activeElement.dataset.fold === 'done' && document.activeElement.getAttribute('aria-expanded') === 'true'), 'a section opens and keeps the focus');

  // ── tapping a row after it moved and changed ─────────────────────────────
  await page.evaluate(() => { for (let i = 0; i < 20; i++) window.__row('s1', { label: 'Tapped ' + i }); });
  await sleep(60);
  await page.tap('[data-open="s1"]');
  await sleep(60);
  check(await page.evaluate(() => location.hash) === '#/s/s1', 'a tap opens the row that was tapped', await page.evaluate(() => location.hash));
  await page.evaluate(() => { location.hash = '#/'; });
  await page.waitForSelector('[data-list] .mk.bar');

  // ── the working indicator ────────────────────────────────────────────────
  await cdp.send('Performance.enable');
  const layouts = async () => (await cdp.send('Performance.getMetrics')).metrics.find((m) => m.name === 'LayoutCount').value;
  await sleep(300);
  const idle = await layouts();
  await sleep(1000);
  const ran = await layouts() - idle;
  check(ran < 10, 'an idle list with working agents is not laid out every frame', ran + ' layouts in a second');
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await sleep(50);
  const still = await page.evaluate(() => getComputedStyle(document.querySelector('[data-list] .mk.bar')).opacity);
  check(still === '1', 'with reduced motion the bar rests at full strength', still);
  await context.close();
}
await browser.close();
server.close();
check(errors.length === 0, 'no page errors', errors.join('; '));

if (failures.length) { console.error(`test-mobile-next-list: ${failures.length} of ${checks} checks failed:\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-list: ok (${checks} checks)`);
