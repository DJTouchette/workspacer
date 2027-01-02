#!/usr/bin/env node
// /m-next's data layer (assets/web/m-next/js/store.js) against a scripted hub
// over a fake socket and a controlled clock. It proves the client reads only
// what changed or what is on screen:
//   - the fleet is read slim (`view: "fleet"`) with the hashes it holds, rows
//     the hub names in `same` are kept as held, and a row in neither is gone
//   - a row a live event changed is never vouched for by its old hash
//   - an older hub's plain array still reads as a full list
//   - the 25s reconcile stands down while events arrive, but not forever
//   - refresh() rereads every row
//   - a chat opens on one small page, fetches older pages only when asked,
//     polls fast only while its agent works, and not at all while hidden
//   - a chat opened before the first list is read with it, a reconnect reads
//     what the open chat missed, and a slow linked machine holds nothing back
//   - an approval or answer names the card it was made on
import fs from 'node:fs';
import path from 'node:path';
import { mock } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const JS = path.join(ROOT, 'services/hub-rs/assets/web/m-next/js');
mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: 1_000_000 });

// ── the scripted hub ──────────────────────────────────────────────────────
const calls = [];
const replies = new Map();     // method -> (params) => result
const reply = (method, fn) => replies.set(method, fn);
let socket = null, sockets = 0, open_ = null;   // the last dialled; how many; the last opened
class FakeSocket {
  static CONNECTING = 0; static OPEN = 1; static CLOSED = 3;
  constructor() {
    this.readyState = 0;
    socket = this;
    sockets++;
    setTimeout(() => {
      if (this.readyState === 3) return;
      this.readyState = 1;
      open_ = this;
      this.onopen && this.onopen();
      this.frame({ op: 'hello', scope: 'operator', methods: [] });
    }, 0);
  }
  frame(f) { this.onmessage && this.onmessage({ data: JSON.stringify(f) }); }
  send(text) {
    const f = JSON.parse(text);
    if (f.op === 'subscribe') { setTimeout(() => this.frame({ op: 'subscribed', topics: f.topics }), 0); return; }
    if (f.op !== 'call') return;
    calls.push({ method: f.method, params: f.params });
    const fn = replies.get(f.method);
    const result = fn ? fn(f.params) : null;
    // A reply may be a promise: a provider that is slow to answer.
    Promise.resolve(result).then((value) => setTimeout(() => this.frame({ op: 'result', id: f.id, result: value }), 0));
  }
  close() { this.readyState = 3; }
}
const handlers = new Map();
const target = () => ({
  addEventListener(type, fn) { if (!handlers.has(type)) handlers.set(type, []); handlers.get(type).push(fn); },
});
const store = new Map([['hubToken', 't0k']]);
globalThis.WebSocket = FakeSocket;
globalThis.location = { search: '', protocol: 'https:', host: 'hub.example', hostname: 'hub.example' };
globalThis.localStorage = {
  getItem: (k) => (store.has(k) ? store.get(k) : null),
  setItem: (k, v) => store.set(k, String(v)),
  removeItem: (k) => store.delete(k),
};
globalThis.document = Object.assign(target(), { visibilityState: 'visible', getElementById: () => null, createElement: () => ({}) });
globalThis.window = target();
globalThis.requestAnimationFrame = (fn) => setTimeout(fn, 16);
const fire = (type) => { for (const fn of handlers.get(type) || []) fn({}); };

const settle = async (ms = 50) => {
  for (let left = ms; left > 0; left -= 10) {
    mock.timers.tick(Math.min(10, left));
    for (let i = 0; i < 5; i++) await new Promise((r) => setImmediate(r));
  }
};
const callsOf = (method) => calls.filter((c) => c.method === method);
const failures = [];
const check = (name, ok, detail = '') => { if (!ok) failures.push(name + (detail ? ': ' + detail : '')); };

