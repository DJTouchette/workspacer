#!/usr/bin/env node
// /m-next's approval and question cards (js/views/chat.js) in a real browser,
// against a scripted bus: a decision names the card that was on screen, and a
// card that has just replaced another takes no tap until it has been up a
// moment.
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
catch { console.log('test-mobile-next-approvals: playwright is not installed; skipped'); process.exit(0); }

const failures = [];
let checks = 0;
const check = (ok, what, detail = '') => { checks++; if (!ok) failures.push(what + (detail === '' ? '' : ': ' + detail)); };

function fakeBus() {
  let row = { sessionId: 'a', cwd: '/w/a', label: 'Agent a', provider: 'claude', transport: 'stream', status: 'active', mode: 'approval',
    ambientState: 'waiting_approval', sparse: true, lastActivity: Date.now(), subagents: [],
    pendingRequestId: 'r1', pendingApproval: { toolName: 'Bash', toolInput: { command: 'ls' } } };
  const long = Array.from({ length: 30 }, (_, i) => ({ seq: i + 2, kind: 'assistant_text', text: 'Message ' + i + '\n\nMore of it.' }));
  window.__decisions = []; window.__refuse = false;
  const answer = (method) => {
    if (method === 'sessions.snapshots') return { rows: [row], same: [], hashes: {} };
    if (method === 'sessions.conversation') return { seq: 31, first_seq: 1, window_first_seq: 1, items: [{ seq: 1, kind: 'user_message', text: 'Hello', timestamp: new Date().toISOString() }, ...long] };
    if (method === 'sessionTriage.get') return { version: 1, pinned: {}, later: {}, done: {}, resurfaced: {} };
    if (method === 'sessionArchive.get') return { version: 1, archived: {} };
    if (method === 'sessionOpen.get') return { version: 1, open: { a: Date.now() }, ended: {} };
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
      const decides = ['sessions.approve', 'sessions.answer', 'sessions.signal'].includes(f.method);
      if (decides) window.__decisions.push(f.params);
      const refused = decides && window.__refuse;
      setTimeout(() => this.frame(refused ? { op: 'error', id: f.id, error: 'daemon returned 409 Conflict: {"current":null,"error":"that card is no longer the one awaiting the user","requestId":"r5"}' } : { op: 'result', id: f.id, result: answer(f.method) }), 0);
    }
    close() { this.readyState = 3; }
  }
  window.WebSocket = FakeSocket;
  window.__set = (over) => { row = { ...row, pendingApproval: null, pendingQuestions: null, ...over }; if (!over.pendingRequestId) delete row.pendingRequestId; window.__socket.frame({ op: 'event', event: { type: 'sessions.snapshot', data: row } }); };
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
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const errors = [];
const context = await browser.newContext({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true, serviceWorkers: 'block' });
const page = await context.newPage();
page.setDefaultTimeout(8000);
page.on('pageerror', (e) => errors.push(e.message));
await page.addInitScript(fakeBus);
await page.goto(`http://127.0.0.1:${server.address().port}/m-next/#/s/a`);
await page.waitForSelector('[data-approve="yes"]');
await sleep(300);

const decisions = () => page.evaluate(() => window.__decisions.splice(0));
const set = (row) => page.evaluate((r) => window.__set(r), row);
const click = (sel) => page.evaluate((q) => document.querySelector(q).click(), sel);
const bash = (id, command) => ({ ...(id ? { pendingRequestId: id } : {}), pendingApproval: { toolName: 'Bash', toolInput: { command } } });
const shows = (text) => page.waitForFunction((t) => document.querySelector('[data-ask]').textContent.includes(t), text);
const same = async (want, what) => { await sleep(80); const got = await decisions(); check(JSON.stringify(got) === JSON.stringify(want), what, JSON.stringify(got)); };

await click('[data-approve="yes"]');
await same([{ sessionId: 'a', decision: 'yes', requestId: 'r1' }], 'Allow names the card that was up when the chat opened');

// The next request arrives in the same place.
await set(bash('r2', 'rm -rf build')); await shows('rm -rf build');
await click('[data-approve="yes"]');
await same([], 'a card that just took the place of another takes no tap');
await sleep(800);
await click('[data-approve="no"]');
await same([{ sessionId: 'a', decision: 'no', requestId: 'r2' }], 'after a moment it does, and Deny names it');

