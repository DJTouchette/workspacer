#!/usr/bin/env node
// /m-next in a phone-sized browser, once for each pairing: Read-only, Triage
// and Full control, each against a scripted hub that refuses what that
// pairing may not call (the scopes of hub-vocabulary.json). Whatever the page
// offers has to work, and nothing is asked for that would be refused.
//
//   node scripts/test-mobile-next-pairings.mjs [folder for screenshots]
//
// Needs Playwright with a Chromium it can launch; without one it says so and
// exits 0, so it is not part of `make` targets that run everywhere.
import fs from 'node:fs';
import http from 'node:http';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { sidebarOf } from './mobile-next-sidebar.mjs';
import { SCOPES } from './mobile-next-scopes.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const WEB = path.resolve(process.env.WKS_WEB_DIR || path.join(ROOT, 'services/hub-rs/assets/web'));
const SHOTS = process.argv[2] || '';
if (SHOTS) fs.mkdirSync(SHOTS, { recursive: true });
let chromium;
try { ({ chromium } = createRequire(import.meta.url)('playwright')); }
catch { console.log('test-mobile-next-pairings: playwright is not installed; skipped'); process.exit(0); }

const failures = [];
let checks = 0;
const check = (ok, what, detail = '') => { checks++; if (!ok) failures.push(what + (detail === '' ? '' : ': ' + detail)); };

