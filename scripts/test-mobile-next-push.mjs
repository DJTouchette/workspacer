#!/usr/bin/env node
// Phone push, client side: /m-next's js/push.js against a scripted hub and a
// fake browser push stack, and both service workers (/sw.js for /m and
// /m-next/sw.js) in a sandbox. Proves:
//   - a subscription made under a stale VAPID key is replaced, and the
//     subscription carries a client label and a device id shared with /m
//   - "Send me a test notification" tests THIS device and names the reason
//   - the worker asking for a re-subscription re-sends it
//   - every push shows a notification (with a fallback), needs-you stays on
//     screen with the hub's timestamp, an older push never replaces a newer
//     one, and a duplicate does not alert again
//   - pushsubscriptionchange re-subscribes even without an old subscription
//   - a needs-you notice is closed once its session waits no more
//   - another machine this phone is paired with has a registration and
//     subscription of its own, sent to that machine alone, and the hub that
//     tells of its sessions too is told not to
//   - a tap on an /m notification never focuses an /m-next window
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath, pathToFileURL } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const WEB = path.join(ROOT, 'services/hub-rs/assets/web');
const failures = [];
const check = (name, ok, detail = '') => { if (!ok) failures.push(name + (detail ? ': ' + detail : '')); };
const tick = () => new Promise((r) => setTimeout(r, 0));
const settle = async () => { for (let i = 0; i < 20; i++) await tick(); };

const b64 = (bytes) => Buffer.from(bytes).toString('base64url');
const KEY_OLD = b64(Uint8Array.from({ length: 65 }, (_, i) => i));
const KEY_NEW = b64(Uint8Array.from({ length: 65 }, (_, i) => 255 - i));

// ── the scripted hub ──────────────────────────────────────────────────────
const calls = [];
const replies = new Map([
  ['push.key', () => ({ publicKey: KEY_NEW })],
  ['push.subscribe', () => ({ ok: true })],
  ['push.test', (p) => ({ ok: true, devices: 1, delivered: 0, gone: 0, failed: 1,
    results: [{ service: 'web.push.apple.com', delivered: false, status: 403, reason: 'the push service refused this hub\'s VAPID credentials (403)', endpoint: p.endpoint }] })],
]);
class FakeSocket {
  static CONNECTING = 0; static OPEN = 1; static CLOSED = 3;
  constructor() {
    this.readyState = 0;
    setTimeout(() => {
      this.readyState = 1;
      this.onopen && this.onopen();
      this.frame({ op: 'hello', scope: 'triage', methods: ['push.*'] });
    }, 0);
  }
  frame(f) { this.onmessage && this.onmessage({ data: JSON.stringify(f) }); }
  send(text) {
    const f = JSON.parse(text);
    if (f.op === 'subscribe') { setTimeout(() => this.frame({ op: 'subscribed', topics: f.topics }), 0); return; }
    if (f.op !== 'call') return;
    calls.push({ method: f.method, params: f.params });
    const fn = replies.get(f.method);
    setTimeout(() => this.frame({ op: 'result', id: f.id, result: fn ? fn(f.params) : null }), 0);
  }
  close() { this.readyState = 3; }
}

