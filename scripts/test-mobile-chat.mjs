#!/usr/bin/env node
// /m's chat screen (services/hub-rs/assets/web/mobile.html) in a real browser,
// against a scripted bus: the first read is one page, earlier messages are read
// on demand without moving the view, a poll leaves unchanged bubbles alone,
// message text stays text, and a dispatch opens its chat before the fleet is
// re-read.
//
// Needs Playwright with a Chromium it can launch; without one it says so and
// exits 0, so it is not part of `make` targets that run everywhere.
import fs from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
let chromium;
try { ({ chromium } = createRequire(import.meta.url)('playwright')); }
catch { console.log('test-mobile-chat: playwright is not installed; skipped'); process.exit(0); }

const PAGE = fs.readFileSync(path.join(ROOT, 'services/hub-rs/assets/web/mobile.html'), 'utf8');
const failures = [];
const check = (ok, what) => { if (!ok) failures.push(what); };

// Runs in the page before its own script: a WebSocket that answers bus calls
// from `window.__bus` and records them in `window.__calls`.
function fakeBus() {
  window.__calls = [];
  // The engine's log as claudemon keeps it: one entry per item, each with
  // its id (the seq it was first pushed at) and the seq of its last update.
  // `seq` counts every fragment pushed, so a fragment folded into the last
  // item advances it without adding one: ids are not dense, and `seq` less
  // the item count names no item. `epoch` is the log's sequence space.
  window.__log = [];
  window.__seq = 0;
  window.__epoch = 1;
  window.__push = (item) => {
    const seq = ++window.__seq;
    const last = window.__log.at(-1);
    if (item.kind === 'assistant_text' && last && last.item.kind === 'assistant_text') {
      last.item = { ...last.item, text: last.item.text + item.text };
      last.at = seq;
    } else {
      window.__log.push({ item, id: seq, at: seq });
    }
  };
  // A message the agent streamed: its text in two fragments, folded into one.
  window.__say = (text) => { const cut = Math.ceil(text.length / 2); window.__push({ kind: 'assistant_text', text: text.slice(0, cut) }); window.__push({ kind: 'assistant_text', text: text.slice(cut) }); };
  // A rebuilt log: numbered from 1 again, in a new epoch.
  window.__rebuild = () => { window.__log = []; window.__seq = 0; window.__epoch++; };
  window.__fleet = [];
  window.__spawnGate = null;      // a promise launch.spawn waits on, if set
  window.__snapshotsGate = null;  // likewise sessions.snapshots
  const row = (id) => ({ sessionId: id, cwd: '/w', provider: 'claude', transport: 'stream', status: 'active', ambientState: 'idle', sparse: true, lastActivity: Date.now() });
  window.__row = row;
  window.__bus = async (method, params) => {
    if (window.__says && window.__says[method]) return window.__says[method](params);
    if (method === 'sessions.snapshots') { if (window.__snapshotsGate) await window.__snapshotsGate; return window.__fleet; }
    if (method === 'sessions.recent') return [{ sessionId: 'old', cwd: '/w', provider: 'claude' }];
    if (method === 'launch.spawn') {
      if (window.__spawnGate) await window.__spawnGate;
      window.__fleet.push(row('new-1'));
      return { sessionId: 'new-1', messageQueued: true };
    }
    if (method === 'sessions.conversation') {
      if (window.__convHook) await window.__convHook(params);
      const log = window.__log, seq = window.__seq;
      let from = log.findIndex((e) => e.at > (params.sinceSeq || 0));
      if (from < 0) from = log.length;
      if (params.limit && log.length - from > params.limit) from = log.length - params.limit;
      const page = log.slice(from);
      return {
        session_id: params.sessionId, seq, epoch: window.__epoch,
        first_seq: log.length ? log[0].at : seq, window_first_seq: page.length ? page[0].at : null,
        items: page.map((e) => e.item), item_ids: page.map((e) => e.id),
      };
    }
    if (method === 'config.get') return { directories: { favourites: ['/w'] } };
    if (method === 'federation.peers' || method === 'library.list' || method === 'launch.providers') return [];
    return {};
  };
  class FakeSocket {
    static CONNECTING = 0; static OPEN = 1; static CLOSING = 2; static CLOSED = 3;
    constructor() {
      this.readyState = 0;
      setTimeout(() => {
        this.readyState = 1;
        this.onopen && this.onopen();
        this.deliver({ op: 'hello', scope: 'operator', methods: ['sessions.snapshots', 'sessions.conversation', 'sessions.recent', 'sessions.sendMessage', 'launch.spawn', 'config.get', 'sessionOpen.get'] });
      }, 0);
    }
    deliver(frame) { this.onmessage && this.onmessage({ data: JSON.stringify(frame) }); }
    send(text) {
      const f = JSON.parse(text);
      if (f.op !== 'call') return;
      window.__calls.push({ method: f.method, params: f.params });
      window.__bus(f.method, f.params).then(
        (result) => this.deliver({ op: 'result', id: f.id, result }),
        (e) => this.deliver({ op: 'error', id: f.id, error: e.message, code: e.code }),
      );
    }
    close() { this.readyState = 3; }
  }
  window.WebSocket = FakeSocket;
}