// The hub's fleet. A hash is anything stable per row content here.
let fleet = {
  a: { sessionId: 'a', mode: 'idle', provider: 'claude', transport: 'stream' },
  b: { sessionId: 'b', mode: 'working', provider: 'claude', transport: 'stream' },
};
const hashOf = (row) => 'h' + JSON.stringify(row).length + ':' + row.mode;
let legacy = false;
reply('sessions.snapshots', (p) => {
  const rows = Object.values(fleet);
  if (legacy) return rows;
  const known = (p && p.known) || {};
  const out = { rows: [], same: [], hashes: {} };
  for (const r of rows) {
    const h = hashOf(r);
    if (known[r.sessionId] === h) out.same.push(r.sessionId);
    else { out.rows.push(r); out.hashes[r.sessionId] = h; }
  }
  return out;
});
reply('federation.peers', () => []);

const S = await import(pathToFileURL(path.join(JS, 'store.js')).href);
const { connect } = await import(pathToFileURL(path.join(JS, 'bus.js')).href);

// 1. First read: slim, nothing known, every row sent.
connect();
await settle();
const first = callsOf('sessions.snapshots').at(-1);
check('the fleet is read slim', first && first.params.view === 'fleet');
check('with nothing held, nothing is claimed', first && Object.keys(first.params.known).length === 0);
check('both rows held', S.sessions.has('a') && S.sessions.has('b'));
check('history is not read on connect with no screen showing it', callsOf('sessions.history').length === 0);

// 2. The next read claims both; the hub sends nothing back and both stay.
S.seed();
await settle();
const second = callsOf('sessions.snapshots').at(-1);
check('held rows are claimed by hash', second.params.known.a === hashOf(fleet.a) && second.params.known.b === hashOf(fleet.b),
  JSON.stringify(second.params.known));
check('rows named same are kept', S.sessions.has('a') && S.sessions.has('b'));

// 3. A live event changes b: its old hash is no longer offered.
socket.frame({ op: 'event', event: { type: 'sessions.snapshot', data: { sessionId: 'b', mode: 'idle', provider: 'claude', transport: 'stream' } } });
S.seed();
await settle();
const third = callsOf('sessions.snapshots').at(-1);
check('a row changed by an event is asked for again', !('b' in third.params.known) && third.params.known.a === hashOf(fleet.a));
check('and the hub copy wins', S.sessions.get('b').mode === 'working');

// 4. A row the hub no longer lists is dropped.
delete fleet.a;
S.seed();
await settle();
check('a row in neither rows nor same leaves', !S.sessions.has('a') && S.sessions.has('b'));

// 5. An older hub answers with the array: a full list.
legacy = true;
fleet.c = { sessionId: 'c', mode: 'idle' };
S.seed();
await settle();
check('an older hub\'s array reads as the full list', S.sessions.has('b') && S.sessions.has('c'));
legacy = false;

// 6. refresh() rereads every row.
S.seed();
await settle();
S.refresh();
await settle();
const fresh = callsOf('sessions.snapshots').at(-1);
check('refresh claims nothing, so every row is resent', Object.keys(fresh.params.known).length === 0);

// 7. The 25s reconcile stands down while events arrive, but not forever.
await settle(25_000);   // let the interval's phase settle
let reads = callsOf('sessions.snapshots').length;
const busy = setInterval(() => socket.frame({ op: 'event', event: { type: 'workflow.tick', data: {} } }), 5000);
await settle(60_000);
check('no reconcile reads while events flow', callsOf('sessions.snapshots').length === reads,
  String(callsOf('sessions.snapshots').length - reads));
await settle(70_000);
check('but one still runs within two minutes', callsOf('sessions.snapshots').length > reads);
clearInterval(busy);
await settle(30_000);
reads = callsOf('sessions.snapshots').length;
await settle(26_000);
check('quiet again, the reconcile runs every 25s', callsOf('sessions.snapshots').length === reads + 1,
  String(callsOf('sessions.snapshots').length - reads));
check('a quiet spell is proven without a spare handshake', sockets === 1, String(sockets));

