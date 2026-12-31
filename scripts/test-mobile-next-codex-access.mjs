#!/usr/bin/env node
// Codex's access levels in a phone-sized browser, on /m-next and the older
// /m page, against a scripted hub:
//   - a new Codex agent is offered Read only and Own folder only when its hub
//     lists them, and starts with the one chosen
//   - a running session shows its level, moves to another, and keeps showing
//     the old one when an older engine refuses
//   - a handoff never widens: to Codex at or below the source, to another
//     agent asking
//   - a job says what its agent may do
//
//   node scripts/test-mobile-next-codex-access.mjs [folder for screenshots]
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
const SHOTS = process.argv[2] || '';
if (SHOTS) fs.mkdirSync(SHOTS, { recursive: true });
let chromium;
try { ({ chromium } = createRequire(import.meta.url)('playwright')); }
catch { console.log('test-mobile-next-codex-access: playwright is not installed; skipped'); process.exit(0); }

const failures = [];
let checks = 0;
const check = (what, ok, detail = '') => { checks++; if (!ok) failures.push(what + (detail === '' ? '' : ': ' + detail)); };

function fakeBus({ old }) {
  const w = window, now = Date.now();
  const row = (id, mode, over = {}) => ({ sessionId: id, cwd: '/w/app', label: id, provider: 'codex', transport: 'stream', status: 'active', mode: 'input',
    ambientState: 'idle', lastActivity: now - 60000, subagents: [], settings: { model: 'gpt-5.5', permissionMode: mode }, ...over });
  const rows = [row('asks', 'ask'), row('folder', 'workspace'), row('reader', 'ask', { observedPermissionMode: 'read-only' }), row('newer', 'network'),
    row('free', 'yolo'), row('claude', 'bypassPermissions', { provider: 'claude' }), row('ended', 'workspace', { status: 'ended', mode: 'stopped', ambientState: 'stopped' })];
  const job = (id, mode) => ({ id, name: id, enabled: true, trigger: { kind: 'daily', at: '02:00' }, action: { kind: 'spawn', spawn: { cwd: '/w/app', provider: 'codex', permissionMode: mode, prompt: 'Look for flaky tests' } }, access: { mode, source: 'job' }, createdAt: 1, updatedAt: 1 });
  w.__calls = [];
  const answer = (method, p) => {
    switch (method) {
      case 'sessions.snapshots': return location.pathname.endsWith('mobile.html') ? rows : { rows, same: [], hashes: {} };
      case 'sessions.conversation': return { seq: 2, first_seq: 1, window_first_seq: 1, items: [{ seq: 1, kind: 'user_message', text: 'Find the flaky test', timestamp: new Date(now - 90000).toISOString() }, { seq: 2, kind: 'assistant_text', message_id: 'x', text: 'It is the retry one.', timestamp: new Date(now - 60000).toISOString() }] };
      case 'sessionArchive.get': return { version: 1, archived: {} };
      case 'sessionOpen.get': return { version: 1, open: Object.fromEntries(rows.map((r) => [r.sessionId, now])), ended: { ended: now } };
      case 'sessionTriage.get': return { version: 1, pinned: {}, later: {}, done: {}, resurfaced: {} };
      case 'config.get': return { agents: { defaultProvider: 'codex' }, directories: { recent: ['/w/app'] }, projects: {} };
      case 'sessions.setPermissionMode': {
        if (old && !['ask', 'yolo'].includes(p.mode)) throw new Error(`unknown managed permission mode "${p.mode}", expected 'ask' or 'yolo'`);
        const s = rows.find((r) => r.sessionId === p.sessionId);
        s.livePermissionMode = s.observedPermissionMode = p.mode;
        setTimeout(() => w.__socket.frame({ op: 'event', event: { type: 'sessions.snapshot', data: { ...s } } }), 0);
        return { ok: true, mode: p.mode };
      }
      case 'launch.providers': return [{ provider: 'claude', found: true }, { provider: 'codex', found: true, ...(old ? {} : { codexAccess: ['read-only', 'workspace', 'ask', 'yolo'] }) }];
      case 'launch.models': return p.provider === 'codex' ? [{ id: 'gpt-5.5', label: 'GPT-5.5' }] : { aliases: [], seen: [] };
      case 'launch.handoffAgentBrief': case 'launch.handoffSummaryBrief': case 'launch.handoffBrief': return { ok: true, path: '/tmp/brief.md' };
      case 'launch.spawn': return { sessionId: 'asks', messageQueued: true };
      case 'fs.listDir': return { path: p.path, dirs: [] };
      case 'jobs.list': return { jobs: [job('Nightly look', 'read-only'), job('Nightly fix', 'workspace'), job('From a newer release', 'network')] };
      case 'jobs.history': return { runs: [] };
      case 'federation.peers': case 'nodes.list': case 'library.list': case 'sessions.recent': return [];
      default: return {};
    }
  };
  w.WebSocket = class {
    static CONNECTING = 0; static OPEN = 1; static CLOSED = 3;
    constructor() { this.readyState = 0; setTimeout(() => { w.__socket = this; this.readyState = 1; this.onopen?.(); this.frame({ op: 'hello', scope: 'operator', methods: ['*'], spawnFullAccess: true }); }, 0); }
    frame(f) { if (this.readyState === 1) this.onmessage?.({ data: JSON.stringify(f) }); }
    send(text) {
      const f = JSON.parse(text);
      if (f.op === 'subscribe') this.frame({ op: 'subscribed', topics: f.topics });
      if (f.op !== 'call') return;
      w.__calls.push({ method: f.method, params: f.params });
      setTimeout(() => {
        try { this.frame({ op: 'result', id: f.id, result: answer(f.method, f.params || {}) }); }
        catch (e) { this.frame({ op: 'error', id: f.id, error: e.message }); }
      }, 0);
    }
    close() { this.readyState = 3; }
  };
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
const base = `http://127.0.0.1:${server.address().port}/`;
const browser = await chromium.launch({ args: ['--no-sandbox'] });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function phone(old) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true, serviceWorkers: 'block' });
  const page = await context.newPage();
  page.setDefaultTimeout(6000);
  page.on('pageerror', (e) => failures.push('page error: ' + e.message));
  await page.addInitScript(fakeBus, { old });
  return {
    page,
    open: async (at, ready) => { await page.goto('about:blank'); await page.goto(base + at); await page.waitForSelector(ready); await sleep(300); },
    tap: async (sel) => { await page.locator(sel).first().tap(); await sleep(250); },
    text: (sel) => page.evaluate((q) => (document.querySelector(q) || { innerText: '' }).innerText.replace(/\s+/g, ' '), sel),
    last: (method) => page.evaluate((m) => window.__calls.filter((c) => c.method === m).at(-1)?.params, method),
    shot: async (name) => { if (SHOTS) { await sleep(350); await page.screenshot({ path: path.join(SHOTS, name + '.png') }); } },
  };
}
/** One step that is reported, not thrown: a page that fails it (or an older
 *  one, for its screenshots) still gets through the rest. */