const browser = await chromium.launch();
async function open(url, setup) {
  const context = await browser.newContext({ viewport: { width: 390, height: 700 }, serviceWorkers: 'block' });
  const page = await context.newPage();
  await page.route('**/*', (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === '/m') return route.fulfill({ contentType: 'text/html', body: PAGE });
    if (pathname === '/auth/pair') return route.fulfill({ contentType: 'application/json', body: '{"paired":true}' });
    return route.fulfill({ status: 404, body: '' });
  });
  await page.addInitScript(fakeBus);
  if (setup) await page.addInitScript(setup);
  await page.goto(url);
  return page;
}
const conversationCalls = (page) => page.evaluate(() => window.__calls.filter((c) => c.method === 'sessions.conversation').map((c) => c.params));

try {
  // ── a long thread: one page, earlier messages on demand ───────────────────
  const page = await open('http://hub.test/m?agent=s1', () => {
    window.__fleet = [window.__row('s1')];
    for (let i = 1; i <= 500; i++) {
      // Message text is data: markup in it must reach the screen as text.
      if (i === 498) window.__push({ kind: 'user_message', text: '<img src=x onerror="window.__xss=1"> message 498' });
      else if (i % 2) window.__push({ kind: 'user_message', text: `message ${i}` });
      else window.__say(`message ${i}`);
    }
  });
  await page.getByText('message 500', { exact: true }).waitFor();
  let reads = await conversationCalls(page);
  check(reads[0].limit === 200 && reads[0].sinceSeq === undefined, `first read is one page: ${JSON.stringify(reads[0])}`);
  check(await page.getByText('message 301', { exact: true }).count() === 1, 'the page starts at its first item');
  check(await page.getByText('message 300', { exact: true }).count() === 0, 'nothing older than the page is drawn');
  check(await page.locator('#main img[src="x"]').count() === 0, 'markup in a message is not parsed');
  check(await page.evaluate(() => window.__xss) === undefined, 'markup in a message does not run');
  check(await page.getByText('<img src=x onerror="window.__xss=1"> message 498').count() === 1, 'the markup is shown as text');

  // A poll that adds a message leaves the bubbles already on screen alone.
  const heldSeq = await page.evaluate(() => window.__seq);
  await page.evaluate(() => {
    // Each block is a wrapper around the bubble or card it draws.
    for (const el of document.querySelectorAll('#main .body > div > *')) el.dataset.kept = '1';
    window.__push({ kind: 'user_message', text: 'message 501' });
  });
  await page.getByText('message 501', { exact: true }).waitFor();
  const blocks = await page.evaluate(() => {
    const all = [...document.querySelectorAll('#main .body > div > *')];
    return { total: all.length, kept: all.filter((el) => el.dataset.kept).length };
  });
  check(blocks.kept >= blocks.total - 2 && blocks.kept > 100, `unchanged blocks are the same elements: ${JSON.stringify(blocks)}`);
  reads = await conversationCalls(page);
  check(reads.at(-1).sinceSeq === heldSeq && reads.at(-1).limit === undefined, `a poll reads past the held sequence: ${JSON.stringify(reads.at(-1))}`);

  // Earlier messages load above the view without moving it.
  // The button is at the top, so that is where the view is when it is pressed.
  await page.evaluate(() => { document.querySelector('#main').scrollTop = 0; });
  const anchor = page.getByText('message 305', { exact: true });
  const before = (await anchor.boundingBox()).y;
  await page.getByText('Load earlier messages').click();
  await page.getByText('message 150', { exact: true }).waitFor({ state: 'attached' });
  reads = await conversationCalls(page);
  check(reads.at(-1).limit === 400 && reads.at(-1).sinceSeq === undefined, `the wider read asks for twice the page: ${JSON.stringify(reads.at(-1))}`);
  const after = (await anchor.boundingBox()).y;
  check(Math.abs(after - before) < 4, `the view stays on the message it showed: ${before} -> ${after}`);
  check(await page.getByText('message 500', { exact: true }).count() === 1, 'the newest messages are still there');
  check(await page.getByText('message 501', { exact: true }).count() === 1, 'so is the one that arrived by poll');
  await page.getByText('Load earlier messages').click();
  await page.getByText('message 1', { exact: true }).waitFor({ state: 'attached' });
  check(await page.getByText('Load earlier messages').count() === 0, 'nothing more is offered at the first message');
  await page.context().close();

  // ── state kept per turn stays on its turn when earlier messages arrive ────
  const keyed = await open('http://hub.test/m?agent=s1', () => {
    window.__fleet = [{ ...window.__row('s1'), pendingQuestions: [{ question: 'Go on?', options: [{ label: 'Yes' }] }] }];
    for (let i = 1; i <= 500; i++) {
      // A tool call with no id: its card can only be keyed by its turn.
      if (i === 450) window.__push({ kind: 'tool_use', name: 'Bash', input: { command: 'ls /keyed' } });
      else if (i % 2) window.__push({ kind: 'user_message', text: `message ${i}` });
      else window.__say(`message ${i}`);
    }
  });
  await keyed.getByText('message 500', { exact: true }).waitFor();
  await keyed.locator('#main [data-work]').first().click();
  // Declining records a trace after the turn that is last now.
  await keyed.locator('[data-decline]').first().click();
  await keyed.locator('#main .trace').first().waitFor();
  const placed = () => keyed.evaluate(() => {
    const blocks = [...document.querySelectorAll('#main .body > div')];
    const at = blocks.findIndex((b) => b.querySelector('.trace'));
    const open = [...document.querySelectorAll('#main [data-work] .chev.open')].map((c) => {
      const wrap = c.closest('.body > div');
      return wrap.previousElementSibling ? wrap.previousElementSibling.textContent.trim() : '';
    });
    return { before: at > 0 ? blocks[at - 1].textContent.trim() : null, open };
  });
  const held = await placed();
  check(held.before === 'message 500', `the trace follows the last turn: ${JSON.stringify(held)}`);
  check(held.open.length === 1 && held.open[0] === 'message 449', `the opened card follows message 449: ${JSON.stringify(held)}`);
  // The agent streams on into the last message before earlier ones are
  // read: `seq` advances by the fragments folded in, the items do not.
  await keyed.evaluate(() => { for (const bit of [' and', ' more']) window.__push({ kind: 'assistant_text', text: bit }); });
  await keyed.getByText('message 500 and more', { exact: true }).waitFor();
  await keyed.evaluate(() => { document.querySelector('#main').scrollTop = 0; });
  await keyed.getByText('Load earlier messages').click();
  await keyed.getByText('message 150', { exact: true }).waitFor({ state: 'attached' });
  const moved = await placed();
  check(moved.before === 'message 500 and more', `the trace stays after its turn once earlier messages are in: ${JSON.stringify(moved)}`);
  check(moved.open.length === 1 && moved.open[0] === 'message 449', `the opened card stays open on its turn: ${JSON.stringify(moved)}`);
  // The log is rebuilt and refills past the seq held, with an id-less card
  // where the opened one's id was: the page reads it whole, and the card
  // there is another turn's, so it is not drawn open.
  await keyed.evaluate(() => {
    const was = window.__log.find((e) => e.item.kind === 'tool_use').id;
    const upTo = window.__seq + 5;
    window.__rebuild();
    while (window.__seq < upTo) {
      if (window.__seq + 1 === was) window.__push({ kind: 'tool_use', name: 'Bash', input: { command: 'ls /rebuilt' } });
      else window.__push({ kind: 'user_message', text: `rebuilt ${window.__seq + 1}` });
    }
  });
  await keyed.getByText('message 500 and more', { exact: true }).waitFor({ state: 'detached', timeout: 5000 }).catch(() => {});
  check(await keyed.getByText('message 500 and more', { exact: true }).count() === 0, 'a rebuilt log is read again whole, even at a higher seq');
  const rebuilt = await keyed.evaluate(() => ({
    open: document.querySelectorAll('#main [data-work] .chev.open').length,
    cards: document.querySelectorAll('#main [data-work]').length,
  }));
  check(rebuilt.cards >= 1 && rebuilt.open === 0, `a card in the rebuilt log does not inherit an old one's state: ${JSON.stringify(rebuilt)}`);
  await keyed.context().close();

  // ── a failed wider read gives the control back; a tap during a poll waits ─
  const flaky = await open('http://hub.test/m?agent=s1', () => {
    window.__fleet = [window.__row('s1')];
    for (let i = 1; i <= 500; i++) window.__push({ kind: i % 2 ? 'user_message' : 'assistant_text', text: `message ${i}` });
  });
  await flaky.getByText('message 500', { exact: true }).waitFor();
  await flaky.evaluate(() => { window.__convHook = async (p) => { if (p.limit === 400) { window.__convHook = null; throw new Error('read refused'); } }; });
  await flaky.locator('[data-older]', { hasText: 'Load earlier messages' }).click();
  await flaky.locator('[data-older]', { hasText: 'Load earlier messages' }).waitFor({ timeout: 3000 }).catch(() => {});
  check(await flaky.locator('[data-older]', { hasText: 'Load earlier messages' }).count() === 1, 'a failed wider read draws the control again');
  check((await flaky.locator('#toast').textContent()).includes('read refused'), 'and says why');
  check(await flaky.locator('[data-older]', { hasText: 'Loading…' }).count() === 0, 'and it does not stay on Loading…');
  // Hold the next poll, tap while it is out, then let it finish.
  await flaky.evaluate(() => {
    window.__polls = 0;
    window.__convHook = (p) => {
      if (p.sinceSeq === undefined) return undefined;
      window.__polls++;
      return new Promise((release) => { window.__releasePoll = release; });
    };
  });
  await flaky.waitForFunction(() => window.__polls > 0);
  await flaky.locator('[data-older]', { hasText: 'Load earlier messages' }).click();
  check(await flaky.locator('[data-older]', { hasText: 'Loading…' }).count() === 1, 'a tap during a poll shows it is waiting');
  await flaky.evaluate(() => { window.__convHook = null; window.__releasePoll(); });
  await flaky.getByText('message 150', { exact: true }).waitFor({ state: 'attached', timeout: 5000 }).catch(() => {});
  const wide = (await conversationCalls(flaky)).filter((p) => p.limit === 400);
  check(wide.length === 2, `the tap is served once the poll is back: ${JSON.stringify(wide)}`);
  check(await flaky.getByText('message 150', { exact: true }).count() === 1, 'and the earlier messages are drawn');
  await flaky.context().close();

  // ── a dispatch opens its chat before the fleet is read again ──────────────
  const spawn = await open('http://hub.test/m', () => { window.__fleet = [window.__row('s1')]; });
  await spawn.locator('[data-tab="new"]').click();
  await spawn.locator('#spawnGo').waitFor();
  await spawn.evaluate(() => { window.__snapshotsGate = new Promise((release) => { window.__releaseSnapshots = release; }); });
  await spawn.locator('#spawnGo').click();
  // The fleet re-read is held back: the chat must already be open.
  await spawn.locator('#composer.show').waitFor({ timeout: 3000 }).catch(() => {});
  const early = await spawn.evaluate(() => ({
    composer: document.querySelector('#composer')?.classList.contains('show'),
    reads: window.__calls.filter((c) => c.method === 'sessions.conversation' && c.params.sessionId === 'new-1').length,
  }));
  check(early.composer === true, 'the new chat is open while the fleet read is still out');
  await spawn.evaluate(() => window.__releaseSnapshots());
  await spawn.waitForFunction(() => window.__calls.some((c) => c.method === 'sessions.conversation' && c.params.sessionId === 'new-1'));
  check(await spawn.evaluate(() => document.querySelector('#composer')?.classList.contains('show')), 'and stays open once the fleet lists the session');
  await spawn.context().close();

  // ── a message to a chat whose agent has ended ─────────────────────────────
  const ended = await open('http://hub.test/m', () => {
    window.__fleet = [{ ...window.__row('s1'), provider: 'pi', status: 'ended' }];
    window.__says = {
      'sessionOpen.get': () => ({ version: 1, open: {}, chatsProblem: 'the disk is full' }),
      'sessions.sendMessage': () => { throw Object.assign(new Error('it has ended'), { code: 'ended' }); },
      'launch.spawn': () => { throw new Error('no pi here'); },
    };
  });
  const problem = ended.locator('[data-chats]');
  await problem.getByText('the disk is full').waitFor();
  await problem.locator('button').click();
  check(await problem.count() === 0, 'the saved chats notice is told once');
  await ended.goto('http://hub.test/m?agent=s1');
  const box = ended.locator('#msg');
  await box.fill('go on');
  await ended.locator('#send').click();
  await ended.locator('#toast').getByText('no pi here').waitFor();
  check(await box.inputValue() === 'go on', 'what could not be sent stays in the box');
  await ended.evaluate(() => { window.__says['launch.spawn'] = () => ({ sessionId: 's1', messageQueued: true }); });
  await ended.locator('#send').click();
  await ended.waitForFunction(() => document.querySelector('#msg').value === '');
  const asked = await ended.evaluate(() => window.__calls.filter((c) => /sendMessage|spawn/.test(c.method)).map((c) => c.params));
  check(asked[0].resumePaused === true, `a paused chat is asked to go on: ${JSON.stringify(asked)}`);
  const resume = asked.at(-1);
  check(resume.resumeSessionId === 's1' && resume.message === 'go on' && resume.provider === 'pi', `an ended one is resumed with the message: ${JSON.stringify(resume)}`);
  await ended.context().close();
} catch (err) {
  failures.push(`test crashed: ${err.stack || err}`);
} finally {
  await browser.close();
}

if (failures.length) { console.error('test-mobile-chat FAILED:\n  ' + failures.join('\n  ')); process.exit(1); }
console.log('test-mobile-chat: ok');