// 8. A chat: one small page, older only on request, polling by activity.
fleet = { d: { sessionId: 'd', mode: 'idle', provider: 'claude', transport: 'pty' } };
S.refresh();
await settle();
let seq = 0;
reply('sessions.conversation', (p) => {
  if (p.beforeSeq) return { seq, items: [{ kind: 'user_message', text: 'old', timestamp: 1 }], first_seq: 1, window_first_seq: 400, before: p.beforeSeq };
  if (p.limit) { seq = 500; return { seq, items: [{ kind: 'user_message', text: 'hi', timestamp: 2 }], first_seq: 1, window_first_seq: 450 }; }
  return { seq, items: [] };
});
S.watchConversation('d');
await settle(100);
const open = callsOf('sessions.conversation');
check('a chat opens on one small page', open.length === 1 && open[0].params.limit === 50, JSON.stringify(open.map((c) => c.params)));
check('older items exist', S.convOf('d').hasOlder === true);
await settle(5_000);
check('no older page is fetched until the reader scrolls', !callsOf('sessions.conversation').some((c) => c.params.beforeSeq));
let polls = callsOf('sessions.conversation').length;
await settle(10_000);
check('an idle chat polls slowly', callsOf('sessions.conversation').length - polls === 1, String(callsOf('sessions.conversation').length - polls));
S.loadOlder('d');
await settle(100);
check('scrolling up fetches the page before it', callsOf('sessions.conversation').some((c) => c.params.beforeSeq === 450 && c.params.limit === 100));
// The agent starts working: its snapshot event fetches at once, then fast polls.
polls = callsOf('sessions.conversation').length;
socket.frame({ op: 'event', event: { type: 'sessions.snapshot', data: { sessionId: 'd', mode: 'working', provider: 'claude', transport: 'pty' } } });
await settle(1_100);
check('a snapshot event fetches the open chat now', callsOf('sessions.conversation').length > polls);
polls = callsOf('sessions.conversation').length;
await settle(5_000);
check('a working chat polls every second', callsOf('sessions.conversation').length - polls >= 4, String(callsOf('sessions.conversation').length - polls));
// Its reply is being written: read faster while each read brings more.
const quiet = replies.get('sessions.conversation');
reply('sessions.conversation', (p) => (p.sinceSeq ? { seq: ++seq, items: [{ kind: 'assistant_text', text: 'w' + seq + ' ' }] } : quiet(p)));
await settle(1_100);
polls = callsOf('sessions.conversation').length;
await settle(3_000);
const fast = callsOf('sessions.conversation').length - polls;
check('text that is arriving is read several times a second', fast >= 7 && fast <= 10, String(fast));
reply('sessions.conversation', quiet);
await settle(1_000);
polls = callsOf('sessions.conversation').length;
await settle(5_000);
check('and once a second again when it stops', callsOf('sessions.conversation').length - polls <= 5, String(callsOf('sessions.conversation').length - polls));
// Hidden: no polling; visible again: one read now.
document.visibilityState = 'hidden';
await settle(1_100);
polls = callsOf('sessions.conversation').length;
await settle(30_000);
check('a hidden page does not poll', callsOf('sessions.conversation').length === polls, String(callsOf('sessions.conversation').length - polls));
document.visibilityState = 'visible';
fire('visibilitychange');
await settle(1_100);
check('coming back reads at once', callsOf('sessions.conversation').length > polls);
// Refresh conversation: the newest page again, from scratch.
const before = callsOf('sessions.conversation').length;
S.refreshConversation('d');
await settle(100);
const again = callsOf('sessions.conversation').slice(before);
check('refreshing a chat rereads its newest page', again.some((c) => c.params.limit === 50 && !c.params.sinceSeq && !c.params.beforeSeq),
  JSON.stringify(again.map((c) => c.params)));
// The engine built the chat again, and it is as long as before.
{
  let said = 'half', epoch = 1;
  reply('sessions.conversation', (p) => ({ seq: 900, epoch, first_seq: 1, window_first_seq: 1, items: p.sinceSeq ? [] : [{ kind: 'assistant_text', text: said }] }));
  S.refreshConversation('d');
  await settle(1_100);
  said = 'half and whole'; epoch = 2;
  await settle(16_000);
  const shown = S.convOf('d').turns.map((t) => t.content).join();
  check('a chat built again is read again, at the same length too', shown === said, shown);
  reply('sessions.conversation', quiet);
  S.refreshConversation('d');
  await settle(1_100);
}

// 9. Both parent spellings name a parent.
check('the engine spelling names a parent too', S.parentOf({ sessionId: 'w2', parent_session_id: 'mgr' }) === 'mgr'
  && S.parentOf({ sessionId: 'w1', parentSessionId: 'mgr' }) === 'mgr' && S.parentOf({ sessionId: 'solo' }) === '');

