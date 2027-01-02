#!/usr/bin/env node
// /m-next's Triage view (docs/triage-view-and-lookout.md) against a scripted
// hub over a fake socket and a controlled clock:
//   - the shared document (`sessionTriage.get`) is read only where the token
//     may, `sessionTriage.changed` replaces it, an older version (a stale
//     reply or event, or a peer's) never does, and a disconnect drops it
//   - the list is the hub's (`sidebar.get`, then `sidebar.changed`): drawn in
//     its sections, order, nesting and words, a change applied only on top of
//     the version it was made from; every case of contracts/sidebar-cases.json
//     is drawn as the native app draws it
//   - what the clients share is written to the hub: cleared
//     children, the first tidy's answer, a chat opened; choices an older page
//     kept on this device are handed over once
//   - writes carry `ifVersion`; a lost compare-and-swap re-reads and tries
//     once more, built again from the fresh document
//   - sending into a lineage marked Done brings it back; Later stays
//   - the Lookout row's states, and its own session hidden from the
//     sections
//   - the assistant's display name (`lookout.status`'s `name`, Juno when
//     missing) on the row, its attribution lines and in search; renaming it
//     through config.save where the token may, and switching running
//     summaries (`lookout.status`'s `summaries`) the same way
//   - the user's skills (`lookout.skills`) listed where the token may, and
//     deleted only from an operator token
//   - a linked machine's Lookout is read-only: no control is sent to it
process.env.TZ = 'UTC';
import fs from 'node:fs';
import path from 'node:path';
import { mock } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { sidebarOf } from './mobile-next-sidebar.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const JS = path.join(ROOT, 'services/hub-rs/assets/web/m-next/js');
// Thursday 2026-12-17 15:00 UTC.
const NOW = Date.UTC(2026, 11, 17, 15, 0, 0);
mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: NOW });

// ── the scripted hub ──────────────────────────────────────────────────────
const calls = [];
const replies = new Map();     // method -> (params) => result (throw = error)
const reply = (method, fn) => replies.set(method, fn);
const SILENT = Symbol('no answer');  // a reply that never comes
let socket = null;
let helloMethods = [];
let helloScope = 'triage';
class FakeSocket {
  static CONNECTING = 0; static OPEN = 1; static CLOSED = 3;
  constructor() {
    this.readyState = 0;
    socket = this;
    setTimeout(() => {
      this.readyState = 1;
      this.onopen && this.onopen();
      this.frame({ op: 'hello', scope: helloScope, methods: helloMethods });
    }, 0);
  }
  frame(f) { this.onmessage && this.onmessage({ data: JSON.stringify(f) }); }
  send(text) {
    const f = JSON.parse(text);
    if (f.op === 'subscribe') { this.topics = f.topics; setTimeout(() => this.frame({ op: 'subscribed', topics: f.topics }), 0); return; }
    if (f.op !== 'call') return;
    calls.push({ method: f.method, params: f.params });
    const fn = replies.get(f.method);
    let out;
    try {
      const result = fn ? fn(f.params) : null;
      if (result === SILENT) return;
      out = { op: 'result', id: f.id, result };
    }
    catch (e) { out = { op: 'error', id: f.id, error: e.message }; }
    setTimeout(() => this.frame(out), 0);
  }
  close() { this.readyState = 3; }
}
const handlers = new Map();
const target = () => ({
  addEventListener(type, fn) { if (!handlers.has(type)) handlers.set(type, []); handlers.get(type).push(fn); },
});
const store = new Map();
globalThis.WebSocket = FakeSocket;
globalThis.location = { search: '', hash: '', protocol: 'https:', host: 'hub.example', hostname: 'hub.example', pathname: '/m-next/' };
globalThis.history = { replaceState() {}, pushState() {} };
globalThis.localStorage = {
  getItem: (k) => (store.has(k) ? store.get(k) : null),
  setItem: (k, v) => store.set(k, String(v)),
  removeItem: (k) => store.delete(k),
};
globalThis.document = Object.assign(target(), { visibilityState: 'visible', getElementById: () => null,
  createElement: (tag) => (tag === 'template' ? { set innerHTML(html) { this.content = fragment(html); } } : {}) });
// As much of a page as the list's update needs: each block the view asks for
// is one element that knows its markup.
function block(outerHTML) {
  const b = { outerHTML, nodeName: 'DIV', nodeType: 1, dataset: {}, attributes: [], childNodes: [outerHTML], remove() { if (b.parent) b.parent.children.splice(b.parent.children.indexOf(b), 1); b.parent = null; } };
  Object.defineProperty(b, 'nextElementSibling', { get: () => b.parent.children[b.parent.children.indexOf(b) + 1] || null });
  return b;
}
const fragment = (html) => ({ firstElementChild: html ? block(html) : null, childElementCount: html ? 1 : 0, childNodes: [] });
globalThis.window = target();
globalThis.requestAnimationFrame = (fn) => setTimeout(fn, 16);

const settle = async (ms = 50) => {
  for (let left = ms; left > 0; left -= 10) {
    mock.timers.tick(Math.min(10, left));
    for (let i = 0; i < 5; i++) await new Promise((r) => setImmediate(r));
  }
};
const callsOf = (method) => calls.filter((c) => c.method === method);
const failures = [];
let checks = 0;
const check = (name, ok, detail = '') => { checks++; if (!ok) failures.push(name + (detail ? ': ' + detail : '')); };
const event = (type, data, hub) => socket.frame({ op: 'event', event: hub ? { type, data, hub } : { type, data } });

// The hub's triage document, with its compare-and-swap.
const empty = () => ({ version: 1, pinned: {}, later: {}, done: {}, resurfaced: {} });
let doc = empty();
const copy = () => JSON.parse(JSON.stringify(doc));
const mutate = (p, fn) => {
  if (p.ifVersion !== undefined && p.ifVersion !== doc.version) {
    throw new Error(`sessionTriage: version conflict (expected ${p.ifVersion}, current ${doc.version})`);
  }
  fn(p);
  doc.version++;
  return copy();
};
reply('sessionTriage.get', () => copy());
reply('sessionTriage.pin', (p) => mutate(p, () => { doc.pinned[p.sessionId] = { order: Object.keys(doc.pinned).length, at: Date.now() }; }));
reply('sessionTriage.unpin', (p) => mutate(p, () => { delete doc.pinned[p.sessionId]; }));
reply('sessionTriage.done', (p) => mutate(p, () => { doc.done[p.sessionId] = { at: Date.now() }; }));
reply('sessionTriage.later', (p) => mutate(p, () => { doc.later[p.sessionId] = { until: p.until, at: Date.now() }; }));
reply('sessionTriage.restore', (p) => mutate(p, () => { delete doc.done[p.sessionId]; delete doc.later[p.sessionId]; doc.resurfaced[p.sessionId] = Date.now(); }));
reply('sessionTriage.reorder', (p) => mutate(p, () => { p.sessionIds.forEach((id, i) => { if (doc.pinned[id]) doc.pinned[id].order = i; }); }));
let lookout = { state: 'off', unread: 0, counts: { needsYou: 0, working: 0 } };
reply('lookout.status', () => JSON.parse(JSON.stringify(lookout)));
reply('federation.peers', () => []);
reply('sessions.sendMessage', () => ({ ok: true }));
const t = (minAgo) => NOW - minAgo * 60000;
const iso = (minAgo) => new Date(t(minAgo)).toISOString();
let fleet = [];
reply('sessions.snapshots', () => fleet);
// The hub's sidebar of that fleet, and what clients set on it.
let sideVersion = 1, extra = {};
const side = () => sidebarOf(fleet, { version: sideVersion, triage: doc, ...extra });
reply('sidebar.get', () => side());
reply('sidebar.set', () => ({}));
reply('sidebar.clear', () => ({}));
/** The hub worked its list out again and says so. */
const relist = (over = {}) => { const { menuItems, ...next } = side(); event('sidebar.changed', { ...next, base: sideVersion, version: ++sideVersion, gone: [], ...over }); };