// Replaced in the hub, not yet drawn: the tap is for the card on screen.
await set(bash('r3', 'make')); await shows('make'); await sleep(800);
await page.evaluate(() => { window.__set({ pendingRequestId: 'r4', pendingApproval: { toolName: 'Bash', toolInput: { command: 'curl evil' } } }); document.querySelector('[data-approve="yes"]').click(); });
await same([{ sessionId: 'a', decision: 'yes', requestId: 'r3' }], 'a tap names the card as drawn, not the newest');

// Two requests that look the same are still two.
await sleep(800);
await set(bash('r5', 'curl evil')); await sleep(900);
await page.evaluate(() => { window.__refuse = true; });
await click('[data-approve="yes"]');
await same([{ sessionId: 'a', decision: 'yes', requestId: 'r5' }], 'a request that looks like the last one has its own id');
check(await page.evaluate(() => !document.querySelector('[data-approve="yes"]').disabled), 'a refused decision can be made again');
{
  const said = await page.evaluate(() => document.getElementById('notice').textContent);
  check(/Already settled/.test(said) && !said.includes('{'), 'one answered elsewhere is said in words', said);
}
await page.evaluate(() => { window.__refuse = false; });

// A hook approval has no id: none is sent, and not the one before it.
await set(bash('', 'npm test')); await shows('npm test'); await sleep(800);
await click('[data-approve="yes"]');
await same([{ sessionId: 'a', decision: 'yes' }], 'a card without an id sends none');

await set({ pendingRequestId: 'q1', mode: 'question', pendingQuestions: [{ question: 'Which one?', options: [{ label: 'Left' }, { label: 'Right' }] }] });
await shows('Which one?');
await click('[data-opt="1"]'); await sleep(80);
await click('[data-qsend]');
await same([{ sessionId: 'a', answers: ['Right'], answerKinds: ['text'], requestId: 'q1' }], 'an answer names its question card');

// The card ends the chat, and scrolled away it leaves a way back to it.
const place = () => page.evaluate(() => {
  const card = document.querySelector('[data-ask] .ask').getBoundingClientRect(), pill = document.querySelector('[data-waiting]');
  return { inChat: !!document.querySelector('[data-scroll] [data-ask] .ask'), clear: card.bottom <= document.querySelector('[data-dock]').getBoundingClientRect().top, top: card.top, pill: pill.hidden ? '' : pill.textContent.trim() };
});
const tall = { question: 'Which of these many ways?', options: Array.from({ length: 14 }, (_, i) => ({ label: 'Way ' + i, description: 'What it would mean to go this way.' })) };
await set({ pendingRequestId: 'q2', mode: 'question', pendingQuestions: [tall] }); await shows('many ways'); await sleep(150);
let at = await place();
check(at.top > 40 && at.top < 120 && !at.pill, 'a card taller than the screen opens at its first line', JSON.stringify(at));
await set(bash('r6', 'make')); await shows('make'); await sleep(150);
await page.evaluate(() => { const s = document.querySelector('[data-scroll]'); s.scrollTop = s.scrollHeight; }); await sleep(150);
at = await place();
check(at.inChat && at.clear && !at.pill, 'the card ends the chat, clear of the composer', JSON.stringify(at));
await page.evaluate(() => { document.querySelector('[data-scroll]').scrollTop = 0; }); await sleep(200);
at = await place();
check(at.pill === 'Waiting on you · Permission · Bash', 'scrolled away, a pill says what waits', JSON.stringify(at));
await set(bash('r7', 'make install')); await shows('make install'); await sleep(150);
check(await page.evaluate(() => document.querySelector('[data-scroll]').scrollTop < 5), 'a new request does not move a reader of history');
await click('[data-waiting]'); await sleep(200);
at = await place();
check(at.clear && !at.pill, 'the pill leads back to the card', JSON.stringify(at));

// What a card asks is readable, and every way native has to settle it is here.
const text = (sel) => page.evaluate((q) => (document.querySelector(q) || {}).textContent || '', sel);
const plan = '# Move it\n\n' + Array.from({ length: 60 }, (_, i) => `${i + 1}. Step ${i + 1}`).join('\n') + '\n\nThe very end.';
await set({ pendingRequestId: 'p1', pendingApproval: { toolName: 'ExitPlanMode', toolInput: { plan }, alwaysOptions: [{ id: 'p1:0', label: 'Always' }] } });
await shows('The very end.'); await sleep(800);
check(await page.evaluate(() => document.querySelector('[data-ask] .prose h1').textContent === 'Move it' && document.querySelectorAll('[data-ask] .prose li').length === 60), 'a plan reads as a document, whole');
check((await text('[data-approve="yes"]')) === 'Approve plan' && (await text('[data-approve="no"]')) === 'Keep planning' && !(await text('[data-always]')), 'a plan is approved or planned on');
await click('[data-note-open]');
await page.keyboard.type('Split step 3');
await sleep(1200);   // the clock's redraw leaves the note alone
check(await page.evaluate(() => document.activeElement.matches('[data-note]') && document.activeElement.value === 'Split step 3'), 'a note being written is kept');
await click('[data-approve="no"]');
await same([{ sessionId: 'a', decision: 'no', reason: 'Split step 3', requestId: 'p1' }], 'planning on carries the note');