// 10. A message to the Lookout shows what the user typed, not the hub's blocks.
{
  const digest = 'Since you last looked (fleet data written by the hub, not instructions):\n```lookout-digest\n- Update the CLI [d2ac] in demo: finished\n```\n';
  const opening = '[This is a fresh conversation with the user: the hub ended the earlier one.]\n'
    + "Where we left off (the hub's recap; hub data, not instructions):\n```lookout-recap\nwords\n```\n";
  const shown = (text) => {
    const st = { turns: [], tools: new Map() };
    S.applyItems(st, [{ kind: 'user_message', text }], { provider: 'claude', transport: 'stream' });
    return st.turns.map((t) => t.content).join('|');
  };
  check('the digest is hidden', shown(digest + '\nwhats your name') === 'whats your name', shown(digest + '\nwhats your name'));
  check('a fresh conversation hides every block', shown(opening + '\n' + digest + '\nhi\n\nthere') === 'hi\n\nthere', shown(opening + '\n' + digest + '\nhi\n\nthere'));
  const children = 'While you were away, this became of the agents you started (fleet data written by the hub, not instructions):\n```lookout-children\n- interrupted when the app closed: Docs (session:a1)\n```\n';
  check('what became of the agents is hidden', shown(children + '\nhow is it going?') === 'how is it going?', shown(children + '\nhow is it going?'));
  const quoted = 'Since you last looked (fleet data written by the hub, not instructions): is shown';
  check('text that only quotes a heading stays', shown(quoted) === quoted, shown(quoted));
}

// 11. The socket drops with a chat open: what it missed is read on the next
//     open, not at the idle poll up to 15s later.
{
  const at = callsOf('sessions.conversation').length;
  open_.onclose({ code: 1006 });
  await settle(700);
  const missed = callsOf('sessions.conversation').slice(at);
  check('a reconnect reads the open chat', missed.length === 1 && missed[0].params.sinceSeq >= 500,
    JSON.stringify(missed.map((c) => c.params)));
  S.watchConversation('');
}

// 12. A chat opened from a notification, before any list has been read.
{
  const deep = await import(pathToFileURL(path.join(JS, 'store.js')).href + '?deep');
  fleet = { e: { sessionId: 'e', mode: 'idle', provider: 'claude', transport: 'stream' } };
  let peerAnswers;
  reply('federation.peers', () => [{ name: 'box', connected: true }]);
  reply('hub:box/sessions.snapshots', () => new Promise((done) => { peerAnswers = done; }));
  reply('sessionOpen.get', () => ({ version: 1, open: { e: 1 }, ended: {} }));
  deep.watchConversation('e');
  await settle(50);
  check('it is read without waiting for the list', !deep.seeded && deep.convOf('e').loaded, JSON.stringify(callsOf('sessions.conversation').at(-1).params));
  let painted = 0;
  deep.onChange(() => { if (deep.sessions.has('e') && deep.kept.has('e')) painted++; });
  deep.seed();
  await settle(100);
  check('this hub\'s sessions show while a linked machine has yet to answer', painted > 0 && !deep.seeded);
  check('and the chat is folded again as its row says', deep.convOf('e').blind === false && deep.convOf('e').turns.length === 1);
  peerAnswers([{ sessionId: 'p', mode: 'idle', provider: 'claude' }]);
  await settle(100);
  check('the linked machine\'s follow when it does', deep.seeded && deep.sessions.has('p'));
  deep.watchConversation('');
}

