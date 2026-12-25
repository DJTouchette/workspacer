#!/usr/bin/env bun
// The scripted hub: serves every state in states.mjs on one bus, plus the phone
// page's own files, so both clients draw the same conversations.
//
//   PORT=7799 WKS_WEB_DIR=<assets/web> bun scripts/chat-states/hub.mjs
import fs from 'node:fs';
import path from 'node:path';
import { STATES, stamped } from './fleet.mjs';
import { sidebarOf } from '../combined/scripts/mobile-next-sidebar.mjs';

const WEB = path.resolve(process.env.WKS_WEB_DIR || path.join(import.meta.dir, '../combined/services/hub-rs/assets/web'));
const now = Date.now();
const T='diff --git a/tests/sleep.rs b/tests/sleep.rs\nnew file mode 100644\n--- /dev/null\n+++ b/tests/sleep.rs\n@@ -0,0 +1,7 @@\n+#[test]\n+fn carries_on_after_a_sleep() {\n+    let queue = Queue::half_done();\n+    queue.sleep();\n+    queue.wake();\n+    assert_eq!(queue.next(), 4);\n+}\n';
const BR=()=>{const base={name:'origin/main',ref:'refs/remotes/origin/main',commit:'5dfbc77a'.repeat(5),ahead:2,source:'closest'};const f=(path,status,added,deleted,u)=>({path,oldPath:null,status,added,deleted,uncommitted:u,untracked:false});return {branch:'fix-sleep',head:'4f2a9c1d'.repeat(5),base,bases:[base],files:[f('docs/uploads.md','M',12,3,false),f('src/queue.rs','M',7,1,true),f('src/wake.rs','M',21,4,false),f('tests/sleep.rs','A',7,0,true)],added:47,deleted:8,commits:2}};
const J=(id,name,trigger,action,m={})=>({id,name,enabled:true,trigger,action,createdAt:now-9e8,updatedAt:now-9e7,...m});
const run=(j,ago)=>({jobId:j,id:'r'+j,startedAt:now-ago,finishedAt:now-ago+42e3,status:'ok',ok:true});
const JOBS=[J('j0','Triage new crash reports',{kind:'daily',at:'08:30'},{kind:'agent',cwd:'/home/dev/acme/uploader',prompt:'Read the crash reports from the last day and group them.'},{enabled:false,proposedBy:'s-upload'}),
 J('j1','Update dependencies',{kind:'daily',at:'07:00'},{kind:'agent',cwd:'/home/dev/acme/uploader',prompt:'Update what is safe to update.'},{nextRunAt:now+6*36e5,lastRun:run('j1',18*36e5)}),
 J('j2','Check the staging site',{kind:'interval',everyMinutes:60},{kind:'command',command:'./scripts/check-staging.sh',cwd:'/home/dev/acme/web'},{nextRunAt:now+14*6e4,lastRun:run('j2',46*6e4)})];
const NAMES={sonnet:'Sonnet',haiku:'Haiku','gpt-5.6-codex':'GPT-5.6 Codex'};
const TRI={version:1,pinned:{},later:{},done:{'s-deps':{at:now}},resurfaced:{}};
const DIFF="diff --git a/src/queue.rs b/src/queue.rs\n--- a/src/queue.rs\n+++ b/src/queue.rs\n@@ -84,9 +84,14 @@ impl Queue {\n     /// Called when the machine wakes.\n     fn resume_chunk(&mut self) {\n-        self.next = 0;\n+        // Two wakes in a row must not send a chunk twice.\n+        if self.resuming {\n+            return;\n+        }\n+        // Carry on after the last finished chunk.\n+        self.next = self.finished + 1;\n+        self.wake.notify_one();\n     }\n \n     fn finish(&mut self, chunk: usize) {\n";
const never = () => new Promise(() => {});
// A long chat for scrolling measurements, not a state to look at.
const LONG = { id: 'bench-long', items: Array.from({ length: 1200 }, (_, i) => (i % 2
  ? { kind: 'assistant_text', message_id: `lm${i}`, text: `## Step ${i}\n\nThe queue keeps its place and \`resume_chunk\` carries on.\n\n- One\n- Two\n\n| A | B |\n|---|---|\n| 1 | 2 |`, ago: 90000 - i * 60 }
  : { kind: 'user_message', message_id: `lu${i}`, text: `Check step ${i} and tell me what you find in the queue.`, ago: 90000 - i * 60 })) };
const states = new Map([...STATES, LONG].map((s) => [s.id, { ...s, items: stamped(s.items, now).map((it, i) => ({ seq: i + 1, ...it })), reactions: s.reactions || [] }]));

const session = (s) => ({ sessionId: s.id, label: s.title || s.id, cwd: '/home/dev/acme/uploader', provider: 'claude', model: 'claude-model-a', transport: 'stream', status: 'active',
  mode: 'input', ambientState: 'idle', lastActivity: now - 60000, updatedAt: now - 60000, startedAt: now - 3600000, lastActivity: now - (s.items.at(-1)?.ago||60)*1000, created_at: new Date(now - 3600000).toISOString(), subagents: [], ...s.row });
const workers = [];