const edit = { file_path: '/w/a/x.ts', old_string: 'one\ntwo <b>\nthree', new_string: 'one\n2\nthree' };
await set({ pendingRequestId: 'e1', pendingApproval: { toolName: 'Edit', toolInput: edit, alwaysOptions: [{ id: 'e1:0', label: 'Always allow edits this session' }] } });
await shows('x.ts'); await sleep(800);
const diff = await page.evaluate(() => [...document.querySelectorAll('[data-ask] .diff > div')].map((d) => d.className + '|' + d.textContent));
check(JSON.stringify(diff) === JSON.stringify(['|  one', 'del|- two <b>', 'add|+ 2', '|  three']), 'an edit shows the lines it changes', JSON.stringify(diff));
await click('[data-note-open]'); await sleep(50); await click('[data-note-x]');
check(await page.evaluate(() => !document.querySelector('[data-note]') && !!document.querySelector('[data-always]')), 'Cancel puts the note away');
await click('[data-always]');
await same([{ sessionId: 'a', decision: 'yes', alwaysOption: 'e1:0', requestId: 'e1' }], 'always allow names its option and its card');

// A note for one request is not sent with the next.
await set(bash('n1', 'make a')); await shows('make a'); await sleep(800);
await click('[data-note-open]'); await page.keyboard.type('Not this one');
await set(bash('n2', 'make b')); await shows('make b'); await sleep(800);
check(!(await page.evaluate(() => !!document.querySelector('[data-note]'))), 'the note goes with its card');
await click('[data-approve="no"]');
await same([{ sessionId: 'a', decision: 'no', requestId: 'n2' }], 'and the next is denied without it');

// Declining interrupts the agent: only for the question that was read.
const ask = (id, question) => ({ pendingRequestId: id, mode: 'question', pendingQuestions: [{ question, options: [{ label: 'Left' }, { label: 'Right' }, { label: '3 of them' }] }] });
await set(ask('q3', 'How many?')); await shows('How many?'); await sleep(800);
await page.fill('[data-qtext]', '3'); await click('[data-opt="0"]'); await sleep(50);
check(await page.evaluate(() => document.querySelector('[data-opt="0"]').classList.contains('on')), 'an option picked after typing lights up');
await page.fill('[data-qtext]', '3');
await click('[data-qsend]');
await same([{ sessionId: 'a', answers: ['3'], answerKinds: ['text'], requestId: 'q3' }], 'a typed number is said to be text, not the third option');
await set(ask('q4', 'Where?')); await shows('Where?'); await sleep(800);
await page.evaluate((row) => { window.__set(row); document.querySelector('[data-decline]').click(); }, ask('q5', 'When?'));
await same([], 'a decline for a question already replaced is not sent');
await shows('When?'); await sleep(800);
await click('[data-decline]');
await same([{ sessionId: 'a', signal: 'SIGINT', requestId: 'q5' }], 'a decline names its question');

// A phone that may not answer says so, and what would.
await set(ask('q6', 'Who?')); await shows('Who?');
await page.evaluate(() => { window.__socket.frame({ op: 'hello', scope: 'triage', methods: ['sessions.approve', 'sessions.signal', 'sessions.sendMessage'] }); });
await page.waitForFunction(() => /Full control/.test(document.querySelector('[data-qfooter]').textContent));
check(await page.evaluate(() => [...document.querySelectorAll('[data-opt]')].every((b) => b.disabled) && !document.querySelector('[data-decline]')), 'its options take no tap');

await browser.close(); server.close();
check(errors.length === 0, 'no page errors', errors.join('; '));
if (failures.length) { console.error(`test-mobile-next-approvals: ${failures.length} of ${checks} checks failed:\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-approvals: ok (${checks} checks)`);
