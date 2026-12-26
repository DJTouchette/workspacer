#!/usr/bin/env node
// /m-next's reconnect (assets/web/m-next/js/bus.js) against a fake browser:
// scripted sockets and a controlled clock, so the cases a real phone produces
// (a zombie socket after sleep, a handshake that stalls on a waking tailnet)
// are exact instead of flaky. The fake browser, like Chrome and Firefox, lets
// only one handshake per host be connecting: a newer one cannot open while an
// older one is still connecting. Proves:
//   - a stalled handshake is aborted (freeing that slot) and replaced by a
//     fresh one on a growing budget, never piled up behind
//   - reopening the app PROBES a quiet socket and keeps it when it answers
//   - a zombie is replaced by the spare handshake, and its calls fail at once
//   - a refused connection backs off instead of hammering
import path from 'node:path';
import { mock } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: 1_000_000 });

// ── the fake browser ───────────────────────────────────────────────────────
const sockets = [];
const RTT = 100;
class FakeSocket {
  static CONNECTING = 0; static OPEN = 1; static CLOSED = 3;
  constructor(url) { this.url = url; this.readyState = 0; this.sent = []; sockets.push(this); }
  send(text) {
    const f = JSON.parse(text);
    this.sent.push(f);
    // A live hub acknowledges a subscribe one round trip later; a zombie
    // (the socket a sleeping phone was left holding) says nothing, ever.
    if (f.op === 'subscribe' && !this.zombie) setTimeout(() => { if (this.readyState === 1) this.frame({ op: 'subscribed', topics: f.topics }); }, RTT);
  }
  close() {
    if (this.readyState === 3) return;
    this.readyState = 3;
    this.closedByClient = true;
  }
  // What the network does. A handshake queued behind an older connecting one
  // cannot complete: the browser has not even started it.
  open() {
    if (this.readyState !== 0) return;
    const ahead = sockets.find((s) => s.readyState === 0);
    if (ahead !== this) throw new Error('a handshake opened while an older one held the host\'s connecting slot');
    this.readyState = 1;
    if (this.onopen) this.onopen();
  }
  frame(f) { if (this.onmessage) this.onmessage({ data: JSON.stringify(f) }); }
  drop(code = 1006) { this.readyState = 3; if (this.onclose) this.onclose({ code }); }
}
const handlers = { document: new Map(), window: new Map() };
const target = (kind) => ({
  addEventListener(type, fn) {
    if (!handlers[kind].has(type)) handlers[kind].set(type, []);
    handlers[kind].get(type).push(fn);
  },
});
const store = new Map([['hubToken', 't0k']]);
globalThis.WebSocket = FakeSocket;
globalThis.location = { search: '', protocol: 'https:', host: 'hub.example' };
globalThis.localStorage = {
  getItem: (k) => (store.has(k) ? store.get(k) : null),
  setItem: (k, v) => store.set(k, String(v)),
  removeItem: (k) => store.delete(k),
};
globalThis.document = Object.assign(target('document'), { visibilityState: 'visible' });
globalThis.window = target('window');
const fire = (kind, type) => { for (const fn of handlers[kind].get(type) || []) fn({}); };
// In steps: a timer armed by a timer that just fired must get its turn.
let mostConnecting = 0;
const connecting = () => sockets.filter((s) => s.readyState === 0).length;
const tick = (ms) => {
  for (let left = ms; left > 0; left -= 250) {
    mock.timers.tick(Math.min(250, left));
    mostConnecting = Math.max(mostConnecting, connecting());
  }
};
const settle = () => new Promise((resolve) => setImmediate(resolve));

const { bus, connect, call, on } = await import(
  pathToFileURL(path.join(ROOT, 'services/hub-rs/assets/web/m-next/js/bus.js')).href
);
let opens = 0;
on('open', () => { opens++; });

const failures = [];
const check = (name, ok, detail = '') => { if (!ok) failures.push(name + (detail ? ': ' + detail : '')); };
/** A socket the client gave up on mid-handshake is left to open and close. */
const pendingDials = () => sockets.filter((s) => s.readyState === 0 && s.onclose);

