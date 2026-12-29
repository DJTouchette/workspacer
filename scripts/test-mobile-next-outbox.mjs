#!/usr/bin/env node
// /m-next's outbox (js/outbox.js), in a real browser against a scripted hub
// that delivers a message id once: what is written offline goes out in order
// when the hub answers again, a lost answer is asked for under the same id,
// nothing goes out while the agent waits for an answer, and each can be
// edited or cancelled. The network goes away as a phone's does: the socket
// closes and nothing can be dialled.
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

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const WEB = path.resolve(process.env.WKS_WEB_DIR || path.join(ROOT, 'services/hub-rs/assets/web'));
const SHOTS = process.env.WKS_SHOTS || '';
let chromium;
try { ({ chromium } = createRequire(import.meta.url)('playwright')); }
catch { console.log('test-mobile-next-outbox: playwright is not installed; skipped'); process.exit(0); }

const failures = [];
let checks = 0;
const check = (ok, what, detail = '') => { checks++; if (!ok) failures.push(what + (detail === '' ? '' : ': ' + detail)); };

/** The hub outlives a reload: what it was sent is kept in sessionStorage. */
function fakeBus(source) {
  const sidebarOf = new Function('return ' + source)();
  const now = Date.now(), w = window;
  const row = (id, over) => ({ sessionId: id, cwd: '/w/a', label: id, provider: 'claude', transport: 'stream', status: 'active', mode: 'idle', ambientState: 'idle', compacting: false, sparse: true, lastActivity: now, subagents: [], ...over });
  const store = (k, v) => { if (v !== undefined) sessionStorage.setItem('fake-' + k, JSON.stringify(v)); return JSON.parse(sessionStorage.getItem('fake-' + k) || 'null'); };
  const over = () => store('rows') || {};
  const rows = () => ['one', 'two', 'three', 'over'].filter((id) => !(over()[id] || {}).none).map((id) => row(id, over()[id]));
  const far = () => [row('far', { hub: 'desk', ...over().far })];
  const hub = () => store('hub') || { said: [], calls: [] };   // said: what agents read; calls: every send
  w.__hub = hub;
  w.__set = (k, v) => store(k, v);
  const answer = (method, p) => {
    if (w.__failOnce === method) { w.__failOnce = ''; throw new Error('timeout'); }
    if (/sessions.sendMessage$/.test(method)) {
      const h = hub(), seen = h.said.find((m) => m.id === p.messageUuid && m.s === p.sessionId);
      h.calls.push({ method, ...p });
      const refuse = store('refuse');
      if (refuse) { store('hub', h); throw new Error(refuse); }
      if (!seen || !store('once')) h.said.push({ s: p.sessionId, id: p.messageUuid, text: p.text });
      store('hub', h);
      if (store('moves')) return { ok: true, redirected: true, sessionId: store('moves') };
      return seen && store('once') ? { ok: true, duplicate: true } : { ok: true };
    }
    if (method === 'launch.spawn') {
      const h = hub();
      if (store('quiet')) { store('refuse', 'the engine is full'); return { sessionId: p.resumeSessionId }; }
      h.said.push({ s: p.resumeSessionId, text: p.message }); store('hub', h);
      return { sessionId: p.resumeSessionId, messageQueued: true };
    }
    if (method === 'sessions.snapshots') return { rows: rows(), same: [], hashes: {} };
    if (method === 'hub:desk/sessions.snapshots') return { rows: far(), same: [], hashes: {} };
    if (/sessions.conversation$/.test(method)) {
      const items = hub().said.filter((m) => m.s === p.sessionId).map((m, i) => ({ seq: i + 1, kind: 'user_message', text: m.text, timestamp: new Date(now - 1000 + i).toISOString() }));
      return { seq: items.length, first_seq: 1, window_first_seq: items.length ? 1 : 0, items: items.filter((it) => it.seq > (p.sinceSeq || 0)) };
    }
    if (method === 'sidebar.get') return sidebarOf(rows());
    if (method === 'sessionTriage.get') return { version: 1, pinned: {}, later: {}, done: {}, resurfaced: {} };
    if (method === 'sessionArchive.get') return { version: 1, archived: {} };
    if (method === 'sessionOpen.get') return { version: 1, open: Object.fromEntries(rows().map((r) => [r.sessionId, now])), ended: {} };
    if (method === 'federation.peers') return [{ name: 'desk', state: store('desk') ? 'offline' : 'connected', connected: !store('desk') }];
    if (['nodes.list', 'launch.providers', 'jobs.list'].includes(method)) return [];
    return {};
  };
  class FakeSocket {
    static CONNECTING = 0; static OPEN = 1; static CLOSED = 3;
    constructor() {
      this.readyState = 0;
      setTimeout(() => {
        if (this.readyState === 3) return;
        if (store('down')) { this.readyState = 3; this.onclose && this.onclose({}); return; }
        w.__socket = this; this.readyState = 1; this.onopen && this.onopen();
        this.frame({ op: 'hello', scope: 'operator', methods: ['*'], ...(store('once') ? { sendsOnce: true } : {}) });
      }, 0);
    }
    frame(f) { if (this.readyState === 1) this.onmessage && this.onmessage({ data: JSON.stringify(f) }); }
    send(text) {
      const f = JSON.parse(text);
      if (f.op === 'subscribe') this.frame({ op: 'subscribed', topics: f.topics });
      if (f.op !== 'call') return;
      const say = () => { try { this.frame({ op: 'result', id: f.id, result: answer(f.method, f.params) }); } catch (e) { this.frame({ op: 'error', id: f.id, error: e.message }); } };
      if (/sendMessage$/.test(f.method) && store('lose')) {
        // Taken, and the connection goes before the answer.
        store('lose', false); answer(f.method, f.params); w.__down(); return;
      }
      if (w.__hold === f.method) { w.__hold = ''; w.__release = () => { w.__release = null; say(); }; } else setTimeout(say, 0);
    }
    close() { this.readyState = 3; }
  }
  w.WebSocket = FakeSocket;
  w.__down = () => { store('down', true); const s = w.__socket; s.readyState = 3; s.onclose && s.onclose({}); };
  w.__up = () => { store('down', false); window.dispatchEvent(new Event('online')); };
  w.__row = (id, o) => { store('rows', { ...over(), [id]: o }); const s = w.__socket; if (s.readyState === 1) s.frame({ op: 'event', event: { type: 'sessions.snapshot', data: { ...row(id, o), pendingQuestions: null, ...o } } }); };
  w.__event = (type, data) => w.__socket.frame({ op: 'event', event: { type, data } });
  if (store('once') === null) store('once', true);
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
async function phone(userAgent) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: SHOTS ? 2 : 1, isMobile: true, hasTouch: true, serviceWorkers: 'block', locale: 'en-US', ...(userAgent ? { userAgent } : {}) });
  const page = await context.newPage();
  page.setDefaultTimeout(8000);
  page.on('pageerror', (e) => errors.push(e.message));
  await page.addInitScript(fakeBus, sidebarOf.toString());
  await page.goto(base);
  await page.waitForSelector('[data-open="one"]');
  return page;
}
const page = await phone();
const shot = async (name, on = page) => { if (SHOTS) { await on.waitForTimeout(350); await on.screenshot({ path: path.join(SHOTS, name + '.png') }); } };
const waits = (fn, arg) => page.waitForFunction(fn, arg);
const chat = async (id, on = page) => { await on.evaluate((h) => { location.hash = h; }, '#/s/' + id); await on.waitForFunction((t) => document.querySelector('.island .tt')?.textContent.includes(t), id); await on.waitForTimeout(60); };
const box = (on = page) => on.evaluate(() => document.querySelector('[data-unsentbox]')?.textContent.replace(/\s+/g, ' ').trim() || '');
const type = async (text, on = page) => { await on.fill('[data-input]', text); await on.click('[data-send] [data-send]'); };
const agentRead = (id) => page.evaluate((s) => window.__hub().said.filter((m) => m.s === s).map((m) => m.text), id);
const count = (id, n) => waits(([s, k]) => window.__hub().said.filter((m) => m.s === s).length >= k, [id, n]);
const down = () => page.evaluate(() => window.__down());
const up = () => page.evaluate(() => window.__up());
const empty = () => waits(() => !document.querySelector('[data-unsentbox]'));

