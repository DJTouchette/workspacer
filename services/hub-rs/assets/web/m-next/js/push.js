// Web Push and the service worker, ported from /m (see
// .rivet/context/modules/hub-web-push.md). A PWA cannot hold a socket in the
// background; the hub pushes when an agent needs you, the worker shows the
// notification, and a tap deep-links back here.
//
// /m-next registers its own worker at ./sw.js (scope /m-next/), so /m's worker
// and subscription are its own. Preferences are shared with /m (same
// localStorage key): they describe the person, not the client. So is the
// device id: the hub keeps one subscription per device and pairing, so a
// phone that turned notifications on in both clients gets each one once
// (whichever client subscribed last delivers).
//
// Every other machine this phone is paired with (machines.js) signs with a key
// of its own, and a registration holds one subscription: each has a worker of
// its own, the same file with the scope ./machine/<id>/, which no page is in.
import { bus, call, can, on as onBus, machines, machineKey } from './bus.js';
import { known, homeName } from './machines.js';
import { sessionHub, upToDate } from './store.js';
import { errText } from './util.js';

export const pushOk = typeof navigator !== 'undefined' && 'serviceWorker' in navigator
  && typeof window !== 'undefined' && 'PushManager' in window && 'Notification' in window;
let swReg = null;

export async function registerSW() {
  if (!('serviceWorker' in navigator)) return null;
  if (swReg) return swReg;
  try { swReg = await navigator.serviceWorker.register('./sw.js', { scope: './' }); return swReg; } catch { return null; }
}

/** The registration for `m`'s notifications. */
const placeOf = (m) => `./machine/${m.key.slice(1)}/`;
async function registerFor(m) {
  if (!m) return registerSW();
  try { return await navigator.serviceWorker.register(`./sw.js?${new URLSearchParams({ m: m.key, n: m.name })}`, { scope: placeOf(m) }); } catch { return null; }
}
/** …if there is one. The browser answers with a wider one when there is not. */
async function registrationOf(m) {
  if (!m) return swReg;
  const at = new URL(placeOf(m), location.href).href, reg = await navigator.serviceWorker.getRegistration(at).catch(() => null);
  return reg && reg.scope === at ? reg : null;
}

const PUSH_PREF_KEY = 'pushPrefs';
const DEVICE_KEY = 'pushDevice';
export const FINISHED_CHOICES = [
  { sec: 0, label: 'Any length' },
  { sec: 60, label: 'Over 1 min' },
  { sec: 300, label: 'Over 5 min' },
  { sec: 900, label: 'Over 15 min' },
];
// Kept apart from the shared ones: /m writes those back whole as it knows
// them, and would drop these.
const OWN_KEY = 'pushPrefsNext', OWN = ['sound', 'muted', 'quiet'];
function load() {
  const read = (key) => JSON.parse(localStorage.getItem(key)) || {};
  try { return { ...read(PUSH_PREF_KEY), ...read(OWN_KEY) }; } catch { return {}; }
}
export let prefs = load();
// Another page of this browser (the installed app, a tab) changed them: this
// one must not send the hub what they were.
if (typeof window !== 'undefined' && window.addEventListener) {
  window.addEventListener('storage', (e) => { if (e.key === PUSH_PREF_KEY || e.key === OWN_KEY) prefs = load(); });
}
/** Absent = on (the hub's default) — except checkpoints, which default off. */
export const prefOn = (k) => (k === 'checkpoints' ? prefs.checkpoints === true : prefs[k] !== false);
export const finishedAfter = () => (typeof prefs.finishedAfterSec === 'number' ? prefs.finishedAfterSec : 60);
export function savePrefs(next) {
  prefs = next;
  const pick = (own) => JSON.stringify(Object.fromEntries(Object.entries(next).filter(([k]) => OWN.includes(k) === own)));
  try {
    localStorage.setItem(PUSH_PREF_KEY, pick(false));
    localStorage.setItem(OWN_KEY, pick(true));
  } catch { /* private mode */ }
  // Re-send now, so turning off an annoying notification takes effect now.
  if (pushOk && Notification.permission === 'granted') ensurePush(true);
}
/** Quiet hours as this phone keeps them: `on`, and `from`/`to` as HH:MM. */
export function quietHours() {
  const q = prefs.quiet || {}, time = (t, d) => (/^([01]\d|2[0-3]):[0-5]\d$/.test(t) ? t : d);
  return { on: q.on === true, from: time(q.from, '22:00'), to: time(q.to, '07:00') };
}
const minutes = (t) => Number(t.slice(0, 2)) * 60 + Number(t.slice(3));
/** …and as the hub keeps them, on this phone's clock. The same times: never. */
function quietForHub() {
  const q = quietHours();
  if (!q.on) return { from: 0, to: 0 };
  let tz = '';
  try { tz = Intl.DateTimeFormat().resolvedOptions().timeZone || ''; } catch { /* the offset has to do */ }
  return { from: minutes(q.from), to: minutes(q.to), tz, offsetMin: -new Date().getTimezoneOffset() };
}
const MUTED_MAX = 200; // as many as the hub keeps
export const mutedSessions = () => (Array.isArray(prefs.muted) ? prefs.muted : []);
export const isMuted = (id) => mutedSessions().includes(id);
/** Mute or unmute a session's notifications on this phone. */
export function setMuted(id, on) {
  const rest = mutedSessions().filter((other) => other !== id);
  savePrefs({ ...prefs, muted: on ? [...rest, id].slice(-MUTED_MAX) : rest });
}
export const permission = () => (pushOk ? Notification.permission : 'unsupported');