// 1. A stalled handshake is aborted and replaced, never queued behind.
connect();
const first = sockets[0];
check('dials once at first', pendingDials().length === 1, String(pendingDials().length));
tick(2999);
check('a slow handshake gets its budget, alone', sockets.length === 1);
tick(1);
check('a stalled handshake is aborted, freeing the host\'s connecting slot', first.readyState === 3 && first.closedByClient === true);
check('and a fresh one dialled at once', sockets.length === 2 && pendingDials().length === 1);
tick(4999);
check('the next gets a longer budget', sockets.length === 2);
tick(1);
check('then is replaced too', sockets.length === 3 && pendingDials().length === 1);
tick(120_000);
check('budgets grow, so a slow link is not hammered', sockets.length < 3 + 120_000 / 12_000, String(sockets.length));
check('never more than one handshake connecting at once', mostConnecting === 1 && connecting() === 1, String(mostConnecting));
const winner = pendingDials()[0];
winner.open();
check('connected on the one that opens', bus.connected === true && opens === 1);
check('it subscribed', winner.sent.some((f) => f.op === 'subscribe'));
check('every abandoned handshake was closed', sockets.filter((s) => s !== winner).every((s) => s.readyState === 3 && s.closedByClient));
// After an open the budget starts over.
const attempts = sockets.length;
winner.drop();
tick(500);
check('a reconnect after an open starts at the short budget again', sockets.length === attempts + 1);
tick(3000);
check('and is replaced after 3s', sockets.length === attempts + 2);
pendingDials()[0].open();
check('reconnected', bus.connected === true && opens === 2);
const live = sockets.find((s) => s.readyState === 1 && s.onclose);

// 2. Reopening the app: a quiet socket that answers the probe is kept.
tick(60_000);                       // asleep; nothing heard for a minute
let before = sockets.length;
let probes = live.sent.filter((f) => f.op === 'subscribe').length;
fire('document', 'visibilitychange');
fire('window', 'focus');            // these arrive in bursts
fire('window', 'pageshow');
check('the quiet socket was probed once', live.sent.filter((f) => f.op === 'subscribe').length === probes + 1);
check('a spare handshake was dialled beside it (one, not one per event)', sockets.length === before + 1, String(sockets.length - before));
check('still shown as connected while proving it', bus.connected === true);
const spare = sockets.at(-1);
tick(RTT);
check('the answer keeps the socket and aborts the spare', spare.readyState === 3 && spare.closedByClient && bus.connected && opens === 2);
tick(10_000);
check('no reconnect followed', bus.connected === true && pendingDials().length === 0 && opens === 2);

// A socket heard from moments ago is not probed at all.
live.frame({ op: 'event', event: { type: 'x' } });
before = sockets.length; probes = live.sent.filter((f) => f.op === 'subscribe').length;
fire('window', 'focus');
check('a fresh socket is trusted', sockets.length === before && live.sent.filter((f) => f.op === 'subscribe').length === probes);

// 3. A zombie: the probe goes unanswered, the spare replaces it, calls fail now.
tick(60_000);
before = sockets.length;
check('a quiet but live socket survives a minute in the foreground', bus.connected === true && opens === 2 && pendingDials().length === 0);
tick(60_000);
check('and proving it in the foreground costs no handshake', sockets.length === before, String(sockets.length - before));
live.zombie = true;
const stuck = call('sessions.snapshots', {}).then(() => 'resolved', (e) => e.message);
fire('document', 'visibilitychange');
const replacement = sockets.at(-1);
check('a spare is dialled beside the zombie', replacement !== live && replacement.readyState === 0);
replacement.open();
check('the spare took over without a disconnected flash', bus.connected === true && opens === 3);
check('the zombie was closed', live.readyState === 3);
await settle();
check('the call on the zombie failed at once, not at its timeout', (await Promise.race([stuck, Promise.resolve('still waiting')])) === 'offline');
const fresh = call('sessions.snapshots', {});
const sentCall = replacement.sent.find((f) => f.op === 'call');
check('new calls go to the new socket', !!sentCall);
replacement.frame({ op: 'result', id: sentCall.id, result: [1] });
check('and resolve', JSON.stringify(await fresh) === '[1]');