// ── the fake browser ──────────────────────────────────────────────────────
const store = new Map([['hubToken', 't0k']]);
const cacheStore = new Map();
const swListeners = new Map();
let subscription = null, unsubscribed = 0;
const makeSub = (key, endpoint) => ({
  endpoint,
  options: { applicationServerKey: Uint8Array.from(Buffer.from(key, 'base64url')).buffer },
  toJSON() { return { endpoint, keys: { p256dh: 'p', auth: 'a' } }; },
  async unsubscribe() { unsubscribed++; subscription = null; return true; },
});
const registration = {
  pushManager: {
    async getSubscription() { return subscription; },
    async subscribe({ applicationServerKey }) {
      const key = typeof applicationServerKey === 'string' ? applicationServerKey : b64(applicationServerKey);
      subscription = makeSub(key, 'https://web.push.apple.com/new-' + key.slice(0, 4));
      return subscription;
    },
  },
  update: async () => {},
};
const others = new Map();   // scope -> the registration of another machine
const handlers = new Map();
const target = () => ({ addEventListener(type, fn) { if (!handlers.has(type)) handlers.set(type, []); handlers.get(type).push(fn); } });
globalThis.WebSocket = FakeSocket;
globalThis.location = { search: '', protocol: 'https:', host: 'hub.example', hostname: 'hub.example', pathname: '/m-next/', href: 'https://hub.example/m-next/', origin: 'https://hub.example' };
globalThis.localStorage = {
  getItem: (k) => (store.has(k) ? store.get(k) : null),
  setItem: (k, v) => store.set(k, String(v)),
  removeItem: (k) => store.delete(k),
};
globalThis.document = Object.assign(target(), { visibilityState: 'visible' });
globalThis.window = Object.assign(target(), { PushManager: function PushManager() {}, Notification: {} });
globalThis.Notification = { permission: 'granted', requestPermission: async () => 'granted' };
Object.defineProperty(globalThis, 'navigator', {
  configurable: true,
  value: {
    userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15',
    serviceWorker: {
      controller: null,
      async register(url, { scope }) {
        if (scope === './') return registration;
        const at = new URL(scope, 'https://hub.example/m-next/').href;
        let sub = null;
        if (!others.has(at)) others.set(at, { scope: at, url, async unregister() { others.delete(at); }, async getNotifications() { return []; }, pushManager: {
          async getSubscription() { return sub; },
          async subscribe({ applicationServerKey: key }) { return (sub = makeSub(b64(key), 'https://web.push.apple.com/' + at.split('/').at(-2))); },
        } });
        return others.get(at);
      },
      async getRegistration(at) { return others.get(at) || registration; },
      addEventListener(type, fn) { if (!swListeners.has(type)) swListeners.set(type, []); swListeners.get(type).push(fn); },
    },
  },
});
globalThis.caches = {
  async open(name) {
    return {
      async put(url, response) { cacheStore.set(name + ' ' + url, await response.text()); },
      async match(url) { const v = cacheStore.get(name + ' ' + url); return v === undefined ? undefined : new Response(v); },
    };
  },
  async keys() { return []; },
};
globalThis.requestAnimationFrame = (fn) => setTimeout(fn, 16);

const push = await import(pathToFileURL(path.join(WEB, 'm-next/js/push.js')).href);
const bus = await import(pathToFileURL(path.join(WEB, 'm-next/js/bus.js')).href);

// 1. Pure helpers.
check('iPhone label', push.clientLabel(navigator.userAgent, '/m-next') === '/m-next · iPhone');
check('Android label', push.clientLabel('Mozilla/5.0 (Linux; Android 15; Pixel 9)', '/m') === '/m · Android');
check('unknown label', push.clientLabel('', '/m') === '/m · browser');
check('same key matches', push.sameKey(makeSub(KEY_NEW, 'x'), KEY_NEW));
check('stale key differs', !push.sameKey(makeSub(KEY_OLD, 'x'), KEY_NEW));
check('unknown key is kept', push.sameKey({ options: {} }, KEY_NEW));
check('scoped failure names the reason', /VAPID/.test(push.testMessage({ results: [{ service: 's', delivered: false, reason: 'VAPID refused' }] })));
check('scoped success names the service', /web\.push\.apple\.com/.test(push.testMessage({ results: [{ service: 'web.push.apple.com', delivered: true }] })));
check('older hub counts still read', push.testMessage({ devices: 2, delivered: 1, failed: 1 }) === 'Delivered to 1 · 1 failed');
check('no device', /not subscribed/.test(push.testMessage({ devices: 0 })));

