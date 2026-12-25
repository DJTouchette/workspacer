#!/usr/bin/env bun
// A scripted hub for the website's pictures: answers the native app and the
// phone page (/m-next) from story.mjs, and serves the phone page's own files.
// Nothing runs, nothing is read from this computer and nothing is sent.
//
//   PORT=7820 bun scripts/landing-shots/hub.mjs      LOG=1 prints calls it has no answer for
//
// A client names the session it opens (/bus/<session>, or a `state` cookie on
// the phone), which decides the sidebar it gets: `view` in story.mjs.
import fs from 'node:fs';
import path from 'node:path';
import { stamped } from '../chat-states/states.mjs';
import { sidebarOf } from '../mobile-next-sidebar.mjs';
import * as story from './story.mjs';

const { now } = story;
const WEB = path.resolve(process.env.WKS_WEB_DIR || path.join(import.meta.dir, '../../services/hub-rs/assets/web'));
const sessions = new Map(story.SESSIONS.map((s) => [s.id, { reactions: [], ...s, items: stamped(s.items, now).map((it, i) => ({ seq: i + 1, ...it })) }]));

const row = (s) => {
  const [first, last] = [s.items[0], s.items.at(-1)].map((it) => Date.parse(it.timestamp));
  return { sessionId: s.id, label: s.title, provider: 'claude', transport: 'stream', status: 'active', mode: 'input', ambientState: 'idle', subagents: [],
    startedAt: first, created_at: new Date(first).toISOString(), updatedAt: last, lastActivity: last, ...s.row };
};
const rows = () => [...sessions.values()].map(row);

/** The phone page draws the sidebar the hub folds; the desktop app folds its own. */
function sidebar(view) {
  // In Triage the assistant has its own row above the list; in Status it is in it.
  const fleet = rows().filter((r) => view !== 'triage' || !r.lookout).sort((a, b) => b.lastActivity - a.lastActivity);
  const out = sidebarOf(fleet, { view, unseen: Object.keys(story.UNSEEN), triage: story.TRIAGE });
  for (const r of fleet) {
    out.rows[r.sessionId].model = story.MODEL_NAMES[r.model] || '';
    if (r.mode === 'question') out.rows[r.sessionId].status = 'Needs your input';
  }
  return out;
}
function usage() {
  const at = Math.floor(now / 1000);
  const window = (value, left, state, expectedPct) => ({ used_percent: { state: 'ok', value }, resets_at: at + left, is_current: true, pace: { known: true, state, expectedPct } });
  const account = (five_hour, seven_day) => [{ account: '', label: 'default', is_default: true, fresh: true, windows: { five_hour, seven_day } }];
  return { generated_at: at, evaluated_at: at, valid_until: at + 3600, providers: [
    { provider: 'claude', accounts: account(window(42, 9900, 'on_track', 45), window(38, 3e5, 'on_track', 40)) },
    { provider: 'codex', accounts: account(window(51, 7400, 'on_track', 59), window(33, 2e5, 'on_track', 40)) }] };
}
function conversation(s, { beforeSeq, sinceSeq, limit }) {
  let items = s.items;
  if (beforeSeq) items = items.filter((x) => x.seq < beforeSeq);
  if (sinceSeq) items = items.filter((x) => x.seq > sinceSeq);
  if (limit) items = items.slice(-limit);
  return { seq: s.items.length, first_seq: 1, window_first_seq: items[0]?.seq ?? 1, items, reactions: { version: '1', items: s.reactions }, ...(beforeSeq ? { before: beforeSeq } : {}) };
}
function history({ query = '' }) {
  const live = rows().filter((r) => !r.lookout).map((r) => {
    const { items } = sessions.get(r.sessionId);
    const count = (kind) => items.filter((it) => it.kind === kind).length;
    return { ...r, name: r.label, title: r.label, onSidebar: true, transcriptCopy: true, firstPrompt: items[0].text, userPrompts: count('user_message'), toolCalls: count('tool_use') };
  });
  const match = (r) => `${r.name} ${r.cwd} ${r.firstPrompt}`.toLowerCase().includes(query.toLowerCase());
  return { sessions: [...live, ...story.HISTORY].filter(match).sort((a, b) => b.updatedAt - a.updatedAt) };
}