function fakeBus({ source, scope, methods }) {
  const sidebarOf = new Function('return ' + source)();
  const now = Date.now(), w = window, iso = (ago) => new Date(now - ago * 1000).toISOString();
  const row = (id, label, over = {}) => ({ sessionId: id, cwd: '/w/app', label, provider: 'claude', transport: 'stream', status: 'active', mode: 'input',
    ambientState: 'idle', sparse: true, lastActivity: now - 60000, subagents: [], settings: { permissionMode: 'default' }, ...over });
  const stopped = { status: 'ended', mode: 'stopped', ambientState: 'stopped' };
  const rows = [
    row('live', 'Fix the uploader'),
    row('paused', 'Write the release notes', stopped),
    row('ended', 'Old review', stopped),
  ];
  const edit = (seq, id, file, over = {}) => [{ seq, kind: 'tool_use', id, name: 'Edit', input: { file_path: '/w/app/' + file, old_string: 'a', new_string: 'b' }, timestamp: iso(300 - seq) },
    ...(over.open ? [] : [{ seq: seq + 1, kind: 'tool_result', tool_use_id: id, content: 'ok', is_error: !!over.failed, timestamp: iso(299 - seq) }])];
  const talk = {
    live: [{ seq: 1, kind: 'user_message', text: 'Fix the retry and commit it', timestamp: iso(300) },
      ...edit(2, 't1', 'src/retry.js'), ...edit(4, 't2', 'src/refused.js', { failed: true }),
      { seq: 6, kind: 'tool_use', id: 't3', name: 'Bash', input: { command: 'sed -i s/3/5/ limits.toml && git commit -am retry' }, timestamp: iso(290) },
      { seq: 7, kind: 'tool_result', tool_use_id: 't3', content: 'ok', timestamp: iso(289) },
      { seq: 8, kind: 'assistant_text', message_id: 'm1', text: 'Fixed and committed.', timestamp: iso(288) }],
  };
  const patch = (p, l) => `diff --git a/${p} b/${p}\n--- a/${p}\n+++ b/${p}\n@@ -1 +1 @@\n-old\n+${l}\n`;
  const jobs = [
    { id: 'j1', name: 'Nightly tests', enabled: true, trigger: { kind: 'daily', at: '02:00' }, action: { kind: 'shell', shell: { command: 'make test' } }, createdAt: 1, updatedAt: 1, nextRunAt: now + 86400000, lastRun: { status: 'ok', startedAt: now - 7200000 } },
    { id: 'j2', name: 'Tidy branches', enabled: false, proposedBy: 'session:worker', trigger: { kind: 'manual' }, action: { kind: 'shell', shell: { command: 'git branch -d old' } }, createdAt: 1, updatedAt: 1 },
  ];
  w.__calls = []; w.__refused = []; w.__hold = ''; w.__release = null; w.__rows = rows;
  const may = (m) => methods.includes('*') || methods.includes(m);
  const answer = (method, p) => {
    switch (method) {
      case 'sessions.snapshots': return { rows, same: [], hashes: {} };
      case 'sessions.conversation': {
        const all = talk[p.sessionId] || [{ seq: 1, kind: 'user_message', text: 'Go', timestamp: iso(4000) }, { seq: 2, kind: 'assistant_text', message_id: 'x', text: 'Done so far.', timestamp: iso(3990) }];
        return { seq: all.at(-1).seq, first_seq: 1, window_first_seq: 1, items: p.sinceSeq ? all.filter((i) => i.seq > p.sinceSeq) : all };
      }
      case 'sidebar.get': return sidebarOf(rows);
      case 'sessionTriage.get': return { version: 1, pinned: {}, later: {}, done: {}, resurfaced: {} };
      case 'sessionArchive.get': return { version: 1, archived: {} };
      case 'sessionOpen.get': return { version: 1, open: { live: now, paused: now, ended: now }, ended: { ended: now } };
      case 'sessions.sendMessage': {
        const s = rows.find((r) => r.sessionId === p.sessionId);
        if (s.status === 'ended') {
          if (!p.resumePaused || s.sessionId === 'ended') throw Object.assign(new Error('session has ended and cannot accept chat input'), { code: 'ended' });
          Object.assign(s, { status: 'active', mode: 'input', ambientState: 'idle' });
          return { ok: true, resumed: true };
        }
        return { ok: true };
      }
      case 'sessions.checkpoints': return p.sessionId === 'live' ? { sessionId: 'live', enabled: true, available: true, working: false, turns: [
        { turn: 1, startedAt: now - 300000, anchorAt: now - 288000, files: 2, insertions: 2, deletions: 2, headMoved: true, complete: true }] } : { sessionId: p.sessionId, enabled: true, available: true, turns: [] };
      case 'sessions.turnDiff': return { sessionId: 'live', turn: 1, headMoved: true, truncated: false, patch: patch('limits.toml', 'five') + patch('src/retry.js', 'retry'),
        files: [{ path: 'limits.toml', status: 'modified', insertions: 1, deletions: 1 }, { path: 'src/retry.js', status: 'modified', insertions: 1, deletions: 1 }] };
      case 'git.status': return { branch: 'fix/retry', root: '/w/app', files: [] };
      case 'git.branchChanges': return { root: '/w/app', branch: 'fix/retry', head: 'h', base: { name: 'origin/main', ref: 'refs/remotes/origin/main', commit: 'c0', ahead: 1 },
        bases: [{ name: 'origin/main', ref: 'refs/remotes/origin/main', commit: 'c0', ahead: 1 }], truncated: false, problem: null,
        files: [{ path: 'limits.toml', status: 'M', added: 1, deleted: 1 }, { path: 'src/retry.js', status: 'M', added: 1, deleted: 1 }] };
      case 'git.branchDiff': return { diff: patch(p.path, 'on the branch') };
      case 'jobs.list': return { jobs };
      case 'jobs.history': return { runs: [{ jobId: p.id, status: 'error', startedAt: now - 7200000, finishedAt: now - 7140000, detail: 'exit status 2' }] };
      case 'jobs.upsert': { const j = jobs.find((x) => x.id === p.id); j.enabled = p.enabled; return j; }
      case 'jobs.run': return { started: true };
      case 'fs.listDir': return { path: p.path, dirs: [] };
      case 'launch.models': return { aliases: [], seen: [] };
      case 'launch.spawn': {
        const id = p.resumeSessionId || p.sessionId || 'new-1';
        const old = rows.find((r) => r.sessionId === id);
        if (old) Object.assign(old, { status: 'active', mode: 'input', ambientState: 'idle' }); else rows.push(row(id, 'New agent'));
        return { sessionId: id, messageQueued: true };
      }
      case 'federation.peers': case 'nodes.list': case 'launch.providers': case 'library.list': return [];
      default: return {};
    }
  };
  class FakeSocket {
    static CONNECTING = 0; static OPEN = 1; static CLOSED = 3;
    constructor() { this.readyState = 0; setTimeout(() => { w.__socket = this; this.readyState = 1; this.onopen && this.onopen(); this.frame({ op: 'hello', scope, methods }); }, 0); }
    frame(f) { if (this.readyState === 1 && this.onmessage) this.onmessage({ data: JSON.stringify(f) }); }
    send(text) {
      const f = JSON.parse(text);
      if (f.op === 'subscribe') this.frame({ op: 'subscribed', topics: f.topics });
      if (f.op !== 'call') return;
      const p = JSON.parse(JSON.stringify(f.params));
      w.__calls.push({ method: f.method, params: p });
      const say = () => {
        if (!may(f.method)) { w.__refused.push(f.method); this.frame({ op: 'error', id: f.id, error: `scope ${scope} may not call ${f.method}` }); return; }
        try { this.frame({ op: 'result', id: f.id, result: answer(f.method, p) }); } catch (e) { this.frame({ op: 'error', id: f.id, error: e.message, ...(e.code ? { code: e.code } : {}) }); }
      };
      if (w.__hold === f.method) w.__release = say; else setTimeout(say, 0);
    }
    close() { this.readyState = 3; }
  }
  w.WebSocket = FakeSocket;
  w.__event = (type, data) => w.__socket.frame({ op: 'event', event: { type, data } });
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
const browser = await chromium.launch();
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** A phone paired with `scope`, and what the checks do with it. */
async function phone(scope) {
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true, serviceWorkers: 'block' });
  const page = await context.newPage();
  page.setDefaultTimeout(8000);
  page.on('pageerror', (e) => failures.push(`${scope}: page error: ${e.message}`));
  await page.addInitScript(fakeBus, { source: sidebarOf.toString(), scope, methods: SCOPES[scope] });
  const it = {
    page, scope,
    open: async (hash, ready) => { await page.goto('about:blank'); await page.goto(base + hash); await page.waitForSelector(ready); await sleep(250); },
    text: (sel) => page.evaluate((q) => (document.querySelector(q) || { innerText: '' }).innerText, sel),
    has: (sel) => page.evaluate((q) => { const el = document.querySelector(q); return !!el && el.getClientRects().length > 0; }, sel),
    tap: async (sel) => { await page.locator(sel).first().tap(); await sleep(120); },
    calls: (method) => page.evaluate((m) => window.__calls.filter((c) => c.method === m).map((c) => c.params), method),
    shot: async (name) => { if (SHOTS) { await sleep(300); await page.screenshot({ path: path.join(SHOTS, `${name}-${scope}.png`) }); } },
    say: (ok, what, detail) => check(ok, `${scope}: ${what}`, detail),
    /** Nothing the page did by itself was refused. */
    quiet: async (where) => { const r = await page.evaluate(() => window.__refused); check(!r.length, `${scope}: ${where} asks for nothing it may not have`, r.join(', ')); },
  };
  return it;
}