// A zombie with no spare in time: shown as reconnecting after the probe window.
tick(10_000);
replacement.zombie = true;
fire('document', 'visibilitychange');
check('connected while the probe is out', bus.connected === true);
tick(2500);
check('an unanswered probe with no spare yet reads as disconnected', bus.connected === false);
check('and the spare handshake carries on, alone', pendingDials().length === 1, String(pendingDials().length));
pendingDials()[0].open();
check('until it opens', bus.connected === true && opens === 4);

// 4. A refused connection backs off rather than hammering.
const current = sockets.find((s) => s.readyState === 1 && s.onclose);
before = sockets.length;
current.drop();
check('a dropped socket reads as disconnected', bus.connected === false);
tick(500);
check('one retry after the first backoff', sockets.length === before + 1);
sockets.at(-1).drop();
tick(999);
check('the next waits longer', sockets.length === before + 1);
tick(1);
check('then retries', sockets.length === before + 2);
sockets.at(-1).drop();
tick(1999);
check('and longer again', sockets.length === before + 2);
// Reopening the app does not wait out a backoff.
fire('document', 'visibilitychange');
check('foregrounding retries now', sockets.length === before + 3);
sockets.at(-1).open();
check('and recovers', bus.connected === true);

// 5. A machine stop pauses everything, spares included.
tick(60_000);
check('still connected before the stop', bus.connected === true);
sockets.filter((s) => s.readyState === 1 && s.onclose)[0].drop(4001);
check('a machine stop pauses', bus.machinePaused === true && bus.connected === false);
before = sockets.length;
tick(120_000);
fire('document', 'visibilitychange');
check('and nothing reconnects until Wake', sockets.length === before && pendingDials().length === 0);

mock.timers.reset();

// 6. No credential in a URL; an old stored token waits for the hub's answer.
check('every handshake dials the bus with no credential in the URL (the cookie authenticates)', sockets.every((s) => s.url === 'wss://hub.example/bus?rows=fleet&z=deflate'), sockets.map((s) => s.url).join(' '));
check('an older page\'s stored token is not dropped before the hub answers', store.get('hubToken') === 't0k');
store.delete('hubToken'); // section 8 covers trading it

// 7. A pairing link: the code leaves the address bar before anything else
//    reads it, and is redeemed once, in a POST body.
const replaced = [];
const posts = [];
globalThis.location = { search: '?token=old&agent=a1', hash: '#pair=ABCDEFGHIJKLMNOPQRSTUVWX', pathname: '/m-next/', protocol: 'https:', host: 'hub.example' };
globalThis.history = { replaceState: (_, __, url) => replaced.push(url) };
globalThis.fetch = async (url, init = {}) => {
  posts.push({ url, method: init.method || 'GET', body: init.body, authorization: init.headers?.authorization, credentials: init.credentials });
  return { ok: true, status: 200, headers: { get: () => null }, json: async () => ({ paired: true, scope: 'triage' }), text: async () => '' };
};
const arrival = await import(pathToFileURL(path.join(ROOT, 'services/hub-rs/assets/web/m-next/js/bus.js')).href + '?arrival');
check('the fragment and ?token= are stripped at module load, other parameters kept', replaced.length === 1 && replaced[0] === '/m-next/?agent=a1', JSON.stringify(replaced));
check('nothing is sent before the page asks', posts.length === 0);
await arrival.authenticate();
check('the code is redeemed once, in a same-origin POST body', posts.length === 1 && posts[0].url === '/auth/pair' && posts[0].method === 'POST' && JSON.parse(posts[0].body).code === 'ABCDEFGHIJKLMNOPQRSTUVWX' && posts[0].credentials === 'same-origin' && !posts[0].authorization, JSON.stringify(posts));
check('and leaves the page paired', arrival.bus.token === 'session');
check('a pasted link, code or old token is told apart', JSON.stringify([
  arrival.credentialFrom('https://hub.example/m#pair=ABCDEFGHIJKLMNOPQRSTUVWX'),
  arrival.credentialFrom('ABCDEFGHIJKLMNOPQRSTUVWX'),
  arrival.credentialFrom('https://hub.example/m?token=old'),
  arrival.credentialFrom('a-much-longer-legacy-token-value-0123456789'),
  arrival.credentialFrom('https://hub.example/m'),
]) === JSON.stringify([{ code: 'ABCDEFGHIJKLMNOPQRSTUVWX' }, { code: 'ABCDEFGHIJKLMNOPQRSTUVWX' }, { token: 'old' }, { token: 'a-much-longer-legacy-token-value-0123456789' }, null]));
// Not paired, and no credential in hand: the gate, not a dial loop.
globalThis.location = { search: '', hash: '#/settings', pathname: '/m-next/', protocol: 'https:', host: 'hub.example' };
globalThis.fetch = async () => ({ ok: true, status: 200, json: async () => ({ paired: false }) });
replaced.length = 0;
const unpaired = await import(pathToFileURL(path.join(ROOT, 'services/hub-rs/assets/web/m-next/js/bus.js')).href + '?unpaired');
check('a route hash is left alone', replaced.length === 0);
await unpaired.authenticate();
check('an unpaired browser is sent to the gate', unpaired.bus.token === '');
// The hub unreachable at start: keep trying rather than demanding a pairing.
globalThis.fetch = async () => { throw new Error('offline'); };
const offline = await import(pathToFileURL(path.join(ROOT, 'services/hub-rs/assets/web/m-next/js/bus.js')).href + '?offline');
await offline.authenticate();
check('an unreachable hub is not taken as signed out', offline.bus.token === 'session');
// A store error on the hub (503) is not a sign-out either.
globalThis.fetch = async () => ({ ok: false, status: 503, json: async () => ({}), text: async () => 'pairing store unavailable' });
const flaky = await import(pathToFileURL(path.join(ROOT, 'services/hub-rs/assets/web/m-next/js/bus.js')).href + '?flaky');
await flaky.authenticate();
check('a 503 from the pairing status is not taken as signed out', flaky.bus.token === 'session');

