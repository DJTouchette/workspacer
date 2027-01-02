#!/usr/bin/env bun
// The scripted hub: serves every state in states.mjs on one bus, plus the phone
// page's own files, so both clients draw the same conversations.
//
//   PORT=7799 WKS_WEB_DIR=<assets/web> bun scripts/chat-states/hub.mjs
import fs from 'node:fs';
import path from 'node:path';
import { STATES, stamped } from './states.mjs';

const WEB = path.resolve(process.env.WKS_WEB_DIR || path.join(import.meta.dir, '../../services/hub-rs/assets/web'));
const now = Date.now();
const never = () => new Promise(() => {});
// A long chat for scrolling measurements, not a state to look at.
const LONG = { id: 'bench-long', items: Array.from({ length: 1200 }, (_, i) => (i % 2
  ? { kind: 'assistant_text', message_id: `lm${i}`, text: `## Step ${i}\n\nThe queue keeps its place and \`resume_chunk\` carries on.\n\n- One\n- Two\n\n| A | B |\n|---|---|\n| 1 | 2 |`, ago: 90000 - i * 60 }
  : { kind: 'user_message', message_id: `lu${i}`, text: `Check step ${i} and tell me what you find in the queue.`, ago: 90000 - i * 60 })) };
const states = new Map([...STATES, LONG].map((s) => [s.id, { ...s, items: stamped(s.items, now).map((it, i) => ({ seq: i + 1, ...it })), reactions: s.reactions || [] }]));

const session = (s) => ({ sessionId: s.id, label: s.title || s.id, cwd: '/home/dev/acme/uploader', provider: 'claude', model: 'claude-opus-5-6', transport: 'stream', status: 'active',
  mode: 'input', ambientState: 'idle', lastActivity: now - 60000, updatedAt: now - 60000, startedAt: now - 3600000, created_at: new Date(now - 3600000).toISOString(), subagents: [], ...s.row });
const workers = [['worker-1', 'Upload queue review'], ['worker-2', 'Docs pass']].map(([sessionId, label]) => ({ ...session({ id: sessionId, title: label }), parentSessionId: 'other-fleet' }));

// A made-up screenshot: a progress bar that stopped.
const png = fs.readFileSync(path.join(import.meta.dir, 'progress.png')).toString('base64');

function conversation(s, p) {
  let items = s.items;
  const before = p.beforeSeq || 0;
  if (before) items = items.filter((x) => x.seq < before);
  if (p.sinceSeq) items = items.filter((x) => x.seq > p.sinceSeq);
  // Small pages where one is to be waited for, so its top is near.
  if (p.limit) items = items.slice(s.older === 'hold' ? -24 : -p.limit);
  return { seq: s.items.length, first_seq: 1, window_first_seq: items.length ? items[0].seq : 1, items, item_ids: items.map((x) => x.seq), reactions: { version: JSON.stringify(s.reactions), items: s.reactions }, ...(before ? { before } : {}) };
}
async function answer(ws, method, p = {}) {
  const s = states.get(p.sessionId);
  switch (method) {
    case 'sessions.snapshots': {
      // Only the state on show: a sidebar with every state in it would differ between runs.
      const rows = [...states.values()].filter((x) => !ws.data.only || x.id === ws.data.only).map(session).concat(ws.data.only && ws.data.only !== 'other-fleet' && !(states.get(ws.data.only) || {}).workers ? [] : workers);
      return ws.data.phone ? { rows, same: [], hashes: {} } : rows;
    }
    case 'sessions.conversation':
      if (!s) return { seq: 0, first_seq: 1, window_first_seq: 1, items: [] };
      if (p.beforeSeq && s.older === 'hold') return never();
      return conversation(s, p);
    // `changed`: what the engine says of an older turn; `recorded`: one it has with git.
    case 'sessions.changedFiles': return s.changed || { files: [], more: 0 };
    case 'sessions.checkpoints': return s && s.recorded ? { available: true, enabled: true, repo: '/home/dev/acme/uploader', turns: s.recorded.map((r, i) => ({ turn: i + 1, complete: true, startedAt: now - r.ago * 1000, files: r.files.length, insertions: r.files.reduce((n, f) => n + f.insertions, 0), deletions: r.files.reduce((n, f) => n + f.deletions, 0) })) } : {};
    case 'sessions.turnDiff': return { files: s.recorded[p.turn - 1].files, patch: '', truncated: false };
    case 'sessions.sendMessage':
      if (s && s.reply === 'hold') return never();
      if (s && s.reply === 'fail') throw new Error('the agent did not take the message');
      return { ok: true };
    case 'sessions.react':
      s.reactions = s.reactions.filter((r) => r.message_id !== p.messageId || r.by !== 'user').concat(p.emoji ? [{ message_id: p.messageId, by: 'user', emoji: p.emoji }] : []);
      return { ok: true, emoji: p.emoji };
    case 'sessionRead.get': return { sessionId: p.sessionId, at: s && s.seen ? now - s.seen * 1000 : null };
    case 'sessionRead.mark': return { sessionId: p.sessionId, at: Date.now() };
    case 'fs.readImage': return { dataUrl: `data:image/png;base64,${png}` };
    case 'config.get': return { projects: {}, ui: { simpleChat: (states.get(ws.data.only) || {}).simple !== false } };
    case 'sessionOpen.get': return { version: 1, open: Object.fromEntries([...states.keys()].map((id) => [id, now])), ended: {} };
    case 'sessionTriage.get': return { version: 1, pinned: {}, later: {}, done: {}, resurfaced: {} };
    case 'sessionArchive.get': return { version: 1, archived: {} };
    case 'federation.peers': case 'nodes.list': case 'providers.models': return [];
    default: return {};
  }
}

