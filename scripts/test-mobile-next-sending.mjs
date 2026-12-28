#!/usr/bin/env node
// Which stopped sessions a message from the phone brings back, for each
// pairing (js/actions.js `send`, `cannotSend`): a paused one through the
// message itself, one the user ended only where the phone may start agents,
// and where neither works the reason, never an invitation.
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { SCOPES } from './mobile-next-scopes.mjs';

let SCOPE = 'triage';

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
    setTimeout(() => { this.readyState = 1; this.onopen?.(); this.frame({ op: 'hello', scope: SCOPE, methods: SCOPES[SCOPE] }); }, 0);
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
      catch (e) { this.frame({ op: 'error', id: f.id, error: e.message, ...(e.code ? { code: e.code } : {}) }); }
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
const row = (id, extra) => ({ sessionId: id, cwd: '/w/app', provider: 'claude', transport: 'stream', status: 'ended', mode: 'stopped', ambientState: 'stopped', lastActivity: now, settings: { permissionMode: 'default' }, ...extra });
replies.set('sessions.snapshots', () => ({ rows: [
  row('live', { status: 'active', mode: 'input', ambientState: 'idle' }), row('paused'), row('ended'), row('mode', { settings: { permissionMode: 'bypassPermissions' } }),
  row('juno', { lookout: true }),
], same: [], hashes: {} }));
replies.set('sessionOpen.get', () => ({ version: 1, open: { paused: now, ended: now, mode: now, juno: now }, ended: { ended: now, mode: now, juno: now } }));
let refuse = null;
replies.set('sessions.sendMessage', () => { if (refuse) throw refuse; return { ok: true }; });
replies.set('launch.spawn', (p) => ({ sessionId: p.resumeSessionId, messageQueued: true }));

const settle = (ms = 60) => new Promise((r) => setTimeout(r, ms));
const failures = [];
let checks = 0;
const check = (name, ok, detail = '') => { checks++; if (!ok) failures.push(name + (detail ? ': ' + detail : '')); };
const mod = (f) => import(pathToFileURL(path.join(JS, f)).href);
const bus = await mod('bus.js'), store = await mod('store.js'), act = await mod('actions.js');
bus.connect();
await settle();
await store.seed();
await settle();
const s = (id) => store.sessions.get(id);
// Sent by a tap just now, as the outbox (js/outbox.js) does.
const say = (id, text) => act.send(id, text, { uuid: 'u1', fresh: true });
const sent = () => calls.filter((c) => c.method === 'sessions.sendMessage').at(-1)?.params;
const spawned = () => calls.filter((c) => c.method === 'launch.spawn');
const as = (scope) => socket.frame({ op: 'hello', scope, methods: SCOPES[scope] });
const ended = (code) => Object.assign(new Error('session has ended and cannot accept chat input'), code ? { code } : {});

check('the roster is read as meant', store.isPaused(s('paused')) && !store.isPaused(s('ended')) && !store.isLive(s('ended')));
// A linked machine's row says it itself: the open set above is this hub's own.
const linked = (extra) => ({ ...row('paused'), hub: 'studio', ...extra });
check("a linked machine's session is paused as its own hub says", store.isPaused(linked({ paused: true })) && !store.isPaused(linked()));
// Triage: a paused session goes on, without the right to start agents.
check('triage may message a paused session', act.cannotSend(s('paused')) === '', act.cannotSend(s('paused')));
check('a paused session is sent to with resumePaused', (await say('paused', 'go on')).ok === true && sent().resumePaused === true && sent().text === 'go on' && sent().messageUuid === 'u1', JSON.stringify(sent()));
check('and nothing is started from the phone', !spawned().length);
check('triage cannot resume an ended one, and is told where to', /can’t start it again/.test(act.cannotSend(s('ended'))) && /computer/.test(act.cannotSend(s('ended'))));
refuse = ended('ended');
check('a refusal does not turn into a launch it may not make', /can’t start it again/.test((await say('paused', 'again')).refused) && !spawned().length);
refuse = null;

as('view');
check('read-only is told it can only read', /only read/.test(act.cannotSend(s('paused'))) && /only read/.test(act.cannotSend(s('live'))));

as('operator');
check('full control may resume an ended one', act.cannotSend(s('ended')) === '');
check('but not one with full access', /full access/.test(act.cannotSend(s('mode'))), act.cannotSend(s('mode')));
for (const code of ['ended', 'gone', '']) {
  refuse = ended(code); calls.length = 0;
  await say('paused', 'go on');
  check(`a paused session the hub will not bring back (${code || 'an older hub'}) is resumed`, spawned().length === 1 && spawned()[0].params.resumeSessionId === 'paused' && spawned()[0].params.message === 'go on', JSON.stringify(spawned()));
}
refuse = ended('ended'); calls.length = 0;
check('nor is one that waited started by itself', /has ended/.test((await act.send('paused', 'go on', { uuid: 'u2' })).refused) && !spawned().length);
await say('juno', 'hello');
check("the assistant's place is never the phone's to choose", !spawned().length);
refuse = new Error('the disk is full'); calls.length = 0;
check('any other refusal starts nothing', (await say('paused', 'go on')).refused === 'the disk is full' && !spawned().length);

// How a new worktree's setup is told.
const { setupLabel } = await mod('views/newagent.js');
check('one setup command', setupLabel({ command: 'npm  ci', index: 1, total: 1 }) === 'Setting up the worktree: npm ci', setupLabel({ command: 'npm  ci', index: 1, total: 1 }));
check('one of several, cut', /^Setting up the worktree \(2 of 3\): x{59}…$/.test(setupLabel({ command: 'x'.repeat(90), index: 2, total: 3 })));

if (failures.length) { console.error(`test-mobile-next-sending: ${failures.length} of ${checks} checks failed:\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-sending: ${checks} checks`);
process.exit(0);