// 8. An older page's stored token is traded once, and forgotten only when
//    the hub has answered: kept through an outage, dropped on 2xx or 401.
const storedRun = async (tag, answer) => {
  store.set('hubToken', 'old-stored');
  const seen = [];
  globalThis.fetch = async (url, init = {}) => { seen.push({ method: init.method || 'GET', authorization: init.headers?.authorization }); return answer(init); };
  const page = await import(pathToFileURL(path.join(ROOT, 'services/hub-rs/assets/web/m-next/js/bus.js')).href + '?' + tag);
  check(`${tag}: still stored at load`, store.get('hubToken') === 'old-stored');
  await page.authenticate();
  return { page, seen };
};
globalThis.location = { search: '', hash: '', pathname: '/m-next/', protocol: 'https:', host: 'hub.example' };
let run = await storedRun('stored-offline', async () => { throw new Error('offline'); });
check('an unreachable hub keeps the stored token for the next start', store.get('hubToken') === 'old-stored' && run.page.bus.token === 'session');
run = await storedRun('stored-ok', async () => ({ ok: true, status: 200, headers: { get: () => null }, json: async () => ({ paired: true }), text: async () => '' }));
check('a redeemed stored token is sent once as a bearer header and then forgotten', !store.has('hubToken') && run.seen[0].method === 'POST' && run.seen[0].authorization === 'Bearer old-stored');
run = await storedRun('stored-refused', async (init) => init.method === 'POST'
  ? { ok: false, status: 401, headers: { get: () => null }, json: async () => ({}), text: async () => 'no' }
  : { ok: true, status: 200, json: async () => ({ paired: false }) });
check('a stored token the hub refuses (401) is forgotten', !store.has('hubToken') && run.page.bus.token === '');
run = await storedRun('stored-busy', async (init) => init.method === 'POST'
  ? { ok: false, status: 503, headers: { get: () => null }, json: async () => ({}), text: async () => 'busy' }
  : { ok: false, status: 503, json: async () => ({}) });
check('a stored token survives a hub that could not answer (503)', store.get('hubToken') === 'old-stored');

