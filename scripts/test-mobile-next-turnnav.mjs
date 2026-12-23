#!/usr/bin/env node
// /m-next's way through a long chat (js/views/turnnav.js) in a real browser,
// against a scripted bus: stepping from message to message, the list of them,
// earlier pages, and a reply arriving meanwhile.
//
// Needs Playwright with a Chromium it can launch; without one it says so and
// exits 0, so it is not part of `make` targets that run everywhere.
// SHOTS=<dir> also saves screenshots.
import fs from 'node:fs';
import http from 'node:http';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const WEB = path.resolve(process.env.WKS_WEB_DIR || path.join(ROOT, 'services/hub-rs/assets/web'));
let chromium;
try { ({ chromium } = createRequire(import.meta.url)('playwright')); }
catch { console.log('test-mobile-next-turnnav: playwright is not installed; skipped'); process.exit(0); }

const WAKE = JSON.parse(fs.readFileSync(path.join(ROOT, 'contracts/fleet-message-cases.json'), 'utf8')).cases[0].expected;

const failures = [];
let checks = 0;
const check = (ok, what, detail = '') => { checks++; if (!ok) failures.push(what + (detail === '' ? '' : ': ' + detail)); };

function fakeBus() {
  const now = Date.now();
  const row = (id) => ({ sessionId: id, cwd: '/w/' + id, label: 'Agent ' + id, provider: 'claude', transport: 'stream', status: 'active', mode: 'input',
    ambientState: 'idle', sparse: true, lastActivity: now, created_at: new Date(now - 3600e3).toISOString(), subagents: [] });
  const log = {};
  const add = (id, item) => { const l = (log[id] ||= []); l.push({ seq: l.length + 1, timestamp: new Date(now - 1e6 + l.length * 1000).toISOString(), ...item }); };
  const ask = (id, text) => add(id, { kind: 'user_message', text });
  const say = (id, text) => add(id, { kind: 'assistant_text', text });
  const turn = (id, n, paragraphs) => { ask(id, `Question ${n}: what about part ${n} of the plan?`); say(id, Array.from({ length: paragraphs }, (_, i) => `**Answer ${n}.${i + 1}**: ` + 'some words about it '.repeat(12)).join('\n\n')); };
  // Everything on one page: long answers, then three turns that share a screen.
  for (let n = 1; n <= 7; n++) turn('short', n, 6);
  add('short', { kind: 'user_message', text: window.__wake });
  for (let n = 8; n <= 10; n++) { ask('short', `Quick ${n}`); say('short', 'Yes.'); }
  // Three pages, the middle one all tool calls.
  for (let n = 1; n <= 20; n++) turn('long', n, 3);
  for (let i = 0; i < 140; i++) { add('long', { kind: 'tool_use', id: 't' + i, name: 'Bash', input: { command: 'true' } }); add('long', { kind: 'tool_result', tool_use_id: 't' + i, content: 'ok' }); }
  for (let n = 21; n <= 40; n++) turn('long', n, 3);
  ask('tiny', 'Hello'); say('tiny', 'Hi.'); ask('tiny', 'Bye'); say('tiny', 'Bye.');
  window.__add = (id, text) => { say(id, text); window.__event('sessions.snapshot', { ...row(id), lastActivity: Date.now() }); };
  window.__fail = false; window.__reads = 0;
  const conversation = ({ sessionId, sinceSeq, beforeSeq, limit }) => {
    const l = log[sessionId] || [];
    const from = beforeSeq ? l.filter((x) => x.seq < beforeSeq) : sinceSeq ? l.filter((x) => x.seq > sinceSeq) : l;
    if (beforeSeq) window.__reads++;
    const items = limit ? from.slice(-limit) : from;
    return { seq: l.length, items, first_seq: 1, window_first_seq: items.length ? items[0].seq : 0, ...(beforeSeq ? { before: beforeSeq } : {}) };
  };
  const answer = (method, params) => {
    if (method === 'sessions.snapshots') return { rows: ['short', 'long', 'tiny'].map(row), same: [], hashes: {} };
    if (method === 'sessions.conversation') return conversation(params);
    if (method === 'sessionTriage.get') return { version: 1, pinned: {}, later: {}, done: {}, resurfaced: {} };
    if (method === 'sessionArchive.get') return { version: 1, archived: {} };
    if (method === 'sessionOpen.get') return { version: 1, open: { short: now, long: now, tiny: now }, ended: {} };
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
      if (f.op !== 'call') return;
      const older = f.method === 'sessions.conversation' && f.params.beforeSeq;
      setTimeout(() => this.frame(older && window.__fail ? { op: 'error', id: f.id, error: 'no' } : { op: 'result', id: f.id, result: answer(f.method, f.params) }), older ? 60 : 0);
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
async function open(id) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true, serviceWorkers: 'block' });
  const page = await context.newPage();
  page.setDefaultTimeout(8000);
  page.on('pageerror', (e) => errors.push(e.message));
  await page.addInitScript((wake) => { window.__wake = wake; }, WAKE);
  await page.addInitScript(fakeBus);
  await page.goto(`http://127.0.0.1:${server.address().port}/m-next/#/s/${id}`);
  await page.waitForSelector('.thread .you');
  await sleep(300);
  return page;
}
const shot = async (page, name) => { if (process.env.SHOTS) await page.screenshot({ path: path.join(process.env.SHOTS, name + '.png') }); };
/** The pill, and the message at the top of the reading area. */
const look = (page) => page.evaluate(() => {
  const s = document.querySelector('[data-scroll]'), top = parseFloat(getComputedStyle(s).paddingTop);
  const nav = document.querySelector('.turnnav'), off = (q) => nav.querySelector(q).getAttribute('aria-disabled') === 'true';
  const at = [...document.querySelectorAll('.thread .you')].find((e) => Math.abs(e.offsetTop - s.scrollTop - top) < 3);
  const found = document.querySelector('.thread .found');
  return { shown: nav.offsetParent !== null, label: nav.querySelector('[data-all]').textContent, up: !off('[data-up]'), down: !off('[data-down]'),
    top: at ? at.querySelector('.tx').textContent : '', found: found ? found.textContent : '', end: s.scrollTop + s.clientHeight >= s.scrollHeight - 2 };
});
const tap = async (page, what) => { await page.tap(`.turnnav [data-${what}]`); await sleep(80); return look(page); };
const drag = (page, by) => page.evaluate((by) => { const s = document.querySelector('[data-scroll]'); s.dispatchEvent(new Event('touchstart')); s.scrollTop += by; }, by).then(() => sleep(120));

