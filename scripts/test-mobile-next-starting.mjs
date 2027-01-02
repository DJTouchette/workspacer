#!/usr/bin/env node
// /m-next's starting, resuming and archiving of agents
// (assets/web/m-next/js/actions.js, store.js) against a scripted hub:
//   - a resume asks for the access the session had, Auto included, on the
//     session's own provider
//   - a Codex session keeps its access level, and an unknown one is the least
//   - which stopped sessions can be resumed from the chat
//   - a stopped session's model change is said to be for its next start
//   - archiving a live session ends its agent first, and one that cannot be
//     ended is not hidden
//   - a task typed for a new agent is kept until it is started
//   - a session in a worktree is shown under its project
//   - a new agent starts with an installed provider while nobody chose one
//   - a session's model list is its account's; a handoff names its source's
//   - any agent the machine has can take a chat over, running or stopped
//   - a stopped session in no list opens from the history
//   - chats that cannot be saved are told of once
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const JS = path.join(ROOT, 'services/hub-rs/assets/web/m-next/js');

const calls = [];
const replies = new Map();
let socket = null;
class FakeSocket {
  static CONNECTING = 0; static OPEN = 1; static CLOSED = 3;
  constructor() {
    this.readyState = 0;
    socket = this;
    setTimeout(() => { this.readyState = 1; this.onopen?.(); this.frame({ op: 'hello', scope: 'operator', methods: ['*'] }); }, 0);
  }
  frame(f) { this.onmessage?.({ data: JSON.stringify(f) }); }
  send(text) {
    const f = JSON.parse(text);
    if (f.op === 'subscribe') { setTimeout(() => this.frame({ op: 'subscribed', topics: f.topics }), 0); return; }
    if (f.op !== 'call') return;
    calls.push({ method: f.method, params: f.params });
    const fn = replies.get(f.method);
    setTimeout(() => {
      try { this.frame({ op: 'result', id: f.id, result: fn ? fn(f.params) : null }); }
      catch (e) { this.frame({ op: 'error', id: f.id, error: e.message }); }
    }, 0);
  }
  close() { this.readyState = 3; }
}
const target = () => ({ addEventListener() {}, removeEventListener() {} });
const kept = new Map([['hubToken', 't0k']]);
const element = () => ({ style: {}, classList: { add() {}, remove() {} }, append() {}, remove() {}, setAttribute() {}, querySelector: () => null });
globalThis.WebSocket = FakeSocket;
globalThis.location = { search: '', protocol: 'https:', host: 'hub.example', hostname: 'hub.example' };
globalThis.localStorage = { getItem: (k) => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, String(v)), removeItem: (k) => kept.delete(k) };
globalThis.document = Object.assign(target(), { visibilityState: 'visible', getElementById: () => null, createElement: element, body: element() });
globalThis.window = target();
globalThis.requestAnimationFrame = (fn) => setTimeout(fn, 1);

const now = Date.now();
const row = (id, extra) => ({ sessionId: id, cwd: '/w/app', provider: 'claude', transport: 'stream', status: 'active', mode: 'input', ambientState: 'idle', lastActivity: now, ...extra });
const stopped = { status: 'ended', mode: 'stopped', ambientState: 'stopped' };
replies.set('sessions.snapshots', () => ({ rows: [
  row('auto', { ...stopped, settings: { permissionMode: 'auto' } }),
  row('edits', { ...stopped, provider: 'antigravity', settings: { permissionMode: 'acceptEdits' } }),
  row('acp', { ...stopped, provider: 'acp' }),
  row('pi', { ...stopped, provider: 'pi' }),
  row('kept', { ...stopped, provider: 'codex', settings: { permissionMode: 'ask' }, observedPermissionMode: 'workspace' }),
  row('newer', { ...stopped, provider: 'codex', settings: { permissionMode: 'network' } }),
  row('live', {}),
  row('stuck', {}),
  row('tree', { cwd: '/trees/app/fix-login', projectCwd: '/w/app' }),
], same: [], hashes: {} }));
replies.set('sessionArchive.get', () => ({ version: 1, archived: {} }));
replies.set('sessionArchive.set', () => ({ version: 2, archived: {} }));
replies.set('sessionOpen.get', () => ({ version: 1, open: {}, ended: {} }));
replies.set('launch.spawn', (p) => ({ sessionId: p.resumeSessionId || 'new', messageQueued: true }));
replies.set('sessions.setModel', () => ({ ok: true, disposition: 'next-start', model: 'opus' }));
replies.set('sessions.signal', (p) => { if (p.sessionId === 'stuck') throw new Error('no such process'); return { ok: true }; });
replies.set('launch.models', () => ({ aliases: [], seen: [] }));
replies.set('sessions.writeHandoff', () => ({ ok: true, path: '/tmp/brief.md' }));

