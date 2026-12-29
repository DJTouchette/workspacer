#!/usr/bin/env node
// /m-next's day and unseen lines (js/lines.js, js/readmark.js) in a real
// browser, against a scripted bus: the hub's mark is read before it is moved,
// opening goes to the line, reading keeps it, a message sent or coming back
// later ends it, and the day is named again when midnight passes. Where the
// lines go is test-mobile-next-lines.mjs.
//
// Needs Playwright with a Chromium it can launch; without one it says so and
// exits 0, so it is not part of `make` targets that run everywhere.
import fs from 'node:fs';
import http from 'node:http';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const WEB = path.resolve(process.env.WKS_WEB_DIR || path.join(ROOT, 'services/hub-rs/assets/web'));
let chromium;
try { ({ chromium } = createRequire(import.meta.url)('playwright')); }
catch { console.log('test-mobile-next-unseen: playwright is not installed; skipped'); process.exit(0); }

const failures = [];
let checks = 0;
const same = (got, want, what) => { checks++; if (JSON.stringify(got) !== JSON.stringify(want)) failures.push(`${what}: ${JSON.stringify(got)}, not ${JSON.stringify(want)}`); };

/** `turns` questions and answers, a minute apart, the last answer just now;
 *  `seen`: minutes ago the hub's mark stands at, null for none. */
function fakeBus({ turns, seen, days = 0 }) {
  const now = Date.now(), MINUTE = 60000;
  const row = { sessionId: 'a', cwd: '/w/a', label: 'Agent a', provider: 'claude', transport: 'stream', status: 'active', mode: 'input', ambientState: 'idle',
    sparse: true, lastActivity: now, created_at: new Date(now - 3600e3).toISOString(), subagents: [] };
  const log = [];
  const add = (kind, text, at) => log.push({ seq: log.length + 1, kind, text, message_id: 'm' + log.length, timestamp: new Date(at).toISOString() });
  if (days) { add('user_message', 'Long ago', now - days * 86400000); add('assistant_text', 'Then.', now - days * 86400000 + 1000); }
  for (let n = 0; n < turns; n++) {
    add('user_message', `Question ${n}`, now - (2 * (turns - n) - 1) * MINUTE);
    add('assistant_text', `Answer ${n}.\n\n${'Some words about it. '.repeat(12)}`, now - (2 * (turns - n) - 2) * MINUTE);
  }
  let mark = seen === null ? null : now - seen * MINUTE;
  window.__calls = []; window.__log = log;
  window.__say = (text, kind = 'assistant_text', at = Date.now()) => { add(kind, text, at); window.__event('sessions.snapshot', { ...row, lastActivity: Date.now() }); };
  window.__elsewhere = (at) => { mark = at; window.__event('sessionRead.changed', { sessionId: 'a', at }); };
  window.__page = (visible) => {
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => (visible ? 'visible' : 'hidden') });
    document.dispatchEvent(new Event('visibilitychange'));
  };
  const answer = (method, p) => {
    if (method === 'sessions.snapshots') return { rows: [row], same: [], hashes: {} };
    if (method === 'sessions.conversation') {
      const from = p.beforeSeq ? log.filter((x) => x.seq < p.beforeSeq) : p.sinceSeq ? log.filter((x) => x.seq > p.sinceSeq) : log;
      const items = p.limit ? from.slice(-p.limit) : from;
      return { seq: log.length, items, first_seq: 1, window_first_seq: items.length ? items[0].seq : 0, ...(p.beforeSeq ? { before: p.beforeSeq } : {}) };
    }
    if (method.startsWith('sessionRead.')) {
      window.__calls.push(method.slice(12));
      if (method === 'sessionRead.mark') { mark = Math.max(mark || 0, Date.now(), p.at || 0); window.__event('sessionRead.changed', { sessionId: 'a', at: mark }); }
      return { sessionId: 'a', at: mark };
    }
    if (method === 'sessions.sendMessage') { setTimeout(() => window.__say(p.text, 'user_message'), 30); return { ok: true }; }
    if (method === 'sessionTriage.get') return { version: 1, pinned: {}, later: {}, done: {}, resurfaced: {} };
    if (method === 'sessionArchive.get') return { version: 1, archived: {} };
    if (method === 'sessionOpen.get') return { version: 1, open: { a: now }, ended: {} };
    if (method === 'federation.peers' || method === 'nodes.list') return [];
    return {};
  };
  class FakeSocket {
    static CONNECTING = 0; static OPEN = 1; static CLOSED = 3;
    constructor() {
      this.readyState = 0; window.__socket = this;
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
const browser = await chromium.launch({ args: ['--no-sandbox'] });
const errors = [];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function open(chat, clock) {
  // Without a clock of its own a case runs around midday, so that its chat never
  // reaches back over midnight and shows a "Today" line. (Etc/GMT+5 is UTC-5.)
  const past = new Date().getUTCHours() - 12;
  const midday = past ? `Etc/GMT${past > 0 ? '+' : ''}${past}` : 'UTC';
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, serviceWorkers: 'block', timezoneId: clock ? 'America/New_York' : midday });
  const page = await context.newPage();
  page.setDefaultTimeout(8000);
  page.on('pageerror', (e) => errors.push(e.message));
  if (clock) await page.clock.install({ time: new Date(clock) });
  await page.addInitScript(fakeBus, chat);
  await page.goto(`http://127.0.0.1:${server.address().port}/m-next/#/s/a`);
  if (clock) await page.clock.runFor(1500);
  await page.waitForSelector('.thread .you');
  await sleep(400);
  return page;
}
/** What the lines say, what the first thing after each is, whether the unseen
 *  one stands under the title, and whether this is the end of the chat. */