/** This browser's id for the hub's one-subscription-per-device rule. */
export function deviceId() {
  try {
    let id = localStorage.getItem(DEVICE_KEY);
    if (!id || !/^[A-Za-z0-9_-]{8,64}$/.test(id)) {
      const bytes = new Uint8Array(16);
      crypto.getRandomValues(bytes);
      id = Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
      localStorage.setItem(DEVICE_KEY, id);
    }
    return id;
  } catch { return ''; }
}

/** "/m-next · iPhone": which client on which kind of device, for the
 *  owner's device list. */
export function clientLabel(ua, client) {
  const s = String(ua || '');
  const kind = /iPhone/.test(s) ? 'iPhone' : /iPad/.test(s) ? 'iPad' : /Android/.test(s) ? 'Android'
    : /Macintosh|Mac OS X/.test(s) ? 'Mac' : /Windows/.test(s) ? 'Windows' : /CrOS/.test(s) ? 'ChromeOS'
    : /Linux/.test(s) ? 'Linux' : 'browser';
  return `${client} · ${kind}`;
}

export function urlB64ToUint8(b64) {
  const pad = '='.repeat((4 - (b64.length % 4)) % 4);
  const s = (b64 + pad).replace(/-/g, '+').replace(/_/g, '/');
  const raw = atob(s), arr = new Uint8Array(raw.length);
  for (let i = 0; i < raw.length; i++) arr[i] = raw.charCodeAt(i);
  return arr;
}

/** Whether a subscription was made under this VAPID public key. A hub that
 *  lost its keys has a new one, and a subscription under the old key can
 *  never be delivered to. */
export function sameKey(subscription, publicKey) {
  const held = subscription && subscription.options && subscription.options.applicationServerKey;
  if (!held || !publicKey) return true; // cannot tell: keep it
  const a = new Uint8Array(held), b = urlB64ToUint8(publicKey);
  return a.length === b.length && a.every((v, i) => v === b[i]);
}

/** Saved where the worker can read it, for a `pushsubscriptionchange` that
 *  brings no old subscription. */
async function rememberKey(publicKey, m) {
  try { await (await caches.open('wks-push')).put('/__wks-push-key' + (m ? m.key : ''), new Response(publicKey)); } catch { /* no Cache API */ }
}