// 2. A subscription under a stale key is replaced, and the subscribe call
//    carries the label, the device id and the prefs.
subscription = makeSub(KEY_OLD, 'https://web.push.apple.com/old');
bus.connect();
await settle();
const subs = calls.filter((c) => c.method === 'push.subscribe');
check('connect re-sends the subscription', subs.length === 1, JSON.stringify(calls));
check('the stale subscription was dropped', unsubscribed === 1);
const sent = subs[0] && subs[0].params;
check('a fresh subscription under the new key', sent && sent.endpoint === 'https://web.push.apple.com/new-' + KEY_NEW.slice(0, 4), sent && sent.endpoint);
check('client label', sent && sent.client === '/m-next · iPhone');
check('device id', sent && /^[0-9a-f]{32}$/.test(sent.device), sent && sent.device);
check('device id shared with /m', sent && store.get('pushDevice') === sent.device);
check('prefs ride along', sent && sent.prefs && sent.prefs.needs === true && sent.prefs.checkpoints === false);
check('key saved for the worker', cacheStore.get('wks-push /__wks-push-key') === KEY_NEW);
const device = sent && sent.device;

// 3. Same key: kept, same device id.
await push.ensurePush(true);
await settle();
check('a current subscription is kept', unsubscribed === 1);
check('the device id is stable', calls.filter((c) => c.method === 'push.subscribe').at(-1).params.device === device);

// 3b. Sound, a muted session and quiet hours ride along, the hours on this
//     phone's clock; switched off again, the hub is told so.
{
  const last = async () => { await settle(); return calls.filter((c) => c.method === 'push.subscribe').at(-1).params.prefs; };
  check('nothing is muted at first', sent.prefs.sound === true && sent.prefs.muted.length === 0 && sent.prefs.quiet.from === sent.prefs.quiet.to);
  push.setMuted('s1', true); push.setMuted('s2', true); push.setMuted('s1', true);
  check('a session is muted once', JSON.stringify((await last()).muted) === '["s2","s1"]');
  push.setMuted('s2', false);
  push.savePrefs({ ...push.prefs, sound: false, quiet: { on: true, from: '22:30', to: '07:00' } });
  const p = await last();
  check('unmuted', JSON.stringify(p.muted) === '["s1"]' && push.isMuted('s1') && !push.isMuted('s2'));
  check('sound off', p.sound === false);
  check('quiet hours in minutes, with the time zone', p.quiet.from === 1350 && p.quiet.to === 420
    && p.quiet.tz === Intl.DateTimeFormat().resolvedOptions().timeZone && p.quiet.offsetMin === -new Date().getTimezoneOffset(), JSON.stringify(p.quiet));
  push.savePrefs({ ...push.prefs, quiet: { ...push.quietHours(), on: false } });
  const off = (await last()).quiet;
  check('quiet hours off', off.from === off.to);
  check('the times are kept for the next time', push.quietHours().from === '22:30');
  // /m writes the shared preferences back without them, and another page of
  // this phone changes them.
  const own = JSON.parse(store.get('pushPrefsNext'));
  check('kept apart from what /m writes', own.muted[0] === 's1' && !('muted' in JSON.parse(store.get('pushPrefs'))));
  store.set('pushPrefs', JSON.stringify({ needs: false }));
  store.set('pushPrefsNext', JSON.stringify({ ...own, muted: ['s9'] }));
  for (const fn of handlers.get('storage') || []) fn({ key: 'pushPrefsNext' });
  check('a change made in another page is followed', push.isMuted('s9') && !push.prefOn('needs') && !push.prefOn('sound'));
}

// 4. The test names this device and reports the reason.
const message = await push.testPush();
const test = calls.filter((c) => c.method === 'push.test').at(-1);
check('the test names this endpoint', test && test.params.endpoint === subscription.endpoint, JSON.stringify(test));
check('the reason is shown', /Not delivered: .*VAPID.*web\.push\.apple\.com/.test(message), message);