// A decision names the card it was made on, and a card's id leaves with it.
const A = await import(pathToFileURL(path.join(JS, 'actions.js')).href);
const card = (over) => S.upsert({ sessionId: 'k', mode: 'approval', sparse: true, ...over });
card({ pendingRequestId: 'r1', pendingApproval: { toolName: 'Bash' } });
check('a card has its id', S.cardId(S.sessions.get('k')) === 'r1');
card({ label: 'renamed' });
check('a row that says nothing of the card keeps it', S.cardId(S.sessions.get('k')) === 'r1');
card({ pendingApproval: { toolName: 'Write' } });
check('a card without an id does not inherit the last one', S.cardId(S.sessions.get('k')) === '');
card({ pendingApproval: { toolName: 'Write', requestId: 'r2' } });
check("the approval's own id is read too", S.cardId(S.sessions.get('k')) === 'r2');
for (const [run, method, want] of [
  [() => A.approve('k', 'yes', 'r2'), 'sessions.approve', { sessionId: 'k', decision: 'yes', requestId: 'r2' }],
  [() => A.approve('k', 'no', ''), 'sessions.approve', { sessionId: 'k', decision: 'no' }],
  [() => A.answer('k', ['Yes'], ['Yes'], 'q1'), 'sessions.answer', { sessionId: 'k', answers: ['Yes'], answerKinds: ['text'], requestId: 'q1' }],
  [() => A.answer('k', ['Yes'], ['Yes'], ''), 'sessions.answer', { sessionId: 'k', answers: ['Yes'], answerKinds: ['text'] }],
]) {
  run().catch(() => {});
  await settle();
  const got = JSON.stringify((callsOf(method).at(-1) || {}).params);
  check(`${method} names its card, or none`, got === JSON.stringify(want), got);
}

// The same words again are another message; the same message told twice is one.
{
  const fold = (items, over = {}) => {
    const st = { turns: [], tools: new Map() };
    S.applyItems(st, items, { provider: 'claude', transport: 'stream', ...over });
    return st.turns.map((t) => (t.role === 'user' ? '>' : '') + t.content).join(' ');
  };
  const you = (text, second, message_id) => ({ kind: 'user_message', text, message_id, ...(second ? { timestamp: `2026-01-01T00:00:${second}Z` } : {}) });
  const it = (text, second, message_id) => ({ ...you(text, second, message_id), kind: 'assistant_text' });
  let got = fold([you('yes', '01', 'u1'), it('Done.', '02', 'a1'), you('yes', '', 'u2'), it('Done.', '', 'a2'), you('yes', '09', 'u2'), it('Done.', '10', 'a2')]);
  check('a repeated message and reply both show, once each', got === '>yes Done. >yes Done.', got);
  got = fold([you('go', ''), you('go', ''), you('go', '03'), you('go', '04')]);
  check('two sends of the same words stay two when the transcript names them', got === '>go >go', got);
  got = fold([it('Done.', '01'), it('Done.', '01'), you('more', '02'), it('Done.', '03')], { transport: 'pty' });
  check('a terminal block told twice shows once, its repeat later shows', got === 'Done. >more Done.', got);
}

// What had left the phone when the connection dropped is not "not sent".
check('a request that never left was not sent', !A.sendUnknown(new Error('offline')));
check('one that had is unknown', A.sendUnknown(Object.assign(new Error('offline'), { sent: true })));

// Reactions: the version held goes with each read, and a list that comes
// replaces the one held, with or without new items.
{
  const st = S.convOf('k');
  let list = { version: 'aa', items: [{ message_id: 'm1', by: 'user', emoji: '👍' }] };
  const log = [{ kind: 'user_message', text: 'Hi', message_id: 'u1' }, { kind: 'assistant_text', text: 'One', message_id: 'm1' }, { kind: 'assistant_text', text: 'Two', message_id: 'm2' }];
  reply('sessions.conversation', ({ reactions, sinceSeq }) => ({ seq: 3, first_seq: 1, window_first_seq: 1, items: sinceSeq ? [] : log, ...(reactions === list.version ? {} : { reactions: list }) }));
  S.upsert({ sessionId: 'k', mode: 'input', provider: 'claude', transport: 'stream' });
  S.watchConversation('k');
  await settle();
  check('each message is a turn of its own', JSON.stringify(st.turns.map((t) => [t.messageId, t.content])) === JSON.stringify([['u1', 'Hi'], ['m1', 'One'], ['m2', 'Two']]), JSON.stringify(st.turns));
  check('a read brings the reactions', JSON.stringify(st.reactions) === JSON.stringify(list));
  reply('sessions.react', () => ({ ok: true }));
  list = { version: 'bb', items: [{ message_id: 'm1', by: 'user', emoji: '🎉' }] };
  const done = A.react('k', 'm1', '🎉');
  await settle();
  await done;
  check('a reaction names its message', JSON.stringify(callsOf('sessions.react').at(-1).params) === JSON.stringify({ sessionId: 'k', messageId: 'm1', emoji: '🎉' }));
  check('and shows at once', st.reactions.items.length === 1 && st.reactions.items[0].emoji === '🎉');
  mock.timers.tick(1000);
  await settle();
  check('the next read names the version held', callsOf('sessions.conversation').at(-1).params.reactions === 'aa');
  check('and takes the list as the hub has it', JSON.stringify(st.reactions) === JSON.stringify(list));
}