/** Subscribe (asking permission unless `silent`) and send prefs along.
 *  Resolves to a message for the person, or '' when silent/unchanged. */
export async function ensurePush(silent) {
  if (!pushOk) return silent ? '' : 'Notifications need the app on your Home Screen';
  if (Notification.permission === 'denied') return silent ? '' : 'Notifications are blocked in settings';
  if (Notification.permission !== 'granted') {
    if (silent) return '';
    if ((await Notification.requestPermission()) !== 'granted') return 'Notifications were not allowed';
  }
  // The others go their own way: one that is off holds nothing up.
  known().then(() => { for (const m of machines.values()) subscribe(m, true); });
  return subscribe(null, silent);
}
/** Whether the sessions of `m` may notify this phone. */
export const wantsFrom = (m) => m.record().push !== false;
export async function setWantsFrom(m, on) {
  await m.remember({ push: on, subscribed: false });
  if (!on) await dropFor(m);
  const why = on ? await subscribe(m) : '';
  retell(m.key);
  return why;
}
const allowed = () => pushOk && Notification.permission === 'granted';
/** What `key` sends itself has changed: say so to each hub linked to it. */
function retell(key, among = links) {
  if (!allowed()) return;
  for (const hub of new Set([...among].filter(([, near]) => near === key).map(([name]) => machineKey(name)))) {
    const by = machines.get(hub);
    if (by ? by.connected : !hub && bus.connected) subscribe(by || null, true);
  }
}
/** The names under which `m` (null: this page's own hub) knows machines whose
 *  news it need not tell: they send it themselves, or are switched off here. */
const links = new Map();   // "<key>:<name>", or a name here -> the machine's key, '' for this page's
let linksRead = false;
function skippedBy(m) {
  const names = [], key = m ? m.key : '';
  for (const [name, near] of links) {
    const teller = near && machines.get(near);
    if (machineKey(name) === key && (!near || (teller && (!wantsFrom(teller) || (teller.record().subscribed && !teller.unpaired))))) names.push(key ? name.slice(key.length + 1) : name);
  }
  return names;
}
/** store.js found out that these are the same machine. Kept, so that a page
 *  that opens does not ask for the news twice until it finds out again. */
