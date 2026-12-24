#!/usr/bin/env node
// /m-next's Simplified chat (js/views/chat.js) in a real browser, against a
// scripted bus: the running line counts up in place, a tap opens it without
// losing it, and what waits on you shows through.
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
catch { console.log('test-mobile-next-simplified: playwright is not installed; skipped'); process.exit(0); }

const failures = [];
let checks = 0;
const check = (ok, what, detail = '') => { checks++; if (!ok) failures.push(what + (detail === '' ? '' : ': ' + detail)); };

function fakeBus() {
  const now = Date.now();
  const row = { sessionId: 'a', cwd: '/w/shop', label: 'Retry failed uploads', provider: 'claude', model: 'claude-opus-5-6', transport: 'stream', status: 'active', mode: 'input',
    ambientState: 'idle', lastActivity: now, created_at: new Date(now - 3600e3).toISOString(), subagents: [] };
  const log = [];
  const add = (ago, item) => log.push({ seq: log.length + 1, timestamp: new Date(now - ago * 1000).toISOString(), ...item });
  let n = 0;
  const tool = (ago, took, name, input, over = {}) => {
    const id = 't' + n++;
    add(ago, { kind: 'tool_use', id, name, input });
    if (over.decision) add(ago - 1, { kind: 'decision', subject: 'approval', request_id: 'r' + id, tool_use_id: id, tool: name, ...over.decision });
    if (took !== null) add(ago - took, { kind: 'tool_result', tool_use_id: id, content: 'ok', is_error: !!over.decision });
  };
  const say = (ago, text) => add(ago, { kind: 'assistant_text', text });
  add(900, { kind: 'user_message', text: 'Uploads that fail on a flaky network are lost. Make them retry.' });
  say(895, 'I will find where uploads are sent.');
  tool(890, 2, 'Grep', { pattern: 'uploadFile' });
  tool(880, 1, 'Read', { file_path: '/w/shop/src/upload.ts' });
  say(860, 'Now the retry.');
  tool(840, 3, 'Edit', { file_path: '/w/shop/src/upload.ts', old_string: 'await put(file);', new_string: 'await retry(() => put(file), {\n  tries: 4,\n});' });
  tool(800, 90, 'Bash', { command: 'npm test -- upload' });
  tool(700, 2, 'Bash', { command: 'git push --force' }, { decision: { outcome: 'denied', summary: 'git push --force', note: 'Open a pull request instead.' } });
  tool(690, 20, 'Bash', { command: 'gh pr create --fill' });
  say(660, 'Failed uploads now retry up to four times, waiting longer each time. The upload tests pass, and the change is in a pull request.');
  window.__chat = () => {
    const at = Date.now();
    log.push({ seq: log.length + 1, timestamp: new Date(at - 70000).toISOString(), kind: 'user_message', text: 'Does it also cover downloads?' });
    log.push({ seq: log.length + 1, timestamp: new Date(at - 62000).toISOString(), kind: 'assistant_text', text: 'No, only uploads. Downloads already resume by themselves.' });
    Object.assign(row, { lastActivity: at });
    window.__event('sessions.snapshot', { ...row });
  };
  window.__work = () => {
    const at = Date.now();
    const push = (ago, item) => log.push({ seq: log.length + 1, timestamp: new Date(at - ago).toISOString(), ...item });
    push(57500, { kind: 'user_message', text: 'Also show the retry count in the upload list.' });
    push(50000, { kind: 'assistant_text', text: 'I will add it to the row.' });
    push(48000, { kind: 'tool_use', id: 'w1', name: 'Read', input: { file_path: '/w/shop/src/UploadList.tsx' } });
    push(47000, { kind: 'tool_result', tool_use_id: 'w1', content: 'ok' });
    push(20000, { kind: 'tool_use', id: 'w2', name: 'Bash', input: { command: 'npm test -- UploadList' } });
    Object.assign(row, { mode: 'responding', ambientState: 'streaming', lastActivity: at });
    window.__event('sessions.snapshot', { ...row });
  };
  window.__ask = () => {
    Object.assign(row, { mode: 'approval', ambientState: 'approval', pendingApproval: { toolName: 'Bash', toolInput: { command: 'npm test -- UploadList' } }, pendingRequestId: 'p1' });
    window.__event('sessions.snapshot', { ...row });
  };
  const answer = (method, { sinceSeq, limit } = {}) => {
    if (method === 'sessions.snapshots') return { rows: [row], same: [], hashes: {} };
    if (method === 'sessions.conversation') { const items = (sinceSeq ? log.filter((x) => x.seq > sinceSeq) : log).slice(-(limit || 1e9)); return { seq: log.length, items, first_seq: 1, window_first_seq: items.length ? items[0].seq : 0 }; }
    if (method === 'config.get') return {};
    if (method === 'sessionOpen.get') return { version: 1, open: { a: now }, ended: {} };
    if (method === 'sessionTriage.get') return { version: 1, pinned: {}, later: {}, done: {}, resurfaced: {} };
    if (method === 'sessionArchive.get') return { version: 1, archived: {} };
    if (method === 'federation.peers' || method === 'nodes.list') return [];
    return {};
  };
  window.WebSocket = class {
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
  };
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
const page = await (await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true, serviceWorkers: 'block' })).newPage();
page.setDefaultTimeout(8000);
page.on('pageerror', (e) => errors.push(e.message));
await page.addInitScript(fakeBus);
await page.goto(`http://127.0.0.1:${server.address().port}/m-next/#/s/a`);
await page.waitForSelector('.workline');
await sleep(300);
const shot = async (name) => { if (process.env.SHOTS) await page.screenshot({ path: path.join(process.env.SHOTS, name + '.png') }); };
const text = () => page.evaluate(() => document.querySelector('.thread').innerText);
const line = (n = 0) => page.evaluate((n) => { const el = document.querySelectorAll('.workline button')[n]; return el && { text: el.querySelector('.h').textContent, top: el.getBoundingClientRect().top, open: el.getAttribute('aria-expanded') === 'true' }; }, n);