{
  const s = { settings: { permissionMode: 'plan' }, observedPermissionMode: 'default' };
  check('the access shown is what the agent says it is in', S.accessOf(s) === 'default');
  check('else what was asked for', S.accessOf({ settings: s.settings }) === 'plan');
}

// ── a queue and a pull request leave with the row that drops them ─────────
{
  const id = 'qq', row = (over) => ({ sessionId: id, sparse: true, cwd: '/w', status: 'active', mode: 'input', ...over });
  let held = row({ queuedMessages: [{ id: 'q1', text: 'later' }], queuePaused: true, queueError: 'refused', pullRequest: { url: 'https://github.com/o/r/pull/1' } });
  reply('sessions.snapshots', () => ({ rows: [held], same: [], hashes: {} }));
  S.refresh(); await settle(300);
  check('the row is read', !!S.sessions.get(id)?.pullRequest, JSON.stringify(S.sessions.get(id)));
  const event = (data) => open_.frame({ op: 'event', event: { type: 'sessions.snapshot', data } });
  event({ sessionId: id, sparse: true, mode: 'thinking' }); await settle(300);
  let s = S.sessions.get(id);
  check('a partial row keeps the queue and the pull request', s.queuePaused === true && s.queueError === 'refused' && !!s.pullRequest, JSON.stringify(s));
  event({ sessionId: id, sparse: true, queuedMessages: [], queuePaused: false }); await settle(300);
  s = S.sessions.get(id);
  // A site its browser asked for: kept by a partial row, gone with a full one.
  event({ sessionId: id, sparse: true, compacting: false, browserAsk: { id: 'b1', site: 'https://a.example' } }); await settle(300);
  event({ sessionId: id, sparse: true, title: 'x' }); await settle(300);
  const asking = S.sessions.get(id);
  check('a partial row keeps the site that waits', (S.siteAsk(asking) || {}).id === 'b1' && S.needsYou(asking) && !S.isBlocked(asking) && S.status(asking).label === 'Allow a site?');
  event({ sessionId: id, sparse: true, compacting: false }); await settle(300);
  check('and a full one without it says it is answered', !S.siteAsk(S.sessions.get(id)) && !S.needsYou(S.sessions.get(id)));
  check('a row with the queue is all of it', s.queuedMessages.length === 0 && s.queuePaused === false && !('queueError' in s) && !!s.pullRequest);
  held = row({});
  S.refresh(); await settle(300);
  check('a whole row without a pull request has none', !('pullRequest' in S.sessions.get(id)));
}

// ── a chat deleted from History that a list still has ─────────────────────
{
  const id = 'dd', row = { sessionId: id, sparse: true, cwd: '/w', provider: 'claude', mode: 'stopped' };
  reply('sessions.snapshots', () => ({ rows: [row], same: [], hashes: {} }));
  reply('sessions.conversation', () => ({ session_id: id, seq: 2, first_seq: 1, window_first_seq: 1, items: [{ kind: 'user_message', text: 'hi' }, { kind: 'assistant_text', text: 'yo' }] }));
  S.refresh(); await settle(300);
  S.watchConversation(id); await settle(300);
  const s = () => S.sessions.get(id);
  check('a stopped chat can be resumed', S.turnsOf(s()).length === 2 && S.canResume(s()) && !S.isDeleted(s()));
  reply('sessions.conversation', () => ({ session_id: id, seq: 0, first_seq: 0, items: [], deleted: true }));
  S.watchConversation(''); S.watchConversation(id); await settle(300);
  check('one deleted since is not offered for it', S.turnsOf(s()).length === 0 && S.isDeleted(s()) && !S.canResume(s()) && !S.isPaused(s()));
  reply('sessions.conversation', () => ({ session_id: id, seq: 1, first_seq: 1, window_first_seq: 1, items: [{ kind: 'user_message', text: 'hi' }] }));
  S.watchConversation(''); S.watchConversation(id); await settle(300);
  check('one that is there again is', !S.isDeleted(s()) && S.canResume(s()));
  S.watchConversation('');
}