const failures = [];
const check = (what, ok, detail = '') => { if (!ok) failures.push(what + (detail === '' ? '' : ': ' + detail)); };
const load = (name) => import(pathToFileURL(path.join(JS, name)));
const S = await load('store.js');
const B = await load('bus.js');
const A = await load('actions.js');
B.connect();
const wait = async (ok) => { for (let i = 0; i < 200 && !ok(); i++) await new Promise((r) => setTimeout(r, 5)); };
await wait(() => socket && socket.readyState === 1);
if (!S.sessions.size) await S.seed();
await wait(() => S.sessions.size === 9);
check('the fleet is read', S.sessions.size === 9, S.sessions.size);
const last = (method) => calls.filter((c) => c.method === method).at(-1)?.params || {};

await A.resumeWith('auto', 'go on');
check('Auto is asked for again', last('launch.spawn').permissionMode === 'auto', JSON.stringify(last('launch.spawn')));
await A.resumeWith('edits', 'go on');
check('and Accept edits, on its own provider', last('launch.spawn').permissionMode === 'acceptEdits' && last('launch.spawn').provider === 'antigravity', JSON.stringify(last('launch.spawn')));
check('the hub’s spelling is taken too', A.accessWire('claude', 'accept-edits') === 'acceptEdits');
check('Codex has no Auto', A.accessWire('codex', 'auto') === 'ask');
check('Auto can be chosen', A.modesFor('claude').some((m) => m.id === 'auto') && !A.modesFor('codex').some((m) => m.id === 'auto'));

// Codex's two levels of its own: carried as they are, never widened.
await A.resumeWith('kept', 'go on');
check('a Codex session at one of its own levels keeps it', last('launch.spawn').permissionMode === 'workspace' && last('launch.spawn').skipPermissions === false, JSON.stringify(last('launch.spawn')));
await A.resumeWith('newer', 'go on');
check('a level from a newer release is resumed as Read only', last('launch.spawn').permissionMode === 'read-only' && last('launch.spawn').skipPermissions === false, JSON.stringify(last('launch.spawn')));
check('and shown as it', A.accessLabel('network', 'codex') === 'Read only' && A.accessLabel('workspace', 'codex') === 'Own folder only' && A.accessLabel('default', 'codex') === 'Ask to approve' && A.accessLabel('', 'codex') === 'Ask to approve');
check('another agent’s words stay as they were', A.accessLabel('network', 'claude') === 'Ask to approve' && A.accessWire('pi', 'workspace') === 'ask' && A.accessWire('claude', 'read-only') === 'default');
const ids = (modes) => modes.map((m) => m.id).join();
const offers = (codexAccess) => ids(A.launchModes('codex', [{ provider: 'codex', found: true, ...(codexAccess ? { codexAccess } : {}) }]));
check('a new Codex agent is offered the levels its hub lists', offers(['read-only', 'workspace', 'ask', 'yolo']) === 'read-only,workspace,ask,yolo');
check('an older hub, or one that has not answered, only Ask and Full access', offers() === 'ask,yolo' && ids(A.launchModes('codex', null)) === 'ask,yolo');
check('a running one all four, and no other agent the two', ids(A.modesFor('codex')) === 'read-only,workspace,ask,yolo' && ids(A.modesFor('pi')) === 'ask,yolo' && !A.modesFor('claude').some((m) => A.sandboxed(m.id)));

