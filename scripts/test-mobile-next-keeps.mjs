#!/usr/bin/env node
// What /m-next keeps when a phone gets in the way, in a real browser against a
// scripted bus: the place in the list and in a long turn, words not yet sent,
// what is on screen when Back is pressed, and the truth about a message whose
// answer was lost. Also: the way on to the next session that waits, a form
// opened offline, why jobs do not load, signing out, and no idle redraws.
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
catch { console.log('test-mobile-next-keeps: playwright is not installed; skipped'); process.exit(0); }

const failures = [];
let checks = 0;
const check = (ok, what, detail = '') => { checks++; if (!ok) failures.push(what + (detail === '' ? '' : ': ' + detail)); };

function fakeBus(source) {
  const sidebarOf = new Function('return ' + source)();
  const now = Date.now();
  const rows = Array.from({ length: 40 }, (_, i) => ({ sessionId: 's' + i, cwd: '/w/a', label: 'Agent ' + i, provider: 'claude', transport: 'stream',
    status: 'active', mode: 'idle', ambientState: 'idle', sparse: true, lastActivity: now - i * 1000, subagents: [] }));
  for (const i of [1, 2, 3]) Object.assign(rows[i], { mode: 'approval', pendingRequestId: 'r' + i, pendingApproval: { toolName: 'Bash', toolInput: { command: 'ls' } } });
  // One turn of 300 paragraphs, told a page at a time.
  const items = [{ seq: 1, kind: 'user_message', text: 'Go', timestamp: new Date(now - 9e5).toISOString() },
    ...Array.from({ length: 300 }, (_, i) => ({ seq: i + 2, kind: 'assistant_text', message_id: 'm', text: `Paragraph ${i + 1} of one long reply.\n\n` }))];
  const w = window;
  w.__calls = []; w.__up = true; w.__drop = ''; w.__sockets = 0; w.__hold = '';
  const answer = (method, p) => {
    if (method === 'sessions.snapshots') return { rows, same: [], hashes: {} };
    if (method === 'sessions.conversation') {
      if (p.sessionId !== 's9') return { seq: 1, first_seq: 1, window_first_seq: 1, items: p.sinceSeq ? [] : [items[0]] };
      const to = p.beforeSeq ? p.beforeSeq - 1 : items.length, page = p.sinceSeq ? [] : items.slice(Math.max(0, to - 60), to);
      return { seq: items.length, first_seq: 1, window_first_seq: page.length ? page[0].seq : 0, items: page, ...(p.beforeSeq ? { before: p.beforeSeq } : {}) };
    }
    if (method === 'sidebar.get') return sidebarOf(rows);
    if (method === 'sessionTriage.get') return { version: 1, pinned: {}, later: {}, done: {}, resurfaced: {} };
    if (method === 'sessionArchive.get') return { version: 1, archived: {} };
    if (method === 'sessionOpen.get') return { version: 1, open: Object.fromEntries(rows.map((r) => [r.sessionId, now])), ended: {} };
    if (method === 'library.list') return [{ id: 'p', kind: 'prompt', title: 'Tidy', body: 'Tidy it up' }];
    if (method === 'federation.peers' || method === 'nodes.list' || method === 'launch.providers') return [];
    if (method === 'jobs.list') throw new Error('the jobs file is damaged at line 3');
    return {};
  };
  class FakeSocket {
    static CONNECTING = 0; static OPEN = 1; static CLOSED = 3;
    constructor() {
      this.readyState = 0; w.__sockets++;
      setTimeout(() => {
        if (!w.__up) return this.die();
        w.__socket = this; this.readyState = 1; this.onopen && this.onopen(); this.frame({ op: 'hello', scope: 'operator', methods: ['*'] });
      }, 0);
    }
    die() { this.readyState = 3; this.onclose && this.onclose({ code: 1006 }); }
    frame(f) { if (this.readyState === 1) this.onmessage && this.onmessage({ data: JSON.stringify(f) }); }
    send(text) {
      const f = JSON.parse(text);
      if (f.op === 'subscribe') this.frame({ op: 'subscribed', topics: f.topics });
      if (f.op !== 'call') return;
      w.__calls.push({ method: f.method, params: f.params });
      if (w.__drop === f.method) { w.__up = false; w.__drop = ''; setTimeout(() => this.die(), 20); return; }
      const say = () => {
        try { this.frame({ op: 'result', id: f.id, result: answer(f.method, f.params) }); } catch (e) { this.frame({ op: 'error', id: f.id, error: e.message }); }
      };
      if (w.__hold === f.method) w.__release = say; else setTimeout(say, 0);
    }
    close() { this.readyState = 3; }
  }
  w.WebSocket = FakeSocket;
  w.__row = (id, over) => { const r = Object.assign(rows.find((x) => x.sessionId === id), over); if (over.pendingApproval === null) delete r.pendingRequestId; w.__socket.frame({ op: 'event', event: { type: 'sessions.snapshot', data: r } }); };
}