const S = await import(pathToFileURL(path.join(JS, 'store.js')).href);
const B = await import(pathToFileURL(path.join(JS, 'sidebar.js')).href);
const { connect } = await import(pathToFileURL(path.join(JS, 'bus.js')).href);
const act = await import(pathToFileURL(path.join(JS, 'actions.js')).href);
const view = await import(pathToFileURL(path.join(JS, 'views/sessions.js')).href);
const reconnect = async () => { socket.onclose && socket.onclose({ code: 1006 }); await settle(10); connect(); await settle(); };

// ── 1. Gated by the token's methods ───────────────────────────────────────
helloMethods = ['sessions.snapshots', 'federation.peers', 'sessions.sendMessage'];
connect();
await settle();
check('no triage read where the token may not', callsOf('sessionTriage.get').length === 0);
check('no lookout read where the token may not', callsOf('lookout.status').length === 0);
check('the hub is not taken to keep triage', S.triageSupported === false && S.triage === null);
check('the subscription asks for both events', socket.topics.includes('sessionTriage.changed') && socket.topics.includes('lookout.changed') && socket.topics.includes('sidebar.changed'));

// ── 2. Read on connect; events replace it; stale never wins ───────────────
helloMethods = [];
doc.version = 4;
await reconnect();
check('the document is read on connect', callsOf('sessionTriage.get').length === 1 && S.triage && S.triage.version === 4);
check('the lookout status is read on connect', callsOf('lookout.status').length === 1 && S.lookout && S.lookout.state === 'off');
check('the hub is known to keep triage', S.triageSupported === true);
event('sessionTriage.changed', { version: 6, pinned: { x: { order: 0, at: 1 } }, later: {}, done: {}, resurfaced: {} });
check('a newer event replaces the document', S.triage.version === 6 && !!S.triage.pinned.x);
event('sessionTriage.changed', { version: 5, pinned: {}, later: {}, done: {}, resurfaced: {} });
check('an older event is ignored', S.triage.version === 6 && !!S.triage.pinned.x);
event('sessionTriage.changed', { version: 99, pinned: {}, later: {}, done: {}, resurfaced: {} }, 'peer');
check('a peer\'s document never touches this hub\'s', S.triage.version === 6);
// A read that left before an event lands after it: the event stands.
doc = { ...empty(), version: 7 };
const read = S.loadTriage();
event('sessionTriage.changed', { version: 8, pinned: { y: { order: 0, at: 1 } }, later: {}, done: {}, resurfaced: {} });
await settle();
await read;
check('a read answered after a newer event is not applied', S.triage.version === 8 && !!S.triage.pinned.y);
// A read that returns an older version than held is not applied either.
doc = { ...empty(), version: 3 };
await Promise.all([S.loadTriage(), settle()]);
check('a stale read never replaces a newer document', S.triage.version === 8);
// Disconnect drops what is held.
socket.onclose({ code: 1006 });
await settle(10);
check('a disconnect clears the document and the lookout', S.triage === null && S.lookout === null);
check('but the hub is still known to keep triage (the setting stays)', S.triageSupported === true);
doc = { ...empty(), version: 10 };
connect();
await settle();
check('reconnecting reads it again', S.triage && S.triage.version === 10);

// ── 3. The hub's list ────────────────────────────────────────────────────
{
  // Words for time, by this device's clock.
  check('ages shorten with distance', [B.ageLabel(t(0.5)), B.ageLabel(t(4)), B.ageLabel(t(150)), B.ageLabel(Date.UTC(2026, 11, 15, 9)), B.ageLabel(Date.UTC(2026, 2, 3, 9))].join(',') === 'now,4m,2h,Tue,Mar 3');
  check('Later names the clock today, then the day', B.untilLabel(Date.UTC(2026, 11, 17, 21, 30)).startsWith('until 9:30') &&
    B.untilLabel(Date.UTC(2026, 11, 22, 9)) === 'until Tue' && B.untilLabel(Date.UTC(2027, 0, 5, 9)) === 'until Jan 5' && B.untilLabel(null) === 'until brought back');
  check('Do later choices land on native\'s times', B.laterUntil('later-hour') === Date.now() + 3600000 && B.laterUntil('later-evening') === Date.UTC(2026, 11, 17, 18)
    && B.laterUntil('later-tomorrow') === Date.UTC(2026, 11, 18, 9) && B.laterUntil('later-next-week') === Date.UTC(2026, 11, 21, 9) && B.laterUntil('later-open') === null);
  check('this evening is not offered once it has passed', B.laterUntil('later-evening', Date.UTC(2026, 11, 17, 19)) === undefined);

  // A change applies on top of the version it was made from, and nothing else.
  fleet = [{ sessionId: 'one', label: 'One', provider: 'claude', mode: 'idle' }, { sessionId: 'two', label: 'Two', provider: 'claude', mode: 'idle' }];
  await reconnect();
  check('the sidebar is read on connect', B.sidebar && B.sidebar.version === sideVersion && B.sidebar.total === 2);
  let reads = callsOf('sidebar.get').length;
  fleet[0].label = 'Uno';
  relist({ rows: { one: { ...side().rows.one, title: 'Uno' } } });
  check('a change replaces the rows it names and keeps the rest', B.rowOf('one').title === 'Uno' && B.rowOf('two').title === 'Two' && callsOf('sidebar.get').length === reads);
  fleet = fleet.slice(0, 1);
  relist({ rows: {}, gone: ['two'] });
  check('and drops the rows that left', B.rowOf('two') === null && B.sidebar.total === 1);
  const held = B.sidebar;
  event('sidebar.changed', { ...side(), base: sideVersion - 1, version: sideVersion, gone: [] });
  check('a change already held is ignored', B.sidebar === held);
  event('sidebar.changed', { ...side(), base: sideVersion, version: sideVersion + 1, sections: [], gone: [] }, 'peer');
  check('a linked machine\'s sidebar is not this hub\'s', B.sidebar === held);
  // One missed: what it was made from is not held, so the list is read whole.
  fleet[0].label = 'Eins';
  sideVersion += 3;
  event('sidebar.changed', { ...side(), base: sideVersion - 1, version: sideVersion, rows: {}, gone: [] });
  await settle();
  check('a change on top of one never seen reads the list again', callsOf('sidebar.get').length === reads + 1 && B.rowOf('one').title === 'Eins' && B.sidebar.version === sideVersion);
  // Already up to date after a reconnect: asked with the version held.
  await reconnect();
  check('a reconnect says which version it holds', callsOf('sidebar.get').at(-1).params.known === sideVersion);
}

// ── 4. Writes: ifVersion, and one retry after a lost compare-and-swap ─────
fleet = [
  { sessionId: 'r1', provider: 'claude', mode: 'idle' },
  { sessionId: 'r2', provider: 'claude', mode: 'idle' },
  { sessionId: 'r3', provider: 'claude', mode: 'idle' },
  { sessionId: 'kid', parentSessionId: 'r1', provider: 'claude', mode: 'idle' },
  { sessionId: 'lk', provider: 'claude', mode: 'idle', lookout: true },
];
doc = { ...empty(), version: 20 };
await reconnect();
check('the fleet is held', S.sessions.has('r1') && S.sessions.has('kid') && S.triage.version === 20);
let err = await Promise.all([S.pinRoot('r1'), settle()]).then(([e]) => e);
check('a pin carries the version it was made against', err === '' && callsOf('sessionTriage.pin').at(-1).params.ifVersion === 20 && !!S.triage.pinned.r1);
doc.version += 5;  // another client changed the document; no event reached us
const before = calls.length;
err = await Promise.all([S.pinRoot('r2'), settle(200)]).then(([e]) => e);
const seqd = calls.slice(before).map((c) => c.method + (c.params.ifVersion ? '@' + c.params.ifVersion : '')).join(',');
check('a version conflict re-reads and tries once more', err === '' && seqd === 'sessionTriage.pin@21,sessionTriage.get,sessionTriage.pin@26', seqd);
check('and the retry lands', !!S.triage.pinned.r2 && S.triage.version === 27);
// A reorder retried is computed again from the fresh document.
doc.pinned.r3 = { order: 0, at: 1 }; doc.pinned.r1.order = 1; doc.pinned.r2.order = 2; doc.version += 1;
err = await Promise.all([S.movePin('r2', -1), settle(200)]).then(([e]) => e);
const reorders = callsOf('sessionTriage.reorder');
check('a pin move is recomputed from the document that won', err === '' && reorders.length === 2 &&
  reorders[0].params.sessionIds.join(',') === 'r2,r1' && reorders[1].params.sessionIds.join(',') === 'r3,r2,r1',
  reorders.map((r) => r.params.sessionIds.join(',')).join(' / '));