const resumable = ['auto', 'edits', 'acp', 'pi', 'live'].filter((id) => S.canResume(S.sessions.get(id)));
check('every provider the hub resumes can be resumed', resumable.join() === 'auto,edits,acp,pi', resumable.join());
check('a worktree session shows its project', S.projectOf(S.sessions.get('tree')) === 'app', S.projectOf(S.sessions.get('tree')));

calls.length = 0;
check('a live session is archived', (await A.archiveSession('live', true)) === '');
const order = calls.map((c) => c.method).filter((m) => /signal|Archive\.set/.test(m)).join();
check('after its agent is ended', order === 'sessions.signal,sessionArchive.set' && last('sessions.signal').signal === 'SIGTERM', order);
calls.length = 0;
const refused = await A.archiveSession('stuck', true);
check('one that cannot be ended is not hidden', /could not be ended/.test(refused) && !calls.some((c) => c.method === 'sessionArchive.set'), refused);
calls.length = 0;
await A.archiveSession('pi', true);
await A.archiveSession('pi', false);
check('a stopped one, and a restore, signal nothing', !calls.some((c) => c.method === 'sessions.signal') && calls.filter((c) => c.method === 'sessionArchive.set').length === 2);

S.keepNewTask('Fix the login');
check('an unsent task is kept', S.newTask() === 'Fix the login');
S.keepNewTask('  ');
check('and forgotten once empty', S.newTask() === '');

await A.listModels('claude', '', 'live');
check('a session’s models are its account’s', last('launch.models').sessionId === 'live');
await A.listModels('claude', '');
check('a new one’s the default account’s', !('sessionId' in last('launch.models')));

// Any agent can take over from any other, running or stopped.
const names = (list) => list.map((a) => a.name).join();
const had = [{ provider: 'claude', found: true }, { provider: 'codex', found: true }, { provider: 'opencode', found: true }, { provider: 'pi', found: true },
  { provider: 'antigravity', found: true }, { provider: 'copilot', found: false }, { provider: 'acp', acpAgent: 'gem', name: 'Gemini', found: true }];
const gem = { sessionId: 'g', cwd: '/w/app', provider: 'acp', mode: 'stopped', settings: { acpAgent: 'gem', acpAgentName: 'Gemini' } };
check('every kind of session is offered a handoff', ['auto', 'edits', 'acp', 'pi', 'kept', 'live'].every((id) => A.canHandOff(S.sessions.get(id))));
check('but not one without a folder, or a manager', !A.canHandOff({ sessionId: 'x', provider: 'pi' }) && !A.canHandOff({ ...gem, isWakeTarget: true }));
check('to what its machine can start', names(A.otherAgents(S.sessions.get('pi'), had)) === 'Codex,Claude,OpenCode,Antigravity,Gemini', names(A.otherAgents(S.sessions.get('pi'), had)));
check('its own agent is the fresh start', names(A.otherAgents(gem, had)) === 'Codex,Claude,OpenCode,Pi,Antigravity' && A.sameAgent(gem).name === 'Gemini'
  && names(A.otherAgents(S.sessions.get('kept'), had)) === 'Claude,OpenCode,Pi,Antigravity,Gemini');
check('which one that cannot be started again has not', A.sameAgent({ sessionId: 'u', cwd: '/w', provider: 'unknown' }) === null && A.sameAgent(S.sessions.get('pi')).name === 'Pi' && A.sameAgent(S.sessions.get('acp')) === null);
check('until the hub has said, Claude and Codex', names(A.otherAgents(S.sessions.get('pi'))) === 'Codex,Claude');
replies.set('launch.handoffSummaryBrief', () => ({ ok: true, path: '/tmp/brief.md' }));
const took = await A.handoff('pi', { ...A.otherAgents(S.sessions.get('pi'), had).at(-1), brief: 'summary', mode: 'default' });
check('a stopped Pi chat goes on with a custom agent', took?.sessionId === 'new' && /\/tmp\/brief\.md/.test(took.prompt)
  && last('launch.handoffSummaryBrief').sessionId === 'pi' && last('launch.spawn').provider === 'acp' && last('launch.spawn').acpAgent === 'gem', JSON.stringify(last('launch.spawn')));