// ── online: as before ─────────────────────────────────────────────────────
await chat('one');
await type('Hello');
await count('one', 1); await empty();
check(await page.inputValue('[data-input]') === '', 'a sent message leaves the composer');
const first = await page.evaluate(() => window.__hub().calls[0]);
check(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(first.messageUuid) && first.resumePaused === true, 'it carries an id of its own', JSON.stringify(first));

// ── offline, and back ─────────────────────────────────────────────────────
await down();
await waits(() => /Reconnecting/.test(document.querySelector('[data-line]').textContent));
await type('First'); await type('Second'); await type('Third');
check(/^3 messages not sent yet/.test(await box()) && /nothing is sent while it is closed or in the background/.test(await box()), 'what is written offline waits, and says what sends it', await box());
check(await page.inputValue('[data-input]') === '', 'and leaves the composer');
await shot('outbox-offline');
await page.click('.qm:nth-of-type(3) [data-unsent="edit"]'); await page.waitForTimeout(60);
check(await page.inputValue('[data-input]') === 'Second' && /^2 messages/.test(await box()), 'one can be changed', await box());
await type('Second, changed');
await page.click('[data-unsentbox] .qm [data-unsent="cancel"]'); await page.waitForTimeout(60);
check(!/First/.test(await box()) && /^2 messages/.test(await box()), 'or cancelled', await box());
await page.evaluate(() => { location.hash = '#/'; });
await page.waitForSelector('[data-unsent-open="one"]');
check(/2 messages not sent to one/.test(await page.evaluate(() => document.querySelector('.unsentlist').textContent)), 'the list says where some wait');
await shot('outbox-list');
// The phone closes the page meanwhile.
await page.reload();
await page.waitForTimeout(200);
check((await agentRead('one')).length === 1, 'nothing goes out while the hub is away');
await up();
await count('one', 3);
check(String(await agentRead('one')) === 'Hello,Third,Second, changed', 'then all go out in order, once', String(await agentRead('one')));
await page.waitForSelector('[data-open="one"]');
check(await page.evaluate(() => !document.querySelector('.unsentlist') && !localStorage.getItem('wks-outbox')), 'and nothing is left of them');

