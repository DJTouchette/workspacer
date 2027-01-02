#!/usr/bin/env node
// /remote's chat transcript (services/hub-rs/assets/web/remote.html) in a real
// browser, against a scripted bus: only the newest page of bubbles is drawn,
// earlier ones come on demand without moving the view, a poll leaves unchanged
// bubbles alone, and message text stays text.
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
catch { console.log('test-remote-chat: playwright is not installed; skipped'); process.exit(0); }

const PAGE = fs.readFileSync(path.join(ROOT, 'services/hub-rs/assets/web/remote.html'), 'utf8');
const failures = [];
const check = (ok, what) => { if (!ok) failures.push(what); };

// Runs in the page before its own script: a WebSocket that answers bus calls.
function fakeBus() {
  window.__calls = [];
  window.__messages = [];
  for (let i = 1; i <= 500; i++) window.__messages.push({ role: i % 2 ? 'user' : 'assistant', content: `message ${i}` });
  // Message text is data: markup in it must reach the screen as text.
  window.__messages[497] = { role: 'user', content: '<img src=x onerror="window.__xss=1"> message 498' };
  // What Workspacer says itself must not pass for the agent's reply.
  window.__messages[495] = { role: 'assistant', content: [{ type: 'text', text: 'message 496', notice: true }] };
  // A second agent, with a transcript of its own, for the cases that move
  // between chats.
  window.__other = [];
  for (let i = 1; i <= 1000; i++) window.__other.push({ role: i % 2 ? 'user' : 'assistant', content: `other ${i}` });
  window.__sessions = [{ sessionId: 's1', cwd: '/w', state: 'thinking', model: 'm' }];
  window.__hold = null;   // (params) => a promise a transcript read waits on, if set
  window.__bus = async (method, params) => {
    if (method === 'sessions.snapshots') return window.__sessions;
    if (window.__says && window.__says[method]) return window.__says[method](params);
    if (method === 'sessions.transcript') {
      const held = window.__hold && window.__hold(params);
      if (held) await held;
      if (window.__failTranscript) { window.__failTranscript = false; throw new Error('read refused'); }
      return { messages: (params.sessionId === 's2' ? window.__other : window.__messages).slice() };
    }
    return {};
  };
  class FakeSocket {
    static CONNECTING = 0; static OPEN = 1; static CLOSING = 2; static CLOSED = 3;
    constructor() {
      this.readyState = 0;
      setTimeout(() => { this.readyState = 1; this.onopen && this.onopen(); }, 0);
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
async function open(setup) {
  const context = await browser.newContext({ viewport: { width: 390, height: 700 }, serviceWorkers: 'block' });
  const page = await context.newPage();
  await page.route('**/*', (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === '/remote') return route.fulfill({ contentType: 'text/html', body: PAGE });
    if (pathname === '/auth/pair') return route.fulfill({ contentType: 'application/json', body: '{"paired":true}' });
    return route.fulfill({ status: 404, body: '' });
  });
  await page.addInitScript(fakeBus);
  if (setup) await page.addInitScript(setup);
  await page.goto('http://hub.test/remote');
  return page;
}
const shownIn = (page) => page.locator('#msgs > [data-block].msg').count();
const toastSays = (page, text) => page.evaluate((text) => {
  const el = document.querySelector('#toast');
  return !!el && el.classList.contains('show') && el.textContent.includes(text);
}, text);
try {
  const page = await open();
  await page.locator('.card').first().click();
  await page.getByText('message 500', { exact: true }).waitFor();

  const drawn = () => shownIn(page);
  check(await drawn() === 200, `only the newest page is drawn: ${await drawn()}`);
  check(await page.getByText('message 300', { exact: true }).count() === 0, 'nothing older than the page is drawn');
  check(await page.locator('#msgs img').count() === 0, 'markup in a message is not parsed');
  check(await page.evaluate(() => window.__xss) === undefined, 'markup in a message does not run');
  check(await page.getByText('<img src=x onerror="window.__xss=1"> message 498').count() === 1, 'the markup is shown as text');
  check(await page.locator('#msgs .notice').allTextContents().then((all) => all.join()) === 'message 496', 'a notice, and only that, is drawn as one');

  // A poll that adds messages while the reader is scrolled up appends them:
  // the window keeps its start, so no bubble already drawn is re-parsed or
  // moved under the reader.
  await page.evaluate(() => window.scrollTo({ top: 400 }));
  const reading = page.getByText('message 320', { exact: true });
  const readingAt = (await reading.boundingBox()).y;
  await page.evaluate(() => {
    for (const el of document.querySelectorAll('#msgs > [data-block]')) el.firstChild.__kept = true;
    window.__messages.push({ role: 'assistant', content: 'message 501' });
    window.__messages.push({ role: 'user', content: 'message 502' });
  });
  await page.getByText('message 502', { exact: true }).waitFor();
  check(await drawn() === 202, `new messages are appended to the page: ${await drawn()}`);
  const slid = await page.evaluate(() => {
    const all = [...document.querySelectorAll('#msgs > [data-block]')];
    return { total: all.length, kept: all.filter((el) => el.firstChild.__kept).length };
  });
  check(slid.kept === slid.total - 2, `every bubble already drawn keeps its element: ${JSON.stringify(slid)}`);
  check(Math.abs((await reading.boundingBox()).y - readingAt) < 4, 'and the message being read does not move');
  check(await page.getByText('message 301', { exact: true }).count() === 1, 'the window still starts where it did');

  // A "Show earlier" whose read fails changes nothing: the next poll neither
  // draws a page above the reader nor jumps to the bottom.
  await page.evaluate(() => window.scrollTo({ top: 400 }));
  const stillAt = (await reading.boundingBox()).y;
  const offer = await page.locator('[data-earlier]').textContent();
  // Pressed in place: a Playwright click would first scroll it into view.
  await page.evaluate(() => { window.__failTranscript = true; document.querySelector('[data-earlier]').click(); });
  await page.locator('#toast').getByText('Could not load earlier messages').waitFor({ timeout: 3000 }).catch(() => {});
  await page.evaluate(() => window.__messages.push({ role: 'assistant', content: 'message 502b' }));
  await page.getByText('message 502b', { exact: true }).waitFor();
  check(await page.getByText('message 300', { exact: true }).count() === 0, 'the failed read added no page');
  check(await page.locator('[data-earlier]').textContent() === offer, `the same earlier blocks are offered: ${offer}`);
  const nowAt = (await reading.boundingBox()).y; check(Math.abs(nowAt - stillAt) < 4, `and the view stayed on the message being read: ${stillAt} -> ${nowAt} scrollY=${await page.evaluate(() => window.scrollY)}`);

  // Earlier bubbles load above the view without moving it.
  await page.evaluate(() => window.scrollTo({ top: 0 }));
  const anchor = page.getByText('message 310', { exact: true });
  const before = (await anchor.boundingBox()).y;
  await page.locator('[data-earlier]').click();
  await page.getByText('message 150', { exact: true }).waitFor({ state: 'attached' });
  check(await drawn() === 403, `a second page is drawn: ${await drawn()}`);
  const after = (await anchor.boundingBox()).y;
  check(Math.abs(after - before) < 4, `the view stays on the message it showed: ${before} -> ${after}`);
  await page.locator('[data-earlier]').click();
  await page.getByText('message 1', { exact: true }).waitFor({ state: 'attached' });
  check(await page.locator('[data-earlier]').count() === 0, 'nothing more is offered at the first message');
  check(await drawn() === 503, `the whole transcript is drawn once asked for: ${await drawn()}`);

  // With everything drawn nothing shifts: a new message appends one element
  // and every other bubble keeps its own.
  await page.evaluate(() => {
    // Mark each bubble's own content node: re-parsing a bubble replaces it.
    for (const el of document.querySelectorAll('#msgs > [data-block]')) el.firstChild.__kept = true;
    window.__messages.push({ role: 'assistant', content: 'message 503' });
  });
  await page.getByText('message 503', { exact: true }).waitFor();
  const kept = await page.evaluate(() => {
    const all = [...document.querySelectorAll('#msgs > [data-block]')];
    return { total: all.length, kept: all.filter((el) => el.firstChild.__kept).length };
  });
  check(kept.total === 504 && kept.kept === 503, `an appended message adds one element: ${JSON.stringify(kept)}`);

  // Coming back down to the newest after reading earlier ones keeps what
  // was asked for: a new block appends to it.
  await page.evaluate(() => {
    window.scrollTo({ top: document.body.scrollHeight });
    window.__messages.push({ role: 'user', content: 'message 504' });
  });
  await page.getByText('message 504', { exact: true }).waitFor();
  await page.waitForTimeout(300);
  check(await drawn() === 505, `returning to the bottom keeps the pages asked for: ${await drawn()}`);

  // A reader following the newest messages gets the window back to one page
  // once it has grown by new blocks two pages past its start, in one step.
  await page.evaluate(() => {
    for (let i = 505; i <= 760; i++) window.__messages.push({ role: i % 2 ? 'user' : 'assistant', content: `message ${i}` });
    window.scrollTo({ top: document.body.scrollHeight });
  });
  await page.getByText('message 760', { exact: true }).waitFor();
  await page.waitForFunction(() => document.querySelectorAll('#msgs > [data-block].msg').length <= 200, null, { timeout: 3000 }).catch(() => {});
  check(await drawn() === 200, `a following reader's window is trimmed to a page: ${await drawn()}`);
  check(await page.locator('[data-earlier]').count() === 1, 'with the rest offered again');
  await page.context().close();

  // ── a "Show earlier" read that returns in another chat changes nothing there
  const moved = await open(() => {
    window.__sessions.push({ sessionId: 's2', cwd: '/x', state: 'thinking', model: 'm' });
  });
  await moved.locator('.card').first().click();
  await moved.getByText('message 500', { exact: true }).waitFor();
  const firstChat = await moved.evaluate(() => document.querySelector('[data-earlier]') ? 's1' : '');
  check(firstChat === 's1', 'the first card opens the chat with earlier blocks');
  // Hold the tap's read and the other chat's first read, then let them land
  // in that order.
  await moved.evaluate(() => {
    window.__releases = {};
    window.__hold = (p) => new Promise((release) => { window.__releases[p.sessionId] = release; });
    document.querySelector('[data-earlier]').click();
  });
  await moved.waitForFunction(() => window.__releases.s1);
  await moved.evaluate(() => document.querySelector('#back').click());
  await moved.locator('.card', { hasText: '/x' }).first().click();
  await moved.waitForFunction(() => window.__releases.s2);
  await moved.evaluate(() => { window.__hold = null; window.__releases.s1(); });
  await moved.waitForTimeout(200);
  await moved.evaluate(() => window.__releases.s2());
  await moved.getByText('other 1000', { exact: true }).waitFor();
  await moved.waitForTimeout(200);
  check(await shownIn(moved) === 200, `the other chat opens on its own newest page: ${await shownIn(moved)}`);
  check(!(await toastSays(moved, 'Could not load earlier')), 'and no failure is reported there');
  await moved.context().close();

  // ── a tap whose read fails after a poll drew the earlier page ────────────
  const raced = await open();
  await raced.locator('.card').first().click();
  await raced.getByText('message 500', { exact: true }).waitFor();
  await raced.evaluate(() => window.scrollTo({ top: 0 }));
  await raced.evaluate(() => {
    // The tap's read is held, then refused; the next (a poll) goes through.
    window.__hold = () => {
      window.__hold = null;
      return new Promise((_, refuse) => { window.__refuse = () => refuse(new Error('read refused')); });
    };
    document.querySelector('[data-earlier]').click();
  });
  await raced.getByText('message 150', { exact: true }).waitFor({ state: 'attached', timeout: 6000 });
  await raced.evaluate(() => window.__refuse());
  await raced.waitForTimeout(300);
  check(!(await toastSays(raced, 'Could not load earlier')), 'a page a poll already drew is not reported as failed');
  check(await raced.getByText('message 150', { exact: true }).count() === 1, 'and it stays drawn');
  await raced.context().close();

  // ── a message to a chat whose agent has ended ─────────────────────────────
  const ended = await open(() => {
    window.__sessions[0] = { sessionId: 's1', cwd: '/w', provider: 'pi', mode: 'stopped' };
    window.__says = {
      'sessionOpen.get': () => ({ version: 1, open: {}, chatsProblem: 'the disk is full' }),
      'sessions.sendMessage': () => { throw Object.assign(new Error('it has ended'), { code: 'ended' }); },
      'launch.spawn': () => { throw new Error('no pi here'); },
    };
  });
  await ended.getByText('There is a problem with your saved chats. the disk is full').waitFor();
  await ended.locator('.card').first().click();
  await ended.locator('#chatInput').fill('go on');
  await ended.locator('#chatSend').click();
  await ended.locator('#toast').getByText('no pi here').waitFor();
  check(await ended.locator('#chatInput').inputValue() === 'go on', 'what could not be sent is back in its box');
  await ended.evaluate(() => { window.__says['launch.spawn'] = () => ({ sessionId: 's1', messageQueued: true }); });
  await ended.locator('#chatSend').click();
  await ended.locator('#toast').getByText('Sent').waitFor();
  const asked = await ended.evaluate(() => window.__calls.filter((c) => /sendMessage|spawn/.test(c.method)).map((c) => c.params));
  check(asked.length === 4 && asked[0].resumePaused === true, `a paused chat is asked to go on: ${JSON.stringify(asked)}`);
  const resume = asked.at(-1);
  check(resume.resumeSessionId === 's1' && resume.message === 'go on' && resume.provider === 'pi', `an ended one is resumed with the message: ${JSON.stringify(resume)}`);
  check(await ended.locator('#chatInput').inputValue() === '', 'and the box is empty');
  // Refused once another screen is up: it waits in its own chat.
  await ended.evaluate(() => { window.__says['sessions.sendMessage'] = () => new Promise((_, no) => { window.__no = () => no(new Error('refused')); }); });
  await ended.locator('#chatInput').fill('later');
  await ended.locator('#chatSend').click();
  await ended.evaluate(() => { document.querySelector('#back').click(); window.__no(); });
  await ended.locator('#toast').getByText('refused').waitFor();
  await ended.locator('.card').first().click();
  check(await ended.locator('#chatInput').inputValue() === 'later', 'a message refused after leaving its chat is there again');
  // So do two that are refused there, in the order they were sent.
  await ended.evaluate(() => {
    const no = [];
    window.__no = () => no.forEach((refuse) => refuse(new Error('both refused')));
    window.__says['sessions.sendMessage'] = () => new Promise((_, refuse) => no.push(refuse));
  });
  for (const text of ['one', 'two']) {
    await ended.locator('#chatInput').fill(text);
    await ended.locator('#chatSend').click();
  }
  await ended.evaluate(() => { document.querySelector('#back').click(); window.__no(); });
  await ended.locator('#toast').getByText('both refused').waitFor();
  await ended.locator('.card').first().click();
  check(await ended.locator('#chatInput').inputValue() === 'one two', 'both messages refused after leaving their chat are there again');
  await ended.context().close();
} catch (err) {
  failures.push(`test crashed: ${err.stack || err}`);
} finally {
  await browser.close();
}

if (failures.length) { console.error('test-remote-chat FAILED:\n  ' + failures.join('\n  ')); process.exit(1); }
console.log('test-remote-chat: ok');
