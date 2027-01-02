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
    row('juno', 'Juno', { lookout: true }),
    row('worker', 'Dark mode', { ambientState: 'thinking', mode: 'thinking' }),
    row('hands', 'Draw the page', { pullRequest: { url: 'https://github.com/o/app/pull/7', provider: 'github', repo: 'o/app', number: 7, title: 'Draw the page', state: 'open', checks: { commit: 'c', state: 'failing', total: 3, pending: 0, failed: 1 } },
      references: [{ kind: 'pullRequest', key: 'o/app#7', url: 'https://github.com/o/app/pull/7' }, { kind: 'pullRequest', key: 'o/lib#12', url: 'https://github.com/o/lib/pull/12', title: 'The part it needs' }, { kind: 'pullRequest', key: 'x', url: 'javascript:alert(1)' }] }),
    row('moved', 'Port the parser', { provider: 'codex', continuesFrom: 'before', settings: { model: 'gpt-5.5', permissionMode: 'default' } }),
    row('code', 'Retry uploads', { cwd: '/w/code' }),
    row('held', 'Tidy the docs', { queuedMessages: [{ id: 'q1', text: 'Then update the changelog', createdAt: now }], queuePaused: true }),
    row('site', 'Compare the docs', { ambientState: 'responding', mode: 'responding', compacting: false, browserAsk: { id: 'q-1', site: 'https://docs.example.com', at: now } }),
    row('busy', 'Long build', { ambientState: 'thinking', mode: 'thinking', queuedMessages: [], queuePaused: false }),
  ];
  const edit = (seq, id, file, over = {}) => [{ seq, kind: 'tool_use', id, name: 'Edit', input: { file_path: '/w/app/' + file, old_string: 'a', new_string: 'b' }, call: { kind: 'edit', files: [{ path: '/w/app/' + file, added: 1, removed: 1 }] }, timestamp: iso(300 - seq) },
    ...(over.open ? [] : [{ seq: seq + 1, kind: 'tool_result', tool_use_id: id, content: 'ok', is_error: !!over.failed, timestamp: iso(299 - seq) }])];
  const talk = {
    live: [{ seq: 1, kind: 'user_message', text: 'Fix the retry and commit it', timestamp: iso(300) },
      ...edit(2, 't1', 'src/retry.js'), ...edit(4, 't2', 'src/refused.js', { failed: true }),
      { seq: 6, kind: 'tool_use', id: 't3', name: 'Bash', input: { command: 'sed -i s/3/5/ limits.toml && git commit -am retry' }, timestamp: iso(290) },
      { seq: 7, kind: 'tool_result', tool_use_id: 't3', content: 'ok', timestamp: iso(289) },
      { seq: 8, kind: 'assistant_text', message_id: 'm1', text: 'Fixed and committed.', timestamp: iso(288) }],
  };
  const use = (seq, id, name, input, content) => [{ seq, kind: 'tool_use', id, name, input, call: { kind: 'hub', tool: name.split('__').pop() }, timestamp: iso(200) }, { seq: seq + 1, kind: 'tool_result', tool_use_id: id, content, timestamp: iso(199) }];
  talk.juno = [{ seq: 1, kind: 'user_message', text: 'Start one on dark mode', timestamp: iso(210) },
    ...use(2, 'sp', 'mcp__workspacer__spawn_agent', { cwd: '/w/app', label: 'Something else', prompt: 'Add dark mode' }, JSON.stringify({ sessionId: 'worker', cwd: '/w/app' })),
    { seq: 4, kind: 'assistant_text', message_id: 'j', text: 'It is on it.', timestamp: iso(198) }];
  talk.hands = [{ seq: 1, kind: 'user_message', text: 'Show me', timestamp: iso(210) },
    ...use(2, 'bd', 'mcp__workspacer__publish_board', { summary: 'Two layouts to choose from.', body: '<p>' }, 'published\nid: 0123456789abcdef0123456789abcdef\ntitle: Where the button goes\n'),
    { seq: 4, kind: 'assistant_text', message_id: 'h', text: 'Here is ![the page](shots/home.png), and [the parser](src/parse.rs:2). See [the notes](NOTES.md) too.', timestamp: iso(198) }];
  talk.site = [{ seq: 1, kind: 'user_message', text: 'Does our retry match what their docs say?', timestamp: iso(70) }, { seq: 2, kind: 'assistant_text', message_id: 'st', text: 'I’ll open their page and compare.', timestamp: iso(62) }];
  talk.before = [{ seq: 1, kind: 'user_message', text: 'Port the parser to Rust', timestamp: iso(900) }, { seq: 2, kind: 'assistant_text', message_id: 'b', text: 'The lexer is done.', timestamp: iso(890) }];
  talk.moved = [{ seq: 1, kind: 'user_message', text: 'You are taking over an in-progress session from another AI coding agent.\n\nRead the brief.', timestamp: iso(800) },
    { seq: 2, kind: 'assistant_text', message_id: 'mv', text: 'I have read the brief.', timestamp: iso(790) }];
  const drawn = document.createElement ? (() => { const c = document.createElement('canvas'); c.width = 640; c.height = 360; const g = c.getContext('2d'); g.fillStyle = '#4a78c2'; g.fillRect(0, 0, 640, 360); g.fillStyle = '#fff'; g.fillRect(40, 40, 300, 60); return c.toDataURL('image/png'); })() : '';
  const queue = (p, change) => { const s = rows.find((x) => x.sessionId === p.sessionId); change(s); setTimeout(() => w.__event('sessions.snapshot', { ...s }), 0); return { ok: true }; };
  const patch = (p, l) => `diff --git a/${p} b/${p}\n--- a/${p}\n+++ b/${p}\n@@ -1 +1 @@\n-old\n+${l}\n`;
  const jobs = [
    { id: 'j1', name: 'Nightly tests', enabled: true, trigger: { kind: 'daily', at: '02:00' }, action: { kind: 'shell', shell: { command: 'make test' } }, createdAt: 1, updatedAt: 1, nextRunAt: now + 86400000, lastRun: { status: 'ok', startedAt: now - 7200000 } },
    { id: 'j2', name: 'Tidy branches', enabled: false, proposedBy: 'session:worker', trigger: { kind: 'manual' }, action: { kind: 'shell', shell: { command: 'git branch -d old' } }, createdAt: 1, updatedAt: 1 },
    { id: 'j3', name: 'Weekly notes', enabled: true, trigger: { kind: 'manual' }, action: { kind: 'spawn', spawn: { cwd: '/w', prompt: 'write' } }, access: { mode: 'default', source: 'job' }, running: true, run: { jobId: 'j3', startedAt: now - 60000, status: 'waiting', sessionId: 's' }, createdAt: 1, updatedAt: 1 },
  ];
  w.__calls = []; w.__refused = []; w.__hold = ''; w.__release = null; w.__rows = rows; w.__maySites = false;
  // The folder of 'code', as git would answer about it.
  const code = w.__code = { branch: 'fix/uploads', head: 'a'.repeat(40), upstream: null, ahead: 0, behind: 0, files: [
    { path: 'src/upload.js', staged: 'M', unstaged: 'M' }, { path: 'src/retry.js', staged: ' ', unstaged: 'M' }, { path: 'docs/uploads.md', staged: '?', unstaged: '?' }] };
  w.__left = 1; w.__creates = 0;
  w.__threads = [
    { id: 't1', path: 'src/page.js', line: 12, resolvable: true, resolved: false, outdated: true, comments: [{ id: 'c1', author: 'sam', body: 'This **leaks** <img src=x onerror=alert(1)>, see [notes](notes.md).<!-- bot -->', createdAt: '2026-10-02T10:00:00Z' }] },
    { id: 't2', path: 'src/old.js', line: null, resolvable: true, resolved: true, outdated: false, comments: [{ id: 'c2', author: 'ana', body: 'Fixed already' }] }];
  const prs = new Map([['https://github.com/o/app/pull/7', { url: 'https://github.com/o/app/pull/7', provider: 'github', repo: 'o/app', number: 7, title: 'Draw the page', state: 'open', author: 'dj', sourceBranch: 'draw', targetBranch: 'main', headCommit: 'c'.repeat(40),
    body: 'Draws it.\n\n- [x] tested', reviewDecision: 'changes-requested', mergeable: 'conflicts', checks: { commit: 'c'.repeat(40), state: 'failing', total: 3, pending: 0, failed: 2, failing: [{ id: '9', name: 'test', url: 'https://github.com/o/app/runs/9' }, { name: 'other service', url: 'https://ci.example/1' }], truncated: false },
    reviews: [{ id: 'r1', author: 'sam', verdict: 'changes-requested', body: 'One leak.' }], reviewsTruncated: false }]]);
  const THEIRS = 'https://github.com/o/app/pull/9';
  prs.set(THEIRS, { url: THEIRS, provider: 'github', repo: 'o/app', number: 9, title: 'Cache the page', state: 'open', author: 'sam', sourceBranch: 'cache', targetBranch: 'main', headCommit: '9'.repeat(40), body: 'Faster.', mergeable: 'clean',
    checks: { commit: '9'.repeat(40), state: 'passing', total: 3, pending: 0, failed: 0, failing: [] }, reviews: [] });
  w.__prs = prs;
  const staging = (p, on) => { for (const f of code.files) if (p.path === '/w/code' || p.path === f.path) { if (on) Object.assign(f, { staged: f.staged === '?' ? 'A' : 'M', unstaged: ' ' }); else Object.assign(f, f.staged === 'A' ? { staged: '?', unstaged: '?' } : { staged: ' ', unstaged: 'M' }); } return { ok: true }; };
  const asShown = (p, what) => { if (p.branch !== code.branch || p.head !== code.head) throw new Error(`The branch has moved since you looked. Nothing was ${what}.`); };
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
      case 'sessionOpen.get': return { version: 1, open: Object.fromEntries(rows.map((r) => [r.sessionId, now])), ended: { ended: now } };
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
      case 'git.stage': return staging(p, true);
      case 'git.unstage': return staging(p, false);
      case 'git.commit': asShown(p, 'committed'); code.head = 'b'.repeat(40); code.files = code.files.filter((f) => f.unstaged !== ' '); if (code.upstream) code.ahead++; return { ok: true };
      case 'git.push': asShown(p, 'pushed'); code.ahead = 0; if (code.upstream) return { ok: true }; code.upstream = 'origin/' + code.branch; return { ok: true, tracking: code.upstream };
      case 'git.pull': code.behind = 0; code.head = 'e'.repeat(40); code.commits = 4; return { ok: true };
      case 'git.status': if (p.cwd === '/w/code') return { ...JSON.parse(JSON.stringify(code)), root: '/w/code' }; return { branch: 'fix/retry', root: '/w/app', files: [] };
      case 'git.branchChanges': return { root: '/w/app', branch: p.cwd === '/w/code' ? code.branch : 'fix/retry', head: p.cwd === '/w/code' ? code.head : 'h', base: { name: 'origin/main', ref: 'refs/remotes/origin/main', commit: 'c0', ahead: p.cwd === '/w/code' && code.commits || 1 },
        bases: [{ name: 'origin/main', ref: 'refs/remotes/origin/main', commit: 'c0', ahead: 1 }], truncated: false, problem: null,
        files: [{ path: 'limits.toml', status: 'M', added: 1, deleted: 1 }, { path: 'src/retry.js', status: 'M', added: 1, deleted: 1 }] };
      case 'git.branchDiff': return { diff: patch(p.path, 'on the branch') };
      case 'fs.readImage': return { path: p.path, dataUrl: drawn, width: 640, height: 360, size: 900 };
      case 'fs.read': if (p.path.endsWith('gone.md')) throw new Error('no such file'); return { path: p.path, contents: p.path.endsWith('.md') ? '# Notes\n\nRead **me**.' : 'fn main() {\n    parse();\n}\n', size: 30 };
      case 'sessions.queueAdd': return queue(p, (s) => { s.queuedMessages = [...s.queuedMessages, { id: 'q' + (s.queuedMessages.length + 5), text: p.text, createdAt: now }]; });
      case 'sessions.queueRemove': return queue(p, (s) => { s.queuedMessages = s.queuedMessages.filter((e) => e.id !== p.id); });
      case 'sessions.queueSendNow': return queue(p, (s) => { s.queuedMessages = s.queuedMessages.filter((e) => e.id !== p.id); s.queuePaused = false; });
      case 'sessions.queueClear': return queue(p, (s) => { s.queuedMessages = []; s.queuePaused = false; });
      case 'sessions.queueResume': return queue(p, (s) => { s.queuedMessages = []; s.queuePaused = false; });
      case 'remote.pairingInfo': return { scope, canManageTokens: false, decidesSites: w.__maySites, finishesPullRequests: scope === 'operator' };
      // The hub's own checks: the right, and that the question is still open.
      case 'browser.decideSite': {
        const s = rows.find((r) => r.sessionId === p.sessionId);
        if (!w.__maySites) throw new Error('owner-only methods require the authenticated server owner\'s connection');
        if (!s.browserAsk || s.browserAsk.id !== p.id) throw new Error('That question is no longer open.');
        delete s.browserAsk;
        setTimeout(() => w.__event('sessions.snapshot', { ...s }), 0);
        return { ok: true };
      }
      case 'pr.get': return JSON.parse(JSON.stringify(prs.get(p.url)));
      case 'pr.inbox': return { review: [{ ...prs.get(THEIRS), createdAt: iso(9000), projects: ['/w/app'], merge: undefined }], mine: [{ ...prs.get('https://github.com/o/app/pull/7'), createdAt: iso(90000), projects: ['/w/app'] }],
        sources: [{ name: 'github.com', truncated: false, problem: null }, { name: 'dev.azure.com/acme', error: 'not signed in' }], projects: 2 };
      case 'pr.diff': return { head: prs.get(p.url).headCommit, truncated: false, files: [{ path: 'src/cache.js', oldPath: null, status: 'M', added: 1, deleted: 1, patch: '@@ -1 +1 @@\n-old\n+kept', missing: null }, { path: 'logo.png', oldPath: null, status: 'A', added: null, deleted: null, patch: null, missing: 'noText' }] };
      case 'pr.markReady': { const x = prs.get(p.url); x.state = 'open'; Object.assign(x.merge, { state: 'checks', canMarkReady: false, canSchedule: true }); return { status: 'ready' }; }
      case 'pr.merge': {
        const x = prs.get(p.url);
        if (p.commit !== x.headCommit) return { status: 'moved', head: x.headCommit };
        if (p.action === 'when-ready') { x.merge.scheduled = { method: p.method, by: 'dj' }; return { status: 'scheduled' }; }
        if (p.action === 'cancel') { delete x.merge.scheduled; return { status: 'cancelled' }; }
        x.state = 'merged'; return { status: 'merged' };
      }
      case 'pr.submitReview': {
        if (p.check) return { status: 'submitted' };
        const x = prs.get(p.url);
        if (p.commit !== x.headCommit) return { status: 'moved', head: x.headCommit };
        x.reviews = [{ id: 'mine', author: 'dj', verdict: 'approved', body: p.body }];
        throw new Error('call timed out; outcome is unknown, do not automatically retry');
      }
      case 'pr.threads': return JSON.parse(JSON.stringify({ threads: w.__threads, truncated: false }));
      case 'pr.reply': w.__threads.find((t) => t.id === p.threadId).comments.push({ id: 'c' + now, author: 'me', body: p.body }); return { ok: true };
      case 'pr.resolve': w.__threads.find((t) => t.id === p.threadId).resolved = p.resolved; return { ok: true };
      case 'pr.comment': w.__threads.push({ id: 't' + w.__threads.length, resolvable: false, comments: [{ id: 'x', author: 'me', body: p.body }] }); return { ok: true };
      case 'pr.checkLog': return { check: 'test', failedStep: 'cargo test', from: p.before ? 1 : 41, to: p.before ? 40 : 80, total: 80, earlier: !p.before, text: p.before ? 'the start <b>' : 'assertion failed: 1 == 2' };
      case 'pr.draft': return { branch: code.branch, base: 'main', defaultBranch: 'main', remote: 'origin', provider: 'github', repo: 'o/app', ahead: 2, problem: null, uncommitted: w.__left, generated: !!p.generate,
        title: p.generate ? 'Retry failed uploads' : 'Retry an upload', body: p.generate ? 'Uploads are tried three times.' : '- one' };
      case 'pr.forBranch': return { branch: code.branch, pullRequest: w.__opened || null, problem: null };
      case 'pr.create': {
        w.__creates++;
        if (w.__creates === 1) throw new Error('Push was rejected: the remote has other commits.');
        const made = { url: 'https://github.com/o/app/pull/31', provider: 'github', repo: 'o/app', number: 31, title: p.title, state: p.draft ? 'draft' : 'open', sourceBranch: code.branch, targetBranch: 'main', body: p.body };
        prs.set(made.url, made); w.__threads = [];
        w.__opened = made;
        throw new Error('call timed out; outcome is unknown, do not automatically retry');
      }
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
    constructor() { this.readyState = 0; if (w.__down) return; setTimeout(() => { w.__socket = this; this.readyState = 1; this.onopen && this.onopen(); this.frame({ op: 'hello', scope, methods }); }, 0); }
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