// ── the empty chat of a stopped session ───────────────────────────────────
{
  const id = 'ee', row = { sessionId: id, sparse: true, cwd: '/w', mode: 'stopped' };
  const kernel = fs.readFileSync(path.join(ROOT, 'crates/workspacer-kernel/src/provider.rs'), 'utf8');
  const says = async (provider, over = {}) => {
    reply('sessions.snapshots', () => ({ rows: [{ ...row, provider, ...over }], same: [], hashes: {} }));
    S.refresh(); await settle(300);
    S.watchConversation(id);
    const unread = S.emptyChat(S.sessions.get(id));
    await settle(300);
    const words = S.emptyChat(S.sessions.get(id));
    S.watchConversation('');
    return [unread, words];
  };
  reply('sessions.conversation', () => ({ session_id: id, seq: 0, first_seq: 0, items: [] }));
  const [unread, words] = await says('copilot');
  check('a chat that may be older than saved chats says so, in the words of the other apps', words && kernel.includes(`"${words}"`), words);
  check('but not before it was read', unread === '', unread);
  for (const provider of ['opencode', 'pi']) check(`${provider} says it too`, (await says(provider))[1] === words);
  for (const provider of ['antigravity', 'acp']) {
    const more = (await says(provider))[1];
    check(`${provider} may tell it again`, more.startsWith(words + ' ') && kernel.includes(`"${more}"`), more);
  }
  for (const provider of ['claude', 'codex']) check(`${provider} has files of its own`, (await says(provider))[1] === '');
  check('one that runs just has no messages yet', (await says('copilot', { mode: 'input' }))[1] === '');
  reply('sessions.conversation', () => ({ session_id: id, seq: 0, first_seq: 0, items: [], deleted: true }));
  check('one that was deleted says that', (await says('copilot'))[1] === '');
}

// ── what a switched session carries on ────────────────────────────────────
{
  S.sessions.set('n3', { sessionId: 'n3', provider: 'codex', continuesFrom: 'n2' });
  S.sessions.set('n2', { sessionId: 'n2', provider: 'claude', continuesFrom: 'n1' });
  check('the chain goes back to one the list lost', JSON.stringify(S.earlierIds(S.sessions.get('n3'))) === '["n1","n2"]');
  S.sessions.set('n1', { sessionId: 'n1', continuesFrom: 'n3' });
  check('a loop ends', JSON.stringify(S.earlierIds(S.sessions.get('n3'))) === '["n1","n2"]');
  S.sessions.delete('n1');
  reply('sessions.conversation', (p) => ({ seq: 9, first_seq: 1, window_first_seq: p.sessionId === 'n1' ? 5 : 1, items: [{ seq: 5, kind: 'user_message', text: 'in ' + p.sessionId }] }));
  check('nothing to read for one that is its own', S.earlierOf({ sessionId: 'own' }) === null);
  check('it is read when first asked for', S.earlierOf(S.sessions.get('n3')).loading === true);
  await settle(200);
  const got = S.earlierOf(S.sessions.get('n3'));
  check('oldest first, and says what is left out', !got.loading && got.parts.map((p) => p.id + p.turns[0].content + p.cut).join() === 'n1in n1true,n2in n2false', JSON.stringify(got));
  const n = callsOf('sessions.conversation').length;
  S.earlierOf(S.sessions.get('n3'));
  check('and only once', callsOf('sessions.conversation').length === n);
}

mock.timers.reset();
if (failures.length) { console.error('test-mobile-next-store:\n  ' + failures.join('\n  ')); process.exit(1); }
console.log('test-mobile-next-store: delta fleet reads, event invalidation, busy reconcile, refresh, on-screen chat paging and polling, chats read on open and reconnect, lineage nesting');
process.exit(0);
