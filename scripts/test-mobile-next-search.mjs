#!/usr/bin/env node
// /m-next's search inside messages, in a real browser against a scripted bus:
// what History lists under Messages, answers that come late or fail, and a
// chat that opens at the match, reading earlier pages on the way, and says so
// when it cannot. Also: an answer that comes after a chat was left moves
// nothing on the screen it was left for.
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
catch { console.log('test-mobile-next-search: playwright is not installed; skipped'); process.exit(0); }

const failures = [];
let checks = 0;
const check = (ok, what, detail = '') => { checks++; if (!ok) failures.push(what + (detail === '' ? '' : ': ' + detail)); };

function fakeBus(source) {
  const sidebarOf = new Function('return ' + source)();
  // All of it was yesterday: a line of today has its time, and is no other's.
  const now = Date.now(), t0 = new Date(now).setHours(-22, 0, 0, 0), iso = (n) => new Date(t0 + n * 60000).toISOString();
  const rows = ['long', 'short', 'moved', 'turn', 'worker', 'grow', 'far', 'near', 'number', 'twice', 'rich', 'slash', 'alike', 'goes'].map((id) => ({ sessionId: id, cwd: '/w/a', label: id, provider: 'claude', transport: 'stream', status: 'active', mode: 'idle', ambientState: 'idle', compacting: false, sparse: true, lastActivity: now, subagents: [] }));
  // 200 questions, each with a tool call and a reply; one reply says it.
  const long = [];
  for (let i = 1; i <= 200; i++) {
    const at = iso(i);
    long.push({ kind: 'user_message', text: `Question ${i}`, timestamp: at });
    long.push({ kind: 'tool_use', id: 't' + i, name: 'Bash', input: { command: i === 60 ? 'grep walrus' : 'ls' }, timestamp: at });
    long.push({ kind: 'tool_result', tool_use_id: 't' + i, content: 'ok', timestamp: at });
    long.push({ kind: 'assistant_text', message_id: 'm' + i, text: `Reply ${i}.\n\n${'More words. '.repeat(30)}\n\n${i === 40 ? 'The Flaky **Test** is <b>here</b>.' : 'Nothing.'}`, timestamp: at });
  }
  long.forEach((it, i) => { it.seq = i + 1; });
  const short = [{ seq: 1, kind: 'user_message', text: 'Hello there', timestamp: iso(1) }];
  // Shapes a match is easily lost in.
  const pad = 'More words. '.repeat(40), U = (text, n) => ({ kind: 'user_message', text, timestamp: iso(n) }), A = (text, n) => ({ kind: 'assistant_text', message_id: text.slice(0, 30) + n, text, timestamp: iso(n) });
  const T = (id, n) => [{ kind: 'tool_use', id, name: 'Bash', input: { command: 'ls' }, timestamp: iso(n) }, { kind: 'tool_result', tool_use_id: id, content: 'ok', timestamp: iso(n) }];
  const times = (n, make) => Array.from({ length: n }, (_, i) => make(i)).flat();
  const seqs = (items) => items.map((it, i) => ({ ...it, seq: i + 1 }));
  const chats = {
    long, short,
    away: seqs([U('Look at the zebra', 1), A('The Café is open ' + pad, 2)]),
    old: seqs([U('It was flaky, long ago', 1), A('Old reply ' + pad, 2)]),
    turn: seqs([U('Start the job', 1), ...times(40, (i) => T('p' + i, 2)), A('The walrus ORIGINAL ' + pad, 10), ...times(20, (i) => A(`Step ${i} ${pad}`, 11)), U('Second question', 20), A('Later walrus elsewhere ' + pad, 21), ...times(8, (i) => [U('Q' + i, 30 + i), A(`R${i} ${pad}`, 30 + i)])]),
    worker: seqs([U('[fleet] session:boss (Boss) says:\nPlease do it', 1), A('The walrus is done ' + pad, 2), A('End ' + pad, 3)]),
    twice: seqs([U('Find the walrus', 1), ...times(12, (i) => [...T('w' + i, 2 + i), A(`Step ${i} ${pad}`, 2 + i)]), A('The **walrus** root cause is [this](http://x/y). ' + pad, 20), A('Then more ' + pad, 21)]),
    rich: seqs([U('Look into it', 1), A('Now the walrus tests.', 2), ...T('r1', 3), A('The root cause:\n\n1. The walrus is late\n2. See [this](http://x/y)\n\n```sh\nls walrus\n```\n\n' + pad, 10), ...T('r2', 12), A('Finally walrus closing. ' + pad, 20)]),
    slash: seqs([{ kind: 'slash_command', name: 'deploy', args: 'walrus', timestamp: iso(1) }, A('Working. ' + pad, 2), A('The walrus is out ' + pad, 9)]),
    grow: seqs([U('First', 1), A('Old reply ' + pad, 2)]),
    far: seqs(times(800, (i) => [U('N' + i, i / 4), ...T('n' + i, i / 4), A(`${i === 2 || i === 760 ? 'walrus' : 'Reply'} ${i} ${pad}`, i / 4)])),
    near: seqs(times(14, (i) => [U('N' + i, i + 1), A(i === 13 ? 'walrus end' : `Reply ${i} ${pad}`, i + 1)])),
    number: seqs([U('Look at it', 1), A('1423 files, and PR 42 is merged ' + pad, 2), U('ok', 3), A('z ' + pad, 4)]),
  };
  // Every turn takes ten seconds, so "Worked for 10 sec" says nothing of which.
  const alike = (i, a) => [U(`Ask ${i}`, i), ...T('k' + i, i), A(a, i + 1 / 6)];
  chats.alike = seqs(times(140, (i) => alike(i, i === 60 ? 'walrus sixty' : `Answer ${i}`)));
  rows.find((r) => r.sessionId === 'alike').mode = 'responding'; // read often
  // It goes on from one with a turn of much work near its end.
  rows.at(-1).continuesFrom = 'before';
  chats.before = seqs(times(66, (i) => [U(`Before ${i}`, i), ...(i === 60 ? times(45, (k) => [A(`Step ${k}`, i), ...T(`b${k}`, i)]) : T('b' + i, i)), A(`Ended ${i}`, i + 1 / 6)]));
  chats.goes = seqs(times(60, (i) => alike(i, `Went on ${i}`)));
  const w = window;
  const unseen = [];
  w.__finish = () => {
    unseen.push('done', 'stuck');
    for (const id of ['done', 'stuck']) rows.push({ ...rows[0], sessionId: id, label: id, ...(id === 'done' && { status: 'ended', mode: 'stopped' }), lastTurn: { outcome: 'finished', at: now } });
  };
  w.__turns = (from, n) => { chats.alike = seqs([...chats.alike, ...times(n, (i) => alike(from + i, `Answer ${from + i}`))]); };
  w.__at = (n) => t0 + n * 60000;
  w.__grow = () => chats.grow.push({ ...U('New question', 50), seq: 3 }, { ...A('Fresh walrus here ' + pad, 51), seq: 4 });
  w.__later = () => { w.__late = [hit('short', 'user', 'nothing much', 1)]; };
  w.__calls = []; w.__fail = {}; w.__hold = '';
  const hit = (session_id, kind, snippet, n, more) => ({ session_id, kind, snippet, cwd: '/w/a', ...(n ? { timestamp: iso(n) } : {}), ...more });
  const answer = (asked, p) => {
    const [, hub, method] = /^(?:hub:([^/]+)\/)?(.+)$/.exec(asked);
    const fail = w.__fail[method];
    if (fail) { delete w.__fail[method]; throw new Error(fail); }
    if (method === 'sessions.snapshots') return { rows, same: [], hashes: {} };
    if (method === 'sessions.conversation') {
      const items = chats[p.sessionId] || short;
      const to = p.beforeSeq ? p.beforeSeq - 1 : items.length, page = p.sinceSeq ? items.filter((it) => it.seq > p.sinceSeq) : items.slice(Math.max(0, to - (p.limit || 50)), to);
      return { seq: items.length, first_seq: 1, window_first_seq: page.length ? page[0].seq : 0, items: page, ...(p.beforeSeq ? { before: p.beforeSeq } : {}) };
    }
    // Two linked machines, one of them off.
    if (method === 'sessions.search' && p.query === 'cafe') return !p.linked
      ? { query: p.query, results: [hit('short', 'user', 'a café here', 1, { item: 1, rank: 2 })], truncated: false, machines: [{ hub: 'studio', state: 'unasked' }, { hub: 'barn', state: 'unasked' }] }
      : p.cursor ? { query: p.query, results: [hit('long', 'user', 'an older cafe', 1, { item: 9 }), hit('long', 'result', 'cafe.txt', 1, { item: 10 })], truncated: false, machines: [{ hub: 'studio', state: 'partly' }, { hub: 'barn', state: 'off' }] }
        : { query: p.query, results: [hit('away', 'assistant', 'The Café is open', 2, { hub: 'studio', title: 'Away', item: 2, rank: 4, more: true }), hit('away', 'assistant', 'a cafe, says the subagent', 30, { hub: 'studio', title: 'Away', agent_id: 'kid', item: 31, rank: 3 }), hit('short', 'user', 'a café here', 1, { item: 1, rank: 2 })], truncated: true, next: 'more',
          incomplete: { chats: 4, damaged: 1, importing: false }, machines: [{ hub: 'studio', state: 'ok' }, { hub: 'barn', state: 'off', error: 'not connected' }] };
    if (method === 'sessions.subagentConversation' && hub === 'studio' && p.agentId === 'kid') return { seq: 60, first_seq: 1, hash: 'h',
      items: seqs(times(30, (i) => [U(`Do ${i}`, i + 1), A(`${i === 29 ? 'a cafe, says' : 'Part'} ${i} ${pad}`, i + 1)])) };
    if (method === 'sessions.history' && hub === 'studio') return { sessions: [{ sessionId: 'away', title: 'Away', cwd: '/w/s', provider: 'claude', mode: 'stopped' }], next: null };
    if (method === 'sessions.history' && w.__linked && !p.query) return { sessions: [{ sessionId: 'gone', title: 'Gone here', cwd: '/w/a', provider: 'claude' }, ...(p.linked ? [{ sessionId: 'away', title: 'Away', cwd: '/w/s', provider: 'claude', hub: 'studio' }] : [])], next: null,
      machines: p.linked ? [{ hub: 'studio', state: 'ok' }, { hub: 'barn', state: 'slow' }] : [{ hub: 'studio', state: 'unasked' }, { hub: 'barn', state: 'unasked' }] };
    if (method === 'sessions.search') return { query: p.query, scanned: 3, truncated: false, results:
      p.query === 'nothing' ? w.__late || [] : p.query === 'proj-77' ? [hit('long', 'reference', 'PROJ-77', 90)] : p.query === 'walrus' ? [hit('long', 'assistant', 'grep walrus', 60)]
        : p.query === 'hello' ? [hit('short', 'user', 'Hello there')]
          : [hit('long', 'assistant', '… The Flaky **Test** is <b>here</b>.', 40), hit('short', 'user', 'a flaky thing in a long log', 1), hit('old', 'user', 'flaky, long ago', 1, { title: 'Old one' })] };
    if (method === 'sessions.history') return { sessions: p.query === 'old' ? [{ sessionId: 'old', title: 'Old one', cwd: '/w/a', provider: 'codex' }] : [], next: null };
    if (method === 'sessions.chatImport') return w.__saving || { running: false, saved: 0, gone: 0, waiting: 0, failed: [], problem: null, summary: '' };
    if (method === 'sessions.importChats') { w.__saving = { running: false, saved: 12, gone: 0, waiting: 0, failed: [], problem: null, summary: 'The chats of 12 sessions are saved.' }; return { ...w.__saving, running: true }; }
    if (method === 'launch.spawn') { rows.push({ ...rows[0], sessionId: 'old', label: 'old' }); return { sessionId: 'old' }; }
    if (method === 'sessionRead.get' && w.__read) return { at: w.__read };
    if (method === 'sessions.sendMessage') return p.sessionId === 'moved' ? { redirected: true, sessionId: 'short' } : {};
    if (method === 'sidebar.get') return sidebarOf(rows, { unseen });
    if (method === 'sessionTriage.get') return { version: 1, pinned: {}, later: {}, done: {}, resurfaced: {} };
    if (method === 'sessionArchive.get') return { version: 1, archived: {} };
    if (method === 'sessionOpen.get') return { version: 1, open: Object.fromEntries(rows.map((r) => [r.sessionId, now])), ended: {} };
    if (['federation.peers', 'nodes.list', 'launch.providers', 'jobs.list'].includes(method)) return [];
    return {};
  };
  class FakeSocket {
    static CONNECTING = 0; static OPEN = 1; static CLOSED = 3;
    constructor() {
      this.readyState = 0;
      setTimeout(() => { w.__socket = this; this.readyState = 1; this.onopen && this.onopen(); this.frame({ op: 'hello', scope: 'operator', methods: ['*'] }); }, 0);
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
const context = await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: SHOTS ? 2 : 1, isMobile: true, hasTouch: true, serviceWorkers: 'block', locale: 'en-US' });
const page = await context.newPage();
page.setDefaultTimeout(8000);
page.on('pageerror', (e) => errors.push(e.message));
await page.addInitScript(fakeBus, sidebarOf.toString());
const shot = async (name) => { if (SHOTS) { await page.waitForTimeout(350); await page.screenshot({ path: path.join(SHOTS, name + '.png') }); } };
const waits = (fn, arg) => page.waitForFunction(fn, arg);
const said = () => page.evaluate(() => document.getElementById('notice').textContent);
const calls = (method) => page.evaluate((m) => window.__calls.filter((c) => c.method === m), method);
const found = () => page.evaluate(() => [...document.querySelectorAll('[data-hit]')].map((b) => b.textContent));
/** Where `text` is on the screen, null when it is not drawn. */
const place = (text) => page.evaluate((t) => {
  const el = [...document.querySelectorAll('[data-tx] p, [data-tx] .you')].findLast((p) => p.textContent.includes(t));
  const box = el && el.getBoundingClientRect();
  return box && box.height ? { top: box.top, bottom: box.bottom } : null;
}, text);
const inView = (p) => !!p && p.top > 60 && p.bottom < 760;

// ── what is found ─────────────────────────────────────────────────────────
await page.goto(base);
await page.waitForSelector('[data-open="long"]');
await page.fill('.search input', 'flaky');
await page.click('[data-say]');
await page.waitForSelector('[data-hit]');
let hits = await found();
check(hits.length === 3 && /^… The Flaky \*\*Test\*\* is <b>here<\/b>\.Agent · long · /.test(hits[0]) && /Old one/.test(hits[2]), 'the list’s search goes on in messages, with who said it and where', JSON.stringify(hits));
check(await page.evaluate(() => document.querySelector('[data-hit] mark').textContent === 'Flaky' && !document.querySelector('[data-hit] b')), 'the match is marked and markup is text');
await shot('search');

// ── the chat opens there ──────────────────────────────────────────────────
await page.click('[data-hit="0"]');
await waits(() => document.querySelector('[data-tx] .found') || [...document.querySelectorAll('[data-tx] p')].some((p) => /Flaky Test/.test(p.textContent)));
await page.waitForTimeout(250);
check(inView(await place('The Flaky')), 'a reply several pages back is on the screen', JSON.stringify(await place('The Flaky')));
await shot('match');
await page.waitForTimeout(400);
check(inView(await place('The Flaky')), 'and stays there', JSON.stringify(await place('The Flaky')));
await page.goBack();
await page.waitForSelector('[data-hit]');
check((await page.inputValue('input')) === 'flaky' && (await found()).length === 3, 'Back finds the results');
await page.click('[data-hit="1"]');
await waits(() => /Opened at that turn/.test(document.getElementById('notice').textContent));
check(true, 'words the page does not draw are said to be there');

await page.evaluate(() => { location.hash = '#/history'; });
await page.waitForSelector('input[type="search"]'); await page.fill('input', 'walrus');
await waits(() => document.querySelectorAll('[data-hit]').length === 1);
await page.evaluate(() => { document.getElementById('notice').textContent = ''; });
await page.click('[data-hit]');
await waits(() => /folded or cut short/.test(document.getElementById('notice').textContent));
check(inView(await place('Question 60')), 'a match in folded work opens at the message that led to it', JSON.stringify(await place('Question 60')));

// ── matches that are easily missed ─────────────────────────────────────────
const open = async (id, q, n) => {
  await page.evaluate(() => { document.getElementById('notice').textContent = ''; });
  await page.evaluate(([i, w, m]) => { location.hash = `#/s/${i}?q=${encodeURIComponent(w)}&at=${window.__at(m)}`; }, [id, q, n]);
};
const lands = async (text, what) => {
  await page.waitForFunction((t) => [...document.querySelectorAll('[data-tx] p')].some((p) => p.textContent.includes(t) && p.getBoundingClientRect().top > 60 && p.getBoundingClientRect().top < 700), text).catch(() => {});
  await page.waitForTimeout(150);
  const p = await place(text);
  check(!!p && p.top > 60 && p.top < 700, what, JSON.stringify([p, await said()]));
};
await open('turn', 'walrus', 10);
await lands('walrus ORIGINAL', 'a match inside one long turn is not taken for a later one');
await open('worker', 'walrus', 2);
await lands('The walrus is done', 'nor missed where no message is yours');
await open('twice', 'walrus', 20);
await lands('root cause is', 'the message that was found, not the first in its turn that says it');
await open('twice', 'walrus', 1);
await lands('Find the walrus', 'nor the last');
await open('rich', 'walrus', 20);
await lands('Finally walrus', 'a closing reply is told from the one before');
await open('rich', 'walrus', 10);
await waits(() => /walrus is late/.test(document.querySelector('[data-tx] .found')?.textContent || ''));
check(await said() === '', 'a reply with a list, a link and code is found too', await said());
await open('twice', 'cause walrus', 20);
await lands('root cause is', 'words are found in any order');
await open('rich', '"walrus late" cause', 10);
await waits(() => /Opened at that turn/.test(document.getElementById('notice').textContent));
check(true, 'words in quotes stay together');
await open('rich', 'cause "walrus is"', 10);
await waits(() => /root cause/.test(document.querySelector('[data-tx] .found')?.textContent || ''));
check(await said() === '', 'and are found with others', await said());
check(await page.evaluate(async () => {
  const { marked } = await import('./js/search.js');
  return JSON.stringify([marked('Webhook retry, web', 'retry web webhook'), marked('a b', 'zz'), marked('PR 12 and 123', '#12')]);
}) === JSON.stringify([[['Webhook', true], [' ', false], ['retry', true], [', ', false], ['web', true]], [['a b', false]], [['PR ', false], ['12', true], [' and 123', false]]]), 'each word is marked on its own');
await open('rich', 'walrus', 2);
await waits(() => /folded or cut short/.test(document.getElementById('notice').textContent));
check(true, 'a remark that is folded away is said to be, not taken for another');
await open('slash', 'walrus', 1);
await waits(() => /deploy/.test(document.querySelector('[data-tx] .found, [data-tx] .found *')?.textContent || document.querySelector('[data-tx] .found')?.textContent || ''));
check(await said() === '', 'a command is found where it is', await said());
await open('number', '#42', 2);
await lands('PR 42 is merged', 'a number written another way is found');
await page.evaluate(() => { location.hash = '#/s/grow'; });
await waits(() => /Old reply/.test(document.querySelector('[data-tx]')?.textContent || ''));
await page.evaluate(() => { location.hash = '#/'; }); await page.waitForSelector('[data-say]');
await page.evaluate(() => window.__grow());
await open('grow', 'walrus', 51);
await lands('Fresh walrus here', 'something said since this phone last read the chat');
await page.evaluate(() => { window.__read = window.__at(5); });
await open('near', 'walrus', 14);
await waits(() => /walrus end/.test(document.querySelector('[data-tx]')?.textContent || ''));
await page.waitForTimeout(300);
await lands('walrus end', 'the unread line does not take the reader off the match');
await page.evaluate(() => { window.__read = 0; });
// Its time is after all that is held, and the read brings nothing.
await open('number', 'ok', 5);
await waits(() => /Opened at that turn/.test(document.getElementById('notice').textContent) || document.querySelector('[data-tx] .found'));
check(true, 'a read that brings nothing new ends the search too');
// An error from before says nothing of this search.
await page.evaluate(() => { window.__fail['sessions.conversation'] = 'gone wrong'; location.hash = '#/s/twice'; });
await waits(() => !window.__fail['sessions.conversation']);
await page.evaluate(() => { location.hash = '#/'; });
await page.waitForSelector('[data-say]');
await open('twice', 'walrus', 20);
await lands('root cause is', 'an earlier failed read does not end it');
// ── a match that is read while the agent goes on ───────────────────────────
await open('alike', 'walrus', 60);
await lands('walrus sixty', 'a match far up a chat whose turns look the same');
const line = await page.evaluate(() => { // one of the lines that are the same at the top of the view
  const scroll = document.querySelector('[data-scroll]');
  const found = [...document.querySelectorAll('[data-tx] p')].find((p) => p.textContent.includes('walrus sixty'));
  const work = [...document.querySelectorAll('[data-tx] .meta-line')].findLast((l) => l.getBoundingClientRect().top < found.getBoundingClientRect().top);
  scroll.scrollTop += work.getBoundingClientRect().top - scroll.getBoundingClientRect().top + 4;
  return [...work.parentNode.children].filter((el) => el.outerHTML === work.outerHTML).length;
});
check(line > 10, 'the line at the top is one of many', line);
await page.waitForTimeout(400);
const before = await place('walrus sixty');
const stays = async (what) => {
  const now = await place('walrus sixty');
  check(!!now && Math.abs(now.top - before.top) < 2, what, JSON.stringify([before, now]));
};
for (const [from, n, what] of [[140, 1, 'stays where it is as a turn comes'], [141, 2, 'and two more'], [143, 60, 'and a great many at once']]) {
  await page.evaluate(([f, c]) => window.__turns(f, c), [from, n]);
  await waits((last) => (document.querySelector('[data-tx]')?.textContent || '').includes(last), `Answer ${from + n - 1}`);
  await page.waitForTimeout(300);
  await stays(what);
}
// Back at the end, what was drawn for the reader goes again.
const drawnNow = () => page.evaluate(() => document.querySelector('[data-tx]').children.length);
const atMost = await drawnNow();
await page.evaluate(() => { const s = document.querySelector('[data-scroll]'); s.scrollTop = s.scrollHeight; });
await page.waitForTimeout(200);
await page.evaluate(() => window.__turns(203, 1));
await waits(() => document.querySelector('[data-tx]').textContent.includes('Answer 203'));
check(atMost - await drawnNow() > 150, 'and is no longer drawn back at the end', `${atMost}, ${await drawnNow()}`);
// What came before the session joins at the top a few blocks at a time.
await page.evaluate(() => { location.hash = '#/s/goes'; });
await waits(() => document.querySelector('[data-tx]')?.textContent.includes('Went on 59'));
let most = 0, last = await drawnNow();
for (let n = 0; n < 40 && !await page.evaluate(() => document.querySelector('[data-tx]').textContent.includes('Ended 65')); n++) {
  await page.evaluate(() => { document.querySelector('[data-scroll]').scrollTop = 0; });
  await page.waitForTimeout(150);
  const now = await drawnNow(); most = Math.max(most, now - last); last = now;
}
check(await page.evaluate(() => document.querySelector('[data-tx]').textContent.includes('Ended 65')) && most < 100, 'the earlier part is not drawn all at once', `${most}`);
// Work opened there does not push its own line away.
await waits(() => { document.querySelector('[data-scroll]').scrollTop = 0; return document.querySelector('[data-tx]').textContent.includes('Before 60'); });
const tapped = await page.evaluate(() => {
  const scroll = document.querySelector('[data-scroll]'), all = [...document.querySelector('[data-tx]').children];
  const line = all[all.findIndex((el) => el.textContent.includes('Before 60')) + 1];
  scroll.scrollTop += line.getBoundingClientRect().top - 400;
  return line.className;
});
await page.waitForTimeout(300);
const closed = await page.evaluate(() => { const b = [...document.querySelectorAll('[data-tx] > *')].find((el) => el.textContent.includes('Before 60')).nextElementSibling.querySelector('button'); window.__key = b.dataset.toggle; const top = b.getBoundingClientRect().top; b.click(); return top; });
await page.waitForTimeout(300);
const opened = await page.evaluate(() => { const b = [...document.querySelectorAll('.workline > button')].find((el) => el.dataset.toggle === window.__key); return b && b.getBoundingClientRect().top; });
check(/workline/.test(tapped) && opened !== null && Math.abs(opened - closed) < 2, 'a turn of it that is opened keeps its line', `${tapped}, ${closed}, ${opened}`);
check(await page.evaluate(async () => {
  // Which element is which: blocks leave and join at either end, and between.
  const { patchBlocks } = await import('./js/ui.js');
  const parent = document.createElement('div'), b = (t) => `<p>${t}</p>`, W = 'same';
  const put = (...all) => { patchBlocks(parent, all.map(b)); return [...parent.children]; };
  const was = put('1', W, '2', W, '3', W);
  const top = put('2', W, '3', W, '4', W);
  const ok = top.slice(0, 4).every((el, i) => el === was[i + 2]);
  const more = put('0', W, '2', W, '3', W, '4', W);
  const both = more.slice(2).every((el, i) => el === top[i]);
  const cut = put(W, '3', W, W, '4', W);
  return ok && both && cut[0] === top[1] && cut[1] === top[2] && cut[2] === top[3] && cut[5] === top[5]
    && parent.textContent === 'same3samesame4same' && put(W, W).length === 2 && put().length === 0;
}), 'of blocks that read the same each stays with its neighbours');
await open('far', 'walrus', 0.5);
await waits(() => /further back/.test(document.getElementById('notice').textContent));
check(true, 'one past what the page reads is said, and no other is shown in its place');
check(await page.evaluate(() => location.hash) === '#/s/far', 'the address does not open it there again');

// ── late, failed and empty ────────────────────────────────────────────────
await page.evaluate(() => { location.hash = '#/history'; });
await page.waitForSelector('input');
await page.evaluate(() => { window.__hold = 'sessions.search'; });
await page.fill('input', 'hello'); await waits(() => window.__release);
check(/Searching messages/.test(await page.evaluate(() => document.querySelector('[data-found]').textContent)), 'a search under way says so');
await page.fill('input', 'nothing');
await waits(() => /Not said in any message/.test(document.querySelector('[data-found]').textContent));
await page.evaluate(() => { window.__release(); window.__release = null; }); await page.waitForTimeout(80);
check((await found()).length === 0, 'a late answer to an older search is dropped');
await page.evaluate(() => { window.__fail['sessions.search'] = 'the engine is away'; });
await page.fill('input', 'hello');
await waits(() => /the engine is away/.test(document.querySelector('[data-found]').textContent));
await page.click('[data-search-again]');
await waits(() => document.querySelectorAll('[data-hit]').length === 1);
check(true, 'a failed search is said and can be tried again');
await page.fill('input', 'nothing');
await waits(() => /Not said in any message/.test(document.querySelector('[data-found]').textContent));
await page.evaluate(() => { window.__later(); location.hash = '#/'; });
await page.waitForSelector('[data-say]');
await page.evaluate(() => { location.hash = '#/history'; });
await waits(() => document.querySelectorAll('[data-hit]').length === 1);
check(true, 'opened again, it is asked again');
await page.fill('input', 'proj-77');
await waits(() => /Attached · long/.test(document.querySelector('[data-hit]')?.textContent || ''));
await page.click('[data-hit]');
await waits(() => location.hash === '#/s/long');
await page.evaluate(() => { document.getElementById('notice').textContent = ''; }); await page.waitForTimeout(500);
check(await said() === '', 'what is attached opens its chat, and is not looked for in it', await said());
await page.evaluate(() => { location.hash = '#/history'; }); await page.waitForSelector('input[type="search"]');
await page.fill('input', 'h'); await page.waitForTimeout(400);
check((await calls('sessions.search')).every((c) => c.params.query.length > 1), 'one letter is not searched');
check(/Type at least two characters to search in chats/.test(await page.evaluate(() => document.querySelector('[data-found]').textContent)), 'and the page says why');
for (const one of ['搜', '👩', '❤\ufe0f']) {
  await page.fill('input', one);
  await waits((q) => window.__calls.some((c) => c.method === 'sessions.search' && c.params.query === q), one);
}
check(!/Type at least/.test(await page.evaluate(() => document.querySelector('[data-found]').textContent)), 'one that can be a word is searched');
check(await page.evaluate(async () => {
  const { placesOf, wordsIn } = await import('./js/search.js');
  return JSON.stringify([placesOf('a re\u2011index', wordsIn('re-index')), placesOf('web\xadhook \u2764\ufe0f', wordsIn('webhook \u2764')), placesOf('a\u200bb', wordsIn('ab'))]);
}) === '[[[2,10]],[[0,8],[9,11]],[[0,3]]]', 'kinds of hyphen and what cannot be seen do not matter');
await page.fill('input', 'é'.repeat(300)); await waits(() => window.__calls.some((c) => c.method === 'sessions.search' && c.params.query.startsWith('é')));
check(Buffer.byteLength((await calls('sessions.search')).at(-1).params.query) <= 200, 'a long query is cut to what the hub takes');

// ── an answer after the chat was left ─────────────────────────────────────
await page.evaluate(() => { location.hash = '#/s/moved'; });
await waits(() => /moved/.test(document.querySelector('.island')?.textContent || ''));
await page.fill('[data-input]', 'Go on');
await page.evaluate(() => { window.__hold = 'sessions.sendMessage'; document.querySelector('[data-send] button').click(); });
await waits(() => window.__release);
await page.evaluate(() => { location.hash = '#/s/long'; });
await waits(() => /long/.test(document.querySelector('.island')?.textContent || ''));
await page.evaluate(() => window.__release()); await page.waitForTimeout(150);
check(await page.evaluate(() => location.hash) === '#/s/long', 'a redirected send does not take the reader off the chat they went to');

// ── opened before the hub answers, and a stopped session ───────────────────
await page.evaluate(() => { location.hash = '#/history?q=flaky'; });
await page.reload();
await waits(() => document.querySelectorAll('[data-hit]').length === 3).catch(() => {});
await page.evaluate(() => { location.hash = '#/'; }); await page.waitForSelector('[data-open="long"]');
await page.evaluate(() => { location.hash = '#/history?q=flaky'; });
await page.waitForSelector('[data-hit]');
await page.evaluate(() => { window.__socket.readyState = 3; window.__socket.onclose({}); });
await page.fill('input', 'hello');
await waits(() => document.querySelectorAll('[data-hit]').length === 1);
check(true, 'a search typed while offline is asked once there is a hub');
await page.fill('input', 'flaky');
await waits(() => document.querySelectorAll('[data-hit]').length === 3);
await page.click('[data-hit="2"]');
await waits(() => location.hash === '#/s/old' && /long ago/.test(document.querySelector('[data-tx]').textContent));
check((await calls('launch.spawn')).length === 0, 'a match in a stopped session opens it without starting its agent');
await shot('stopped');
await page.fill('[data-input]', 'go on'); await page.click('[data-send] button');
await waits(() => window.__calls.some((c) => c.method === 'launch.spawn'));
check(JSON.stringify((await calls('launch.spawn')).map((c) => [c.params.resumeSessionId, c.params.provider])) === '[["old","codex"]]', 'a message to it resumes it as what it was');

// ── the chats of earlier sessions, saved from their transcripts ────────────
await page.evaluate(() => { window.__saving = { running: false, saved: 10, gone: 1, waiting: 0, problem: null, summary: '2 sessions could not be read.', failed: [{ session_id: 'x', title: 'Fix <the> login', why: 'permission denied' }, { session_id: 'y', title: 'Docs', why: 'gone' }] }; location.hash = '#/history'; });
await page.waitForSelector('[data-import-again]');
const told = await page.evaluate(() => document.querySelector('[data-import]').textContent);
check(told.includes('2 sessions could not be read.') && told.includes('Fix <the> login: permission denied') && told.includes('Try again'), 'History says whose chat could not be saved, and why', told);
await shot('saving');
await page.click('[data-import-again]');
await waits(() => !document.querySelector('[data-import-again]'));
await waits(() => /Check again/.test(document.querySelector('[data-import]').textContent));
check((await calls('sessions.importChats')).length === 1 && /The chats of 12 sessions are saved/.test(await page.evaluate(() => document.querySelector('[data-import]').textContent)), 'trying again follows it to its end');

// ── what linked machines have ─────────────────────────────────────────────
await page.evaluate(() => { location.hash = '#/history?q=cafe'; });
await page.waitForSelector('[data-more-hits]');
hits = await found();
check(hits.length === 3 && /Away · on studio · .*more in this chat$/.test(hits[0]) && !/ on |more in/.test(hits[2]), 'a match on a linked machine says which', JSON.stringify(hits));
const without = await page.evaluate(() => document.querySelector('[data-missing]').textContent);
check(/^Not searched: barn \(not connected\)\. Some chats on this machine are damaged .* Some chats on this machine are still/.test(without), 'and a machine that was not searched is named', without);
await shot('linked');
await page.click('[data-more-hits]');
await waits(() => document.querySelectorAll('[data-hit]').length === 4);
check(await page.evaluate(() => !document.querySelector('[data-more-hits]')), 'further matches join them until there are none');
check(await page.evaluate(() => document.querySelector('[data-missing]').textContent) === 'Not searched: barn (not connected). Only partly searched: studio (older version).', 'and how that page went is said', await page.evaluate(() => document.querySelector('[data-missing]').textContent));
await page.click('[data-hit="1"]');
await lands('a cafe, says 29', 'a match in a subagent’s chat opens there');
check(await page.evaluate(() => location.hash) === '#/s/away/a/kid?on=studio' && (await calls('sessions.subagentConversation')).length === 0, 'on the machine it is on', await page.evaluate(() => location.hash));
await shot('subagent');
await page.click('[data-parent]');
await waits(() => location.hash === '#/s/away?on=studio' && /Café is open/.test(document.querySelector('[data-tx]').textContent));
check(true, 'and leads to its parent there');
await page.evaluate(() => { location.hash = '#/history?q=cafe'; });
await page.waitForSelector('[data-hit]');
await page.click('[data-hit="0"]');
await lands('The Café is open', 'it opens at the match, found without its accent');
check((await calls('hub:studio/sessions.conversation')).length > 0 && await page.evaluate(() => !window.__calls.some((c) => c.method === 'sessions.conversation' && c.params.sessionId === 'away')), 'read from the machine it is on');
check(await page.evaluate(() => location.hash) === '#/s/away?on=studio', 'a reload finds it there again', await page.evaluate(() => location.hash));
await page.evaluate(() => { window.__linked = true; location.hash = '#/history'; });
await page.waitForSelector('input[type="search"]'); await page.fill('input', '');
await page.waitForSelector('[data-forget="away"]');
const listed = await page.evaluate(() => [document.querySelector('[data-list]').textContent, document.querySelector('[data-without]').textContent]);
check(/studio · s/.test(listed[0]) && /Gone here/.test(listed[0]) && /Not listed: barn \(did not answer in time\)/.test(listed[1]), 'History lists the sessions of linked machines under their names', JSON.stringify(listed));
// Listed here, and deleted from another window since.
await page.click('[data-open="gone"]');
await waits(() => /not in History any more: it was deleted/.test(document.querySelector('[data-tx]')?.textContent || ''));
check(await page.evaluate(() => !/resume/i.test(document.getElementById('app')?.textContent || document.body.textContent)), 'a chat deleted since says so and offers no resume');
await shot('deleted');
await page.evaluate(() => { location.hash = '#/history'; });
await page.waitForSelector('[data-forget="away"]');
page.once('dialog', (d) => d.accept());
await page.click('[data-forget="away"]');
await waits(() => window.__calls.some((c) => c.method === 'hub:studio/sessions.forget'));
check((await calls('sessions.forget')).length === 0, 'and deletes one on the machine it is on');

// ── one that finished and stopped can be deleted ───────────────────────────
await page.evaluate(() => { window.__finish(); window.__socket.readyState = 3; window.__socket.onclose({}); location.hash = '#/history'; });
await page.waitForSelector('input[type="search"]'); await page.fill('input', '');
await waits(() => document.querySelector('[data-forget="done"]'));
check(await page.evaluate(() => !document.querySelector('[data-forget="done"]').disabled && document.querySelector('[data-forget="stuck"]').disabled), 'a stopped session can be deleted whatever its last turn came to, a live one cannot');

// ── a page loaded on History, before there is a hub to ask ─────────────────
await page.addInitScript(() => { window.__saving = { running: false, saved: 12, gone: 0, waiting: 0, failed: [], problem: null, summary: 'The chats of 12 sessions are saved.' }; });
await page.reload();
await page.waitForSelector('input[type="search"]');
check(await waits(() => /The chats of 12 sessions are saved/.test(document.querySelector('[data-import]').textContent)).then(() => true, () => false), 'it says how far the saving of earlier chats is');

await browser.close(); server.close();
check(errors.length === 0, 'no page errors', errors.join('; '));
if (failures.length) { console.error(`test-mobile-next-search: ${failures.length} of ${checks} checks failed:\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-search: ok (${checks} checks)`);