// 9. A sleep-on-idle (server mode) hub: a failed dial reads as waking, the
//    page detaches after 30s in the background and dials nothing while
//    hidden, then reconnects on return.
{
mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: 2_000_000 });
globalThis.location = { search: '', hash: '', pathname: '/m-next/', protocol: 'https:', host: 'sleepy.example' };
document.visibilityState = 'visible';
const sleepy = await import(pathToFileURL(path.join(ROOT, 'services/hub-rs/assets/web/m-next/js/bus.js')).href + '?sleepy');
sleepy.connect();
const sleeper = sockets[sockets.length - 1];
sleeper.open();
sleeper.frame({ op: 'hello', scope: 'operator', methods: ['*'], sleepsWhenIdle: true });
check('server mode is learned from the hello', sleepy.bus.sleepsWhenIdle === true);
document.visibilityState = 'hidden';
fire('document', 'visibilitychange');
tick(29000);
check('still attached before the detach delay', sleepy.bus.connected === true);
tick(2000);
check('detached after 30s hidden', sleepy.bus.connected === false && sleeper.closedByClient === true);
const before = sockets.length;
tick(60000);
check('nothing dials while detached and hidden', sockets.length === before);
document.visibilityState = 'visible';
fire('document', 'visibilitychange');
const back = sockets[sockets.length - 1];
check('returning dials again', sockets.length === before + 1 && back.readyState === 0);
back.drop(1006); // the platform answers 502 while the host cold-starts
check('a failed dial to a sleeping host reads as waking', sleepy.bus.waking === true && sleepy.offlineLabel() === 'Waking remote host…');
tick(1000);
const again = sockets[sockets.length - 1];
check('and keeps dialling', again !== back);
again.open();
mock.timers.reset();
check('an open socket ends waking', sleepy.bus.waking === false && sleepy.bus.connected === true);
}

// 10. A deflated frame is read like a text one, and a text frame that arrives
//     while it is still inflating does not overtake it.
{
globalThis.location = { search: '', hash: '', pathname: '/m-next/', protocol: 'https:', host: 'packed.example' };
const { deflateRawSync } = await import('node:zlib');
const packed = await import(pathToFileURL(path.join(ROOT, 'services/hub-rs/assets/web/m-next/js/bus.js')).href + '?packed');
const got = [];
packed.on('event', (e) => got.push(e.n));
packed.connect();
const sock = sockets[sockets.length - 1];
sock.open();
const pack = (f) => { const b = deflateRawSync(JSON.stringify(f)); return b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength); };
const ev = (n) => ({ op: 'event', event: { n } });
sock.frame(ev(1));
sock.onmessage({ data: pack(ev(2)) });
sock.frame(ev(3));
sock.onmessage({ data: pack(ev(4)) });
for (let i = 0; i < 200 && got.length < 4; i++) await new Promise((r) => setTimeout(r, 5));
check('deflated and text frames are read in the order sent', got.join() === '1,2,3,4', got.join());
const say = console.error;
console.error = () => {}; // the client logs the bad frame
sock.onmessage({ data: new Uint8Array([255, 255, 255, 1]).buffer });
for (let i = 0; i < 200 && sock.readyState !== 3; i++) await new Promise((r) => setTimeout(r, 5));
check('a frame that cannot be inflated reconnects instead of leaving a hole', sock.readyState === 3 && sockets[sockets.length - 1] !== sock);
console.error = say;
// Paired and nothing to redeem: the socket is dialled without waiting for
// /auth/pair; an unpaired browser still ends at the gate, dialling nothing.
store.delete('hubToken');
let answer;
globalThis.fetch = () => new Promise((r) => { answer = r; });
const eager = await import(pathToFileURL(path.join(ROOT, 'services/hub-rs/assets/web/m-next/js/bus.js')).href + '?eager');
const n = sockets.length;
const starting = eager.start();
check('a start dials at once', sockets.length === n + 1);
answer({ ok: true, status: 200, json: async () => ({ paired: false }) });
await starting;
check('and stops when the hub says this browser is not paired', eager.bus.token === '' && sockets[n].readyState === 3 && sockets.length === n + 1);
packed.bus.machinePaused = eager.bus.machinePaused = true;
}