// A session in no list is read from the history for as long as it is open.
const past = (id) => ({ sessionId: id, cwd: '/w/old', provider: 'acp', transport: 'stream', mode: 'stopped', title: 'Long ago', updatedAt: now - 9e8 });
replies.set('sessions.history', (p) => ({ sessions: p.query === 'old' ? [past('old')] : [], next: null }));
replies.set('sessions.conversation', (p) => (p.sessionId === 'old' ? { seq: 2, first_seq: 1, window_first_seq: 1, items: [{ kind: 'user_message', text: 'Hello' }, { kind: 'assistant_text', text: 'Hi' }] } : { seq: 0, items: [] }));
S.watchConversation('old');
await wait(() => S.turnsOf(S.sessions.get('old')).length === 2);
check('a stopped session in no list can be read', S.turnsOf(S.sessions.get('old')).length === 2 && S.titleOf(S.sessions.get('old')) === 'Long ago');
await S.seed();
check('and stays while it is read', S.sessions.has('old'));
calls.length = 0;
await A.resumeWith('old', 'go on');
check('resumed, it keeps the access the hub knows', last('launch.spawn').resumeSessionId === 'old' && last('launch.spawn').provider === 'acp' && !('permissionMode' in last('launch.spawn')), JSON.stringify(last('launch.spawn')));
S.watchConversation('');
check('and is in no list after', !S.sessions.has('old'));
check('a stopped Copilot chat goes on with a message too, and a Pi one', S.canResume({ sessionId: 'c', cwd: '/w', provider: 'copilot', mode: 'stopped' })
  && S.canResume({ sessionId: 'p', cwd: '/w', provider: 'pi', mode: 'stopped' }));

// Deleted, though something of it is still to be said.
S.recents.push(past('left'), past('stays'));
replies.set('sessions.forget', () => { throw new Error('This session is deleted from History, but the text of its chat is still on this computer: damaged.'); });
check('a session deleted with a remark leaves the list', /still on this computer/.test(await S.forgetSession('left')) && !S.recents.some((r) => r.sessionId === 'left'));
replies.set('sessions.forget', () => { throw new Error('This session could not be deleted now.'); });
check('one that was not deleted stays', /could not/.test(await S.forgetSession('stays')) && S.recents.some((r) => r.sessionId === 'stays'));
S.watchConversation('never');
await wait(() => S.pastMissing === 'never');
check('one nobody knows is said to be gone', S.pastMissing === 'never' && !S.sessions.has('never'));
S.watchConversation('');

// What the hub cannot save is told once, and again when it comes back.
let version = 1;
const problem = async (chatsProblem) => { replies.set('sessionOpen.get', () => ({ version: ++version, open: {}, ended: {}, ...(chatsProblem && { chatsProblem }) })); await S.seed(); return S.chatsProblem(); };
check('a chat that cannot be saved is told', await problem('disk full') === 'disk full');
S.chatsProblemRead();
check('once', await problem('disk full') === '');
check('until it was well in between', await problem('') === '' && await problem('disk full') === 'disk full');

const codexOnly = [{ provider: 'claude', found: false }, { provider: 'codex', found: true }];
check('with only Codex installed a new agent is Codex', A.startProvider(undefined, codexOnly) === 'codex');
check('so it is where the hub says Claude, its default', A.startProvider('claude', codexOnly) === 'codex');
check('the hub’s chosen provider stays', A.startProvider('codex', codexOnly.map((r) => ({ ...r, found: r.provider === 'claude' }))) === 'codex');
check('nothing known, or nothing installed, is Claude', A.startProvider(undefined, null) === 'claude'
  && A.startProvider(undefined, codexOnly.map((r) => ({ ...r, found: false }))) === 'claude');

if (failures.length) { console.error('test-mobile-next-starting:\n  ' + failures.join('\n  ')); process.exit(1); }
console.log('test-mobile-next-starting: resume access and providers, archive ends the agent, kept task, project of a worktree, account model lists, handoffs, a stopped chat, unsaved chats');
process.exit(0);