const step = async (what, fn) => { try { await fn(); } catch (e) { check(what, false, e.message.split('\n')[0]); } };
const BOTH = /Read only.*Own folder only.*Ask to approve.*Full access/;

for (const old of [false, true]) {
  const it = await phone(old), { page } = it, on = old ? 'older hub: ' : '', n = old ? '-older-hub' : '';
  const info = async (id) => { await it.open('m-next/#/s/' + id, '[data-island]'); await it.tap('[data-island]'); await page.waitForSelector('.islandx [data-access]'); };

  await step(on + 'new agent', async () => {
    await it.open('m-next/#/new?cwd=/w/app', '[data-access]');
    await it.tap('[data-agent="codex"]');
    await it.tap('[data-access]');
    const sheet = await it.text('.sheet');
    check(on + 'a new Codex agent’s levels', BOTH.test(sheet) === !old && /Ask to approve.*Full access/.test(sheet), sheet);
    await it.shot('new-agent-access' + n);
    if (old) return;
    await it.tap('.sheet [data-i="1"]');
    check('the chosen level is shown', /Own folder only/.test(await it.text('[data-access]')));
    await it.shot('new-agent-chosen');
    await it.tap('[data-start]');
    const sent = await it.last('launch.spawn');
    check('and is what the agent starts with', sent.permissionMode === 'workspace' && sent.skipPermissions === false, JSON.stringify(sent));
  });
  await step(on + 'running session', async () => {
    await info('folder');
    check(on + 'a running session’s level', /Own folder only/.test(await it.text('.islandx [data-access]')), await it.text('.islandx [data-access]'));
    await it.shot('running-session' + n);
    await it.tap('.islandx [data-access]');
    check(on + 'it is offered all four', BOTH.test(await it.text('.sheet')));
    await it.shot('running-session-access' + n);
    await it.tap('.sheet [data-i="0"]');
    check(on + 'a change is asked for by its wire name', (await it.last('sessions.setPermissionMode')).mode === 'read-only');
    await it.shot('running-session-changed' + n);
    if (old) check('a refusal is shown', /expected 'ask' or 'yolo'/.test(await page.evaluate(() => document.body.innerText)));
    await it.tap('[data-island]'); await page.waitForSelector('.islandx [data-access]');
    check(on + (old ? 'and the level stays' : 'the new level is shown'), (old ? /Own folder only/ : /Read only/).test(await it.text('.islandx [data-access]')), await it.text('.islandx [data-access]'));
  });
  if (old) continue;
  await step('levels', async () => {
    for (const [id, label] of [['newer', 'Read only'], ['reader', 'Read only'], ['asks', 'Ask to approve']]) {
      await info(id);
      check(`${id} reads as ${label}`, (await it.text('.islandx [data-access]')).includes(label), await it.text('.islandx [data-access]'));
    }
  });
  await step('ended session', async () => {
    await it.open('m-next/#/s/ended', '[data-cards] .note');
    check('an ended one says what it resumes with', /Own folder only/.test(await it.text('[data-cards]')), await it.text('[data-cards]'));
  });
  await step('handoff', async () => {
    const options = () => page.evaluate(() => [...document.querySelectorAll('.sheet select[data-mode] option')].map((o) => o.value).join());
    for (const [id, target, want, first] of [
      ['folder', 'claude', 'default,plan', 'default'], ['folder', 'codex', 'read-only,workspace', 'workspace'], ['newer', 'codex', 'read-only', 'read-only'],
      ['asks', 'codex', 'ask', 'ask'], ['free', 'codex', 'ask,yolo', 'yolo'], ['claude', 'codex', 'ask,yolo', 'yolo']]) {
      await info(id); await it.tap('.islandx [data-handoff]'); await page.waitForSelector('.sheet select[data-mode]');
      await it.tap(`.sheet [data-target="${id !== 'claude' && target === 'codex' ? 'same' : 'other'}"]`);
      check(`${id} handed to ${target} offers`, await options() === want, await options());
      check(`${id} handed to ${target} starts at`, await page.inputValue('.sheet select[data-mode]') === first);
      if (id === 'folder') { await page.locator('.sheet select[data-mode]').scrollIntoViewIfNeeded(); await it.shot('handoff-to-' + target); }
      if (id === 'claude') continue;
      await it.tap('.sheet [data-go]'); await sleep(200);
      const sent = await it.last('launch.spawn');
      check(`${id} handed to ${target} is sent as`, sent.provider === target && sent.permissionMode === first && sent.skipPermissions === (first === 'yolo'), JSON.stringify(sent));
    }
  });
  await step('jobs', async () => {
    await it.open('m-next/#/jobs', '[data-toggle-job]');
    for (const i of [0, 1, 2]) await page.locator('[data-toggle-job]').nth(i).tap();
    await sleep(300);
    const text = await it.text('[data-list]');
    check('a job says what its agent may do', /change nothing; will wait/.test(text) && /Never asks: changes files in its own folder/.test(text) && !/network”/.test(text), text);
    await it.shot('jobs');
  });
}
for (const old of [false, true]) {
  const it = await phone(old), { page } = it;
  await step('/m', async () => {
    await it.open('mobile.html?agent=folder', '[data-chip="perm"]');
    check('/m shows the level', /Own folder only/.test(await it.text('[data-chip="perm"]')), await it.text('[data-chip="perm"]'));
    await it.tap('[data-chip="perm"]');
    await it.shot('old-page-running' + (old ? '-older-hub' : ''));
    check('/m offers all four', BOTH.test(await page.evaluate(() => document.body.innerText.replace(/\s+/g, ' '))));
  });
  await step('/m new', async () => {
    await it.open('mobile.html', 'body');
    await it.tap('[data-tab="new"]');
    await it.tap('[data-prov="codex"]');
    const perms = await page.evaluate(() => [...document.querySelectorAll('[data-perm]')].map((b) => b.dataset.perm + (b.classList.contains('on') ? '*' : '')).join());
    check('/m offers a new agent what its hub lists', perms === (old ? 'ask*,yolo' : 'read-only,workspace,ask*,yolo'), perms);
    if (old) return;
    await it.tap('[data-perm="read-only"]');
    await page.locator('[data-perm="read-only"]').scrollIntoViewIfNeeded();
    await it.shot('old-page-new');
    await it.tap('#spawnGo');
    const sent = await it.last('launch.spawn');
    check('/m starts it with the one chosen', sent.permissionMode === 'read-only' && sent.skipPermissions === false, JSON.stringify(sent));
  });
}

await browser.close(); server.close();
if (failures.length) { console.error(`test-mobile-next-codex-access: ${failures.length} of ${checks} failed\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-codex-access: ${checks} checks`);