const look = (page) => page.evaluate(() => {
  const s = document.querySelector('[data-scroll]'), top = parseFloat(getComputedStyle(s).paddingTop), line = document.querySelector('.chatline.new');
  return { lines: [...document.querySelectorAll('.chatline')].map((e) => e.textContent), over: line ? (line.nextElementSibling.matches('.workline') ? line.nextElementSibling.nextElementSibling : line.nextElementSibling).textContent.slice(0, 11) : '',
    at: !!line && Math.abs(line.offsetTop - s.scrollTop - top) < 3, end: s.scrollTop + s.clientHeight >= s.scrollHeight - 80 };
});
const calls = (page) => page.evaluate(() => window.__calls.splice(0));
const run = (page, fn, ...a) => page.evaluate(fn, ...a).then(() => sleep(350));
/** Something said, and the chat drawn with it. */
const say = async (page, text) => {
  await page.evaluate((text) => window.__say(text), text);
  await page.waitForFunction((text) => document.querySelector('.thread').textContent.includes(text), text);
  await sleep(150);
};
const drag = (page, to) => run(page, (to) => { const s = document.querySelector('[data-scroll]'); s.dispatchEvent(new Event('touchstart')); s.scrollTop = to; }, to);

await Promise.all([
  async () => {
    const page = await open({ turns: 20, seen: 11.5 });
    same(await calls(page), ['get', 'mark'], 'the mark is read before it is moved');
    same(await look(page), { lines: ['6 new'], over: 'Answer 14.S', at: true, end: false }, 'opening goes to the line');
    await say(page, 'Answer 20. One more.');
    same(await look(page), { lines: ['7 new'], over: 'Answer 14.S', at: true, end: false }, 'what comes while reading there is new too, and moves nothing');
    await drag(page, 1e6);
    await say(page, 'Answer 21. Watched.');
    same((await look(page)).lines, ['7 new'], 'read to the end, the line stands and what is watched is not counted');
    await page.fill('[data-input]', 'Thanks');
    await page.locator('button[data-send]').tap();
    await sleep(500);
    same(await look(page), { lines: [], over: '', at: false, end: true }, 'a message sent ends it');
  },
  async () => {
    // The line is further back than the first page of the chat.
    const page = await open({ turns: 60, seen: 90.5 });
    await sleep(400);
    same(await look(page), { lines: ['46 new'], over: 'Answer 14.S', at: true, end: false }, 'older pages are read until it is found');
  },
  async () => {
    const page = await open({ turns: 20, seen: null });
    same(await look(page), { lines: [], over: '', at: false, end: true }, 'a chat no client ever marked has nothing new');
    await say(page, 'Watched.');
    same((await look(page)).lines, [], 'nor what is watched live');
    await calls(page);
    await run(page, () => window.__page(false));
    await run(page, () => { window.__say('Mine.', 'user_message'); for (let i = 0; i < 9; i++) window.__say(`Unwatched ${i}. ` + 'Words about it. '.repeat(20)); });
    same(await calls(page), [], 'nothing is marked while the page is hidden');
    await run(page, () => window.__page(true));
    await sleep(1200);
    same(await look(page), { lines: ['9 new'], over: 'Unwatched 0', at: true, end: false }, 'coming back goes to what came meanwhile, past what was mine');
    same(await calls(page), ['mark'], 'and marks it');
  },
  async () => {
    // Frozen in the background: what came is only delivered after coming back.
    const page = await open({ turns: 20, seen: 0 });
    await run(page, () => window.__page(false));
    await run(page, () => { window.__late = Date.now(); });
    await run(page, () => window.__page(true));
    await sleep(1200);
    await run(page, () => window.__say('While away.', 'assistant_text', window.__late));
    await sleep(1200);
    same((await look(page)).lines, ['1 new'], 'a message from before coming back was not watched');
  },
  async () => {
    const page = await open({ turns: 20, seen: 0 });
    await drag(page, 600);
    await calls(page);
    await say(page, 'Below.');
    same((await look(page)).lines, ['1 new'], 'scrolled up, what comes is new');
    same(await calls(page), [], 'and not marked');
    await drag(page, 1e6);
    same(await calls(page), ['mark'], 'until it is scrolled to');
  },
  async () => {
    // Read on the computer while the phone was put away.
    const page = await open({ turns: 20, seen: 0 });
    await run(page, () => window.__page(false));
    await run(page, () => window.__say('Read on the computer.'));
    await run(page, () => window.__elsewhere(Date.now()));
    await run(page, () => window.__page(true));
    await sleep(1200);
    same((await look(page)).lines, [], 'what another client showed is not new here');
  },
  async () => {
    const page = await open({ turns: 2, seen: 1.5, days: 3 }, '2026-10-14T23:59:00-04:00');
    same((await look(page)).lines, ['Sunday', 'Today', '1 new'], 'days are named by local time');
    await page.clock.runFor(70000);
    await sleep(200);
    same((await look(page)).lines, ['Sunday', 'Yesterday', '1 new'], 'and again when midnight passes');
  },
].map((f) => f().catch((e) => failures.push(String(e.message).split('\n')[0]))));

same(errors, [], 'no page errors');
await browser.close();
server.close();
if (failures.length) { console.error(`test-mobile-next-unseen: ${failures.length} of ${checks} checks failed:\n  ${failures.join('\n  ')}`); process.exit(1); }
console.log(`test-mobile-next-unseen: ${checks} checks hold`);