// ── the answer is lost ────────────────────────────────────────────────────
await chat('two');
await page.evaluate(() => window.__set('lose', true));
await type('Only once');
await waits(() => /No answer to it yet/.test(document.querySelector('[data-unsentbox]')?.textContent || ''));
await up();
await empty();
let sends = await page.evaluate(() => window.__hub().calls.filter((c) => c.sessionId === 'two').map((c) => c.messageUuid));
check(sends.length === 2 && sends[0] === sends[1] && String(await agentRead('two')) === 'Only once', 'a lost answer is asked for again under the same id, and said once', JSON.stringify(sends));
await page.waitForTimeout(100);
check(await page.evaluate(() => [...document.querySelectorAll('[data-tx] .you')].length) === 1, 'the chat shows it once');

// A hub that would say it twice is not asked again.
await page.evaluate(() => { window.__set('once', false); });
await down(); await up();
await waits(() => document.querySelector('[data-line]').textContent === '');
await page.evaluate(() => window.__set('lose', true));
await type('Maybe'); await up();
await waits(() => /may have been sent/.test(document.querySelector('[data-unsentbox]')?.textContent || ''));
await page.waitForTimeout(150);
check((await agentRead('two')).filter((t) => t === 'Maybe').length === 1, 'an older hub is not sent it twice');
await shot('outbox-unsure');
await page.click('[data-unsent="send"]'); await empty();
sends = await page.evaluate(() => window.__hub().calls.filter((c) => c.text === 'Maybe').map((c) => c.messageUuid));
check(sends.length === 2 && sends[0] !== sends[1], 'unless you say so, as a new message', JSON.stringify(sends));
await page.evaluate(() => { window.__set('once', true); });
await down(); await up();