for (const scope of ['view', 'triage', 'operator']) {
  const it = await phone(scope), { page, say } = it, full = scope === 'operator';

  // ── a paused agent goes on with a message ───────────────────────────────
  await it.open('#/s/paused', '[data-cards] .note');
  await it.shot('paused');
  const invites = /Send a message to pick up/.test(await it.text('[data-cards]'));
  if (scope === 'view') {
    say(!invites && /can only read/.test(await it.text('[data-cards]')) && await page.isDisabled('[data-input]'), 'a paused agent is not said to go on with a message', await it.text('[data-cards]'));
  } else {
    say(invites && !await page.isDisabled('[data-input]'), 'a paused agent invites a message');
    await page.fill('[data-input]', 'Go on');
    await it.tap('button[data-send]'); await sleep(200);
    const sent = (await it.calls('sessions.sendMessage')).at(-1);
    say(sent && sent.sessionId === 'paused' && sent.text === 'Go on' && sent.resumePaused === true, 'the message resumes it', JSON.stringify(sent));
    say(!(await it.calls('launch.spawn')).length, 'without starting an agent');
    say(await page.inputValue('[data-input]') === '' && !await it.has('[data-cards] .note'), 'and it runs again');
  }
  await it.quiet('a paused session');

  // ── one the user ended needs the right to start agents ──────────────────
  await it.open('#/s/ended', '[data-cards] .note');
  await it.shot('ended');
  if (full) {
    // Only a pairing that may grant full access is asked nothing here: this one runs on Ask.
    await page.fill('[data-input]', 'Once more');
    await it.tap('button[data-send]'); await sleep(200);
    say((await it.calls('launch.spawn')).at(-1)?.resumeSessionId === 'ended', 'an ended session is resumed');
  } else {
    const card = await it.text('[data-cards]');
    say(!/Send a message to resume/.test(card) && /Resume it on your computer/.test(card) && await page.isDisabled('[data-input]'), 'an ended session says where to resume it', card);
  }
  await it.quiet('an ended session');

  // ── what a turn changed ─────────────────────────────────────────────────
  await it.open('#/s/live', '.files');
  await it.shot('turn');
  const card = (await it.text('.files')).replace(/\s+/g, ' ');
  if (full) {
    say(/^2 files changed/.test(card), 'the turn card counts what changed on disk', card);
    await it.tap('.files'); await page.waitForSelector('.sheet [data-i]');
    const files = await it.text('.sheet');
    say(/limits\.toml/.test(files) && !/refused\.js/.test(files), 'a shell change is listed, a refused edit is not', files);
    await it.shot('turn-files');
    await it.tap('.sheet [data-i="0"]'); await page.waitForSelector('.sheet .diff');
    say(/\+five/.test(await it.text('.sheet .diff')) && !/retry/.test(await it.text('.sheet .diff')), 'a file opens on its own diff');
    await it.tap('[data-return]'); await page.waitForSelector('.sheet [data-i]');
    await it.tap('.sheet [data-close]');
    // Committed: nothing is uncommitted, and the branch has it all.
    await it.tap('[data-island]'); await it.tap('.qa [data-changes]'); await page.waitForSelector('.sheet [data-view]');
    say(/src\/retry\.js/.test(await it.text('.sheet')) && await page.getAttribute('[data-view="branch"]', 'aria-selected') === 'true', 'Changes opens on the branch once it is committed');
    await it.shot('branch');
    await it.tap('.sheet [data-i="1"]'); await page.waitForSelector('.sheet .diff');
    say(/on the branch/.test(await it.text('.sheet .diff')), 'with a diff against the base');
    await it.tap('[data-return]'); await it.tap('[data-view="now"]');
    say(/Everything is committed/.test(await it.text('.sheet')), 'and says that nothing is left to commit');
    await it.tap('.sheet [data-close]');
  } else {
    say(/^1 file changed/.test(card), 'the estimate leaves a failed edit out', card);
    await it.tap('.files'); await page.waitForSelector('.sheet');
    say(/Estimated/.test(await it.text('.sheet')), 'and says it is one');
    await it.tap('.sheet [data-close]');
    await it.tap('[data-island]'); await it.tap('.qa [data-changes]');
    say(/Full control/.test(await it.text('.sheet')), 'Changes says what it needs');
    await it.tap('.sheet [data-close]');
  }
  await it.quiet('a chat with changes');

  // ── a new agent in a worktree ───────────────────────────────────────────
  if (full) {
    await it.open('#/new?cwd=' + encodeURIComponent('/w/app'), '[data-worktree]');
    say(/Suggested/.test(await it.text('[data-worktree]')) && await page.getAttribute('[data-worktree]', 'aria-checked') === 'false', 'a worktree is suggested where another agent works', await it.text('[data-worktree]'));
    await it.tap('[data-worktree]');
    say(await page.getAttribute('[data-worktree]', 'aria-checked') === 'true', 'and switched on with a tap');
    await it.shot('worktree');
    await page.evaluate(() => { window.__hold = 'launch.spawn'; });
    await it.tap('[data-start]');
    const asked = (await it.calls('launch.spawn')).at(-1);
    say(asked.worktree === true && asked.requireWorktree === true && /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(asked.sessionId), 'the launch requires one', JSON.stringify(asked));
    await page.evaluate((id) => { window.__event('launch.progress', { sessionId: 'another', stage: 'setup', command: 'rm x', index: 1, total: 1 }); window.__event('launch.progress', { sessionId: id, stage: 'setup', command: 'npm ci', index: 1, total: 2 }); }, asked.sessionId);
    say(/Setting up the worktree \(1 of 2\): npm ci/.test(await it.text('[data-footer]')), 'its setup is told', await it.text('[data-footer]'));
    await it.shot('worktree-setup');
    await page.evaluate(() => { window.__hold = ''; window.__release(); }); await sleep(250);
    say(await page.evaluate(() => location.hash) === '#/s/' + asked.sessionId, 'and it opens');
    await it.quiet('a new agent');
  }

  // ── jobs ────────────────────────────────────────────────────────────────
  await it.open('', '[data-list]');
  await it.shot('list');
  say(await it.has('[data-jobs]') === full, full ? 'jobs are offered' : 'jobs are not offered');
  if (full) {
    await it.tap('[data-jobs]'); await page.waitForSelector('[data-job="j1"]');
    await it.tap('[data-job="j1"] .jh'); await page.waitForSelector('[data-job="j1"] .run');
    say(/Failed · 1m 00s/.test(await it.text('[data-job="j1"]')) && /exit status 2/.test(await it.text('[data-job="j1"]')), 'a job shows its runs', await it.text('[data-job="j1"]'));
    say(/on your computer/.test(await it.text('[data-job="j2"]')) && !await it.has('[data-job="j2"] .ja button'), 'a proposal is approved on the computer');
    await it.shot('jobs');
    await it.tap('[data-job="j1"] [data-pause]'); await sleep(150);
    const row = (await it.calls('jobs.upsert')).at(-1);
    say(row.id === 'j1' && row.enabled === false && !('lastRun' in row) && !('nextRunAt' in row), 'a job is paused', JSON.stringify(row));
    await it.tap('[data-job="j1"] [data-run]'); await sleep(150);
    say((await it.calls('jobs.run')).at(-1)?.id === 'j1', 'and run');
  }
  await it.quiet('the list');
  await page.context().close();
}

await browser.close();
server.close();
if (failures.length) { console.error(`test-mobile-next-pairings: ${failures.length} of ${checks} checks failed:\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-pairings: ${checks} checks as Read-only, Triage and Full control`);
process.exit(0);