// A made-up screenshot: a progress bar that stopped.
const png = fs.readFileSync(path.join(import.meta.dir, '../combined/scripts/chat-states/progress.png')).toString('base64');

function conversation(s, p) {
  let items = s.items;
  const before = p.beforeSeq || 0;
  if (before) items = items.filter((x) => x.seq < before);
  if (p.sinceSeq) items = items.filter((x) => x.seq > p.sinceSeq);
  // Small pages where one is to be waited for, so its top is near.
  if (p.limit) items = items.slice(s.older === 'hold' ? -24 : -p.limit);
  return { seq: s.items.length, first_seq: 1, window_first_seq: items.length ? items[0].seq : 1, items, reactions: { version: JSON.stringify(s.reactions), items: s.reactions }, ...(before ? { before } : {}) };
}
async function answer(ws, method, p = {}) {
  const s = states.get(p.sessionId);
  switch (method) {
    case 'sessions.snapshots': {
      // Only the state on show: a sidebar with every state in it would differ between runs.
      const rows = [...states.values()].filter((x) => x.id!=='bench-long').map(session).concat([]);
      return ws.data.phone ? { rows, same: [], hashes: {} } : rows;
    }
    case 'sessions.conversation':
      if (!s) return { seq: 0, first_seq: 1, window_first_seq: 1, items: [] };
      if (p.beforeSeq && s.older === 'hold') return never();
      return conversation(s, p);
    case 'sessions.sendMessage':
      if (s && s.reply === 'hold') return never();
      if (s && s.reply === 'fail') throw new Error('the agent did not take the message');
      return { ok: true };
    case 'sessions.react':
      s.reactions = s.reactions.filter((r) => r.message_id !== p.messageId || r.by !== 'user').concat(p.emoji ? [{ message_id: p.messageId, by: 'user', emoji: p.emoji }] : []);
      return { ok: true, emoji: p.emoji };
    case 'fs.readImage': return { dataUrl: `data:image/png;base64,${png}` };
    case 'config.get': return { projects: {}, ui: { simpleChat: (states.get(ws.data.only) || {}).simple !== false } };
    case 'sessionOpen.get': return { version: 1, open: Object.fromEntries([...states.keys()].map((id) => [id, now])), ended: {} };
    case 'sessionTriage.get': return TRI;
    case 'sessionArchive.get': return { version: 1, archived: {} };
    case 'federation.peers': case 'nodes.list': case 'providers.models': return [];
    case 'usage.report': { const t=Math.floor(now/1000), w=(v,r,s,e)=>({used_percent:{state:'ok',value:v},resets_at:t+r,is_current:true,pace:{known:true,state:s,expectedPct:e}}); const acc=(a,b)=>[{account:'',label:'default',is_default:true,fresh:true,windows:{five_hour:a,seven_day:b}}]; return {generated_at:t,evaluated_at:t,valid_until:t+60,providers:[{provider:'claude',accounts:acc(w(42,8040,'on_track',45),w(38,3e5,'on_track',40))},{provider:'codex',accounts:acc(w(61,7400,'ahead',52),w(33,2e5,'on_track',40))}]}; }
    case 'sessionSeen.get': return { version: 1, unseen: { 's-search': now-95*60000 } };
    case 'git.branchChanges': return BR(p);
    case 'git.branchDiff': return { diff: p.path==='tests/sleep.rs'?T:DIFF };
    case 'git.numstat': return { files:[{path:'src/queue.rs',added:7,deleted:1},{path:'tests/sleep.rs',added:8,deleted:0}] };
    case 'git.log': return { commits:[{hash:'4f2a9c1',subject:'Carry on after the last finished chunk',authoredAt:Math.floor(now/1000)-600}] };
    case 'jobs.list': return { jobs: JOBS };
    case 'jobs.history': return { runs: JOBS.filter(j=>j.lastRun).map(j=>j.lastRun) };
    case 'sidebar.get': { const rows=[...states.values()].filter(x=>x.id!=='juno'&&x.id!=='bench-long').map(session); const sb=sidebarOf(rows,{view:process.env.VIEW||'status',version:1,unseen:['s-search'],triage:TRI}); for(const r of rows){const x=sb.rows[r.sessionId]; if(x) x.model=NAMES[r.model]||''; if(r.mode==='question'&&x) x.status='Needs your input';} return sb; }
    case 'sidebar.settings': return { version: 1, view: process.env.VIEW||'status', firstTidyDecided: true, cleared: {} };
    case 'lookout.status': return { state: 'needsYou', name: 'Juno', sessionId: 'juno', unread: 1, summaries: true, counts: { needsYou: 2, working: 3 }, line: '2 need you, 3 working' };
    case 'git.status': return { branch:'fix-sleep', upstream:'origin/fix-sleep', ahead:1, behind:0, root:p.cwd, files:[{path:'src/queue.rs',staged:' ',unstaged:'M'},{path:'tests/sleep.rs',staged:'A',unstaged:' '}] };
    case 'git.diff': return { diff: DIFF, path: 'src/queue.rs' };
    default: if (process.env.LOG) console.log(method, JSON.stringify(p)); return {};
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