// ── the agent asks something meanwhile ────────────────────────────────────
await chat('three');
await down();
await type('Also the docs');
await page.evaluate(() => window.__set('rows', { three: { mode: 'waiting', ambientState: 'waiting', pendingRequestId: 'r1', pendingQuestions: [{ question: 'Which one?', options: [{ label: 'A' }, { label: 'B' }] }] } }));
await up();
await waits(() => /Which one/.test(document.querySelector('[data-dock]').textContent + document.querySelector('[data-tx]').parentElement.textContent));
await page.waitForTimeout(200);
check(!(await agentRead('three')).length && /never answers for you/.test(await box()), 'a waiting message is not sent to an agent that asks', await box());
await shot('outbox-asks');
await page.evaluate(() => window.__row('three', {}));
await count('three', 1); await empty();
check(String(await agentRead('three')) === 'Also the docs', 'it goes out once that is settled');

// ── refused ───────────────────────────────────────────────────────────────
await page.evaluate(() => window.__set('refuse', 'the engine is full'));
await type('No room');
await waits(() => /Not sent: the engine is full/.test(document.querySelector('[data-unsentbox]')?.textContent || ''));
await page.evaluate(() => window.__set('refuse', false));
await type('Room for this');
await count('three', 2);
check(/^1 message not sentNo room/.test(await box()), 'a refused one stays, and holds up no other', await box());
await page.click('[data-unsent="send"]'); await empty();
check((await agentRead('three')).at(-1) === 'No room', 'and can be tried again');
// Said by the hub: it may have arrived, and it will not take it again.
await page.evaluate(() => window.__set('refuse', 'sessions.sendMessage: this message was sent before and may have arrived; outcome is unknown, do not automatically retry'));
await type('Unclear');
await waits(() => /may have been sent/.test(document.querySelector('[data-unsentbox]')?.textContent || ''));
await page.evaluate(() => window.__set('refuse', false));
await page.click('[data-unsent="cancel"]'); await empty();

// ── written long ago, and for a linked machine ────────────────────────────
await down();
await type('From the weekend');
await page.evaluate(() => { const l = JSON.parse(localStorage.getItem('wks-outbox')); l[0].at -= 3 * 86400000; localStorage.setItem('wks-outbox', JSON.stringify(l)); });
await page.reload(); await up();

await waits(() => /more than a day ago/.test(document.querySelector('[data-unsentbox]')?.textContent || ''));
check(!(await agentRead('three')).includes('From the weekend'), 'an old one waits for you');
await page.click('[data-unsent="send"]'); await empty();
await chat('far');
await down(); await type('Over there'); await up();
await count('far', 1);
check((await page.evaluate(() => window.__hub().calls.at(-1).method)) === 'hub:desk/sessions.sendMessage', 'one for a linked machine goes to it');
await empty();

// ── its link comes back while its agent asks ──────────────────────────────
await down(); await type('For desk');
await page.evaluate(() => window.__set('desk', true)); await up();
await waits(() => /Goes out when desk is back/.test(document.querySelector('[data-unsentbox]')?.textContent || ''));
const question = { mode: 'waiting', ambientState: 'waiting', pendingRequestId: 'r3', pendingQuestions: [{ question: 'Which one?', options: [{ label: 'A' }, { label: 'B' }] }] };
await page.evaluate((q) => { window.__set('desk', false); window.__set('rows', { far: q }); window.__hold = 'hub:desk/sessions.snapshots'; window.__event('hub.peer.connected', { peer: 'desk' }); }, question);
await waits(() => window.__release);
await page.waitForTimeout(100);
check(!(await agentRead('far')).includes('For desk'), 'nothing goes to a linked machine on what was known before');
await page.evaluate(() => window.__release());
await waits(() => /never answers for you/.test(document.querySelector('[data-unsentbox]')?.textContent || ''));
check(!(await agentRead('far')).includes('For desk'), 'nor when its agent turns out to ask');
await page.evaluate(() => { window.__set('desk', true); location.hash = '#/'; });
await page.reload();
await page.waitForSelector('.unsentlist');
await waits(() => /waits for desk/.test(document.querySelector('.unsentlist').textContent) || document.querySelector('[data-unsent-open]'));
check(!/session is gone/.test(await page.evaluate(() => document.querySelector('.unsentlist').textContent)), 'its session is not called gone while it is away');
await page.evaluate(() => { window.__set('desk', false); window.__set('rows', {}); });
await page.reload();
await waits(() => window.__hub().said.some((m) => m.text === 'For desk'));