// ── stepping ───────────────────────────────────────────────────────────────
let page = await open('short');
let v = await look(page);
check(v.shown && v.label === '10 of 10' && v.end && v.up && !v.down, 'a chat opens at its last message', JSON.stringify(v));
await shot(page, 'rest');
v = await tap(page, 'up');
check(v.label === '9 of 10' && v.found.includes('Quick 9'), 'one that cannot reach the top is still gone to, and marked', JSON.stringify(v));
v = await tap(page, 'up'); check(v.label === '8 of 10', 'and stepped on from', JSON.stringify(v));
v = await tap(page, 'up'); check(v.label === '7 of 10' && v.top.startsWith('Question 7'), 'a message lands under the title', JSON.stringify(v));
await drag(page, 500);
v = await look(page); check(v.label === '7 of 10', 'inside its answer it is still the one being read', JSON.stringify(v));
v = await tap(page, 'up'); check(v.label === '7 of 10' && v.top.startsWith('Question 7'), 'the first step goes back to its start', JSON.stringify(v));
v = await tap(page, 'up'); check(v.top.startsWith('Question 6'), 'the next to the one before', JSON.stringify(v));
await page.evaluate(() => window.__add('short', 'More came in.'));
await page.waitForFunction(() => /More came in/.test(document.querySelector('.thread').textContent));
v = await look(page); check(v.top.startsWith('Question 6'), 'a reply that arrives does not take the reader away', JSON.stringify(v));
for (let i = 0; i < 5; i++) v = await tap(page, 'up');
check(v.top.startsWith('Question 1') && v.label === '1 of 10' && !v.up && v.down, 'at the first there is nowhere further up', JSON.stringify(v));
v = await tap(page, 'down'); check(v.top.startsWith('Question 2'), 'and down goes on', JSON.stringify(v));