const TYPES = { html: 'text/html; charset=utf-8', js: 'application/javascript', css: 'text/css', svg: 'image/svg+xml', woff2: 'font/woff2', webmanifest: 'application/manifest+json' };
let paired = true;
const auth = [];
const server = http.createServer((req, res) => {
  let p = new URL(req.url, 'http://x').pathname;
  if (p === '/auth/pair') {
    auth.push(req.method);
    if (req.method === 'DELETE') paired = false;
    res.setHeader('content-type', 'application/json');
    return res.end(JSON.stringify({ paired }));
  }
  if (p.endsWith('/')) p += 'index.html';
  const file = path.join(WEB, path.normalize(p));
  if (!file.startsWith(WEB) || !fs.existsSync(file)) { res.statusCode = 404; return res.end(); }
  res.setHeader('content-type', TYPES[file.split('.').pop()] || 'application/octet-stream');
  res.end(fs.readFileSync(file));
});
await new Promise((r) => server.listen(0, '127.0.0.1', r));
const base = `http://127.0.0.1:${server.address().port}/m-next/`;
const browser = await chromium.launch({ args: ['--no-sandbox'] });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const errors = [];
const context = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, serviceWorkers: 'block' });
const page = await context.newPage();
page.setDefaultTimeout(8000);
page.on('pageerror', (e) => errors.push(e.message));
await page.addInitScript(fakeBus, sidebarOf.toString());
const at = () => page.evaluate(() => location.hash);
const click = (sel) => page.evaluate((q) => document.querySelector(q).click(), sel);
const calls = (method) => page.evaluate((m) => window.__calls.filter((c) => c.method === m), method);
const said = () => page.evaluate(() => document.getElementById('notice').textContent);
const waits = (fn, arg) => page.waitForFunction(fn, arg);

// ── the list ──────────────────────────────────────────────────────────────
await page.goto(base);
await page.waitForSelector('[data-open="s30"]');
await page.evaluate(() => { document.querySelector('[data-list]').scrollTop = 900; });
await click('[data-open="s20"]');
await page.waitForSelector('[data-input]');
await click('[data-back]');
await page.waitForSelector('[data-list]');
check(await page.evaluate(() => document.querySelector('[data-list]').scrollTop) === 900, 'Back finds the list where it was');

// ── Back and what is on top ───────────────────────────────────────────────
await click('[data-open="s20"]');
await page.waitForSelector('[data-plus]');
const top = () => page.evaluate(() => !document.getElementById('overlay').hidden);
for (const [what, open] of [['a sheet', '[data-plus]'], ['the session menu', '[data-island]']]) {
  await click(open); await sleep(60);
  check(await top(), `${what} opens`);
  await page.goBack(); await sleep(60);
  check(!await top() && await at() === '#/s/s20', `Back closes ${what} and stays in the chat`, await at());
}
// Closed by its own button, Back is for the screen again, once.
await click('[data-plus]'); await sleep(60); await click('[data-close]'); await sleep(60);
await click('[data-plus]'); await sleep(60); await click('[data-close]'); await sleep(60);
await page.goBack(); await page.waitForSelector('[data-list]');
check(await page.evaluate(() => !!document.querySelector('.screen.sessions')), 'then Back leaves the chat');
await click('[data-open="s20"]'); await page.waitForSelector('[data-plus]');
await click('[data-plus]'); await sleep(60); await click('[data-close]'); await sleep(60);
await click('[data-back]'); await sleep(100);
check(await page.evaluate(() => !!document.querySelector('.screen.sessions')), 'so does the page’s own Back');