export function sameMachines(found) {
  // A link of that name leads to another machine now: its sessions come
  // through it alone, though the one it was answers.
  for (const [name, near] of links) if (!found.has(name) && machines.has(near) && upToDate(near) && [...sessionHub.values()].includes(name)) {
    links.delete(name);
    const by = machines.get(machineKey(name)) || null;
    // Both keep it.
    keepLinks(machines.get(near));
    if (by) keepLinks(by);
    if (allowed() && (by || !machineKey(name))) subscribe(by, true);
  }
  for (const [name, near] of found) {
    if (links.get(name) === near) continue;
    links.set(name, near);
    const m = machines.get(near) || machines.get(machineKey(name));
    if (!m) continue;
    keepLinks(m);
    const by = machines.get(machineKey(name)) || null;
    if (allowed() && (by || !machineKey(name))) subscribe(by, true);
  }
}
const keepLinks = (m) => m.remember({ links: [...links].filter(([n, k]) => k === m.key || machineKey(n) === m.key) });
/** A worker just registered is not there yet, and cannot be subscribed. */
const awake = (reg) => (reg.active || !reg.installing && !reg.waiting ? reg : new Promise((resolve) => {
  const worker = reg.installing || reg.waiting, done = () => { clearTimeout(timer); resolve(reg); }, timer = setTimeout(done, 10000);
  worker.addEventListener('statechange', () => { if (reg.active) done(); });
}));
async function subscribe(m, silent) {
  await known();
  if (m) await m.reread();
  // Once: one dropped since does not come back from a record.
  if (!linksRead) for (const o of machines.values()) for (const [name, near] of o.record().links || []) if (!links.has(name)) links.set(name, near);
  linksRead = true;
  if (m && !m.connected) return silent ? '' : `${m.name} is not answering. It is asked once it does.`;
  if (m && (!wantsFrom(m) || !can('push.subscribe', m.key))) return '';
  const ask = m ? m.call : call;
  const reg = await registerFor(m);
  if (!reg) return silent ? '' : 'The service worker did not register';
  try {
    const r = await ask('push.key', {});
    if (!r || !r.publicKey) return silent ? '' : 'This hub has no push key';
    rememberKey(r.publicKey, m);
    let sub = await reg.pushManager.getSubscription();
    if (sub && !sameKey(sub, r.publicKey)) {
      try { await sub.unsubscribe(); } catch { /* replaced below either way */ }
      sub = null;
    }
    if (!sub) sub = await (await awake(reg)).pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: urlB64ToUint8(r.publicKey) });
    // Prefs ride on push.subscribe: no extra bus surface; an older hub ignores them.
    await ask('push.subscribe', Object.assign(sub.toJSON(), {
      client: clientLabel(navigator.userAgent, '/m-next'),
      device: deviceId(),
      prefs: {
        needs: prefOn('needs'),
        finished: prefOn('finished'),
        ended: prefOn('ended'),
        finishedAfterSec: finishedAfter(),
        preview: prefOn('preview'),
        checkpoints: prefOn('checkpoints'),
        // Another machine's are decided there.
        tickets: !m && prefOn('tickets'),
        sound: prefOn('sound'),
        muted: mutedSessions(),
        quiet: quietForHub(),
        skipHosts: skippedBy(m),
      },
    }));
    if (m && !m.record().subscribed) {
      await m.remember({ subscribed: true });
      retell(m.key);
    }
    return silent ? '' : 'Notifications on';
  } catch (e) {
    // Refused, by its hub or this browser: a link has to tell its news.
    if (m && m.record().subscribed && !/^(offline|timeout)$/.test(errText(e))) { await m.remember({ subscribed: false }); retell(m.key); }
    return silent ? '' : "Couldn't enable: " + errText(e);
  }
}

/** No more notifications from `m`. */
export async function dropFor(m) {
  try { const reg = await registrationOf(m); if (reg) await reg.unregister(); } catch { /* its hub drops a subscription nobody answers for */ }
}

/** Signed out: this device takes no more notifications. */
export async function stopPush() {
  try {
    const sub = pushOk && swReg && (await swReg.pushManager.getSubscription());
    if (sub) await sub.unsubscribe();
  } catch { /* the hub drops a subscription whose session is gone, or refuses it */ }
}

/** What a `push.test` reply means for the person. Scoped to this device, it
 *  names the push service's reason; an older hub answers with counts only. */
export function testMessage(r) {
  r = r || {};
  const result = Array.isArray(r.results) ? r.results[0] : null;
  if (result) {
    if (result.delivered) return `Sent to ${result.service} — it should arrive in a moment`;
    return `Not delivered: ${result.reason || 'the push service refused it'}${result.service ? ` (${result.service})` : ''}`;
  }
  const d = r.delivered || 0, gone = r.gone || 0, failed = r.failed || 0;
  if (!r.devices) return 'This device is not subscribed — turn notifications on again';
  if (d) return `Delivered to ${d}${gone ? ` · ${gone} stale removed` : ''}${failed ? ` · ${failed} failed` : ''}`;
  if (gone) return `All ${gone} subscriptions were stale — removed. Turn notifications on again.`;
  return `The push service refused all ${failed} — see the hub log`;
}

/** Report what HAPPENED to THIS device. */
export async function testPush() {
  await known();
  const asked = [...machines.values()].filter((m) => m.connected && wantsFrom(m) && can('push.test', m.key));
  if (!asked.length) return testOne(null);
  return (await Promise.all([null, ...asked].map(async (m) => `${m ? m.name : homeName()}: ${await testOne(m)}`))).join('\n');
}
async function testOne(m) {
  try {
    const reg = await registerFor(m);
    const sub = reg && (await reg.pushManager.getSubscription());
    if (!sub) return 'This device is not subscribed — turn notifications on again';
    return testMessage(await (m ? m.call : call)('push.test', { endpoint: sub.endpoint }));
  } catch (e) { return 'Test failed: ' + errText(e); }
}

