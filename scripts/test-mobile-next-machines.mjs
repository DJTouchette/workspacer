#!/usr/bin/env node
// /m-next with several machines (assets/web/m-next/js/machines.js) against
// scripted hubs over fake sockets, each on an address of its own:
//   - pairing sends a public key and the code, never a cookie, and keeps a key
//     no script can read; each connection answers a fresh challenge
//   - the sessions of all are in one list, each named by its machine
//   - one reached two ways is there once: from its own machine, or through the
//     link while that machine does not answer
//   - each call goes to the machine whose session it is, under its own access
//   - one machine off, or one that dropped the phone, leaves the others alone
import assert from 'node:assert/strict';
import path from 'node:path';
import { mock } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { sidebarOf } from './mobile-next-sidebar.mjs';
import { SCOPES } from './mobile-next-scopes.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const JS = path.join(ROOT, 'services/hub-rs/assets/web/m-next/js');
const realTimeout = globalThis.setTimeout;
mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: 1_700_000_000_000 });
const { subtle } = globalThis.crypto;
const bytes = (text) => Buffer.from(text, 'base64url');

// ── the scripted hubs ─────────────────────────────────────────────────────
const NOW = Date.now();
const row = (id, over = {}) => ({ sessionId: id, cwd: '/w/' + id, label: 'Agent ' + id, provider: 'claude', transport: 'stream', status: 'active',
  mode: 'input', ambientState: 'idle', sparse: true, lastActivity: NOW - 60000, subagents: [], settings: { permissionMode: 'default' }, ...over });