// ── words not yet sent ────────────────────────────────────────────────────
await page.evaluate(() => { location.hash = '#/s/s20'; });
await page.fill('[data-input]', 'Half a thought');
await click('[data-plus]'); await sleep(60); await click('[data-lib]');
await page.waitForSelector('[data-i="0"]'); await click('[data-i="0"]'); await sleep(60);
check(await page.inputValue('[data-input]') === 'Half a thought\n\nTidy it up', 'a saved prompt goes under what was written', await page.inputValue('[data-input]'));
await page.reload(); await page.waitForSelector('[data-input]');
check(await page.inputValue('[data-input]') === 'Half a thought\n\nTidy it up', 'a reload keeps the draft');

await page.fill('[data-input]', 'First');
await page.evaluate(() => { window.__hold = 'sessions.sendMessage'; });
await click('[data-send] button'); await sleep(60);
await page.fill('[data-input]', 'and a second');
await page.evaluate(() => { window.__hold = ''; window.__release(); }); await sleep(100);
check(await page.inputValue('[data-input]') === 'and a second', 'what was typed during a send stays', await page.inputValue('[data-input]'));
check((await calls('sessions.sendMessage')).at(-1).params.text === 'First', 'and was not sent');

// The connection goes after the message left: nobody can say it was not sent.
await page.evaluate(() => { window.__drop = 'sessions.sendMessage'; });
await click('[data-send] button');
await waits(() => /No answer to it yet/.test(document.querySelector('[data-unsentbox]')?.textContent || ''));
check(!/Not sent/.test(await said()) && /and a second/.test(await page.evaluate(() => document.querySelector('[data-unsentbox]').textContent)), 'a lost answer is not "Not sent", and the text is kept', await said());
await page.evaluate(() => { window.__up = true; });
await waits(() => document.querySelector('[data-line]').textContent === '');

// ── one chat after another ────────────────────────────────────────────────
// What is tapped is for the chat on the screen, never for one left before it.
await page.evaluate(() => { for (const id of ['s21', 's22']) window.__row(id, { mode: 'responding', ambientState: 'responding' }); location.hash = '#/s/s21'; });
await waits(() => /Agent 21/.test(document.querySelector('.island').textContent) && document.querySelector('[data-stop]'));
await page.evaluate(() => { location.hash = '#/s/s22'; });
await waits(() => /Agent 22/.test(document.querySelector('.island').textContent) && document.querySelector('[data-stop]'));
await click('[data-stop]'); await sleep(60);
check(String((await calls('sessions.signal')).map((c) => c.params.sessionId)) === 's22', 'Stop stops the open chat only', JSON.stringify(await calls('sessions.signal')));
const sentTo = async () => (await calls('sessions.sendMessage')).map((c) => `${c.params.sessionId} ${c.params.text}`);
await page.evaluate(() => { location.hash = '#/s/s23'; }); await waits(() => /Agent 23/.test(document.querySelector('.island').textContent));
await page.fill('[data-input]', 'For 23, later');
await page.evaluate(() => { location.hash = '#/s/s24'; }); await waits(() => /Agent 24/.test(document.querySelector('.island').textContent));
const had = (await sentTo()).length;
await page.fill('[data-input]', 'For 24'); await click('[data-send] button'); await sleep(60);
check(String((await sentTo()).slice(had)) === 's24 For 24', 'and Send sends what is written there, no draft of another chat', String((await sentTo()).slice(had)));
await page.evaluate(() => { for (const id of ['s21', 's22']) window.__row(id, { mode: 'idle', ambientState: 'idle' }); });

// ── a long turn ───────────────────────────────────────────────────────────
await page.evaluate(() => { location.hash = '#/s/s9'; });
await waits(() => /Paragraph 300 /.test((document.querySelector('[data-tx]') || {}).textContent || ''));
let first = 300;
for (let i = 0; i < 4 && first > 1; i++) {
  const seen = await page.evaluate(async () => {
    const box = document.querySelector('[data-scroll]'), names = () => [...document.querySelectorAll('[data-tx] p')].filter((p) => /^Paragraph/.test(p.textContent));
    const oldest = names()[0].textContent;
    box.scrollTop = 0; box.dispatchEvent(new Event('scroll'));
    const y = names()[0].getBoundingClientRect().top;
    for (let k = 0; k < 100 && names()[0].textContent === oldest; k++) await new Promise((r) => setTimeout(r, 20));
    await new Promise((r) => requestAnimationFrame(() => r()));
    const same = names().find((p) => p.textContent === oldest);
    return { grew: names()[0].textContent !== oldest, moved: Math.abs(same.getBoundingClientRect().top - y), first: Number(/\d+/.exec(names()[0].textContent)[0]) };
  });
  if (!seen.grew) break;
  check(seen.moved < 40, 'an earlier part of the turn joins above without moving what is read', JSON.stringify(seen));
  first = seen.first;
}
check(first < 200, 'and the way up goes on', String(first));