// 5. The worker asks for a re-subscription.
push.onOpenAgent(() => {});
const before = calls.filter((c) => c.method === 'push.subscribe').length;
for (const fn of swListeners.get('message') || []) fn({ data: { type: 'push-resubscribe' } });
await settle();
check('push-resubscribe re-sends', calls.filter((c) => c.method === 'push.subscribe').length === before + 1);

// 6. Another machine this phone is paired with.
{
  const there = [];
  let record = {};
  const m = { key: '@0a0b0c0d', name: 'den', connected: true, scope: { name: 'triage', methods: ['push.*'] }, record: () => record, async remember(more) { record = { ...record, ...more }; }, async reread() {},
    async call(method, params) { there.push({ method, params }); return method === 'push.key' ? { publicKey: KEY_OLD } : method === 'push.test' ? { results: [{ service: 'x', delivered: true }] } : { ok: true }; } };
  const here = () => calls.filter((c) => c.method === 'push.subscribe').at(-1).params;
  const told = () => there.filter((c) => c.method === 'push.subscribe').at(-1).params;
  bus.machines.set(m.key, m);
  bus.emit('other-open', m);
  await settle();
  const at = 'https://hub.example/m-next/machine/0a0b0c0d/';
  check('it has a registration of its own', others.has(at) && others.get(at).url.includes('n=den'), JSON.stringify([...others.keys()]));
  check('its subscription goes to that machine alone', told().endpoint === 'https://web.push.apple.com/0a0b0c0d' && here().endpoint !== told().endpoint);
  check('under its own key, kept apart', cacheStore.get('wks-push /__wks-push-key@0a0b0c0d') === KEY_OLD && cacheStore.get('wks-push /__wks-push-key') === KEY_NEW);
  check('its tickets are not for this page', told().prefs.tickets === false && here().prefs.tickets === true);
  check('nothing is skipped before a link is known', here().prefs.skipHosts.length === 0);
  push.sameMachines(new Map([['den-pc', m.key], [m.key + ':hub', '']]));
  await settle();
  check('a linked machine heard from directly is skipped here', JSON.stringify(here().prefs.skipHosts) === '["den-pc"]', JSON.stringify(here().prefs));
  check('and this one there', JSON.stringify(told().prefs.skipHosts) === '["hub"]', JSON.stringify(told().prefs));
  const all = await push.testPush();
  check('a test goes to each', /^hub: .*\nden: Sent to x/.test(all), all);
  await push.setWantsFrom(m, false);
  await settle();
  check('switched off: its registration goes, and the link does not tell instead', !others.has(at) && here().prefs.skipHosts.length === 1);
  await push.setWantsFrom(m, true);
  await settle();
  check('switched on again', others.has(at) && here().prefs.skipHosts.length === 1);
  // A third, linked to it as well: it hears of each change too.
  const theirs = [];
  let its = {};
  const third = { ...m, key: '@0a0b0c0e', name: 'cave', record: () => its, async remember(more) { its = { ...its, ...more }; }, async call(method, params) { theirs.push({ method, params }); return method === 'push.key' ? { publicKey: KEY_OLD } : { ok: true }; } };
  const its3 = () => theirs.filter((c) => c.method === 'push.subscribe').at(-1).params.prefs.skipHosts.join();
  bus.machines.set(third.key, third);
  bus.emit('other-open', third);
  await settle();
  push.sameMachines(new Map([['den-pc', m.key], [m.key + ':hub', ''], [third.key + ':den', m.key]]));
  await settle();
  check('one linked to it skips it too', its3() === 'den', its3());
  m.unpaired = true; bus.emit('other', m);
  await settle();
  check('it dropped this phone: the links tell again', here().prefs.skipHosts.length === 0 && its3() === '' && !record.subscribed, its3());
  m.unpaired = false; bus.emit('other-open', m);
  await settle();
  check('paired again: they do not', here().prefs.skipHosts.length === 1 && its3() === 'den', its3());
  // The third's link of that name leads to another machine now: a session
  // comes through it alone, though the one it was answers.
  const st = await import(pathToFileURL(path.join(WEB, 'm-next/js/store.js')).href);
  push.sameMachines(new Map([[third.key + ':hub', '']]));
  await settle();
  check('skipped before that', its3() === 'den,hub' && st.upToDate(m.key), its3());
  st.sessionHub.set('x1', third.key + ':den');
  const asked = theirs.length;
  for (let i = 0; i < 5; i++) { push.sameMachines(new Map([[third.key + ':hub', '']])); await settle(); }
  check('its news is let through', its3() === 'hub', its3());
  check('and that is said once', theirs.slice(asked).filter((c) => c.method === 'push.subscribe').length === 1);
  st.sessionHub.delete('x1');
  push.sameMachines(new Map([[third.key + ':den', m.key]]));
  await settle();
  bus.machines.delete(m.key);
  bus.emit('other', m);
  await settle();
  check('removed: nothing of it is left', !others.has(at) && here().prefs.skipHosts.length === 0 && its3() === 'hub', its3());
  bus.machines.delete(third.key);
  bus.emit('other', third);
  await settle();
}