const TYPES = { html: 'text/html; charset=utf-8', js: 'application/javascript', css: 'text/css', svg: 'image/svg+xml', woff2: 'font/woff2', webmanifest: 'application/manifest+json', png: 'image/png' };
const server = Bun.serve({
  port: Number(process.env.PORT || 7799), hostname: '127.0.0.1',
  fetch(req, srv) {
    const url = new URL(req.url);
    // Which state a client is on: /bus/<state> from native, a cookie from the phone page.
    if (url.pathname.startsWith('/bus')) {
      const only = url.pathname.split('/')[2] || (/state=([\w-]+)/.exec(req.headers.get('cookie') || '') || [])[1] || '';
      return srv.upgrade(req, { data: { only, phone: url.searchParams.has('rows'), topics: new Set() } }) ? undefined : new Response('', { status: 400 });
    }
    if (url.pathname === '/auth/pair') return Response.json({ paired: true });
    let p = url.pathname.endsWith('/') ? url.pathname + 'index.html' : url.pathname;
    const file = path.join(WEB, path.normalize(p));
    if (!file.startsWith(WEB) || !fs.existsSync(file)) return new Response('', { status: 404 });
    return new Response(fs.readFileSync(file), { headers: { 'content-type': TYPES[file.split('.').pop()] || 'application/octet-stream' } });
  },
  websocket: {
    open(ws) { ws.send(JSON.stringify({ op: 'hello', scope: 'operator', hubProtocol: 2, methods: ['*'] })); },
    async message(ws, raw) {
      const f = JSON.parse(raw);
      const event = (type, data) => ws.send(JSON.stringify({ op: 'event', event: { type, data } }));
      if (f.op === 'subscribe') {
        ws.send(JSON.stringify({ op: 'subscribed', topics: f.topics }));
        for (const t of f.topics) {
          const s = t.startsWith('sessions.conversation.') && states.get(t.slice('sessions.conversation.'.length));
          if (!s) continue;
          event(t, { ready: true });
          // The rest of a streaming reply, once, a moment after the chat is up.
          if (s.stream) setTimeout(() => event(t, { session_id: s.id, seq: s.items.length + 1, reset: false, items: [{ ...s.items.at(-1), seq: s.items.length + 1, text: s.stream }] }), 1500);
        }
      }
      if (f.op !== 'call') return;
      try { const result = await answer(ws, f.method, f.params); ws.send(JSON.stringify({ op: 'result', id: f.id, result })); }
      catch (e) { ws.send(JSON.stringify({ op: 'error', id: f.id, error: e.message })); }
    },
  },
});
console.log(`chat-states hub on ${server.port}`);