// ── quiet screens stay still ──────────────────────────────────────────────
const redraws = (sel, other) => page.evaluate(async ([q, id]) => {
  let n = 0;
  const watch = new MutationObserver((m) => { n += m.length; });
  watch.observe(document.querySelector(q), { childList: true, subtree: true, characterData: true });
  for (let i = 0; i < 5; i++) { window.__row(id, { lastActivity: Date.now(), label: 'Agent ' + i }); await new Promise((r) => setTimeout(r, 40)); }
  watch.disconnect();
  return n;
}, [sel, other]);
check(await redraws('[data-dock]', 's30') === 0, 'another session’s news does not redraw the composer');
await page.evaluate(() => { location.hash = '#/settings'; }); await page.waitForSelector('[data-signout]'); await sleep(100);
check(await redraws('[data-page]', 's30') === 0, 'nor Settings');

// ── on to the next that waits ─────────────────────────────────────────────
await page.evaluate(() => { location.hash = '#/s/s1'; });
await page.waitForSelector('[data-approve="yes"]'); await sleep(100);
check(await page.evaluate(() => document.querySelector('[data-next]').hidden), 'before a decision nothing points elsewhere');
await click('[data-approve="yes"]');
await page.evaluate(() => window.__row('s1', { mode: 'idle', pendingApproval: null }));
await waits(() => !document.querySelector('[data-next]').hidden);
check(/^2 more waiting/.test(await page.evaluate(() => document.querySelector('[data-next]').textContent.trim())), 'after it, the others are counted');
await click('[data-next]'); await sleep(80);
check(/^#\/s\/s[23]$/.test(await at()), 'and the tap opens one', await at());

// ── opened out of reach ───────────────────────────────────────────────────
await page.evaluate(() => { window.__up = false; window.__socket.die(); location.hash = '#/new?cwd=%2Fw%2Fa'; });
await page.waitForSelector('[data-task]'); await sleep(100);
let form = await page.evaluate(() => document.querySelector('[data-page]').textContent);
check(!form.includes('Folder not found') && form.includes('Checked once'), 'no answer is not a missing folder');
await page.evaluate(() => { window.__up = true; });
await page.focus('[data-task]'); await page.keyboard.type('Fix');
await waits(() => /git repository/.test(document.querySelector('.gitline').textContent) && !/Could not load/.test(document.querySelector('[data-page]').textContent));
check(await page.evaluate(() => document.activeElement.matches('[data-task]') && document.activeElement.value === 'Fix' && !document.querySelector('[data-start]').disabled), 'it is checked once the hub is back, and typing goes on');
await page.evaluate(() => { window.__drop = 'launch.spawn'; });
await click('[data-start]');
await waits(() => /may have started/.test(document.getElementById('notice').textContent));
check((await calls('launch.spawn')).length === 1, 'a lost start says so');
await page.evaluate(() => { window.__up = true; });

// ── jobs that do not load say why ─────────────────────────────────────────
await page.evaluate(() => { location.hash = '#/jobs'; });
await waits(() => /damaged at line 3/.test((document.querySelector('[data-list]') || {}).textContent || ''));
check(true, 'jobs say why they did not load');

// ── signing out ───────────────────────────────────────────────────────────
await page.evaluate(() => { location.hash = '#/settings'; });
await page.waitForSelector('[data-signout]');
check(await page.evaluate(() => !!localStorage.getItem('wks-drafts')), 'a draft is kept until then');
await click('[data-signout]'); await page.waitForSelector('[data-yes]'); await click('[data-yes]');
await page.waitForSelector('[data-token]');
await sleep(300);
check(auth.includes('DELETE') && await page.evaluate(() => !!document.querySelector('[data-token]') && !localStorage.getItem('wks-drafts')), 'signing out revokes the session, clears the drafts and asks to pair');

await browser.close(); server.close();
check(errors.length === 0, 'no page errors', errors.join('; '));
if (failures.length) { console.error(`test-mobile-next-keeps: ${failures.length} of ${checks} checks failed:\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-keeps: ok (${checks} checks)`);