const answers = {
  'sessions.snapshots': (p, ws) => (ws.data.phone ? { rows: rows(), same: [], hashes: {} } : rows()),
  'sessions.conversation': (p) => { const s = sessions.get(p.sessionId); return s ? conversation(s, p) : { seq: 0, first_seq: 1, window_first_seq: 1, items: [] }; },
  'sessions.history': history,
  'sessions.recent': () => rows(),
  'sessionOpen.get': () => ({ version: 1, open: Object.fromEntries([...sessions.keys()].map((id) => [id, now])), ended: {} }),
  'sessionTriage.get': () => story.TRIAGE,
  'sessionArchive.get': () => ({ version: 1, archived: {} }),
  'sessionSeen.get': () => ({ version: 1, unseen: story.UNSEEN }),
  'sidebar.get': (p, ws) => sidebar(ws.data.view),
  'sidebar.settings': (p, ws) => ({ version: 1, view: ws.data.view, firstTidyDecided: true, cleared: {} }),
  'lookout.status': () => ({ state: 'needsYou', name: 'Juno', sessionId: 'juno', unread: 0, summaries: true, counts: { needsYou: 2, working: 3 }, line: '2 need you, 3 working' }),
  'usage.report': usage,
  'usage.refresh': usage,
  'config.get': () => ({ projects: story.PROJECTS, ui: { simpleChat: true } }),
  'projectGroups.list': () => ({ revision: 1, groups: story.GROUPS }),
  'projectLinks.list': () => ({ links: [] }),
  'projectLinks.matrix': () => ({ projects: [] }),
  'federation.peers': () => [],
  'nodes.list': () => [],
  'launch.models': ({ provider }) => (!provider || provider === 'claude'
    ? { aliases: ['Sonnet', 'Opus', 'Haiku'].map((label) => ({ model: label.toLowerCase(), label, contextWindow: 200000 })) }
    : [{ id: 'gpt-5.6-codex', label: 'GPT-5.6 Codex', default: true, effortLevels: ['low', 'medium', 'high'], defaultEffort: 'medium' }]),
  'launch.providers': () => ['claude', 'codex'].map((provider) => ({ provider, found: true, customBin: '', resolvedPath: `/home/dev/.local/bin/${provider}` })),
  'launch.providerReadiness': () => ({ state: 'ready' }),
  'terminals.shells': () => ({ platform: 'unix', default: '/bin/zsh', shells: [{ name: 'default', path: '', label: 'Default ($SHELL)' }, { name: 'zsh', path: '/bin/zsh', label: 'Zsh' }] }),
  'terminals.create': () => ({ sessionId: 'terminal' }),
  'sessions.attachTerminal': (p, ws) => { ws.data.event(`pty.bytes.${p.sessionId}`, Buffer.from(story.TERMINAL).toString('base64')); return { ok: true }; },
  'git.status': ({ cwd }) => story.gitStatus(cwd),
  'git.branchChanges': () => story.BRANCH,
  'git.branchDiff': (p) => ({ diff: story.DIFFS[p.path] || story.DIFFS['src/queue.rs'] }),
  'git.diff': (p) => ({ diff: story.DIFFS[p.path] || '', path: p.path }),
  'git.numstat': () => ({ files: story.BRANCH.files.filter((f) => f.uncommitted).map(({ path, added, deleted }) => ({ path, added, deleted })) }),
  'git.log': () => ({ commits: story.COMMITS }),
  // A real hub shows jobs to its owner only, never to a paired phone.
  'jobs.list': (_params, ws) => ({ jobs: ws.data.phone ? [] : story.jobs() }),
  'jobs.history': ({ id }) => ({ runs: story.RUNS.filter((r) => !id || r.jobId === id) }),
  'tickets.providers': () => story.TICKET_PROVIDERS,
  'tickets.mine': () => ({ tickets: story.TICKETS, truncated: false }),
  'tickets.search': () => ({ tickets: story.TICKETS, truncated: false }),
  'tickets.get': ({ key }) => story.TICKETS.find((t) => t.key === key),
  'tickets.transitions': () => ({ transitions: story.TICKET_MOVES }),
  'tickets.projects': () => ({ projects: [{ key: 'UP', name: 'Uploader' }, { key: 'WEB', name: 'Web app' }], truncated: false }),
  'tickets.issueTypes': () => ({ issueTypes: ['Bug', 'Story', 'Task'].map((name, i) => ({ id: String(i + 1), name, subtask: false })) }),
  'tickets.proposals': () => ({ proposals: [] }),
  'tickets.proposalStatus': () => ({ waiting: 0, sessions: {}, mayDecide: true }),
  'remote.tailscaleInfo': () => story.REMOTE.tailscale,
  'remote.pairingInfo': () => ({ scope: 'operator', canManageTokens: true }),
  'remote.tokensList': () => story.REMOTE.devices,
  'remote.pairingCode': () => story.REMOTE.code(),
  'push.list': () => [],
};
function answer(ws, method, params) {
  if (answers[method]) return answers[method](params, ws);
  if (process.env.LOG) console.log('no answer for', method, JSON.stringify(params));
  return {};
}

const TYPES = { html: 'text/html; charset=utf-8', js: 'application/javascript', css: 'text/css', svg: 'image/svg+xml', woff2: 'font/woff2', webmanifest: 'application/manifest+json', png: 'image/png' };
const server = Bun.serve({
  port: Number(process.env.PORT || 7820), hostname: '127.0.0.1',
  fetch(req, srv) {
    const url = new URL(req.url);
    if (url.pathname.startsWith('/bus')) {
      const id = url.pathname.split('/')[2] || (/state=([\w-]+)/.exec(req.headers.get('cookie') || '') || [])[1];
      const { view = 'status' } = sessions.get(id) || {};
      return srv.upgrade(req, { data: { view, phone: url.searchParams.has('rows') } }) ? undefined : new Response('', { status: 400 });
    }
    if (url.pathname === '/auth/pair') return Response.json({ paired: true });
    const file = path.join(WEB, path.normalize(url.pathname.endsWith('/') ? `${url.pathname}index.html` : url.pathname));
    if (!file.startsWith(WEB) || !fs.existsSync(file)) return new Response('', { status: 404 });
    return new Response(fs.readFileSync(file), { headers: { 'content-type': TYPES[file.split('.').pop()] || 'application/octet-stream' } });
  },
  websocket: {
    open(ws) {
      ws.data.event = (type, data) => ws.send(JSON.stringify({ op: 'event', event: { type, data } }));
      ws.send(JSON.stringify({ op: 'hello', scope: 'operator', hubProtocol: 2, methods: ['*'] }));
    },
    message(ws, raw) {
      const f = JSON.parse(raw);
      if (f.op === 'subscribe') {
        ws.send(JSON.stringify({ op: 'subscribed', topics: f.topics }));
        for (const t of f.topics) if (t.startsWith('sessions.conversation.')) ws.data.event(t, { ready: true });
      }
      if (f.op === 'call') ws.send(JSON.stringify({ op: 'result', id: f.id, result: answer(ws, f.method, f.params || {}) ?? {} }));
    },
  },
});
console.log(`landing-shots hub on ${server.port}`);