// Each phone has its own page and hub, so they are tried at once.
await Promise.all(['view', 'triage', 'operator'].map(async (scope) => {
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

  // ── committing and pushing from the phone ───────────────────────────────
  if (full) {
    await it.open('#/s/code', '[data-island]');
    await it.tap('[data-island]'); await it.tap('.qa [data-changes]'); await page.waitForSelector('.sheet [data-view="now"]');
    if (await page.getAttribute('[data-view="now"]', 'aria-selected') !== 'true') await it.tap('[data-view="now"]');
    await page.waitForSelector('[data-stage]');
    say(await page.$$eval('[data-stage]', (els) => els.map((e) => e.getAttribute('aria-checked')).join()) === 'mixed,false,false', 'each file says how much of it is staged');
    await it.tap('[data-stage="1"]');
    say((await it.calls('git.stage')).at(-1)?.path === 'src/retry.js' && /2 of 3 files staged/.test(await it.text('[data-bulk]')), 'a tap stages one', await it.text('[data-bulk]'));
    await it.shot('commit-staging');
    await it.tap('[data-stage-all]');
    say(/Commit 3 staged/.test(await it.text('[data-commit]')), 'or all of them', await it.text('[data-commit]'));
    await it.tap('[data-commit]');
    say(!(await it.calls('git.commit')).length && /Write a commit message/.test(await it.text('[data-actions]')), 'a commit needs a message');
    await page.fill('[data-message]', 'Retry an upload three times');
    await it.shot('commit-message');
    // An agent commits in the same folder before the tap lands.
    await page.evaluate(() => { window.__code.head = 'c'.repeat(40); });
    await it.tap('[data-commit]'); await sleep(200);
    say(!(await it.calls('git.commit')).length && /has moved since you looked/.test(await it.text('[data-actions]')) && await page.inputValue('[data-message]') === 'Retry an upload three times', 'a folder that moved is not committed, and the message stays', await it.text('[data-actions]'));
    await it.shot('commit-moved');
    await it.tap('[data-commit]'); await sleep(200);
    const made = (await it.calls('git.commit')).at(-1);
    say(made && made.message === 'Retry an upload three times' && made.branch === 'fix/uploads' && made.head === 'c'.repeat(40) && !('allowMarkers' in made), 'looked at again, it is', JSON.stringify(made));
    say(/Committed\./.test(await it.text('[data-actions]')) && !await it.has('[data-message]'), 'and nothing is left to commit');
    say(/Publish branch/.test(await it.text('[data-push]')), 'a branch the server does not have is published', await it.text('[data-actions]'));
    await it.shot('commit-publish');
    await it.tap('[data-push]'); await sleep(200);
    const pushed = (await it.calls('git.push')).at(-1);
    say(pushed && pushed.head === 'b'.repeat(40) && pushed.branch === 'fix/uploads' && /Pushed\. Now tracking origin\/fix\/uploads/.test(await it.text('[data-actions]')) && !await it.has('[data-push]'), 'with the commit that was shown', JSON.stringify(pushed));
    await it.tap('[data-view="branch"]'); await page.waitForSelector('.sheet [data-view="branch"][aria-selected="true"]');
    await page.evaluate(() => Object.assign(window.__code, { ahead: 2 })); await it.tap('.sheet [data-close]');
    await it.tap('[data-island]'); await it.tap('.qa [data-changes]'); await page.waitForSelector('.sheet [data-push]');
    say(await page.getAttribute('[data-view="branch"]', 'aria-selected') === 'true' && /Push ↑2/.test(await it.text('[data-push]')), 'the branch can be pushed where its changes are read', await it.text('.sheet'));
    await it.shot('commit-branch');
    // Looked at while an agent commits: what would be pushed is shown first.
    const before = (await it.calls('git.push')).length;
    await page.evaluate(() => Object.assign(window.__code, { head: 'd'.repeat(40), ahead: 3 }));
    await it.tap('[data-push]'); await sleep(200);
    say((await it.calls('git.push')).length === before && await it.has('[data-again]') && !await it.has('[data-push]'), 'a branch that moved is looked at again', await it.text('[data-actions]'));
    await it.tap('[data-again]'); await page.waitForSelector('.sheet [data-push]');
    say(/Push ↑3/.test(await it.text('[data-push]')), 'and then pushed', await it.text('.sheet'));
    await it.tap('.sheet [data-close]');
    // Its own pull is no news: the sheet counts again by itself.
    await page.evaluate(() => Object.assign(window.__code, { ahead: 0, behind: 3 }));
    await it.tap('[data-island]'); await it.tap('.qa [data-changes]'); await page.waitForSelector('.sheet [data-pull]');
    await it.tap('[data-pull]'); await sleep(400);
    say((await it.calls('git.pull')).length === 1 && /· 4 commits/.test(await it.text('.sheet')) && /Pulled\./.test(await it.text('[data-actions]')) && !await it.has('[data-again]') && !await it.has('[data-pull]'), 'after a pull the branch is counted again', await it.text('.sheet'));
    await it.shot('commit-pulled');
    await it.tap('.sheet [data-close]');
    await it.quiet('committing');
  }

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
    await it.tap('[data-job="j3"] .jh'); await page.waitForSelector('[data-job="j3"] .jd');
    await page.waitForSelector('[data-job="j3"] .run');
    say(/Needs approval/.test(await it.text('[data-job="j3"] .run')), 'a run whose agent waits says so');
    say(/will wait for you/.test(await it.text('[data-job="j3"]')), 'a job says what its agent may do');
    await it.shot('jobs');
    await it.tap('[data-job="j3"] [data-pause]'); await sleep(150);
    const row3 = (await it.calls('jobs.upsert')).at(-1);
    say(!['access', 'run'].some((k) => k in row3), 'which is not sent back with the job');
    await it.tap('[data-job="j1"] [data-pause]'); await sleep(150);
    const row = (await it.calls('jobs.upsert')).at(-1);
    say(row.id === 'j1' && row.enabled === false && !('lastRun' in row) && !('nextRunAt' in row), 'a job is paused', JSON.stringify(row));
    await it.tap('[data-job="j1"] [data-run]'); await sleep(150);
    say((await it.calls('jobs.run')).at(-1)?.id === 'j1', 'and run');
  }
  await it.quiet('the list');

  // ── what an agent hands over ────────────────────────────────────────────
  await it.open('#/s/hands', '.board');
  const board = await it.text('.board');
  say(/Where the button goes/.test(board) && /Two layouts/.test(board) && /on your computer/.test(board), 'a board is a card', board);
  if (full) {
    await page.waitForSelector('.pic img');
    say((await it.calls('fs.readImage'))[0]?.path === '/w/app/shots/home.png', 'a picture is read from the session’s folder', JSON.stringify(await it.calls('fs.readImage')));
    await it.shot('hands');
    await it.tap('.flink'); await page.waitForSelector('.sheet .viewfile');
    say((await it.calls('fs.read')).at(-1)?.path === '/w/app/src/parse.rs' && /parse\(\);/.test(await it.text('.sheet .viewfile')) && !await it.has('.sheet textarea'), 'a file opens read-only');
    await it.shot('file');
    await it.tap('.sheet [data-close]');
    await it.tap('.flink >> nth=1'); await page.waitForSelector('.sheet .viewdoc');
    say(/^Notes/.test(await it.text('.sheet .viewdoc')), 'a Markdown file as its page');
    await it.tap('.sheet [data-close]');
    await it.tap('.pic'); await page.waitForSelector('.sheet .viewpic img');
    await it.tap('.sheet [data-close]');
  } else {
    const said = (await it.text('.prose')).replace(/\s+/g, ' ').trim();
    say(said === 'Here is the page, and the parser. See the notes too.' && !(await page.$$('.pic img')).length, 'a picture and a file are words', said);
    await it.shot('hands');
    say(await page.evaluate(() => getComputedStyle(document.querySelector('.flink')).pointerEvents) === 'none', 'that nothing opens');
  }

  // The photo button is still the composer's own.
  if (scope !== 'view') {
    await it.tap('[data-plus]');
    const chooser = page.waitForEvent('filechooser', { timeout: 3000 }).catch(() => null);
    await it.tap('.sheet [data-photo]');
    say(!!await chooser && !await it.has('.sheet'), 'a photo can be attached beside linked files');
    if (await it.has('.sheet')) await it.tap('.sheet [data-close]');
  }

  // ── its pull request ────────────────────────────────────────────────────
  await it.tap('[data-island]'); await page.waitForSelector('[data-pr]');
  const prRows = await page.$$eval('[data-pr]', (els) => els.map((a) => [a.innerText.replace(/\s+/g, ' ').trim(), a.dataset.pr, a.href || '', a.target || '', a.rel || '']));
  say(prRows.length === 2 && prRows[0][0] === 'Pull request #7, open, checks failing Draw the page' && /^Pull request #12/.test(prRows[1][0]), 'the menu lists its pull requests', JSON.stringify(prRows));
  say(full ? /^#\/pr\?u=https%3A%2F%2Fgithub.com%2Fo%2Fapp%2Fpull%2F7&p=github&s=hands$/.test(prRows[0][1]) && !prRows[0][2]
    : prRows[0][2] === 'https://github.com/o/app/pull/7' && prRows[0][3] === '_blank' && /noopener/.test(prRows[0][4]), full ? 'which open here' : 'which open on the web', JSON.stringify(prRows));
  await it.shot('pull-request');
  say((await it.calls('pr.get')).length === (full ? 1 : 0), 'which only Full control has read again');
  await it.quiet('what an agent hands over');
  if (full) {
    await it.tap('[data-pr]'); await page.waitForSelector('[data-reply]');
    const head = await it.text('[data-head]');
    say(/GitHub · o\/app/i.test(head) && /#7 Draw the page/.test(head) && /dj · draw → main/.test(head) && /2 of 3 checks failed/.test(head) && /Changes requested/.test(head) && /Conflicts with main/.test(head), 'its page says how it stands', head);
    const said = await it.text('[data-threads]');
    say(/1 unresolved · 1 resolved/i.test(said) && /src\/page.js:12/.test(said) && /<img src=x/.test(said) && !/bot/.test(said) && !/Fixed already/.test(said), 'and what is still open on it, as text', said);
    say(!await it.has('[data-threads] img') && await page.evaluate(() => getComputedStyle(document.querySelector('[data-threads] .flink')).pointerEvents) === 'none', 'which draws and opens nothing by itself');
    await it.shot('pull');
    await it.tap('[data-check="9"]'); await page.waitForSelector('[data-lines]');
    say(/Failed in cargo test/.test(await it.text('.sheet')) && /assertion failed/.test(await it.text('[data-lines]')), 'a failed check shows the end of its log');
    await it.shot('pull-log');
    await it.tap('[data-earlier]'); await sleep(150);
    say(/^the start <b>\nassertion/.test(await it.text('[data-lines]')) && (await it.calls('pr.checkLog')).at(-1).before === 41 && !await it.has('[data-earlier]'), 'and the lines before it', await it.text('[data-lines]'));
    await it.tap('.sheet [data-close]');
    await it.tap('[data-show-resolved]');
    say(/Fixed already/.test(await it.text('[data-threads]')), 'resolved ones can be shown');
    await it.tap('[data-reply="t1"]'); await page.fill('.sheet textarea', 'Good catch'); await it.tap('.sheet [data-close]');
    say(/Finish reply/.test(await it.text('[data-reply="t1"]')), 'a reply put away is kept');
    await it.tap('[data-reply="t1"]');
    say(await page.inputValue('.sheet textarea') === 'Good catch', 'and found again');
    await it.shot('pull-reply');
    await it.tap('[data-post]'); await sleep(200);
    say(JSON.stringify((await it.calls('pr.reply')).at(-1)) === JSON.stringify({ url: 'https://github.com/o/app/pull/7', provider: 'github', threadId: 't1', body: 'Good catch' }) && /Good catch/.test(await it.text('[data-threads]')) && /^Reply$/.test(await it.text('[data-reply="t1"]')), 'posted once, it is there');
    await it.tap('[data-resolve="t1"]'); await sleep(200);
    say((await it.calls('pr.resolve')).at(-1).resolved === true && /0 unresolved · 2 resolved/i.test(await it.text('[data-threads]')), 'a thread can be resolved', await it.text('[data-threads]'));
    await it.tap('[data-comment]'); await page.fill('.sheet textarea', 'Ready again'); await it.tap('[data-post]'); await sleep(200);
    say((await it.calls('pr.comment')).length === 1 && /Ready again/.test(await it.text('[data-threads]')), 'and the whole commented on');
    await it.tap('[data-ask="checks"]'); await page.waitForSelector('[data-input], textarea');
    const box = await page.evaluate(() => document.querySelector('textarea').value);
    say(await page.evaluate(() => location.hash) === '#/s/hands' && /^Checks are failing on pull request #7 \(Draw the page\)/.test(box) && /- test: https/.test(box) && !(await it.calls('sessions.send')).length, 'its agent is asked in the message box, not behind your back', box);
    // Under a message already begun it is out of sight, unless shown.
    await page.fill('[data-input]', Array.from({ length: 14 }, (_, i) => `My line ${i}`).join('\n'));
    await it.open('#/pr?u=' + encodeURIComponent('https://github.com/o/app/pull/7') + '&p=github&s=hands', '[data-ask="checks"]');
    await it.tap('[data-ask="checks"]'); await page.waitForSelector('[data-input]'); await sleep(200);
    const under = await page.evaluate(() => { const t = document.querySelector('[data-input]'); return { value: t.value, left: t.scrollHeight - t.scrollTop - t.clientHeight, top: t.scrollTop }; });
    say(/^My line 0\n[^]*My line 13\n\nChecks are failing on/.test(under.value) && under.top > 0 && under.left < 4 && /Added under the message you had begun/.test(await it.text('body')), 'added to a message already begun, it is what you see', JSON.stringify(under));
    await it.shot('pull-ask-under');

    // Opening one.
    await it.open('#/s/code', '[data-island]');
    await it.tap('[data-island]'); await it.tap('.qa [data-changes]'); await page.waitForSelector('.sheet [data-view="branch"]');
    if (await page.getAttribute('[data-view="branch"]', 'aria-selected') !== 'true') await it.tap('[data-view="branch"]');
    await it.tap('[data-pull-page]'); await page.waitForSelector('[data-create]');
    say(await page.inputValue('[data-title]') === 'Retry an upload' && /From fix\/uploads, 2 commits, on o\/app/.test(await it.text('[data-from]')) && /1 uncommitted file will not/.test(await it.text('[data-left]')), 'a pull request starts from the branch’s commits', await it.text('.page'));
    await it.tap('[data-write]'); await sleep(200);
    say(await page.inputValue('[data-title]') === 'Retry failed uploads' && await it.has('[data-undo]'), 'AI can write it');
    await it.tap('[data-undo]');
    say(await page.inputValue('[data-title]') === 'Retry an upload' && !await it.has('[data-undo]'), 'and be undone');
    await page.fill('[data-title]', 'Retry uploads');
    await it.tap('[data-draft]');
    await it.shot('pull-new');
    await it.tap('[data-create]'); await sleep(200);
    say(/Push was rejected/.test(await it.text('[data-note]')) && await page.inputValue('[data-title]') === 'Retry uploads', 'a refusal keeps what was written', await it.text('[data-note]'));
    await it.tap('[data-create]'); await page.waitForSelector('[data-open]');
    say(/#31 is already open/.test(await it.text('.page')) && (await it.calls('pr.create')).length === 2, 'one whose answer was lost is found, not opened again', await it.text('.page'));
    await it.tap('[data-open]');
    const asked = (await it.calls('pr.create')).at(-1);
    say(JSON.stringify(asked) === JSON.stringify({ cwd: '/w/code', branch: 'fix/uploads', title: 'Retry uploads', body: '- one', draft: true, sessionId: 'code' }), 'it names the branch it is for', JSON.stringify(asked));
    await page.waitForFunction(() => /#31/.test((document.querySelector('[data-head]') || {}).innerText || ''));
    say(/Draft/.test(await it.text('[data-head]')), 'and its page opens');

    // Finishing it: a draft, then left to the provider, then merged.
    say(!await it.has('[data-merge] .card'), 'nothing is offered where the hub names no way to merge');
    await page.evaluate(() => { const x = window.__prs.get('https://github.com/o/app/pull/31'); x.headCommit = 'e'.repeat(40); x.merge = { head: x.headCommit, target: 'main', state: 'draft', merged: false, methods: ['squash', 'merge'], canSchedule: false, pushCancels: true, queue: false, canMarkReady: true }; });
    const act = async (id) => { await page.waitForSelector(`[data-act="${id}"]:not(.held):not([disabled])`); await it.tap(`[data-act="${id}"]`); };
    await it.tap('[data-refresh]'); await act('ready');
    await page.waitForSelector('[data-act="when-ready"]');
    say(/Commit eeeeeee into main, on GitHub as you/.test(await it.text('[data-merge]')) && /Not every check has passed/.test(await it.text('[data-merge]')) && /Ready for review\./.test(await it.text('[data-merge]')), 'a draft can be ended', await it.text('[data-merge]'));
    await act('when-ready'); await page.waitForSelector('[data-act="cancel"]');
    say(/merges it by itself \(squash\)/.test(await it.text('[data-merge]')) && !await it.has('[data-act="now"]'), 'it can be left to the provider', await it.text('[data-merge]'));
    await act('cancel'); await page.waitForSelector('[data-act="now"]');
    await it.shot('pull-merge');
    await act('now');
    say(await it.has('[data-act="confirm"].held') && /Not every check has passed\. Squash and merge eeeeeee into main\?/.test(await it.text('[data-merge]')), 'merging it now is asked about, and a second tap waits', await it.text('[data-merge]'));
    await it.tap('[data-act="confirm"]');
    const before = (await it.calls('pr.merge')).length;
    await it.shot('pull-merge-ask');
    await page.evaluate(() => { window.__prs.get('https://github.com/o/app/pull/31').headCommit = 'f'.repeat(40); });
    await act('confirm'); await page.waitForFunction(() => /its head is fffffff now/.test(document.querySelector('[data-merge]').innerText));
    say((await it.calls('pr.merge')).length === before + 1 && !await it.has('[data-act="confirm"]'), 'commits nobody saw are not merged', await it.text('[data-merge]'));
    await act('now'); await act('confirm'); await page.waitForFunction(() => /Merged/.test(document.querySelector('[data-head]').innerText));
    const last = (await it.calls('pr.merge')).at(-1);
    say(last.commit === 'f'.repeat(40) && last.overChecks === true && last.target === 'main' && last.method === 'squash' && !await it.has('[data-merge] .card'), 'the commit shown is', JSON.stringify(last));

    // The ones that wait, and a review.
    await it.open('#/prs', '[data-pr]');
    const list = await it.text('.page');
    say(/Waiting for your review[\s\S]*Cache the page[\s\S]*sam[\s\S]*Yours[\s\S]*Draw the page/i.test(list) && /dev\.azure\.com\/acme: not signed in/.test(list), 'pull requests that wait are listed, and what could not be read', list);
    await it.shot('pulls');
    await it.tap('[data-pr]'); await page.waitForSelector('[data-rbody]');
    await it.tap('[data-files]'); await page.waitForSelector('.sheet [data-i]');
    say(/Commit 9999999/.test(await it.text('.sheet')) && /cache\.js/.test(await it.text('.sheet')), 'its files are listed', await it.text('.sheet'));
    await it.tap('.sheet [data-i="0"]'); await page.waitForSelector('.sheet .diff');
    say(/\+kept/.test(await it.text('.sheet')), 'with what changed in each');
    await it.tap('.sheet [data-close]');
    say(await page.locator('[data-act="submit"]').isDisabled(), 'a comment needs words');
    await page.fill('[data-rbody]', 'Nice'); await it.tap('[data-verdict="approve"]');
    await it.shot('pull-review');
    await act('submit'); await page.waitForSelector('[data-act="check"]');
    say(/may have been submitted/.test(await it.text('[data-review]')) && await page.inputValue('[data-rbody]') === 'Nice' && !await it.has('[data-act="submit"]'), 'a review without an answer is not sent again', await it.text('[data-review]'));
    await it.shot('pull-review-lost');
    await act('check'); await page.waitForFunction(() => /was submitted/.test(document.querySelector('[data-review]').innerText));
    const reviews = await it.calls('pr.submitReview');
    say(reviews.length === 2 && reviews[0].commit === '9'.repeat(40) && reviews[1].check && reviews[1].requestId === reviews[0].requestId && await page.inputValue('[data-rbody]') === '', 'the hub says it is there', JSON.stringify(reviews));
    await it.quiet('pull requests');

  } else {
    await it.open('#/pr?u=https%3A%2F%2Fgithub.com%2Fo%2Fapp%2Fpull%2F7', '.empty');
    say(/need Full control/.test(await it.text('.page')) && !(await it.calls('pr.get')).length, 'its page asks for nothing');
    await it.open('#/pr/new?s=code', '.empty');
    say(/needs Full control/.test(await it.text('.page')) && !(await it.calls('pr.draft')).length, 'nor does opening one', await it.text('.page'));
    await it.open('#/prs', '.empty');
    say(/need Full control/.test(await it.text('.page')) && !(await it.calls('pr.inbox')).length, 'nor the list of them', await it.text('.page'));
    await it.quiet('pull requests');
  }

  // ── a session that switched provider ────────────────────────────────────
  await it.open('#/s/moved', '.divider');
  const whole = await it.text('.thread');
  say(whole.indexOf('Port the parser to Rust') >= 0 && whole.indexOf('The lexer is done') < whole.indexOf('Switched to Codex') && whole.indexOf('Switched to Codex') < whole.indexOf('I have read the brief') && !/taking over/.test(whole), 'what was said before the switch is above it', whole);
  await it.shot('switched');
  await it.quiet('a switched session');

  // ── what the assistant started ──────────────────────────────────────────
  await it.open('#/s/juno', '.childrow');
  say(/Dark mode/.test(await it.text('.childrow')), 'the assistant shows what it started', await it.text('.thread'));
  await it.shot('juno');
  await it.tap('.childrow');
  say(await page.evaluate(() => location.hash) === '#/s/worker', 'and opens it');

  // ── the queue ───────────────────────────────────────────────────────────
  await it.open('#/s/held', '.queue');
  const held = await it.text('.queue');
  say(/1 message held/.test(held) && /Then update the changelog/.test(held), 'a held message shows', held);
  await it.shot('held');
  if (scope === 'view') say(!await it.has('.queue button'), 'with nothing to press');
  else {
    say(/Send/.test(held) && /Clear/.test(held), 'with Send and Clear', held);
    await it.tap('[data-queue="resume"]'); await sleep(200);
    say((await it.calls('sessions.queueResume')).length === 1 && !await it.has('.queue'), 'Send lets it go');
    await it.open('#/s/busy', '[data-stop]');
    for (const text of ['First this', 'Then that', 'And this']) { await page.fill('[data-input]', text); if (text === 'First this') await it.shot('queue-button'); await it.tap('[data-later]'); await sleep(200); }
    say((await it.calls('sessions.queueAdd')).map((c) => c.text).join() === 'First this,Then that,And this' && !(await it.calls('sessions.sendMessage')).length && await page.inputValue('[data-input]') === '', 'Queue leaves a message for the end of the turn');
    say(/3 messages queued/.test(await it.text('.queue')), 'and it is listed', await it.text('.queue'));
    await it.shot('queue');
    await it.tap('[data-queue="remove"]'); await sleep(200);
    await it.tap('[data-queue="sendNow"]'); await sleep(200);
    const now = (await it.calls('sessions.queueSendNow')).at(-1);
    say((await it.calls('sessions.queueRemove')).length === 1 && now && now.delivery === 'now' && /1 message queued/.test(await it.text('.queue')), 'one is removed, one sent now', JSON.stringify(now));
    await it.tap('[data-queue="clear"]'); await sleep(200);
    say(!await it.has('.queue'), 'and the rest cleared');
  }
  await it.quiet('the queue');

  // ── "Allow this site?" ──────────────────────────────────────────────────
  await it.open('', '[data-id="site"]');
  const waits = await it.text('[data-id="site"]');
  say(/Open https:\/\/docs\.example\.com in its browser\?|Allow a site\?/.test(waits), 'the list says a site waits', waits);
  await it.open('#/s/site', '[data-site-ask]');
  const asked = await it.text('[data-site-ask]');
  say(/https:\/\/docs\.example\.com/.test(asked) && /Answer on your computer/.test(asked) && !await it.has('[data-site]'), 'the site is named, and where to answer', asked);
  say(scope === 'operator' ? /Settings → Remote → Paired devices/.test(asked) : /paired with Full control/.test(asked), 'and how this phone could', asked);
  say(/A site is waiting/.test(await it.text('[data-line]')), 'under the chat too', await it.text('[data-line]'));
  if (scope !== 'view') say(await it.has('[data-stop]'), 'the agent can still be stopped');
  await it.shot('site-computer');
  // The owner turns it on at the computer: the open page hears of it.
  await page.evaluate(() => { window.__maySites = true; window.__event('tickets.proposalsChanged', {}); }); await sleep(250);
  if (scope !== 'operator') say(!await it.has('[data-site]') && !(await it.calls('remote.pairingInfo')).length, 'which only Full control can be given');
  else {
    say(await it.has('[data-site="yes"]') && await it.has('[data-site="no"]') && !/Settings →/.test(await it.text('[data-site-ask]')), 'allowed by the owner, it has the buttons', await it.text('[data-site-ask]'));
    await it.shot('site');
    await it.tap('[data-site="yes"]');
    say(!(await it.calls('browser.decideSite')).length, 'which take no tap the moment they come up');
    await sleep(900);
    // Answered at the computer, and another asked meanwhile.
    const next = (id, site) => page.evaluate(([id, site]) => { const s = window.__rows.find((r) => r.sessionId === 'site'); s.browserAsk = { id, site, at: Date.now() }; window.__event('sessions.snapshot', { ...s }); }, [id, site]);
    await next('q-2', 'https://other.example.net:8443'); await sleep(150);
    await it.tap('[data-site="yes"]');
    say(!(await it.calls('browser.decideSite')).length && /other\.example\.net:8443/.test(await it.text('[data-site-ask]')), 'nor does the next question’s card');
    await sleep(900);
    await it.tap('[data-site="yes"]'); await sleep(200);
    say(JSON.stringify(await it.calls('browser.decideSite')) === '[{"sessionId":"site","id":"q-2","allow":true,"remember":false}]', 'Allow once answers the question shown', JSON.stringify(await it.calls('browser.decideSite')));
    say(!await it.has('[data-site-ask]'), 'and its card goes');
    await next('q-3', 'https://third.example.org'); await sleep(1000);
    await it.tap('[data-site="no"]'); await sleep(200);
    say((await it.calls('browser.decideSite')).at(-1).allow === false && !await it.has('[data-site-ask]'), 'so does Don’t allow');
    // The right goes while the card is up.
    await next('q-4', 'https://fourth.example.org'); await sleep(200);
    await page.evaluate(() => { window.__maySites = false; window.__event('tickets.proposalsChanged', {}); }); await sleep(250);
    say(await it.has('[data-site-ask]') && !await it.has('[data-site]'), 'taken away, the buttons go at once');
  }
  await it.quiet('a site to allow');

  // ── a computer that does not answer ─────────────────────────────────────
  await page.clock.install();
  await it.open('#/s/live', '.files');
  await page.evaluate(() => { window.__down = true; window.__socket.readyState = 3; window.__socket.onclose({ code: 1006 }); });
  await page.clock.runFor(5000);
  say(/Reconnecting…/.test(await it.text('[data-line]')) && !await it.has('[data-away]'), 'a short break reconnects', await it.text('[data-line]'));
  await page.clock.runFor(17000);
  const gone = await it.text('[data-cards]');
  say(/Your computer hasn’t answered since .+ It may be asleep, or Workspacer may be closed\./.test(gone) && /Not answering/.test(await it.text('[data-line]')), 'a long one says why', gone);
  await it.shot('away');
  await page.evaluate(() => { location.hash = ''; }); await page.clock.runFor(500);
  say(/hasn’t answered since/.test(await it.text('[data-away]')), 'on the list too');
  await it.shot('away-list');
  await page.evaluate(() => { window.__down = false; });
  await it.tap('[data-away] [data-retry]'); await page.clock.runFor(3000);
  say(!await it.has('[data-away]'), 'and goes once it answers');
  await page.context().close();
}));

await browser.close();
server.close();
if (failures.length) { console.error(`test-mobile-next-pairings: ${failures.length} of ${checks} checks failed:\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-pairings: ${checks} checks as Read-only, Triage and Full control`);
process.exit(0);
