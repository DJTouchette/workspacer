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
import { call, on as onBus } from './bus.js';
import { errText } from './util.js';

export const pushOk = typeof navigator !== 'undefined' && 'serviceWorker' in navigator
  && typeof window !== 'undefined' && 'PushManager' in window && 'Notification' in window;
let swReg = null;

export async function registerSW() {
  if (!('serviceWorker' in navigator)) return null;
  if (swReg) return swReg;
  try { swReg = await navigator.serviceWorker.register('./sw.js', { scope: './' }); return swReg; } catch { return null; }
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
async function rememberKey(publicKey) {
  try { await (await caches.open('wks-push')).put('/__wks-push-key', new Response(publicKey)); } catch { /* no Cache API */ }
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
  const reg = await registerSW();
  if (!reg) return silent ? '' : 'The service worker did not register';
  try {
    const r = await call('push.key', {});
    if (!r || !r.publicKey) return silent ? '' : 'This hub has no push key';
    rememberKey(r.publicKey);
    let sub = await reg.pushManager.getSubscription();
    if (sub && !sameKey(sub, r.publicKey)) {
      try { await sub.unsubscribe(); } catch { /* replaced below either way */ }
      sub = null;
    }
    if (!sub) sub = await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: urlB64ToUint8(r.publicKey) });
    // Prefs ride on push.subscribe: no extra bus surface; an older hub ignores them.
    await call('push.subscribe', Object.assign(sub.toJSON(), {
      client: clientLabel(navigator.userAgent, '/m-next'),
      device: deviceId(),
      prefs: {
        needs: prefOn('needs'),
        finished: prefOn('finished'),
        ended: prefOn('ended'),
        finishedAfterSec: finishedAfter(),
        preview: prefOn('preview'),
        checkpoints: prefOn('checkpoints'),
        tickets: prefOn('tickets'),
        sound: prefOn('sound'),
        muted: mutedSessions(),
        quiet: quietForHub(),
      },
    }));
    return silent ? '' : 'Notifications on';
  } catch (e) { return silent ? '' : "Couldn't enable: " + errText(e); }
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
  try {
    const reg = await registerSW();
    const sub = reg && (await reg.pushManager.getSubscription());
    if (!sub) return 'This device is not subscribed — turn notifications on again';
    return testMessage(await call('push.test', { endpoint: sub.endpoint }));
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

onBus('open', () => { if (pushOk && Notification.permission === 'granted') ensurePush(true); });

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
      for (const n of await swReg.getNotifications()) {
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
