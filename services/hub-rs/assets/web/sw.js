// Workspacer /m service worker.
//
// Two jobs:
//   1. Background Web Push — the hub sends a push when an agent needs you
//      (approval/question); we surface it as a lock-screen notification even
//      when the PWA is closed. This does NOT keep a socket alive (mobile OSes
//      forbid that) — it wakes us on demand.
//   2. Fast, resilient load — cache the app shell so re-opening the installed
//      app is instant and survives a brief network blip.
//
// The shell is versioned; bump CACHE to ship a new one.

const CACHE = 'wks-m-v21';
const SHELL = ['/m', '/icon-192.png'];
// The hub's VAPID key, saved by the page (see ensurePush in mobile.html) so a
// `pushsubscriptionchange` without an old subscription can still subscribe.
const PUSH_KEY_CACHE = 'wks-push';
const PUSH_KEY_URL = '/__wks-push-key';

self.addEventListener('install', (event) => {
  self.skipWaiting();
  event.waitUntil(caches.open(CACHE).then((c) => c.addAll(SHELL).catch(() => {})));
});

self.addEventListener('activate', (event) => {
  event.waitUntil((async () => {
    // Only /m's own old shells: /m-next's caches and the push key share
    // this origin and are not ours to delete.
    for (const key of await caches.keys()) if (key.startsWith('wks-m-v') && key !== CACHE) await caches.delete(key);
    await self.clients.claim();
  })());
});

// Network-first for the /m navigation (so a fresh shell wins when online),
// falling back to the cached shell offline. Everything else passes through.
self.addEventListener('fetch', (event) => {
  const req = event.request;
  if (req.method !== 'GET') return;
  const url = new URL(req.url);
  if (url.origin === self.location.origin && url.pathname === '/m') {
    event.respondWith((async () => {
      try {
        const fresh = await fetch(req);
        // Only a real shell: an old ?token= link answers with a redirect
        // to the clean URL, which must not become the offline copy.
        if (fresh.ok) (await caches.open(CACHE)).put('/m', fresh.clone());
        return fresh;
      } catch {
        return (await caches.match('/m')) || Response.error();
      }
    })());
  }
});

// A push from the hub: { title, body, sessionId, kind, at, id }, and
// proposalId when an agent proposes a ticket change.
//
// Every push MUST show a notification (iOS revokes the subscription of a
// worker that stays silent), so each path below ends in showNotification,
// with a plain fallback if the rich one throws. Repeats for one session share
// a tag; a push older than the one on screen (a delayed retry) re-shows the
// newer one rather than replacing it, and a duplicate of the one on screen
// (an ambiguous retry the service delivered twice) does not alert again.
self.addEventListener('push', (event) => {
  let data = {};
  try { data = (event.data && event.data.json()) || {}; } catch (_) { /* not JSON */ }
  if (typeof data !== 'object') data = {};
  event.waitUntil(showPush(data));
});

async function showPush(data) {
  // A proposal has its own place: a second one, or its session's news, does
  // not take it off the screen.
  const tag = data.proposalId ? 'ticket-' + data.proposalId : data.sessionId || 'workspacer';
  const at = typeof data.at === 'number' ? data.at : Date.now();
  let title = data.title || 'Workspacer';
  let options = {
    body: data.body || 'A worker needs you',
    icon: '/icon-192.png',
    badge: '/icon-192.png',
    tag,
    renotify: true,
    timestamp: at,
    requireInteraction: data.kind === 'needs',
    data: { sessionId: data.sessionId || '', kind: data.kind || '', at, id: data.id || '', proposalId: data.proposalId || '' },
  };
  try {
    const shown = (await self.registration.getNotifications({ tag }))[0];
    const prev = shown && shown.data;
    if (prev && typeof prev.at === 'number' && prev.at > at) {
      title = shown.title;
      options = { ...options, body: shown.body, timestamp: prev.at, requireInteraction: prev.kind === 'needs', data: prev, renotify: false, silent: true };
    } else if (prev && data.id && prev.id === data.id) {
      options = { ...options, renotify: false, silent: true };
    }
  } catch (_) { /* getNotifications unsupported: show as sent */ }
  try {
    await self.registration.showNotification(title, options);
  } catch (_) {
    await self.registration.showNotification(title, { body: options.body, tag, data: options.data });
  }
}

// The push service replaced or expired the subscription. Subscribe again with
// the same key when we can, then ask open pages to send the new one to the hub
// (the worker has no hub connection of its own); a page that opens later sends
// it on connect.
self.addEventListener('pushsubscriptionchange', (event) => {
  event.waitUntil((async () => {
    try {
      const old = event.oldSubscription;
      let key = old && old.options && old.options.applicationServerKey;
      if (!key) {
        const saved = await (await caches.open(PUSH_KEY_CACHE)).match(PUSH_KEY_URL);
        if (saved) key = await saved.text();
      }
      if (key && !(await self.registration.pushManager.getSubscription())) {
        await self.registration.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: key });
      }
    } catch (_) { /* the page re-subscribes on its next connect */ }
    const wins = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
    for (const c of wins) c.postMessage({ type: 'push-resubscribe' });
  })());
});

// Tapping the notification focuses an open /m (deep-linking to the agent via a
// postMessage) or opens a fresh one at /m?agent=<id>. Only /m itself: an
// /m-next window has its own worker and its own deep link.
self.addEventListener('notificationclick', (event) => {
  event.notification.close();
  const sid = (event.notification.data && event.notification.data.sessionId) || '';
  // Ticket changes are decided in /m-next, which this device's pairing opens too.
  const proposal = (event.notification.data && event.notification.data.proposalId) || '';
  if (proposal) {
    event.waitUntil(self.clients.openWindow('/m-next/?ticket=' + encodeURIComponent(proposal)));
    return;
  }
  event.waitUntil((async () => {
    const wins = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
    for (const c of wins) {
      let path = '';
      try { path = new URL(c.url).pathname; } catch (_) { /* opaque */ }
      if (path === '/m' || path === '/m/') { try { await c.focus(); } catch (_) {} c.postMessage({ type: 'open-agent', sessionId: sid }); return; }
    }
    await self.clients.openWindow(sid ? '/m?agent=' + encodeURIComponent(sid) : '/m');
  })());
});