// 11. What a page asks on every open travels in the dial URL. A hub that took
//     it is not asked again; an older one is asked in the ordinary way.
for (const takes of [true, false]) {
for (const s of sockets) s.readyState = 3; // the clients above are done
globalThis.location = { search: '', hash: '', pathname: '/m-next/', protocol: 'https:', host: 'first.example' };
const ahead = await import(pathToFileURL(path.join(ROOT, 'services/hub-rs/assets/web/m-next/js/bus.js')).href + '?first' + takes);
ahead.setFirstReads(() => [['sessions.snapshots', { view: 'fleet' }]]);
let reply = null;
ahead.on('open', () => { ahead.call('sessions.snapshots', { view: 'fleet', known: {} }).then((r) => { reply = r; }); });
ahead.connect();
const sock = sockets[sockets.length - 1];
const asked = JSON.parse(new URL(sock.url).searchParams.get('first'));
check('subscribed first, then the reads', asked[0].op === 'subscribe' && asked[1].method === 'sessions.snapshots' && asked.length === 2, JSON.stringify(asked));
const sent = [];
sock.send = (text) => sent.push(JSON.parse(text));
sock.open();
const calls = () => sent.filter((f) => f.method === 'sessions.snapshots');
check('nothing is asked twice before the hub has spoken', calls().length === 0);
if (takes) sock.frame({ op: 'first' });
sock.frame({ op: 'hello', scope: 'operator', methods: [] });
check(takes ? 'a hub that took it is not asked again' : 'an older hub is asked now', calls().length === (takes ? 0 : 1));
sock.frame({ op: 'result', id: asked[1].id, result: 'rows' });
await new Promise((r) => setTimeout(r, 1));
check('the caller gets the answer', reply === 'rows');
ahead.call('sessions.snapshots', { view: 'fleet', known: {} }).catch(() => {});
check('a later call is a new question', calls().length === (takes ? 1 : 2) && calls().at(-1).id !== asked[1].id);
ahead.bus.machinePaused = true;
}

// 11. Nothing answers for a while: say so, with when the computer was last
// heard from. A phone that only just woke has waited for nothing yet.
{
  const real = globalThis.setTimeout, waits = [];
  store.set(`wks.lastHeard:${location.protocol === 'https:' ? 'wss:' : 'ws:'}//${location.host}/bus`, String(new Date(2026, 0, 2, 15, 51).getTime()));
  globalThis.setTimeout = (fn, ms, ...a) => { const t = real(fn, ms, ...a); if (ms === 20000) waits.push(fn); return t; };
  const url = pathToFileURL(path.join(ROOT, 'services/hub-rs/assets/web/m-next/js/bus.js')).href;
  document.visibilityState = 'hidden';
  handlers.document.clear(); handlers.window.clear();   // the clients before it
  const away = await import(url + '?away');
  away.connect();
  check('no waiting is counted while the phone is locked', waits.length === 0);
  document.visibilityState = 'visible';
  fire('document', 'visibilitychange');
  check('twenty seconds in view are', waits.length > 0);
  check('until then it reconnects', away.offlineLabel() === 'Reconnecting…' && away.awayText() === '');
  let told = 0;
  away.on('state', () => { told++; });
  waits.at(-1)();
  const text = away.awayText();
  check('then it says when the computer last answered', /^Your computer hasn’t answered since .*3:51.*\. It may be asleep, or Workspacer may be closed\.$/.test(text) && told === 1, text);
  check('and no longer that it is connecting', away.offlineLabel() === 'Not answering');
  const last = sockets.findLast((s) => s.readyState === 0 && s.onclose);
  for (const s of sockets) if (s !== last && s.readyState === 0) s.readyState = 3;
  last.send = () => {};
  last.open();
  last.frame({ op: 'hello', scope: 'operator', methods: [] });
  check('an answer ends it', away.awayText() === '' && away.bus.away === false, JSON.stringify([away.awayText(), away.bus.connected, sockets.length, last === undefined]));
  globalThis.setTimeout = real;
}

if (failures.length) { console.error('test-mobile-next-bus:\n  ' + failures.join('\n  ')); process.exit(1); }
console.log('test-mobile-next-bus: stalled handshakes replaced one at a time, resume probe, zombie swap, backoff and pause hold, sleep-on-idle detach and waking');
process.exit(0); // section 10 runs on real timers; its clients would keep redialling