// ── the service workers ───────────────────────────────────────────────────
function worker(file, scope, search = '') {
  const listeners = new Map();
  const shown = [];
  const posted = [];
  const opened = [];
  let failNext = 0;
  const windows = [];
  const swCaches = new Map();
  const reg = {
    scope,
    async showNotification(title, options) {
      if (failNext > 0) { failNext--; throw new TypeError('bad options'); }
      const n = { title, body: options.body, data: options.data, tag: options.tag, options };
      const i = shown.findIndex((s) => s.tag === options.tag);
      if (i >= 0) shown.splice(i, 1);
      shown.push(n);
    },
    async getNotifications({ tag }) { return shown.filter((s) => s.tag === tag); },
    pushManager: {
      sub: null,
      async getSubscription() { return this.sub; },
      async subscribe(o) { this.sub = { key: o.applicationServerKey }; return this.sub; },
    },
  };
  const self = {
    registration: reg,
    location: { origin: 'https://hub.example', search },
    addEventListener(type, fn) { listeners.set(type, fn); },
    skipWaiting() {},
    clients: {
      async matchAll() { return windows; },
      async openWindow(url) { opened.push(url); },
      async claim() {},
    },
  };
  const sandbox = {
    self, URL, URLSearchParams, Response, console, Date,
    caches: {
      async open(name) {
        return {
          async match(url) { const v = swCaches.get(name + ' ' + url); return v === undefined ? undefined : new Response(v); },
          async addAll() {}, async put() {},
        };
      },
      async keys() { return []; }, async delete() { return true; },
    },
    fetch: async () => new Response(''),
  };
  vm.runInNewContext(fs.readFileSync(path.join(WEB, file), 'utf8'), sandbox, { filename: file });
  const fire = async (type, event) => {
    let done = Promise.resolve();
    listeners.get(type)({ ...event, waitUntil(p) { done = p; } });
    await done;
  };
  return {
    shown, posted, opened, windows, reg, swCaches,
    failOnce() { failNext = 1; },
    push: (data) => fire('push', { data: { json: () => data } }),
    click: (data) => fire('notificationclick', { notification: { data, close() {} } }),
    change: (event) => fire('pushsubscriptionchange', event),
    window(url) {
      const w = { url, focused: 0, messages: [], async focus() { this.focused++; }, postMessage(m) { this.messages.push(m); posted.push(m); } };
      windows.push(w);
      return w;
    },
  };
}