function hub(host, scope, over = {}) {
  return { host, scope, up: true, fleet: [], links: {}, calls: [], asked: [], devices: new Map(), challenges: new Set(), sockets: [], seq: 0, version: 1, view: 'triage', triage: {}, sendsOnce: true, ...over };
}
const home = hub('home.tail1.ts.net', 'operator');
const work = hub('work.tail1.ts.net', 'triage');
const den = hub('den.tail1.ts.net', 'operator');
const hubs = new Map([home, work, den].map((h) => [h.host, h]));
/** What it lists: its own, and those of the hubs it is linked to. */
const listed = (h) => [...h.fleet, ...Object.entries(h.links).flatMap(([host, l]) => (l.up && l.of.up ? l.of.fleet.map((r) => ({ ...r, host })) : []))];
function answer(h, method, p, linked = false) {
  const [, name, bare] = /^hub:([^/]+)\/(.+)$/.exec(method) || [];
  if (name) { const l = h.links[name]; if (!l || !l.up || !l.of.up) throw new Error('peer is not connected'); if (l.low && !may(l.of, bare)) throw new Error(`not authorized: method "${bare}" is outside this token's "triage" scope (mint a broader token with \`workspacer token create\`)`); return answer(l.of, bare, p, true); }
  h.calls.push({ method, params: p, linked });
  switch (method) {
    case 'sessions.snapshots': return { rows: h.fleet, same: [], hashes: {} };

    case 'sessions.search': return { query: p.query, truncated: false, ...h.said };
    case 'sessions.transcript': return { items: [], hasMore: false };
    case 'federation.peers': return Object.entries(h.links).map(([n, l]) => ({ name: n, connected: l.up && l.of.up, lastSeen: '' }));
    case 'sidebar.get': return withAssistant(h.assistant, { ...sidebarOf(listed(h), { version: h.version, view: h.view, triage: h.triage, hosts: Object.entries(h.links).map(([n, l]) => ({ name: n, reachable: l.up })) }) });
    case 'sessionArchive.get': return { version: 1, archived: {} };
    case 'sessionOpen.get': return { version: 1, open: {}, ended: {} };
    case 'nodes.list': return [];
    case 'usage.report': return { providers: [] };
    default: return {};
  }
}
/** Its own assistant is in no section; its row is told beside them. */
function withAssistant(id, doc) {
  if (!id) return doc;
  const { [id]: own, ...rows } = doc.rows;
  const sections = doc.sections.map((s) => ({ ...s, lineages: s.lineages.filter((l) => l.rows[0].id !== id) }));
  return { ...doc, rows, sections, assistant: { id, at: NOW - 1000, row: own } };
}
const may = (h, method) => SCOPES[h.scope].some((m) => m === '*' || m === method || (m.endsWith('.*') && method.startsWith(m.slice(0, -1))));
async function proven(h, purpose, { id, challenge, proof }) {
  if (!h.devices.has(id) || !h.challenges.delete(challenge)) return false;
  const text = ['workspacer-device-v1', purpose, 'https://' + home.host, h.host, id, challenge].join('\n');
  return subtle.verify({ name: 'ECDSA', hash: 'SHA-256' }, h.devices.get(id), bytes(proof), new TextEncoder().encode(text));
}
let homeSays = 200;
globalThis.fetch = async (address, init = {}) => {
  const url = new URL(address, 'https://' + home.host), h = hubs.get(url.host);
  if (h === home && init.method === 'DELETE') return homeSays === 200 ? Response.json({}) : new Response('', { status: homeSays });
  if (h === home) return Response.json({ paired: true });
  if (!h || !h.up) throw new TypeError('Failed to fetch');
  h.asked.push({ path: url.pathname, ...init });
  assert.equal(init.credentials, 'omit', 'no cookie goes to another machine');
  assert.equal(init.headers, undefined, 'a request a browser may send without asking first');
  if (url.pathname === '/auth/device' && init.method === 'POST') {
    const { code, key } = JSON.parse(init.body);
    if (code !== 'good') return new Response('that code was used or has expired', { status: 401 });
    const id = 'dev' + (++h.seq);
    h.devices.set(id, await subtle.importKey('raw', bytes(key), { name: 'ECDSA', namedCurve: 'P-256' }, true, ['verify']));
    return Response.json({ id, scope: h.scope, expires: '' });
  }
  if (url.pathname === '/auth/device') {
    if (!h.devices.has(url.searchParams.get('id'))) return new Response('not paired', { status: 401 });
    const challenge = 'c' + (++h.seq);
    h.challenges.add(challenge);
    return Response.json({ challenge, scope: h.scope });
  }
  const body = JSON.parse(init.body);
  if (!await proven(h, 'forget', body)) return new Response('no', { status: 401 });
  h.devices.delete(body.id);
  return Response.json({ paired: false });
};
class FakeSocket {
  static CONNECTING = 0; static OPEN = 1; static CLOSED = 3;
  constructor(address) {
    this.readyState = 0;
    this.url = new URL(address);
    this.hub = hubs.get(this.url.host);
    this.opened();
  }
  async opened() {
    await null;   // its handlers are set after it is made
    const h = this.hub, q = Object.fromEntries(this.url.searchParams);
    const ok = h.up && !(h.devices.held && this.url.searchParams.has('device')) && (h === home || await proven(h, 'bus', { ...q, id: q.device }));
    if (this.readyState === 3) return;
    if (!ok) { this.readyState = 3; if (this.onclose) this.onclose({ code: 1006 }); return; }
    this.readyState = 1;
    h.sockets.push(this);
    if (this.onopen) this.onopen();
    this.frame({ op: 'hello', scope: h.scope, methods: SCOPES[h.scope], sendsOnce: h.sendsOnce });
  }
  frame(f) { if (this.readyState === 1 && this.onmessage) this.onmessage({ data: JSON.stringify(f) }); }
  send(text) {
    const f = JSON.parse(text), h = this.hub;
    if (f.op === 'subscribe') this.frame({ op: 'subscribed', topics: f.topics });
    if (f.op !== 'call' || !h.up) return;
    queueMicrotask(() => {
      if (!may(h, f.method.replace(/^hub:[^/]+\//, ''))) { this.frame({ op: 'error', id: f.id, error: 'scope may not call ' + f.method }); return; }
      try { const result = answer(h, f.method, f.params); const say = () => this.frame({ op: 'result', id: f.id, result }); if (h.slow === f.method) setTimeout(say, 2000); else if (!h.mute) say(); } catch (e) { this.frame({ op: 'error', id: f.id, error: e.message }); }
    });
  }
  close() { this.readyState = 3; }
}
const event = (h, type, data, from) => { for (const s of h.sockets) s.frame({ op: 'event', event: { type, data, ...(from ? { hub: from } : {}) } }); };
function off(h) { h.up = false; for (const s of h.sockets.splice(0)) { s.readyState = 3; if (s.onclose) s.onclose({ code: 1006 }); } }

const called = (h, method) => h.calls.filter((c) => c.method === method);

// ── the browser ───────────────────────────────────────────────────────────
const kept = new Map();
/** As much of IndexedDB as one store of records needs. */
globalThis.indexedDB = { open() {
  const open = {}, soon = (fn) => queueMicrotask(() => fn && fn());
  open.result = { createObjectStore() {}, close() {}, transaction() {
    const tx = {}, done = (result) => { soon(() => soon(() => tx.oncomplete())); return { result }; };
    tx.objectStore = () => ({ put: (r) => { kept.set(r.id, r); return done(); }, delete: (id) => { kept.delete(id); return done(); }, get: (id) => { const asked = { result: kept.get(id) }; soon(() => { asked.onsuccess && asked.onsuccess(); soon(() => soon(() => tx.oncomplete())); }); return asked; }, getAll: () => done([...kept.values()]) });
    return tx;
  } };
  soon(() => { open.onupgradeneeded && open.onupgradeneeded(); open.onsuccess(); });
  return open;
} };
const store = new Map([['hubToken', 'session']]);
const target = () => ({ addEventListener() {}, removeEventListener() {} });
globalThis.WebSocket = FakeSocket;
globalThis.location = { search: '', protocol: 'https:', host: home.host, hostname: home.host, origin: 'https://' + home.host };
globalThis.localStorage = { getItem: (k) => (store.has(k) ? store.get(k) : null), setItem: (k, v) => store.set(k, String(v)), removeItem: (k) => store.delete(k) };
globalThis.document = Object.assign(target(), { visibilityState: 'visible', getElementById: () => null, createElement: () => ({}) });
globalThis.window = Object.assign(target(), { isSecureContext: true });
globalThis.requestAnimationFrame = (fn) => setTimeout(fn, 16);
/** Let `ms` pass, with what comes of it. Signing is real, so it takes real
 *  time, a little of which goes by at each step. */
async function pass(ms = 0) {
  for (let left = ms; ; left -= 250) {
    mock.timers.tick(Math.min(250, Math.max(0, left)));
    for (let i = 0; i < 3; i++) await new Promise((r) => realTimeout(r, 0));
    if (left <= 250) break;
  }
  for (let i = 0; i < 8; i++) { mock.timers.tick(1); await new Promise((r) => realTimeout(r, 1)); }
}
const load = (file) => import(pathToFileURL(path.join(JS, file)));

home.fleet = [row('h1', { lastActivity: NOW - 5000 }), row('h2', { mode: 'responding', ambientState: 'streaming', createdAt: NOW - 9000 })];
work.fleet = [row('w1', { lastActivity: NOW - 1000 }), row('w2', { lastActivity: NOW - 9000, pendingApproval: { id: 'a', toolName: 'Bash', input: {} } })];
den.fleet = [row('d1', { mode: 'responding', ambientState: 'streaming', createdAt: NOW - 1000 })];
home.links = { workpc: { up: true, of: work, low: true } };

const bus = await load('bus.js'), others = await load('machines.js'), st = await load('store.js'), side = await load('sidebar.js'), outbox = await load('outbox.js');
// A chat opened before any list has come: this hub knows nothing of it, and
// says so after the list has told whose it is.
home.slow = 'sessions.conversation';
st.watchConversation('w1');
await bus.start();
st.watchConversation('w1');
await others.start();
await pass(3000);
assert.equal(called(home, 'sessions.conversation').length, 1);
assert.ok(called(work, 'sessions.conversation').length > 0, 'and read where it is');
home.slow = '';
st.watchConversation('');
const list = (query = {}) => side.shownList(query).sections.map((s) => [s.id, s.rows.map((r) => r.id)]);
const ids = (query) => list(query).flatMap(([, rows]) => rows).sort().join();
const link = (h, code = 'good') => `https://${h.host}/m-next/#pair=${code}`;
const key = (h) => [...bus.machines.values()].find((m) => m.url === 'https://' + h.host).key;

assert.equal(ids(), 'h1,h2,w1,w2', 'its own and its linked machine\'s, as before');
assert.equal(st.sessionHub.get('w1'), 'workpc');

// The link's own access is what counts for a linked machine's files.
await assert.rejects(bus.call(st.qualify('w1', 'git.status'), { cwd: '/w/w1' }), /^Error: The link to workpc does not reach its files\. Link it again/);
await assert.rejects(bus.call(st.qualify('w1', 'fs.read'), { path: '/w/w1/a' }), /The link to workpc/);
await assert.rejects(bus.call(st.qualify('w1', 'launch.spawn'), {}), /not authorized/, 'other refusals keep their words');
home.links.workpc.low = false;
await bus.call(st.qualify('w1', 'git.status'), { cwd: '/w/w1' });
assert.ok(called(work, 'git.status').at(-1).linked);

// ── pairing ───────────────────────────────────────────────────────────────
assert.match(await others.add('nonsense'), /whole pairing link/);
assert.match(await others.add(link(home)), /page comes from/);
assert.match(await others.add(`https://${work.host}/m-next/`), /no pairing code/);
assert.match(await others.add(link(work).replace('https', 'http')), /not HTTPS/);
assert.match(await others.add(link(work, 'used')), /used or has expired/);
assert.equal(kept.size, 0, 'nothing is kept of a pairing that failed');
assert.equal(await others.add(link(den)), '');
await pass(500);
assert.equal(ids(), 'd1,h1,h2,w1,w2', 'a machine no other hub knows is in the same list');
assert.equal(side.rowOf('d1').host, 'den', 'and named');
const [record] = kept.values();
assert.equal(record.key.extractable, false, 'no script can read the key');
await assert.rejects(subtle.exportKey('pkcs8', record.key));
assert.ok(!JSON.stringify([...store]).includes(record.device), 'nothing of it in localStorage');
const [first] = den.sockets;
assert.ok(first.url.searchParams.get('proof') && !first.url.searchParams.has('token'));

// ── one session, two ways ─────────────────────────────────────────────────
assert.equal(await others.add(link(work)), '');
await pass(500);
const W = key(work), D = key(den);
assert.equal(ids(), 'd1,h1,h2,w1,w2', 'reached both ways, there once');
assert.equal(st.sessionHub.get('w1'), W, 'from its own machine');
assert.deepEqual(list(), [['open', ['w1', 'h1', 'w2', 'h2', 'd1']]], 'one list, newest first across machines');
// Only this page's own assistant has a row above the list: another machine's
// is a session in it, though that machine lists it nowhere.
const relist = async () => { for (const h of [home, work]) { h.version = (h.version || 1) + 1; event(h, 'sidebar.changed', { base: -1, version: h.version }); } await pass(500); };
[home.assistant, work.assistant] = ['h1', 'w1'];
await relist();
assert.deepEqual(list(), [['open', ['w1', 'w2', 'h2', 'd1']]], 'another machine\'s assistant is still in the list');
assert.equal(side.rowOf('w1').host, 'work');
[home.assistant, work.assistant] = [];
await relist();
assert.equal(ids(), 'd1,h1,h2,w1,w2');
assert.deepEqual(side.hosts().map((h) => h.name), ['den', 'work'], 'known by its link too, one machine to choose');
assert.equal(ids({ host: 'work' }), 'w1,w2');
assert.equal(ids({ host: 'local' }), 'h1,h2');
// The link's copy of a change does not replace the nearer one.
event(home, 'sessions.snapshot', row('w1', { label: 'from the link', sparse: false }), 'workpc');
assert.equal(st.sessions.get('w1').label, 'Agent w1');
event(work, 'sessions.snapshot', row('w1', { label: 'from itself', sparse: false }));
await pass(100);
assert.equal(st.sessions.get('w1').label, 'from itself');
assert.equal(st.sessions.get('w1').hub, W);

// ── calls go where the session is, under the access given there ───────────
work.calls.length = home.calls.length = den.calls.length = 0;
await bus.call(st.qualify('w1', 'sessions.sendMessage'), { sessionId: 'w1' });
assert.equal(called(work, 'sessions.sendMessage').length, 1);
await bus.call(st.qualify('d1', 'sessions.sendMessage'), { sessionId: 'd1' });
assert.equal(called(den, 'sessions.sendMessage').length, 1);
assert.equal(called(home, 'sessions.sendMessage').length, 0);
assert.ok(bus.can('launch.spawn', st.sessions.get('d1')) && bus.isOperator(st.sessions.get('d1')));
assert.ok(!bus.can('launch.spawn', st.sessions.get('w1')) && !bus.isOperator(st.sessions.get('w1')), 'Triage there, whatever it is here');
assert.ok(bus.can('launch.spawn', st.sessions.get('h1')));
assert.ok(outbox.repeatable({ s: 'd1', hub: D, tried: Date.now(), once: true }), 'its own machine tells a message by its id');
assert.ok(!outbox.repeatable({ s: 'w1', hub: '', tried: Date.now(), once: true }), 'only the one that took it the first time');
assert.ok(!outbox.repeatable({ s: 'w1', hub: 'workpc', at: Date.now() }), 'nothing is said twice over a link');
await st.setArchived('d1', true);
assert.equal(called(den, 'sessionArchive.set').length, 1);
assert.equal(called(home, 'sessionArchive.set').length, 0);
await pass(3500);

// ── its own machine goes away: the link takes over, and back ──────────────
work.calls.length = 0;
off(den);
await pass(500);
assert.equal(st.online(st.sessions.get('d1')), false);
assert.equal(st.online(st.sessions.get('h1')) && st.online(st.sessions.get('w1')), true, 'one that is off does not stop the others');
assert.equal(ids(), 'd1,h1,h2,w1,w2', 'its sessions stay, read-only');
den.up = true;
await pass(3000);
assert.equal(st.online(st.sessions.get('d1')), true, 'and it is dialled again by itself');
for (const s of work.sockets.splice(0)) { s.readyState = 3; s.onclose({ code: 1006 }); }
const dialled = work.asked.length;
await pass(100);
assert.equal(st.sessionHub.get('w1'), 'workpc', 'through the link meanwhile');
assert.equal(st.online(st.sessions.get('w1')), true);
assert.equal(ids(), 'd1,h1,h2,w1,w2');
await pass(3000);
assert.ok(work.asked.length > dialled);
assert.equal(st.sessionHub.get('w1'), W, 'and from itself once it answers');
assert.equal(ids(), 'd1,h1,h2,w1,w2');

// ── a chat opened before its machine has told of it ───────────────────────
{
  st.watchConversation('d9');
  await st.seed();
  den.fleet.push(row('d9'));
  await pass(30000);
  assert.ok(called(den, 'sessions.conversation').some((c) => c.params.sessionId === 'd9'), 'read once it has');
  den.fleet.pop();
  st.watchConversation('');
  await pass(30000);
}

// ── a chat, a message and a link while its machine is away ────────────────
{
  st.watchConversation('w1');
  await pass(500);
  // Its answer is lost: the message left, and nobody says what became of it.
  work.mute = true;
  outbox.submit('w1', 'only once');
  await pass(50);
  assert.equal(called(work, 'sessions.sendMessage').length, 1);
  work.mute = false;
  const reads = () => called(work, 'sessions.conversation').length;
  work.devices.held = true;   // its own way is shut for a while
  for (const s of work.sockets.splice(0)) { s.readyState = 3; s.onclose({ code: 1006 }); }
  await pass(500);
  assert.equal(st.sessionHub.get('w1'), 'workpc');
  const before = reads();
  await pass(30000);
  assert.ok(reads() > before, 'the open chat is read through the link');
  assert.equal(outbox.unsent('w1')[0].state, 'wait', 'the message waits for the machine that got it');
  assert.equal(called(work, 'sessions.sendMessage').length, 1);
  assert.ok(outbox.awaits(outbox.unsent('w1')[0]));
  outbox.submit('w1', 'written since');
  await pass(500);
  assert.deepEqual(called(work, 'sessions.sendMessage').map((c) => [c.params.text, c.linked]), [['only once', false], ['written since', true]], 'and holds up none written since');
  assert.equal(outbox.unsent('w1').length, 1);
  assert.equal(side.rowOf('w1').host, 'work', 'called the same either way');
  assert.equal(ids({ host: 'work' }), 'w1,w2');
  work.devices.held = false;
  await pass(35000);
  assert.equal(st.sessionHub.get('w1'), W);
  const sent = called(work, 'sessions.sendMessage');
  assert.equal(sent.length, 3);
  assert.equal(sent[0].params.uuid, sent[2].params.uuid, 'said again under the same id');
  assert.equal(outbox.unsent('w1').length, 0);
  st.watchConversation('');
}

// ── this page's own machine goes away ─────────────────────────────────────
off(home);
await pass(1000);
assert.equal(st.online(st.sessions.get('w1')) && st.online(st.sessions.get('d1')), true, 'the others work without it');
assert.equal(st.online(st.sessions.get('h1')), false);
home.up = true;
await pass(8000);
assert.equal(st.online(st.sessions.get('h1')), true);
assert.equal(ids(), 'd1,h1,h2,w1,w2');

// ── a linked fleet is not read twice ──────────────────────────────────────
{
  await pass(1000);
  home.calls.length = work.calls.length = 0;
  await pass(120000);
  const reads = called(work, 'sessions.snapshots');
  assert.ok(reads.length > 0);
  assert.ok(reads.every((c) => !c.linked), 'one heard from directly is not read through the link too');
}

// ── another page of this browser removed it, or paired it anew ────────────
{
  const rec = [...kept.values()].find((r) => r.url.includes('work.'));
  kept.set(rec.id, { ...rec, device: 'newer' });
  for (const s of work.sockets.splice(0)) { s.readyState = 3; s.onclose({ code: 1006 }); }
  await pass(50);
  assert.equal(kept.get(rec.id).device, 'newer', 'what another page kept stays');
  kept.delete(rec.id);
  bus.machines.get(W).drop();
  await pass(50);
  assert.ok(!kept.has(rec.id), 'and one it removed does not come back');
  kept.set(rec.id, rec);
  await pass(35000);
}

// ── revoked there, paired again, removed ──────────────────────────────────
den.devices.clear();
for (const s of den.sockets.splice(0)) { s.readyState = 3; s.onclose({ code: 1006 }); }
await pass(5000);
assert.equal(bus.machines.get(D).unpaired, true);
const quiet = den.asked.length;
await pass(60000);
assert.equal(den.asked.length, quiet, 'one that dropped the phone is not asked again');
assert.equal(await others.add(link(den)), '');
await pass(500);
assert.equal(key(den), D, 'paired again, it keeps its place');
assert.equal(bus.machines.size, 2);
assert.equal(st.online(st.sessions.get('d1')), true);
assert.equal(await others.remove(D), '');
await pass(500);
assert.equal(den.devices.size, 0, 'it is told to forget the phone');
assert.equal(ids(), 'h1,h2,w1,w2');
assert.equal(kept.size, 1);

// ── one on an older hub, which groups by state ──────────────────────────────────────
home.triage = { pinned: { h1: { at: 1 } } }; home.version = 9;
work.view = 'status'; work.version = 9;
event(work, 'sidebar.changed', { version: 9, base: 8 });
event(home, 'sidebar.changed', { version: 9, base: 8 });
await pass(500);
assert.deepEqual(list(), [['pinned', ['h1']], ['open', ['w1', 'w2', 'h2']]]);
// What a session puts out does not move it, though its machine's list says no more.
for (const [id, at, over] of [['w1', 1000, {}], ['w2', 9000, { lastActivity: NOW }]]) event(work, 'sessions.snapshot', row(id, { mode: 'responding', ambientState: 'streaming', surfacedAt: NOW - at, ...over }));
work.version += 1; event(work, 'sidebar.changed', { version: work.version, base: 0 });
await pass(500);
assert.deepEqual(list()[1], ['open', ['w1', 'w2', 'h2']], 'the order holds still');
// A hub that says a row has no mark is believed; one that never says is guessed for.
assert.equal(side.markOf({ at: '', asks: true, mark: null }), '');
assert.equal(side.markOf({ at: '', asks: true }), 'waiting');
work.fleet[1] = row('w2', { lastActivity: NOW - 9000 }); work.triage = { later: { w1: { until: null } }, done: { w2: { at: 1 } } }; work.version = 11;
event(work, 'sidebar.changed', { version: 11, base: 8 });
await pass(500);
assert.deepEqual(list({ open: new Set(['later', 'done']) }), [['pinned', ['h1']], ['open', ['h2']], ['later', ['w1']], ['done', ['w2']]]);
assert.ok('until' in side.shownList({ open: new Set(['later']) }).sections[2].rows[0].lineage, 'and says how long it is set aside');

// ── one search asks every machine ─────────────────────────────────────────
{
  const { searchMessages, matchHash } = await load('search.js');
  const hit = (session_id, rank, over) => ({ session_id, kind: 'user', snippet: 'the zebra', item: 1, rank, ...over });
  // The same chat, told by this page's hub over its link and by the machine itself.
  home.said = { results: [hit('h1', 2)], machines: [{ hub: 'workpc', state: 'unasked' }] };
  work.said = { results: [hit('w1', 5)], next: 'w-more', machines: [] };
  const early = [];
  const all = async () => { const asked = searchMessages('zebra', { first: (some) => early.push(some.hits.map((h) => h.id)) }); await pass(6000); return asked; };
  let got = await all();
  assert.deepEqual(early, [['h1']], 'what this hub has is shown first');
  assert.deepEqual(got.hits.map((h) => [h.id, h.hub]), [['w1', key(work)], ['h1', '']], 'the best first, wherever it was said');
  assert.equal(matchHash(got.hits[0], 'zebra'), `#/s/w1?on=${encodeURIComponent(key(work))}&q=zebra`);
  assert.equal(called(home, 'sessions.search').at(-1).params.linked, true, 'this hub asks the machines linked to it');
  work.mute = true;
  const missed = searchMessages('zebra', { next: got.next });
  await pass(6000);
  got = await missed;
  assert.equal(got.missing, 'Not searched: work (did not answer in time).', 'one that misses a page is named');
  work.mute = false;
  work.said = { results: [hit('w2', 1)], machines: [] };
  got = await searchMessages('zebra', { next: got.next });
  assert.deepEqual(got.hits.map((h) => h.id), ['w2']);
  assert.equal(called(work, 'sessions.search').at(-1).params.cursor, 'w-more', 'and asked for that page again');
  assert.deepEqual([got.next, got.missing], [null, '']);
  work.mute = true;
  got = await all();
  assert.deepEqual([got.hits.map((h) => h.id), got.missing], [['h1'], 'Not searched: work (did not answer in time).'], 'one that is silent holds up nothing and is named');
  work.mute = false;
  // An older release, which also finds what tools answered.
  work.said = { results: [hit('w3', 0), hit('w4', 0, { kind: 'result' })], truncated: true };
  got = await all();
  assert.deepEqual([got.hits.map((h) => h.id), got.missing], [['h1', 'w3'], 'Only partly searched: work (older version).']);
  // One that missed the first page is named with each, and does not page alone.
  home.said = { ...home.said, next: 'h-more' };
  work.mute = true;
  got = await all();
  const next = got.next;
  got = await searchMessages('zebra', { next });
  assert.equal(got.missing, 'Not searched: work (did not answer in time).');
  home.said = { results: [], machines: [] };
  assert.equal((await searchMessages('zebra', { next })).next, null);
  work.mute = false;
}

// ── what was written goes with its machine, and only that ────────────────
{
  const { leave, signOutHere } = await load('leave.js');
  if (![...bus.machines.values()].some((m) => m.url.includes('den.'))) { await others.add(link(den)); await pass(3000); }
  const D = key(den), about = () => [...st.drafts.keys()].sort().join();
  for (const id of ['h1', 'd1', `commit:${D}:/w/d1`, 'commit:workpc:/w', 'pr:https://x/1', 'prreview:https://x/1', 'unknown']) st.drafts.set(id, 'words');
  assert.deepEqual(JSON.parse(localStorage.getItem('wks-drafts')).find(([id]) => id === 'd1'), ['d1', 'words', D], 'kept with its machine');
  off(den); den.up = false;
  st.sessions.delete('d1'); st.sessionHub.delete('d1');
  homeSays = 503;
  assert.ok((await signOutHere(true)).error);
  assert.ok(bus.machines.has(D) && st.drafts.has('d1'), 'nothing is let go of when this one cannot be');
  const said = await leave(bus.machines.get(D));
  assert.match(said, /could not be told/);
  assert.equal(about(), 'commit:workpc:/w,h1,pr:https://x/1,prreview:https://x/1,unknown');
  homeSays = 200;
  const out = await signOutHere(false);
  assert.equal(out.error, '');
  assert.ok(bus.machines.size > 0);
  assert.equal(about(), 'unknown');
}

// ── signed out here: the others are let go ────────────────────────────────
others.stop();
await pass(100);
assert.equal(bus.machines.get(W).connected, false);
const after = work.asked.length;
await pass(60000);
assert.equal(work.asked.length, after);
console.log('test-mobile-next-machines: ok');
process.exit(0);
