#!/usr/bin/env node
// Reactions in the assistant's chat on /m-next (js/reactions.js), in a real
// browser against a scripted bus: its thumbs up stands for a whole turn, and
// yours is left, changed and taken back.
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
catch { console.log('test-mobile-next-reactions: playwright is not installed; skipped'); process.exit(0); }

const failures = [];
let checks = 0;
const check = (ok, what, detail = '') => { checks++; if (!ok) failures.push(what + (detail === '' ? '' : ': ' + detail)); };

function fakeBus() {
  const now = Date.now();
  const row = { sessionId: 'a', cwd: '/w', label: 'Juno', lookout: true, provider: 'claude', model: 'claude-opus-5-6', transport: 'stream', status: 'active', mode: 'input',
    ambientState: 'idle', lastActivity: now, created_at: new Date(now - 3600e3).toISOString(), subagents: [] };
  const log = [];
  const add = (ago, item) => log.push({ seq: log.length + 1, timestamp: new Date(now - ago * 1000).toISOString(), ...item });
  add(900, { kind: 'user_message', text: 'How did the upload fix go?', message_id: 'u1' });
  add(894, { kind: 'assistant_text', text: 'Merged. Failed uploads now retry up to four times, and all checks passed.', message_id: 'm1' });
  add(800, { kind: 'user_message', text: 'Great, thanks!', message_id: 'u2' });
  add(798, { kind: 'tool_use', id: 't1', name: 'mcp__workspacer__react', input: {}, call: { kind: 'hub', tool: 'react' } });
  add(797, { kind: 'tool_result', tool_use_id: 't1', content: '{"ok":true}' });
  add(300, { kind: 'user_message', text: 'What else needs me today?', message_id: 'u3' });
  add(290, { kind: 'assistant_text', text: 'Two things:\n\n- The **billing export** is ready to review.\n- The release notes need a title.', message_id: 'm2' });
  add(120, { kind: 'user_message', text: 'FYI, I will do both after lunch.', message_id: 'u4' });
  add(118, { kind: 'tool_use', id: 't2', name: 'mcp__workspacer__react', input: {}, call: { kind: 'hub', tool: 'react' } });
  add(117, { kind: 'tool_result', tool_use_id: 't2', content: '{"ok":true}' });
  let reactions = [{ message_id: 'u2', by: 'agent', emoji: '👍' }, { message_id: 'u4', by: 'agent', emoji: '👍' }];
  let version = 1;
  window.__reacts = [];
  window.__refuse = false;
  const answer = (method, { sinceSeq, limit, reactions: held, messageId, emoji } = {}) => {
    if (method === 'sessions.snapshots') return { rows: [row], same: [], hashes: {} };
    if (method === 'sessions.conversation') { const items = (sinceSeq ? log.filter((x) => x.seq > sinceSeq) : log).slice(-(limit || 1e9)); return { seq: log.length, items, first_seq: 1, window_first_seq: items.length ? items[0].seq : 0, ...(held === String(version) ? {} : { reactions: { version: String(version), items: reactions } }) }; }
    if (method === 'sessions.react') {
      window.__reacts.push([messageId, emoji]);
      if (window.__refuse) throw new Error('not saved');
      reactions = reactions.filter((r) => r.message_id !== messageId || r.by !== 'user');
      if (emoji) reactions.push({ message_id: messageId, by: 'user', emoji });
      version++;
      return { ok: true, emoji };
    }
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
      if (f.op === 'call') setTimeout(() => {
        try { this.frame({ op: 'result', id: f.id, result: answer(f.method, f.params) }); }
        catch (e) { this.frame({ op: 'error', id: f.id, error: e.message }); }
      }, 0);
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
await page.waitForSelector('.reacted');
await sleep(300);
const shot = async (name) => { if (process.env.SHOTS) await page.screenshot({ path: path.join(process.env.SHOTS, name + '.png') }); };
const count = (selector) => page.locator(selector).count();

check(await count('.reacted') === 2, 'the assistant reacted to two messages');
check(await count('.workline') === 2 && await count('.workrow') === 0 && await count('.meta-line') === 2, 'a turn that only reacted has no line, no work and no time');
check(await page.locator('.reacted').first().getAttribute('aria-label') === 'Juno reacted: Thumbs up', 'it says who and what');
check(await count('.react .add') === 2, 'each of its messages can be reacted to');
await shot('m-next-reactions');

await page.locator('[data-react-pick="m1"]').tap();
check(await count('.react.picking button[data-react]') === 6, 'a small set to pick from');
const sizes = await page.locator('.react.picking button').evaluateAll((all) => all.map((b) => b.getBoundingClientRect()).map((r) => [r.width, r.height, r.right]));
check(sizes.every(([w, h, right]) => w >= 40 && h >= 44 && right <= 390), 'each big enough for a thumb, inside the screen', JSON.stringify(sizes));
await shot('m-next-picker');
await page.getByRole('button', { name: 'React: Heart' }).tap();
await page.waitForSelector('.react .mine');
check(await page.locator('.react .mine').innerText() === '❤️', 'yours shows under the message');
await shot('m-next-reacted');

// Another replaces it, and the same again takes it back.
for (const [name, label] of [['React: Party', 'You reacted: Party. Change or take back'], ['Take back Party', 'React']]) {
  await page.locator('[data-react-pick="m1"]').tap();
  await page.getByRole('button', { name, exact: true }).tap();
  await page.waitForFunction((want) => { const b = document.querySelector('[data-react-pick="m1"]'); return b && b.getAttribute('aria-label') === want; }, label);
}
check(JSON.stringify(await page.evaluate(() => window.__reacts)) === JSON.stringify([['m1', '❤️'], ['m1', '🎉'], ['m1', null]]), 'left, changed, taken back');

// One that was not saved does not show.
await page.evaluate(() => { window.__refuse = true; });
await page.locator('[data-react-pick="m2"]').tap();
await page.getByRole('button', { name: 'React: Thumbs up' }).tap();
await page.waitForFunction(() => window.__reacts.length === 4);
await sleep(200);
check(await count('.react .mine') === 0, 'a refused one leaves nothing');

check(!errors.length, 'no page errors', errors.join('; '));
await browser.close();
server.close();
if (failures.length) { console.error(`test-mobile-next-reactions: ${failures.length} of ${checks} checks failed:\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-reactions: ${checks} checks: a thumbs up in place of a reply, and yours left, changed and taken back`);