// ── a list that is slow or fails ──────────────────────────────────────────
await chat('one');
await down(); await type('Past the laptop');
await page.evaluate(() => { window.__hold = 'hub:desk/sessions.snapshots'; });
await up();
await waits(() => window.__hub().said.some((m) => m.text === 'Past the laptop'));
check(true, 'a linked machine that does not answer holds up nothing here');
await page.evaluate(() => window.__release && window.__release());
await down(); await type('After a failed read');
await page.evaluate(() => { window.__failOnce = 'sessions.snapshots'; });
await up();
await waits(() => window.__hub().said.some((m) => m.text === 'After a failed read'));
check(true, 'a list that failed is asked for again soon');
await empty();
// The link comes back while the reads of the reconnect are under way.
await chat('far');
await down(); await type('Twice linked');
await page.evaluate(() => { window.__hold = 'hub:desk/sessions.snapshots'; });
await up(); await waits(() => window.__release);
await page.evaluate(() => window.__event('hub.peer.connected', { peer: 'desk', resync: true }));
await waits(() => window.__hub().said.some((m) => m.text === 'Twice linked'));
await page.evaluate(() => window.__release()); await page.waitForTimeout(150);
await type('And once more');
await waits(() => window.__hub().said.some((m) => m.text === 'And once more'));
check(true, 'an older read of a linked machine does not undo a newer one');
await empty();

// Which machines are linked could not be read.
await chat('far'); await down(); await type('Links unread');
await page.evaluate(() => { window.__failOnce = 'federation.peers'; });
await up();
await waits(() => window.__hub().said.some((m) => m.text === 'Links unread'));
check(await page.evaluate(() => location.hash) === '#/s/far', 'nor does a failed read of the linked machines');
await empty();
// Two reads of a machine linked twice, answered in the wrong order.
await page.evaluate(() => { window.__hold = 'hub:desk/sessions.snapshots'; window.__event('hub.peer.connected', { peer: 'desk' }); });
await waits(() => window.__release);
await page.evaluate(() => window.__event('hub.peer.connected', { peer: 'desk', resync: true }));
await page.waitForTimeout(100);
await page.evaluate(() => window.__release()); await page.waitForTimeout(100);
await type('Out of order');
await waits(() => window.__hub().said.some((m) => m.text === 'Out of order'));
check(true, 'nor do answers in the wrong order');
await empty();

// ── two on their way when the line drops, and the agent asks ──────────────
await chat('two');
await page.evaluate(() => { window.__hold = 'sessions.sendMessage'; });
await type('Leaves'); await type('Right behind');
await down();
await page.evaluate((q) => window.__set('rows', { two: q }), question);
await up();
await waits(() => /never answers for you/.test(document.querySelector('[data-unsentbox]')?.textContent || ''));
await page.click('[data-unsentbox] [data-unsent="cancel"]');
await page.waitForTimeout(150);
check(!(await agentRead('two')).includes('Right behind') && /Right behind/.test(await box()), 'what was written before the line dropped does not go out into a question', await box());
await page.evaluate(() => window.__row('two', {}));
await waits(() => window.__hub().said.some((m) => m.text === 'Right behind'));

// ── an old one holds up none written since ────────────────────────────────
await down(); await type('Old');
await page.evaluate(() => { const l = JSON.parse(localStorage.getItem('wks-outbox')); l[0].at -= 2 * 86400000; localStorage.setItem('wks-outbox', JSON.stringify(l)); });
await page.reload(); await up();
await chat('two'); await waits(() => /more than a day ago/.test(document.querySelector('[data-unsentbox]')?.textContent || ''));
await type('Brand new');
await waits(() => window.__hub().said.some((m) => m.text === 'Brand new'));
check(!(await agentRead('two')).includes('Old'), 'an old one waits on, and a new one goes past it');
await page.click('[data-unsent="cancel"]'); await empty();