// ── the list ───────────────────────────────────────────────────────────────
await page.tap('.turnnav [data-all]'); await sleep(350);
let list = await page.evaluate(() => [...document.querySelectorAll('.asks .mi')].map((b) => ({ q: b.querySelector('.q').textContent, s: (b.querySelector('.s') || {}).textContent || '', here: b.classList.contains('here') })));
await shot(page, 'list');
check(list.length === 10 && !list.some((r) => r.q.includes('[fleet]')), 'the list has what you said and no updates', JSON.stringify(list.map((r) => r.q)));
check(list.findIndex((r) => r.here) === 1 && /^Answer 2\.1: some words/.test(list[1].s), 'the one being read is marked, answers are plain words', JSON.stringify(list[1]));
await page.evaluate(() => { window.__was = document.querySelector('.asks [data-i="3"]'); window.__add('short', 'A new last word.'); });
await page.waitForFunction(() => /A new last word/.test(document.querySelector('.asks [data-i="9"] .s').textContent)).catch(() => check(false, 'the list shows a reply that arrives'));
check(await page.evaluate(() => window.__was.isConnected), 'it follows a reply without rebuilding its rows');
await page.tap('.asks [data-i="4"]'); await sleep(100);
v = await look(page); check(v.top.startsWith('Question 5') && await page.evaluate(() => document.getElementById('overlay').hidden), 'a row goes to its message', JSON.stringify(v));
await page.evaluate(() => document.body.classList.add('kb'));
check(!(await look(page)).shown, 'it is out of the way while typing');
await page.context().close();

// ── earlier pages ──────────────────────────────────────────────────────────
page = await open('long');
v = await look(page);
check(v.shown && v.label === 'Messages', 'no numbers while earlier messages wait', JSON.stringify(v));
await page.tap('.turnnav [data-all]'); await sleep(350);
const first = () => page.evaluate(() => { const b = document.querySelectorAll('.asks .mi:not(.more)'); return { n: b.length, first: b[0].textContent, more: !!document.querySelector('.asks .more') }; });
const was = await first();
await page.evaluate(() => { window.__fail = true; });
await page.evaluate(() => document.querySelector('.asks .more').click()); await sleep(300);
const failed = await first();
check(failed.n === was.n && failed.more && await page.evaluate(() => /earlier messages/.test(document.getElementById('notice').textContent) && !document.querySelector('.asks .more').disabled), 'a page that cannot be read says so and can be asked for again');
await page.evaluate(() => { window.__fail = false; window.__reads = 0; });
await page.evaluate(() => document.querySelector('.asks .more').click()); await sleep(900);
const more = await first();
check(more.n > was.n && await page.evaluate(() => window.__reads) >= 2, 'earlier messages are found past pages of tool calls', JSON.stringify([was, more, await page.evaluate(() => window.__reads)]));
await shot(page, 'more');
await page.evaluate(() => document.querySelector('.asks [data-i="0"]').click()); await sleep(200);
v = await look(page); check(v.top && more.first.startsWith(v.top), 'one the page had not drawn is drawn and gone to', JSON.stringify([v, more.first]));
for (let i = 0; i < 30 && (await look(page)).up; i++) { await tap(page, 'up'); await sleep(250); }
v = await look(page); check(v.top.startsWith('Question 1:') && v.label === '1 of 40', 'stepping up reads the rest of the chat', JSON.stringify(v));
await page.context().close();

page = await open('tiny');
check(!(await look(page)).shown, 'a chat that fits the screen has no pill');
await browser.close(); server.close();
check(errors.length === 0, 'no page errors', errors.join('; '));

if (failures.length) { console.error(`test-mobile-next-turnnav: ${failures.length} of ${checks} checks failed:\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-turnnav: ok (${checks} checks)`);