/** A notification tap names a session: hand it to whoever opens chats. The
 *  worker also asks for a re-subscription when the push service changed it. */
export function onOpenAgent(fn) {
  if (!('serviceWorker' in navigator)) return;
  navigator.serviceWorker.addEventListener('message', (e) => {
    if (e.data && e.data.type === 'open-agent' && e.data.sessionId) fn(e.data.sessionId);
    if (e.data && e.data.type === 'push-resubscribe' && pushOk && Notification.permission === 'granted') ensurePush(true);
  });
}

/** A tap on a notification about a proposed ticket change names it. */
export function onOpenTicket(fn) {
  if (!('serviceWorker' in navigator)) return;
  navigator.serviceWorker.addEventListener('message', (e) => {
    if (e.data && e.data.type === 'open-ticket' && e.data.proposalId) fn(e.data.proposalId);
  });
}

onBus('open', () => { if (pushOk && Notification.permission === 'granted') subscribe(null, true); });
onBus('other-open', (m) => { if (pushOk && Notification.permission === 'granted') subscribe(m, true); });
onBus('other', (m) => {
  if (!pushOk) return;
  if (machines.has(m.key)) {
    // It dropped this phone, so its news comes over a link again.
    if (m.unpaired && m.record().subscribed) { m.remember({ subscribed: false }); retell(m.key); }
    return;
  }
  // Removed: its worker and subscription go, and a link tells of it again.
  dropFor(m);
  const were = new Map(links);
  for (const [name, near] of links) if (near === m.key || machineKey(name) === m.key) links.delete(name);
  retell(m.key, were);
});

// ── settled notices ───────────────────────────────────────────────────────
// A "needs you" stays on the screen until it is dealt with, so one answered on
// the computer has to be taken down by whoever knows that: this page, on each
// list it reads. Never a proposed ticket change's, which is not a session's.
/** A notice may come ahead of the row that says why. */
const FRESH_NOTICE_MS = 5000;
let settling = null, settleAgain = null;
/** Close the "needs you" notices `settled(sessionId)` says are dealt with. */
export function closeSettled(settled) {
  if (settling || !swReg || !swReg.getNotifications) return;
  settling = setTimeout(async () => {
    settling = null;
    let young = false;
    try {
      const regs = await Promise.all([null, ...machines.values()].map(registrationOf));
      const notices = await Promise.all(regs.filter(Boolean).map((reg) => reg.getNotifications()));
      for (const n of notices.flat()) {
        const d = n.data || {};
        if (d.kind !== 'needs' || d.proposalId || !d.sessionId || !settled(d.sessionId)) continue;
        if (Date.now() - (d.at || 0) < FRESH_NOTICE_MS) young = true; else n.close();
      }
    } catch { /* this browser cannot list them */ }
    clearTimeout(settleAgain);
    if (young) settleAgain = setTimeout(() => closeSettled(settled), FRESH_NOTICE_MS);
  }, 300);
}

// ── shell updates ─────────────────────────────────────────────────────────
// The shell is cache-first, and a browser only looks for a new worker on a
// navigation — which an installed app that is resumed, not relaunched, may not
// make for days. A socket opening is when the hub may have changed (it just
// restarted, or the phone just came back): ask then. A new worker precaches
// the new shell, takes over, and `onShellUpdate` hears about it.
onBus('open', () => { if (swReg) swReg.update().catch(() => { /* offline, or no worker */ }); });

/** Call `fn` when a NEW shell has replaced the one this page booted from
 *  (not on the first install, which replaces nothing). */
export function onShellUpdate(fn) {
  if (!('serviceWorker' in navigator)) return;
  const replaced = !!navigator.serviceWorker.controller;
  navigator.serviceWorker.addEventListener('controllerchange', () => { if (replaced) fn(); });
}