let l = await line(), all = await text();
check(l.text === 'Worked for 4 min' && !l.open, 'a finished turn is one closed line', JSON.stringify(l));
check(!all.includes('Now the retry.') && !all.includes('npm test'), 'its calls and notes are folded', all);
check(all.includes('Failed uploads now retry') && all.includes('Denied') && all.includes('Open a pull request instead.'), 'the reply and a denial with its note are not', all);
await shot('m-next-folded');

await page.tap('.workline button');
await sleep(100);
const opened = await line();
all = await text();
check(opened.open && Math.abs(opened.top - l.top) < 3, 'opened, the line stays under the thumb', JSON.stringify([l, opened]));
check(all.includes('Now the retry.') && await page.locator('.workrow').count() >= 2, 'and the work shows as it does without it', all);
await shot('m-next-open');
await page.tap('.workline button');

await page.evaluate(() => window.__chat());
await page.waitForFunction(() => document.querySelectorAll('.workline').length === 2);
check(await page.evaluate(() => { const el = document.querySelectorAll('.workline')[1]; return el.textContent === 'Worked for 8 sec' && !el.querySelector('button, svg'); }), 'a plain reply has its time, with nothing to open');
await sleep(200);
await shot('m-next-plain');

await page.evaluate(() => window.__work());
await page.waitForFunction(() => document.querySelectorAll('.workline').length === 3);
l = await line(1);
check(/^Worked for 5\d sec$/.test(l.text), 'a turn at work counts in seconds first', JSON.stringify(l));
await page.evaluate(() => { document.querySelectorAll('.workline')[2].__kept = true; });
await page.waitForFunction(() => document.querySelectorAll('.workline .h')[2].textContent === 'Worked for 1 min');
check(await page.evaluate(() => !!document.querySelectorAll('.workline')[2].__kept && !!document.querySelector('.workline .spin')), 'and goes on counting in place');
check(!(await text()).includes('I will add it to the row.'), 'with its notes folded');
await shot('m-next-working');

await page.evaluate(() => window.__ask());
await page.waitForSelector('[data-ask] .ask');
check(await page.locator('.workline .spin').count() === 0 && await page.isVisible('[data-approve="yes"]'), 'what waits on you is in view, and the time stands still');
await shot('m-next-waiting');

check(!errors.length, 'no page errors', errors.join('; '));
await browser.close();
server.close();
if (failures.length) { console.error(`test-mobile-next-simplified: ${failures.length} of ${checks} checks failed:\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-simplified: ${checks} checks: on by default, a turn folds to one line, opens in place, a plain reply says its time, counts up, and shows what waits on you`);