check('and the pins are in the new order', S.pinOrder().join(',') === 'r3,r2,r1');
// Two lost races in a row: the second is reported, not retried forever.
const pinReply = replies.get('sessionTriage.pin');
reply('sessionTriage.pin', (p) => { doc.version++; return pinReply(p); });
err = await Promise.all([S.pinRoot('kid'), settle(200)]).then(([e]) => e);
check('a second conflict is reported', /version conflict/.test(err) && callsOf('sessionTriage.pin').filter((c) => c.params.sessionId === 'kid').length === 2, err);
reply('sessionTriage.pin', pinReply);

// ── 5. Restore on send: Done comes back, Later stays ─────────────────────
doc = { ...empty(), version: 40, done: { r1: { at: t(10) } }, later: { r2: { until: t(-60), at: t(10) } } };
await Promise.all([S.loadTriage(), settle()]);
let n = callsOf('sessionTriage.restore').length;
await Promise.all([act.send('kid', 'keep going'), settle(200)]);
const restored = callsOf('sessionTriage.restore').slice(n);
check('sending into a Done lineage restores its root', restored.length === 1 && restored[0].params.sessionId === 'r1' && !S.triage.done.r1,
  JSON.stringify(restored.map((c) => c.params)));
n = callsOf('sessionTriage.restore').length;
await Promise.all([act.send('r2', 'later is fine'), settle(200)]);
check('sending into a Later lineage leaves it set aside', callsOf('sessionTriage.restore').length === n && !!S.triage.later.r2);
await Promise.all([act.send('r3', 'nothing marked'), settle(200)]);
check('sending into an unmarked lineage writes nothing', callsOf('sessionTriage.restore').length === n);

// A linked machine's session is kept here under `hub:<machine>/<id>`, by a hub
// that says it can.
event('sessions.snapshot', { sessionId: 'far', label: 'Far', mode: 'idle' }, 'laptop');
event('sessions.snapshot', { sessionId: 'farkid', parentSessionId: 'far', label: 'Far kid', mode: 'idle' }, 'laptop');
await settle(10);
const FAR = 'hub:laptop/far', farRow = { root: 'far', host: 'laptop' };
check('a linked row is kept by its machine and id', S.triageKey('far') === FAR && B.rootKey(farRow) === FAR && B.rootKey({ root: 'r1' }) === 'r1');
check('one of another paired machine is not this hub\'s', B.rootKey({ root: 'far', at: 'other' }) === '');
check('a hub that does not say so is asked nothing', !S.canTriage(FAR) && S.canTriage('r1'));
doc = { ...empty(), version: 60, linked: true, done: { [FAR]: { at: t(10) } } };
await Promise.all([S.loadTriage(), settle()]);
check('one that does may be', S.canTriage(FAR) && S.canTriage('r1'));
n = callsOf('sessionTriage.restore').length;
await Promise.all([act.send('farkid', 'go on'), settle(200)]);
check('sending into it brings its lineage back', callsOf('sessionTriage.restore').slice(n).map((c) => c.params.sessionId).join() === FAR);

// A message to the assistant the hub started afresh goes to the new
// conversation; the reply says where, and the client follows it.
reply('sessions.sendMessage', (params) => (params.sessionId === 'lk-old' ? { ok: true, sessionId: 'lk-new', redirected: true } : { ok: true }));
const moved = await Promise.all([act.send('lk-old', 'are we there yet?'), settle(200)]).then(([r]) => r);
check('a redirected send resolves to the new conversation', moved.ok && moved.to === 'lk-new', JSON.stringify(moved));
const stayed = await Promise.all([act.send('r3', 'plain'), settle(200)]).then(([r]) => r);
check('an ordinary send resolves to that it was taken', stayed.ok === true && !stayed.to, JSON.stringify(stayed));
check('redirectedTo reads only a redirect to another session',
  act.redirectedTo('a', { redirected: true, sessionId: 'b' }) === 'b' && act.redirectedTo('a', { sessionId: 'b' }) === ''
  && act.redirectedTo('a', { redirected: true, sessionId: 'a' }) === '' && act.redirectedTo('a', null) === '');
reply('sessions.sendMessage', () => ({ ok: true }));

// ── 6. The Lookout row ────────────────────────────────────────────────────
check('off: informational only', JSON.stringify(S.lookoutRow()) === JSON.stringify({ id: '', name: 'Juno', state: 'off', text: 'Off — tap to start' }));
check('no name reads as Juno', S.assistantName() === 'Juno' && S.assistantName(null) === 'Juno' &&
  S.assistantName({ name: '   ' }) === 'Juno' && S.assistantName({ name: 7 }) === 'Juno');
check('a name is trimmed, collapsed and capped', S.assistantName({ name: '  Iris   Two ' }) === 'Iris Two' && S.assistantName({ name: 'x'.repeat(40) }) === 'x'.repeat(24));
event('lookout.changed', { state: 'idle', sessionId: 'lk', unread: 0, counts: { needsYou: 0, working: 1 } });
check('idle', S.lookoutRow().text === 'Nothing new' && S.lookoutRow().id === 'lk');
event('lookout.changed', { state: 'noticing', sessionId: 'lk', unread: 3, counts: { needsYou: 0, working: 1 } });
check('noticing counts unread', S.lookoutRow().text === '3 new' && S.lookoutRow().state === 'noticing');
event('lookout.changed', { state: 'needsYou', sessionId: 'lk', unread: 3, counts: { needsYou: 2, working: 1 } });
check('needs you counts the fleet', S.lookoutRow().text === '2 need you' && S.lookoutRow().state === 'needsYou');
event('lookout.changed', { state: 'off', unread: 0, counts: { needsYou: 0, working: 0 } }, 'peer');
check('a peer\'s lookout is not this hub\'s', S.lookoutRow().state === 'needsYou');
S.upsert({ ...S.sessions.get('lk'), pendingQuestions: [{ question: 'Which?' }] });
check('its own question outranks the fleet\'s', S.lookoutRow().text === 'Needs your answer');
S.upsert({ ...S.sessions.get('lk'), pendingQuestions: [] });
event('lookout.changed', { state: 'idle', sessionId: 'lk', unread: 0, counts: { needsYou: 0, working: 0 } });

// ── 7. Rendering ─────────────────
function stub() {
  const kids = new Map();
  const e = {
    innerHTML: '', hidden: false, value: '', dataset: {}, style: {}, scrollTop: 0, listeners: {},
    classList: { add() {}, remove() {}, toggle() {}, contains: () => false },
    addEventListener(type, fn) { (e.listeners[type] ||= []).push(fn); },
    querySelector(sel) { if (!kids.has(sel)) kids.set(sel, stub()); return kids.get(sel); },
    querySelectorAll: () => [],
    children: [], contains: () => false,
    get firstElementChild() { return e.children[0] || null; },
    insertBefore(b, at) { b.remove(); b.parent = e; e.children.splice(at ? e.children.indexOf(at) : e.children.length, 0, b); },
  };
  return e;
}
const markup = (list) => list.children.map((b) => b.outerHTML).join('');
const render = async () => {
  const root = stub();
  const v = view.mount(root, { go: (h) => { render.went = h; } });
  await settle(20);
  v.update();
  const list = root.querySelector('[data-list]');
  const html = markup(list);
  v.destroy();
  return { html, list, v, root };
};
// Click a button the list rendered: a stand-in for the event's target.
const click = async (list, dataset) => {
  const button = { dataset, closest: (sel) => (sel === 'button' ? button : null) };
  for (const fn of list.listeners.click || []) await fn({ target: button });
};
fleet = [
  { sessionId: 'lk', provider: 'claude', mode: 'idle', lookout: true },
  { sessionId: 'a', provider: 'claude', mode: 'idle', lastActivity: t(5), startedAt: iso(60) },
  { sessionId: 'a-kid', parentSessionId: 'a', provider: 'claude', mode: 'working', startedAt: iso(30) },
  { sessionId: 'b', provider: 'claude', mode: 'idle', lastActivity: t(20), startedAt: iso(90) },
  { sessionId: 'c', provider: 'claude', mode: 'idle', lastActivity: t(30), startedAt: iso(90) },
];
extra = { hidden: ['lk'] };
doc = { ...empty(), version: 60, pinned: { b: { order: 0, at: 1 } }, done: { c: { at: t(2) } } };
await reconnect();
event('lookout.changed', { state: 'noticing', sessionId: 'lk', unread: 2, counts: { needsYou: 0, working: 1 } });
await settle(20);
let tri = await render();
const at = (s) => tri.html.indexOf(s);
check('the Lookout row comes first, with its summary', at('class="lookout"') >= 0 && at('class="lookout"') < at('data-section="pinned"') && tri.html.includes('2 new'));
check('the Lookout\'s own session is not listed again', !tri.html.includes('data-open="lk"'));
check('sections in order', at('data-section="pinned"') < at('data-open="b"') && at('data-open="b"') < at('class="listgap"') &&
  at('class="listgap"') < at('data-open="a"') && at('data-open="a"') < at('data-open="a-kid"') && at('data-open="a-kid"') < at('data-fold="done"'));