for (const [file, scope, home] of [['sw.js', 'https://hub.example/', '/m'], ['m-next/sw.js', 'https://hub.example/m-next/', 'https://hub.example/m-next/']]) {
  const w = worker(file, scope);
  await w.push({ title: 'repo needs you', body: 'Approve a tool use', sessionId: 's1', kind: 'needs', at: 2000, id: 'n2' });
  const first = w.shown.find((n) => n.tag === 's1');
  check(`${file}: needs-you is shown`, !!first);
  check(`${file}: needs-you stays on screen`, first && first.options.requireInteraction === true);
  check(`${file}: the hub's timestamp`, first && first.options.timestamp === 2000);
  // A delayed retry of an older notification must not replace the newer one.
  await w.push({ title: 'repo still in flight', body: 'old', sessionId: 's1', kind: 'checkpoint', at: 1000, id: 'n1' });
  const kept = w.shown.find((n) => n.tag === 's1');
  check(`${file}: an older push does not replace a newer one`, kept && kept.body === 'Approve a tool use' && kept.options.silent === true, JSON.stringify(kept));
  // A duplicate (an ambiguous retry delivered twice) does not alert again.
  await w.push({ title: 'repo needs you', body: 'Approve a tool use', sessionId: 's1', kind: 'needs', at: 2000, id: 'n2' });
  check(`${file}: a duplicate is silent`, w.shown.find((n) => n.tag === 's1').options.renotify === false);
  await w.push({ title: 'repo landed', body: 'Ran for 5m', sessionId: 's1', kind: 'finished', at: 3000, id: 'n3' });
  const landed = w.shown.find((n) => n.tag === 's1');
  check(`${file}: a newer push replaces`, landed.body === 'Ran for 5m' && landed.options.requireInteraction === false && landed.options.renotify === true);
  // A push that is not JSON, and a showNotification that throws.
  await w.push(undefined);
  check(`${file}: an empty push still shows`, w.shown.some((n) => n.tag === 'workspacer'));
  w.failOnce();
  await w.push({ title: 'x', body: 'y', sessionId: 's2', kind: 'needs', at: 1 });
  check(`${file}: a failing notification falls back`, w.shown.some((n) => n.tag === 's2'));
  // pushsubscriptionchange without an old subscription uses the saved key.
  w.swCaches.set('wks-push /__wks-push-key', KEY_NEW);
  const open = w.window(home === '/m' ? 'https://hub.example/m' : home);
  await w.change({ oldSubscription: null });
  check(`${file}: re-subscribes with the saved key`, w.reg.pushManager.sub && w.reg.pushManager.sub.key === KEY_NEW);
  check(`${file}: asks pages to re-send`, open.messages.some((m) => m.type === 'push-resubscribe'));
}

// Another machine's worker: its name first, its own key, and the tap opens the
// page, which its scope is not. The shell is not its concern.
{
  const w = worker('m-next/sw.js', 'https://hub.example/m-next/machine/0a0b0c0d/', '?m=%400a0b0c0d&n=den');
  await w.push({ title: 'repo needs you', body: 'x', sessionId: 's1', kind: 'needs', at: 1 });
  check('its machine is named', w.shown[0].title === 'den · repo needs you', w.shown[0].title);
  await w.click({ sessionId: 's1' });
  check('a tap opens the page', w.opened[0] === 'https://hub.example/m-next/?agent=s1', w.opened[0]);
  const open = w.window('https://hub.example/m-next/#/');
  await w.click({ sessionId: 's1' });
  check('or tells the open one', open.focused === 1 && open.messages[0].sessionId === 's1');
  w.swCaches.set('wks-push /__wks-push-key', KEY_NEW); w.swCaches.set('wks-push /__wks-push-key@0a0b0c0d', KEY_OLD);
  await w.change({ oldSubscription: null });
  check('subscribes again under its own key', w.reg.pushManager.sub.key === KEY_OLD);
}