// ── a stopped session is started for it ───────────────────────────────────
const stopped = { status: 'ended', mode: 'stopped', ambientState: 'stopped', exitReason: 'app closed' };
await page.evaluate((r) => { window.__set('rows', { two: r }); window.__set('refuse', 'the session has ended and cannot accept messages'); window.__set('quiet', true); }, stopped);
await page.reload(); await chat('two');
await type('Wake up');
await waits(() => /Not sent: the engine is full/.test(document.querySelector('[data-unsentbox]')?.textContent || ''));
check(true, 'one the resumed session would not take is kept');
await page.click('[data-unsent="cancel"]'); await empty();
await page.evaluate(() => { window.__set('refuse', 'the session has ended and cannot accept messages'); window.__set('quiet', false); window.__hold = 'launch.spawn'; });
await type('Do it once');
await waits(() => window.__release);
await page.evaluate(() => { window.__release(); });
await page.evaluate(() => 0);
const kept = await page.evaluate(() => localStorage.getItem('wks-outbox'));
await waits(() => !localStorage.getItem('wks-outbox'));
check(!kept || JSON.parse(kept)[0].once === false, 'one a resume carries is not sent again by itself', kept);
// As if the page had closed before the answer.
await page.evaluate(() => { window.__set('refuse', false); localStorage.setItem('wks-outbox', JSON.stringify([{ id: 'x', s: 'two', hub: '', text: 'Do it once', at: Date.now(), state: 'wait', tried: Date.now(), once: false }])); });
await page.reload(); await chat('two');
await waits(() => /may have been sent/.test(document.querySelector('[data-unsentbox]')?.textContent || ''));
check((await agentRead('two')).filter((m) => m === 'Do it once').length === 1, 'the person decides about it');
await page.click('[data-unsent="cancel"]'); await empty();

// ── the hub starts the assistant afresh ───────────────────────────────────
await page.evaluate(() => { window.__set('rows', {}); window.__set('moves', 'three'); });
await page.reload(); await chat('two');
await page.evaluate(() => { window.__hold = 'sessions.sendMessage'; });
await type('Good morning');
await waits(() => window.__release);
await page.fill('[data-input]', 'half a thought');
await page.evaluate(() => window.__release());
await waits(() => location.hash === '#/s/three');
await page.waitForTimeout(100);
check(await page.inputValue('[data-input]') === 'half a thought', 'what was written since goes along to the new conversation');
await page.fill('[data-input]', '');
await page.evaluate(() => window.__set('moves', false));

// ── no decision is ever kept ──────────────────────────────────────────────
await page.evaluate(() => window.__row('one', { mode: 'waiting', ambientState: 'waiting', pendingRequestId: 'r2', pendingApproval: { toolName: 'Bash', toolInput: { command: 'ls' } } }));
await chat('one');
await page.waitForSelector('[data-approve]');
await down();
const yes = await page.$('[data-approve="yes"]:not([disabled])');
if (yes) await yes.click();
await page.waitForTimeout(100);
check(await page.evaluate(() => !localStorage.getItem('wks-outbox')), 'an approval tapped offline is not kept');
await up(); await page.waitForTimeout(150);

const iphone = await phone('Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1');
await chat('one', iphone);
await iphone.evaluate(() => window.__down());
await type('From the train', iphone);
check(/On iPhone, keep this page open/.test(await box(iphone)), 'an iPhone is told what it cannot do', await box(iphone));
await shot('outbox-iphone', iphone);

await browser.close(); server.close();
check(errors.length === 0, 'no page errors', errors.join('; '));
if (failures.length) { console.error(`test-mobile-next-outbox: ${failures.length} of ${checks} checks failed:\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-outbox: ok (${checks} checks)`);