check('the one list has no heading', !/data-section="(?!pinned)/.test(tri.html));
check('a working child is nested under its root', /data-id="a-kid" style="--d:1"/.test(tri.html));
check('Done starts collapsed', at('data-fold="done"') >= 0 && !tri.html.includes('data-open="c"'));
check('a swipe offers native\'s hover buttons', tri.html.includes('data-tdone="a"') && tri.html.includes('data-archive="a"') && !tri.html.includes('data-tdone="a-kid"'));
check('roots show their time', /data-open="a"[\s\S]*?<span class="when">5m<\/span>/.test(tri.html));
await click(tri.list, { fold: 'done' });
tri = await render();
check('opening Done lists it', tri.html.includes('data-open="c"') && !tri.html.includes('data-tdone="c"'));
await click(tri.list, { lookout: 'lk' });
check('tapping the Lookout opens its chat', render.went === '#/s/lk');
check('the counts say how many show each mark', /data-only="working"[^>]*aria-label="1 working, show only these"/.test(tri.html) && !tri.html.includes('data-only="waiting"') && !tri.html.includes('data-count'));
await click(tri.list, { only: 'working' });
tri = await render();
check('a count lists only its rows, under their roots', tri.html.includes('data-open="a-kid"') && tri.html.includes('data-open="a"') && !tri.html.includes('data-open="b"') && !tri.html.includes('data-fold') && tri.html.includes('data-count>2 / 4<') && /class="count on" data-only="working"/.test(tri.html), tri.html.match(/data-count>[^<]*/)?.[0]);
await click(tri.list, { only: 'working' });
tri = await render();
check('tapped again, everything', tri.html.includes('data-open="b"') && tri.html.includes('data-fold="done"'));
event('lookout.changed', { state: 'off', unread: 0, counts: { needsYou: 0, working: 0 } });
await settle(20);
tri = await render();
check('an off Lookout can be started from its row', tri.html.includes('class="lookout"') && tri.html.includes('data-lookout=""') && tri.html.includes('>Off — tap to start<'));
check('the row is called Juno when the hub sends no name', tri.html.includes('<b>Juno</b>') && tri.html.includes('aria-label="Juno, Off — tap to start"') && !tri.html.includes('<b>Lookout</b>'));
event('lookout.changed', { state: 'idle', sessionId: 'lk', name: 'Iris', unread: 0, counts: { needsYou: 0, working: 0 } });
await settle(20);
tri = await render();
check('a custom name is the row\'s label', tri.html.includes('<b>Iris</b>') && tri.html.includes('aria-label="Iris, Nothing new"'));
const searched = async (text) => {
  const root = stub();
  const v = view.mount(root, { go() {} });
  await settle(20);
  const input = root.querySelector('input');
  input.value = text;
  input.oninput();
  const html = markup(root.querySelector('[data-list]'));
  input.value = '';
  input.oninput();
  v.destroy();
  return html;
};
for (const q of ['iris', 'IR', 'lookout', 'Look']) check(`search "${q}" finds the row`, (await searched(q)).includes('class="lookout"'));
check('a search for neither hides the row', !(await searched('juno')).includes('class="lookout"'));
// Renaming: an operator token that may save config; else read-only.
check('no rename without config.save', S.canRenameAssistant() === false);
event('lookout.changed', { state: 'idle', sessionId: 'lk', unread: 0, counts: { needsYou: 0, working: 0 } });
// One row changing leaves every other row's element alone.
{
  relist();
  const root = stub();
  const v = view.mount(root, { go() {} });
  await settle(20);
  v.update();
  const list = root.querySelector('[data-list]');
  const was = [...list.children], b = fleet.find((x) => x.sessionId === 'b');
  b.label = 'Renamed';
  relist();
  v.update();
  const fresh = list.children.filter((x) => !was.includes(x));
  check(`a renamed session redraws its own row only`, was.length > 5 && list.children.length === was.length && fresh.length === 1 && fresh[0].outerHTML.includes('Renamed'),
    `${fresh.length} of ${list.children.length} new`);
  v.destroy();
}
// An endless animation that moves anything but transform or opacity lays the
// page out again every frame, for as long as an agent works.
{
  const css = fs.readFileSync(path.join(JS, '../app.css'), 'utf8').replace(/\/\*[^]*?\*\//g, '');
  const endless = [...css.matchAll(/animation:\s*([\w-]+)[^;}]*\binfinite\b/g)].map((m) => m[1]);
  check('the endless animations are found', endless.includes('breathe') && endless.includes('spin'), endless.join(','));
  for (const name of new Set(endless)) {
    const frames = new RegExp(`@keyframes ${name}\\s*\\{((?:[^{}]*\\{[^{}]*\\})*)`).exec(css);
    const props = [...(frames ? frames[1] : '').matchAll(/([\w-]+)\s*:/g)].map((m) => m[1]);
    check(`${name} moves on the compositor`, props.length > 0 && props.every((p) => p === 'transform' || p === 'opacity'), props.join(','));
  }
}
// Swipe actions from the list reach the hub.
n = callsOf('sessionTriage.done').length;
await Promise.all([click(tri.list, { tdone: 'a' }), settle(100)]);
check('Done from the row marks the root', callsOf('sessionTriage.done').length === n + 1 && callsOf('sessionTriage.done').at(-1).params.sessionId === 'a' && !!S.triage.done.a);

// Finished turns, the hub going away, and what an older page kept.
{
  extra = { unseen: ['b'] };
  doc.later.c = { until: null, at: 1 };
  relist();
  let st = await render();
  check('a finished turn nobody opened is marked', st.html.includes('aria-label="1 finished,') && st.html.includes('<span class="st t-success">Finished</span>'));
  socket.onclose({ code: 1006 });
  await settle(10);
  st = await render();
  check('offline: the same rows, said to be offline', st.html.includes('data-open="b"') && st.html.includes('<span class="st t-muted">Offline</span>') && !st.html.includes('Finished<') && !st.html.includes('data-archive='));
  connect();
  await settle();
  // Opening a chat marks its finished turn read, once, for every client.
  reply('sessionSeen.mark', () => ({ ok: true }));
  B.markSeen('b'); B.markSeen('b'); B.markSeen('a');
  await settle();
  check('opening a chat marks its finish read', JSON.stringify(callsOf('sessionSeen.mark').map((c) => c.params)) === '[{"sessionId":"b"}]');
  // The assistant's own chat too, though no section lists it.
  const heldList = B.sidebar;
  socket.frame({ op: 'event', event: { type: 'sidebar.changed', data: { ...heldList, base: heldList.version, version: heldList.version + 1,
    rows: {}, assistant: { working: false, unseen: true, id: 'juno', row: { ...heldList.rows.b, unseen: true, menu: ['open', 'rename'] } } } } });
  await settle();
  B.markSeen('juno');
  await settle();
  check('and so does opening the assistant\'s', callsOf('sessionSeen.mark').at(-1).params.sessionId === 'juno' && !B.listedPins().includes('juno'));
  // What each client used to keep for itself goes to the hub.
  localStorage.setItem('wks.mnext.sidebarView', 'triage');
  localStorage.setItem('wks.mnext.firstTidy', 'moved');
  localStorage.setItem('wks.mnext.clearedChildren', JSON.stringify(['a/sub1']));
  n = calls.length;
  await reconnect();
  const given = calls.slice(n).filter((c) => /^sidebar\.(set|clear)$/.test(c.method)).map((c) => JSON.stringify(c.params)).sort().join(' ');
  check('an older page\'s own choices are handed over once', given === '{"firstTidyDecided":true} {"keys":["agent:[\\"a\\",\\"sub1\\"]"]}', given);
  check('and forgotten here', ['sidebarView', 'firstTidy', 'clearedChildren'].every((k) => localStorage.getItem('wks.mnext.' + k) === null));
}

// ── 8. Every shared case, drawn ───────────────────────────────────────────
// The hub and the native app are held to the same file by their own tests.
{
  const cases = JSON.parse(fs.readFileSync(path.join(ROOT, 'contracts/sidebar-cases.json'), 'utf8'));
  const { sections, rows } = cases.expected;
  const held = { fleet, doc };
  fleet = cases.rows;
  doc = { ...empty(), version: doc.version + 1 };
  S.sessions.clear();
  reply('sidebar.get', () => ({ version: ++sideVersion, view: 'triage', total: Object.keys(rows).length, hosts: [], menuItems: {},
    sections: sections.map((s) => ({ id: s.id, label: s.label, collapsible: false, lineages: [{ rows: s.rows.map((r) => ({ id: r.split(' ')[0], depth: +r.split(' ')[1] })) }] })),
    rows: Object.fromEntries(Object.entries(rows).map(([id, r]) => [id, { root: id, cwd: '', provider: 'claude', asks: false, midTurn: false, ...r,
      subagents: (r.subagents || []).map(([title, status, tone, provider, model], i) => ({ id: 'n' + i, title, status, tone, provider, model, working: false })) }])) }));
  await reconnect();
  const st = await render();
  const text = (html) => html.replace(/<[^>]*>/g, '');
  const drawn = [...st.html.matchAll(/data-section="(\w+)"[^]*?<span class="overline">([^<]*)<span class="n">(\d+)|data-id="([^"/]+)" style="--d:(\d+)"/g)].map((m) => (m[1] ? `# ${m[1]} ${m[2]} ${m[3]}` : `${m[4]} ${m[5]}`));
  const wanted = sections.flatMap((s) => [...(s.label ? [`# ${s.id} ${s.label} ${s.rows.length}`] : []), ...s.rows]);
  check('cases: every section, order, depth and count', drawn.join('|') === wanted.join('|'), drawn.join('|'));
  const wrong = Object.entries(rows).filter(([id, r]) => {
    const html = st.html.slice(st.html.indexOf(`data-id="${id}"`)).split('</button>\n  </div>')[0];
    return !(html.includes(`<span class="title">${r.title.replace(/&/g, '&amp;')}</span>`) && html.includes(`<span class="pj">${r.project}</span>`) &&
      html.includes(`<span class="st t-${r.mark === 'working' && r.tone === 'busy' ? 'accent' : r.tone}">${r.status}</span>`) === (r.status !== 'Idle') && text(html).includes(r.model || 'Provider default') && (html.match(/<span class="mk [a-z]+ t-([a-z]+)"/) || [])[1] === { waiting: 'warning', failed: 'error', finished: 'success', working: 'accent' }[r.mark]);
  }).map(([id]) => id);
  check('cases: every row\'s title, project, model, status word, tone and mark', wrong.length === 0, wrong.join());
  const kids = Object.values(rows).flatMap((r) => r.subagents || []);
  check('cases: every subagent', kids.length > 0 && kids.every(([title, status, tone]) => st.html.includes(`<span class="title">${title}</span>`) && st.html.includes(`<span class="st t-${tone}">${status}</span>`)));
  reply('sidebar.get', () => side());
  ({ fleet, doc } = held);
  extra = {};
  sideVersion++;
  S.sessions.clear();
}

// ── 9. The first tidy ─────────────────────────────────────────────────────
// The hub says which roots (`tidy`), until some client has answered.
const olds = (n) => Array.from({ length: n }, (_, i) => 'old' + i).sort();
const tidyFleet = (n) => [...olds(n), 'tpin'].map((id) => ({ sessionId: id, provider: 'claude', mode: 'idle', lastActivity: t(20000) }));
const tidyDoc = () => ({ ...empty(), version: 80, pinned: { tpin: { order: 0, at: 1 } } });
let skip = new Set();
reply('sessionTriage.doneMany', (p) => {
  const out = mutate(p, () => { for (const id of p.sessionIds) if (!skip.has(id)) doc.done[id] = { at: Date.now() }; });
  return { ...out, applied: p.sessionIds.filter((id) => !skip.has(id)), skipped: p.sessionIds.filter((id) => skip.has(id)).map((id) => ({ sessionId: id, reason: 'pinned' })) };
});
reply('sessionTriage.restoreMany', (p) => mutate(p, () => { for (const id of p.sessionIds) { delete doc.done[id]; delete doc.later[id]; } }));
const offered = () => (B.tidyOffer() || []).join(',') || null;
S.sessions.clear();
fleet = tidyFleet(5);
doc = tidyDoc();
extra = { tidy: olds(5) };
const decided = () => callsOf('sidebar.set').filter((c) => c.params.firstTidyDecided).length;
const already = decided(), answered_ = () => decided() - already;
reply('sidebar.set', (p) => { if (p.firstTidyDecided) { extra = {}; setTimeout(relist, 0); } return {}; });
// A token whose tier lacks the bulk move: not offered.
helloMethods = ['sessions.snapshots', 'federation.peers', 'sidebar.get', 'sessionTriage.get', 'sessionTriage.done', 'lookout.status'];
await reconnect();
check('tidy: the fleet and document are held', S.sessions.has('old0') && S.triage && S.triage.version === 80);
check('tidy: not offered without sessionTriage.doneMany in the tier', offered() === null);
helloMethods = [];
await reconnect();
check('tidy: what the hub names is offered', offered() === olds(5).join(','), String(offered()));
tri = await render();
check('tidy: the card sits below the Lookout row', tri.html.includes('data-first-tidy') && tri.html.includes('5 sessions have been idle for more than a week. Move them to Done?') &&
  (tri.html.indexOf('class="lookout') < 0 || tri.html.indexOf('class="lookout') < tri.html.indexOf('data-first-tidy')));
// Rows an assistant placed say by whom, and why to a screen reader.
{
  const rows = side().rows;
  relist({ rows: { ...rows, tpin: { ...rows.tpin, by: 'Juno', why: 'Pinned by Juno: Keep an eye on it' } } });
  const noted = await render();
  check('a root the assistant placed is tagged with its name', /data-open="tpin"[^>]*aria-label="[^"]*Pinned by Juno: Keep an eye on it[^"]*"[^]*?<span class="tag">by Juno<\/span>/.test(noted.html));
  // An open chat says what the list says of a turn that did not finish.
  for (const word of ['Blocked', 'Failed', 'Limit', 'Interrupted', 'Stopped']) {
    relist({ rows: { ...rows, tpin: { ...rows.tpin, status: word, tone: 'warning' } } });
    check(`the chat says ${word} too`, S.status(S.sessions.get('tpin')).label === word, S.status(S.sessions.get('tpin')).label);
  }
  relist({ rows: { ...rows, tpin: { ...rows.tpin, merged: true, why: 'Moved to Done: its pull request was merged' } } });
  check('a root its merge moved to Done is tagged so', /data-open="tpin"[^>]*aria-label="[^"]*its pull request was merged[^"]*"[^]*?<span class="tag">Merged<\/span>/.test((await render()).html));
  relist();
}
socket.onclose({ code: 1006 });
await settle(10);
check('tidy: not while disconnected', offered() === null);
connect();
await settle();
check('tidy: back once connected', offered() === olds(5).join(','));
// Move: one call with the roots; the hub skips one; Undo restores what it moved.
skip = new Set(['old4']);
tri = await render();
await Promise.all([click(tri.list, { tidy: '' }), settle(100)]);
const many = callsOf('sessionTriage.doneMany');
check('tidy: Move sends doneMany with the root ids', many.length === 1 && [...many[0].params.sessionIds].sort().join(',') === olds(5).join(','), JSON.stringify(many.map((c) => c.params)));
check('tidy: the document the hub answers is applied', !!S.triage.done.old0 && !S.triage.done.old4);
check('tidy: the Undo names what moved', B.tidyUndo && B.tidyUndo.ids.join(',') === 'old0,old1,old2,old3' && B.movedText(B.tidyUndo.ids.length, B.tidyUndo.skipped) === 'Moved 4 (1 skipped)');
check('tidy: without skips it says to Done', B.movedText(6, 0) === 'Moved 6 to Done');
check('tidy: answered for every client', answered_() === 1 && offered() === null);
tri = await render();
check('tidy: the Undo replaces the card', tri.html.includes('data-first-tidy-undo') && tri.html.includes('Moved 4 (1 skipped)') && !tri.html.includes('data-tidy-not-now'));
await Promise.all([click(tri.list, { undoTidy: '' }), settle(100)]);
const back = callsOf('sessionTriage.restoreMany');
check('tidy: Undo sends restoreMany with the applied ids', back.length === 1 && back[0].params.sessionIds.join(',') === 'old0,old1,old2,old3' && !S.triage.done.old0 && B.tidyUndo === null);
// The Undo lapses on its own.
skip = new Set();
doc.done = { tdone: { at: 1 } }; doc.version++;
await Promise.all([S.loadTriage(), settle()]);
await Promise.all([B.runTidy(olds(5)), settle(50)]);
check('tidy: an Undo is offered', !!B.tidyUndo);
await settle(10100);
check('tidy: and lapses after ten seconds', B.tidyUndo === null);
// Not now: answered for every client, and nothing moved.
extra = { tidy: olds(5) };
relist();
check('tidy: offered while no client has answered', offered() === olds(5).join(','), String(offered()));
n = calls.length;
tri = await render();
await Promise.all([click(tri.list, { tidyNotNow: '' }), settle(50)]);
check('tidy: Not now is told to the hub and moves nothing', answered_() === 3 && offered() === null && !calls.slice(n).some((c) => /Many$/.test(c.method)), String(answered_()));
// A failure says why and keeps the offer.
extra = { tidy: olds(5) };
relist();
reply('sessionTriage.doneMany', () => { throw new Error('the hub is busy'); });
const busy = await Promise.all([B.runTidy(olds(5)), settle(50)]).then(([r]) => r);
check('tidy: a failed move says why and keeps the offer', busy.err === 'the hub is busy' && offered() === olds(5).join(',') && answered_() === 3);

// ── 10. Renaming the assistant ────────────────────────────────────────────
let config = { agents: { lookout: { name: 'Juno' } } };
reply('config.save', (p) => {
  const name = p && p.agents && p.agents.lookout && p.agents.lookout.name;
  if (typeof name === 'string' && !/^[\p{L}\p{N}' -]{1,24}$/u.test(name)) throw new Error('agents.lookout.name: use 1 to 24 letters, digits, spaces, hyphens or apostrophes');
  if (typeof name === 'string') config = { agents: { lookout: { name } } };
  return JSON.parse(JSON.stringify(config));
});
helloMethods = ['sessions.snapshots', 'federation.peers', 'sessionTriage.get', 'lookout.status', 'config.save'];
helloScope = 'operator';
await reconnect();
check('rename: an operator that may save config may rename it', S.canRenameAssistant() === true);
n = callsOf('config.save').length;
const renamed = await Promise.all([S.renameAssistant('  Ada   Byron '), settle(50)]).then(([r]) => r);
const saves = callsOf('config.save').slice(n);
check('rename: saves agents.lookout.name, collapsed', renamed === '' && saves.length === 1 && JSON.stringify(saves[0].params) === JSON.stringify({ agents: { lookout: { name: 'Ada Byron' } } }), JSON.stringify(saves.map((c) => c.params)));
check('rename: shown at once', S.assistantName() === 'Ada Byron' && S.lookoutRow().name === 'Ada Byron');
const blank = await Promise.all([S.renameAssistant('   '), settle(50)]).then(([r]) => r);
check('rename: blank saves the default', blank === '' && callsOf('config.save').at(-1).params.agents.lookout.name === 'Juno' && S.assistantName() === 'Juno');
const refused = await Promise.all([S.renameAssistant('<b>'), settle(50)]).then(([r]) => r);
check('rename: the hub\'s refusal is said and nothing changes', /agents\.lookout\.name/.test(refused) && S.assistantName() === 'Juno', refused);
reply('config.save', () => ({ agents: { lookout: { name: 'Juno' } } }));
const skipped = await Promise.all([S.renameAssistant('Iris'), settle(50)]).then(([r]) => r);
check('rename: a save the hub did not keep is reported', /did not save/.test(skipped) && S.assistantName() === 'Juno');
// Running summaries: on unless the hub says false; switched through config.save.
check('summaries: on when the hub does not say', S.summariesOn() === true && S.summariesOn({ state: 'idle', summaries: false }) === false);
reply('config.save', (params) => params);
n = callsOf('config.save').length;
const off = await Promise.all([S.setSummaries(false), settle(50)]).then(([r]) => r);
check('summaries: off saves agents.lookout.summaries false', off === '' && callsOf('config.save').length === n + 1
  && JSON.stringify(callsOf('config.save').at(-1).params) === JSON.stringify({ agents: { lookout: { summaries: false } } }) && S.summariesOn() === false);
reply('config.save', () => ({ agents: { lookout: { summaries: false } } }));
const kept = await Promise.all([S.setSummaries(true), settle(50)]).then(([r]) => r);
check('summaries: a save the hub did not keep is reported', /did not save/.test(kept) && S.summariesOn() === false);
// The assistant's folder and idle reset: read from the hub's config, saved
// through config.save.
check('folder: blank and 8 hours when the config does not say', S.assistantFolder({}) === '' && S.freshAfterIdleHours({}) === 8
  && S.assistantFolder({ agents: { lookout: { cwd: '~/juno' } } }) === '~/juno'
  && S.freshAfterIdleHours({ agents: { lookout: { freshAfterIdleHours: 24 } } }) === 24
  && S.freshAfterIdleHours({ agents: { lookout: { freshAfterIdleHours: 5 } } }) === 8);
reply('config.save', (params) => params);
n = callsOf('config.save').length;
const folder = await Promise.all([S.setAssistantFolder('  /srv/juno '), settle(50)]).then(([r]) => r);
check('folder: saves agents.lookout.cwd, trimmed', folder === '' && callsOf('config.save').length === n + 1
  && JSON.stringify(callsOf('config.save').at(-1).params) === JSON.stringify({ agents: { lookout: { cwd: '/srv/juno' } } })
  && S.assistantFolder() === '/srv/juno');
const idle = await Promise.all([S.setFreshAfterIdleHours(24), settle(50)]).then(([r]) => r);
check('idle: saves agents.lookout.freshAfterIdleHours', idle === ''
  && JSON.stringify(callsOf('config.save').at(-1).params) === JSON.stringify({ agents: { lookout: { freshAfterIdleHours: 24 } } })
  && S.freshAfterIdleHours() === 24);
n = callsOf('config.save').length;
const odd = await S.setFreshAfterIdleHours(5);
check('idle: a choice outside Off/4/8/24 is not sent', /Choose/.test(odd) && callsOf('config.save').length === n);
reply('config.save', () => ({ agents: { lookout: { cwd: '/srv/juno' } } }));
const unkept = await Promise.all([S.setAssistantFolder('/elsewhere'), settle(50)]).then(([r]) => r);
check('folder: a save the hub did not keep is reported', /did not save/.test(unkept) && S.assistantFolder() === '/srv/juno');
// What the assistant runs on: its own provider, else the manager's.
const runsOn = (agents) => { const a = S.assistantAgent({ agents }); return a.acpAgent || a.provider; };
check('runs on: as the hub works it out', runsOn({}) === 'claude' && runsOn({ managerProvider: 'pi' }) === 'pi'
  && runsOn({ managerProvider: 'pi', lookout: { provider: 'codex' } }) === 'codex'
  && runsOn({ managerProvider: 'pi', lookout: { provider: 'acp', acpAgent: 'gem' } }) === 'gem');
reply('config.save', (params) => params);
const agentSave = async (agent, sent) => {
  const r = await Promise.all([S.setAssistantAgent(agent), settle(50)]).then(([e]) => e);
  const now = S.assistantAgent();
  return r === '' && JSON.stringify(callsOf('config.save').at(-1).params) === JSON.stringify({ agents: sent })
    && now.provider === agent.provider && now.acpAgent === (agent.acpAgent || '');
};
check('runs on: a custom agent is the assistant’s alone', await agentSave({ provider: 'acp', acpAgent: 'gem' }, { lookout: { provider: 'acp', acpAgent: 'gem' } }));
check('runs on: a provider replaces it', await agentSave({ provider: 'opencode' }, { managerProvider: 'opencode', lookout: { provider: null } }));
reply('config.save', () => ({ agents: { managerProvider: 'claude' } }));
const other = await Promise.all([S.setAssistantAgent({ provider: 'pi' }), settle(50)]).then(([r]) => r);
check('runs on: a save the hub did not keep is reported', /did not save/.test(other) && S.assistantAgent().provider === 'opencode');
// ── 11. The user's skills ────────────────────────────────────────────────
// Read through lookout.skills where the token may; deleted through
// lookout.skillRemove only from an operator token the hub offers it to.
let skillStore = [
  { name: 'release-notes', description: 'Draft release notes', body: 'x', by: 'assistant', request: 'write release notes' },
  { name: 'triage-bugs', description: 'Sort new bugs', body: 'y', by: 'user' },
  { name: '', description: 'nameless rows are dropped' },
];
reply('lookout.skills', () => ({ skills: JSON.parse(JSON.stringify(skillStore)), skipped: [], max: 100 }));
reply('lookout.skillRemove', (p) => { skillStore = skillStore.filter((sk) => sk.name !== p.name); return { name: p.name, removed: true }; });
helloMethods = ['sessions.snapshots', 'federation.peers', 'sessionTriage.get', 'lookout.status', 'config.save'];
await reconnect();
n = callsOf('lookout.skills').length;
check('skills: not read without the method', S.canReadSkills() === false && (await S.loadSkills()) === '' && S.userSkills() === null
  && callsOf('lookout.skills').length === n);
// Settings mounted before lookout.status arrives: no rows yet, then the
// list is read as soon as the status lands (not stuck on Loading).
helloMethods = ['sessions.snapshots', 'federation.peers', 'sessionTriage.get', 'config.save', 'lookout.skills', 'lookout.skillRemove'];
await reconnect();
const settingsView = await import(pathToFileURL(path.join(JS, 'views/settings.js')).href);
const settingsRoot = stub();
const settingsPage = settingsRoot.querySelector('[data-page]');
const sv = settingsView.mount(settingsRoot, { go() {}, back() {} });
await settle(20);
check('skills: no rows before the assistant\'s status', S.canReadSkills() === false && !/data-skill/.test(settingsPage.innerHTML));
n = callsOf('lookout.skills').length;
helloMethods = [...helloMethods, 'lookout.status'];
await reconnect();
sv.update();
await settle(50);
sv.update();
check('skills: read once the status lands, then listed', callsOf('lookout.skills').length === n + 1
  && /data-skill-row="release-notes"/.test(settingsPage.innerHTML) && !/data-skills-loading/.test(settingsPage.innerHTML), settingsPage.innerHTML.slice(0, 200));
check('skills: an operator token gets a delete button', /data-skill-remove="triage-bugs"/.test(settingsPage.innerHTML));
// A change published as lookout.changed's skillsVersion re-reads the list.
skillStore = [...skillStore, { name: 'standup', description: 'Write the standup', by: 'assistant' }];
n = callsOf('lookout.skills').length;
event('lookout.changed', { ...JSON.parse(JSON.stringify(lookout)), skillsVersion: 7 });
await settle(50);
check('skills: a new skillsVersion re-reads the list', callsOf('lookout.skills').length === n + 1
  && S.userSkills().skills.some((sk) => sk.name === 'standup'));
event('lookout.changed', { ...JSON.parse(JSON.stringify(lookout)), skillsVersion: 7, unread: 3 });
await settle(50);
check('skills: the same skillsVersion does not', callsOf('lookout.skills').length === n + 1);
skillStore = skillStore.filter((sk) => sk.name !== 'standup');
const skillsRead = await Promise.all([S.loadSkills(), settle(50)]).then(([r]) => r);
const skillsListed = S.userSkills();
check('skills: skillsListed with their author', skillsRead === '' && skillsListed && skillsListed.skills.length === 2
  && skillsListed.skills[0].name === 'release-notes' && S.skillAuthor(skillsListed.skills[0]) === 'Written by Juno'
  && S.skillAuthor(skillsListed.skills[1]) === 'Written by you' && S.skillAuthor({ name: 'old' }) === '', JSON.stringify(skillsListed));
check('skills: an operator token may delete', S.canRemoveSkills() === true);
const skillGone = await Promise.all([S.removeSkill('release-notes'), settle(50)]).then(([r]) => r);
check('skills: a delete sends the name and drops the row', skillGone === ''
  && callsOf('lookout.skillRemove').at(-1).params.name === 'release-notes'
  && S.userSkills().skills.map((sk) => sk.name).join() === 'triage-bugs');
reply('lookout.skills', () => { throw new Error('lookout: the hub is busy'); });
const busySkills = await Promise.all([S.loadSkills(), settle(50)]).then(([r]) => r);
check('skills: a failed read says why and keeps the list', /busy/.test(busySkills) && S.userSkills().skills.length === 1);
helloScope = 'triage';
await reconnect();
check('rename: not from a narrower token', S.canRenameAssistant() === false);
n = callsOf('lookout.skillRemove').length;
const skillNarrow = await S.removeSkill('triage-bugs');
check('skills: a narrower token reads but never deletes', S.canReadSkills() === true && S.canRemoveSkills() === false
  && /cannot delete/.test(skillNarrow) && callsOf('lookout.skillRemove').length === n);

// ── A linked machine's Lookout is read-only here ───────────────────────
// Its hub refuses every control over the link (it cannot tell the user from
// that machine's agents): nothing is sent, and the notice says why. The same
// machine's other sessions, and this hub's own Lookout row, keep controls.
{
  let roShown = null;
  const roEl = { classList: { remove() {} }, setAttribute() {}, set innerHTML(html) { roShown = html; } };
  const before = document.getElementById;
  document.getElementById = (id) => (id === 'notice' ? roEl : null);
  event('sessions.snapshot', { sessionId: 'peerlook', label: 'Iris', mode: 'idle', lookout: true,
    pendingApproval: { toolName: 'Bash', toolInput: { command: 'ls' } } }, 'laptop');
  event('sessions.snapshot', { sessionId: 'peerwork', label: 'Worker', mode: 'idle' }, 'laptop');
  await settle(10);
  const look = S.sessions.get('peerlook');
  check('read-only: a linked machine\'s Lookout is', !!look && S.readOnlyLookout(look), JSON.stringify(look));
  check('read-only: the notice names it and its machine',
    S.readOnlyLine(look) === 'Iris on laptop is read-only here. Talk to it on that machine, or ask your assistant to tell it.', S.readOnlyLine(look));
  check('read-only: unnamed, it is "The assistant"', S.readOnlyLine({ hub: 'laptop', lookout: true }).startsWith('The assistant on laptop '));
  check('read-only: not the same machine\'s other session', !S.readOnlyLookout(S.sessions.get('peerwork')));
  check('read-only: not this hub\'s own Lookout row', !S.readOnlyLookout({ sessionId: 'lk', lookout: true }));
  const sentBefore = calls.length;
  const results = await Promise.all([
    act.send('peerlook', 'hi').then((r) => (r.refused ? false : r)), act.approve('peerlook', 'yes'), act.answer('peerlook', ['1'], ['A']),
    act.interrupt('peerlook'), act.endSession('peerlook'), act.setModel('peerlook', 'opus'),
    act.setEffort('peerlook', 'high'), act.setAccess('peerlook', 'yolo'), settle(50),
  ]);
  const peerCalls = calls.slice(sentBefore).filter((c) => c.method.startsWith('hub:laptop/'));
  check('read-only: no control reaches it', peerCalls.length === 0, JSON.stringify(peerCalls));
  check('read-only: sends and decisions report not sent', results[0] === false && results[1] === false && results[2] === false);
  check('read-only: the notice says why', /Iris on laptop is read-only here/.test(roShown || ''), String(roShown));
  // A control on the same machine's other session goes out over the link.
  reply('hub:laptop/sessions.signal', () => ({ ok: true }));
  await Promise.all([act.interrupt('peerwork'), settle(50)]);
  check('read-only: the same machine\'s other session takes controls',
    calls.slice(sentBefore).some((c) => c.method === 'hub:laptop/sessions.signal' && c.params.sessionId === 'peerwork'));

  // The chat header's model chip: no picker (its hub refuses the switch),
  // the notice instead, and no model list is asked for.
  const island = await import(pathToFileURL(path.join(JS, 'views/island.js')).href);
  roShown = null;
  const pickerBefore = calls.length;
  await Promise.all([island.openModelPicker(look), settle(20)]);
  check('read-only: the model chip opens no picker',
    !calls.slice(pickerBefore).some((c) => /launch\.models$/.test(c.method)) && /Iris on laptop is read-only here/.test(roShown || ''),
    String(roShown));

  // The background tasks sheet: a running task's log opens, but "Stop task"
  // is not offered on a linked machine's Lookout (still is on its other
  // session).
  const tasksView = await import(pathToFileURL(path.join(JS, 'views/tasks.js')).href);
  const running = [{ id: 'bg1', taskType: 'local_bash', status: 'running', description: 'build', hasOutput: true, startedAt: t(1) }];
  event('sessions.snapshot', { sessionId: 'peerlook', label: 'Iris', mode: 'idle', lookout: true, background_task_list: running }, 'laptop');
  event('sessions.snapshot', { sessionId: 'peerwork', label: 'Worker', mode: 'idle', background_task_list: running }, 'laptop');
  await settle(10);
  reply('hub:laptop/sessions.taskOutput', () => ({ text: 'ok', offset: 0, next_offset: 2, size: 2, done: false, running: true }));
  const stopOffered = async (id) => {
    let html = '';
    let click = null;
    const sheetEl = {
      isConnected: true,
      set innerHTML(v) { html = v; }, get innerHTML() { return html; },
      querySelector: () => null, querySelectorAll: () => [],
      addEventListener: (type, fn) => { if (type === 'click') click = fn; },
    };
    const overlay = {
      hidden: true, classList: { add() {}, remove() {} }, set innerHTML(v) {},
      querySelector: (q) => (q === '.sheet' ? sheetEl : {}),
    };
    document.getElementById = (el) => (el === 'overlay' ? overlay : el === 'notice' ? roEl : null);
    tasksView.openTasks(S.sessions.get(id), { go() {} });
    const row = { dataset: { task: 'bg1', shows: '1', agent: '' }, hasAttribute: () => false };
    await click({ target: { closest: () => row }, stopPropagation() {} });
    await settle(20);
    sheetEl.isConnected = false;
    return { shown: /data-log/.test(html), stop: /data-stop=/.test(html) };
  };
  // A token that may stop tasks (this token's own list would hide it).
  const { bus } = await import(pathToFileURL(path.join(JS, 'bus.js')).href);
  const heldMethods = bus.scope.methods;
  bus.scope.methods = [];
  const lookTasks = await stopOffered('peerlook');
  const workTasks = await stopOffered('peerwork');
  bus.scope.methods = heldMethods;
  check('read-only: the tasks sheet offers no "Stop task"', lookTasks.shown && !lookTasks.stop, JSON.stringify(lookTasks));
  check('read-only: the same machine\'s other session can stop a task', workTasks.shown && workTasks.stop, JSON.stringify(workTasks));
  document.getElementById = before;
}

// ── Last (it moves the clock on by minutes) ────────────────────────────
// A send that starts the assistant's fresh conversation can take as long
// as a launch: waited for past the usual 15 s, and a send with no answer in
// the end may have gone through, so it never reads "Not sent".
let shown = null;
const noticeEl = { classList: { remove() {} }, setAttribute() {}, set innerHTML(html) { shown = html; } };
const findEl = document.getElementById;
document.getElementById = (id) => (id === 'notice' ? noticeEl : null);
reply('sessions.sendMessage', () => SILENT);
// The outbox (js/outbox.js) keeps the message and says which it is.
let answered = 'waiting';
const slow = act.send('lk', 'start afresh').then((r) => { answered = r; });
await settle(16000);
check('a send is still waited for past the usual budget', answered === 'waiting' && shown === null, String(answered));
mock.timers.tick(425000);
await slow;
check('a send with no answer is not known to have arrived', answered.unknown === true && !answered.final, JSON.stringify(answered));
check('and is not called refused', !answered.refused && !answered.ok && !/Not sent/.test(shown || ''), String(shown));
reply('sessions.sendMessage', () => { throw new Error('call timed out; outcome is unknown, do not automatically retry'); });
const [stalled] = await Promise.all([act.send('lk', 'stalled'), settle(200)]);
check('the hub\'s own timeout is not "Not sent" either', stalled.unknown === true && !stalled.final, JSON.stringify(stalled));
reply('sessions.sendMessage', () => { throw new Error('session is gone'); });
const [gone] = await Promise.all([act.send('lk', 'refused'), settle(200)]);
check('a refused send says why', gone.refused === 'session is gone', JSON.stringify(gone));
document.getElementById = findEl;

// ── Simplified chat: the hub's `ui.simpleChat` ────────────────────────────────
const simple = await import(pathToFileURL(path.join(JS, 'simple.js')).href);
const SIMPLE = 'wks.mnext.simpleChat';
config = {};
reply('config.get', () => JSON.parse(JSON.stringify(config)));
reply('config.save', (p) => { config = { ...config, ui: { ...(config.ui || {}), ...p.ui } }; return JSON.parse(JSON.stringify(config)); });
helloScope = 'operator';
helloMethods = ['sessions.snapshots', 'config.get', 'config.save'];
localStorage.removeItem(SIMPLE);
await reconnect();
check('simple: on until someone chose', simple.simpleShared() && simple.simpleChat() === true);
localStorage.setItem(SIMPLE, '0');
check('simple: this phone keeps its own until someone chose', simple.simpleChat() === false);
localStorage.removeItem(SIMPLE);
config = { ui: { simpleChat: false } };
check('simple: the subscription asks for config.changed', socket.topics.includes('config.changed'));
event('config.changed', {}, 'peer');
await settle();
check('simple: a linked machine\'s config is not this hub\'s', simple.simpleChat() === true);
event('config.changed', {});
await settle();
check('simple: a change on another device shows here', simple.simpleChat() === false && localStorage.getItem(SIMPLE) === '0');
err = await Promise.all([simple.setSimpleChat(true), settle()]).then((r) => r[0]);
check('simple: switched here, saved on the hub', err === '' && simple.simpleChat() === true && config.ui.simpleChat === true, err);
reply('config.save', () => ({ ui: { simpleChat: true } }));
err = await Promise.all([simple.setSimpleChat(false), settle()]).then((r) => r[0]);
check('simple: a save the hub did not keep is reported', /did not save/.test(err) && simple.simpleChat() === true, err);
helloScope = 'phone';
helloMethods = ['sessions.snapshots', 'config.get'];
await reconnect();
const sent = callsOf('config.save').length;
await simple.setSimpleChat(false);
check('simple: a token that may not save keeps its own', simple.simpleChat() === false && callsOf('config.save').length === sent);

mock.timers.reset();
if (failures.length) { console.error(`test-mobile-next-triage: ${failures.length} of ${checks} checks failed:\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-triage: ${checks} checks: gated reads, stale versions, the hub's sidebar and every shared case of it, compare-and-swap retry, restore on send, Lookout row and name, attribution, first tidy, renaming the assistant, running summaries, the assistant's folder and idle reset, the user's skills, following a redirected send, a linked machine's Lookout read-only (model chip, tasks sheet), a slow send's wait and wording, Simplified chat shared through the hub`);
process.exit(0);