// Sound off on this phone.
{
  const w = worker('m-next/sw.js', 'https://hub.example/m-next/');
  await w.push({ title: 'x', body: 'y', sessionId: 's1', kind: 'needs', at: 1, silent: true });
  await w.push({ title: 'x', body: 'y', sessionId: 's2', kind: 'needs', at: 1 });
  check('sound off is silent', w.shown.find((n) => n.tag === 's1').options.silent === true);
  check('sound on is not', w.shown.find((n) => n.tag === 's2').options.silent === undefined);
}

// /m's deep link: an /m-next window is not /m.
{
  const w = worker('sw.js', 'https://hub.example/');
  const next = w.window('https://hub.example/m-next/#/');
  await w.click({ sessionId: 'abc' });
  check('/m tap does not focus /m-next', next.focused === 0 && next.messages.length === 0);
  check('/m tap opens /m with the agent', w.opened[0] === '/m?agent=abc', JSON.stringify(w.opened));
  const m = w.window('https://hub.example/m?token=x');
  await w.click({ sessionId: 'def' });
  check('/m tap focuses /m', m.focused === 1 && m.messages[0] && m.messages[0].sessionId === 'def');
}

// A proposed ticket change: its own place on the screen, no action button,
// and a tap opens it in /m-next, whichever page the phone subscribed from.
for (const [file, scope] of [['sw.js', 'https://hub.example/'], ['m-next/sw.js', 'https://hub.example/m-next/']]) {
  const w = worker(file, scope);
  await w.push({ title: 'repo wants to change a ticket', body: 'WEB-7: comment', sessionId: 's1', kind: 'ticket', proposalId: 'p1', at: 1 });
  await w.push({ title: 'repo needs you', body: 'x', sessionId: 's1', kind: 'needs', at: 2 });
  await w.push({ title: 'repo wants to change a ticket', body: 'WEB-8: move', sessionId: 's1', kind: 'ticket', proposalId: 'p2', at: 3 });
  const p1 = w.shown.find((n) => n.tag === 'ticket-p1');
  check(`${file}: a proposal keeps its own notification`, w.shown.length === 3 && p1 && p1.data.proposalId === 'p1');
  check(`${file}: nothing is approved from a notification`, w.shown.every((n) => !n.options.actions));
  await w.click(p1.data);
  check(`${file}: a tap opens the proposal`, /(^|hub\.example)\/m-next\/\?ticket=p1$/.test(w.opened[0] || ''), JSON.stringify(w.opened));
}
{
  const w = worker('m-next/sw.js', 'https://hub.example/m-next/');
  const open = w.window('https://hub.example/m-next/#/');
  await w.click({ sessionId: 's1', proposalId: 'p1' });
  check('an open /m-next is told which proposal', open.focused === 1 && open.messages[0].type === 'open-ticket' && open.messages[0].proposalId === 'p1');
}

// A settled request takes its notice down; nothing else does.
{
  const shown = [];
  const note = (data) => { const n = { data, closed: false, close() { this.closed = true; } }; shown.push(n); return n; };
  registration.getNotifications = async () => shown.filter((n) => !n.closed);
  const old = Date.now() - 60000;
  const answered = note({ kind: 'needs', sessionId: 'answered', at: old }), waits = note({ kind: 'needs', sessionId: 'waits', at: old });
  const done = note({ kind: 'finished', sessionId: 'answered', at: old }), ticket = note({ kind: 'ticket', sessionId: 'answered', proposalId: 'p', at: old });
  const early = note({ kind: 'needs', sessionId: 'early', at: Date.now() });
  push.closeSettled((id) => id !== 'waits');
  push.closeSettled(() => true);
  await new Promise((r) => setTimeout(r, 350));
  check('an answered request takes its notice down', answered.closed);
  check('one that still waits stays', !waits.closed);
  check('what finished and what a ticket proposes stay', !done.closed && !ticket.closed);
  check('one that came ahead of its session is given time', !early.closed);
}

if (failures.length) {
  console.error('test-mobile-next-push: FAIL\n  ' + failures.join('\n  '));
  process.exit(1);
}
console.log('test-mobile-next-push: ok');
process.exit(0);
