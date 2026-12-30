// Up to when a chat was looked at, on any client: the hub keeps one time per
// session (`sessionRead`), so this page and the app put the "New" line in the
// same place. What it is for is lines.js `reading`.
import { call, can, on, machineKey, ownMethod } from './bus.js';
import { changed, sessionHub } from './store.js';

/** What this connection has heard: key -> ms, null when none ever looked. */
const marks = new Map(), asked = new Set();
/** What a machine calls `id`: the hub keeps a linked one's sessions under the
 *  key the app uses. */
const nameOf = (id) => {
  const hub = sessionHub.get(id) || '', at = machineKey(hub), linked = at ? hub.slice(at.length + 1) : hub;
  return linked ? `hub:${linked}/${id}` : id;
};
/** The same, apart for each machine this phone is paired with. */
const keyOf = (id) => machineKey(sessionHub.get(id)) + nameOf(id);
const forget = (at) => { for (const held of [marks.keys(), asked]) for (const key of [...held]) if ((/^@[0-9a-f]{8}/.exec(key) || [''])[0] === at) { marks.delete(key); asked.delete(key); } };
on('open', () => forget(''));
on('other-open', (m) => forget(m.key));

/** Marks only move forward: a reply that lands late takes none back. */
function take(key, at) {
  const held = marks.get(key);
  if (held !== undefined && (held || 0) >= (at || 0)) return false;
  marks.set(key, at);
  return true;
}
/** A `sessionRead.changed`: the session it moved, '' for none. */
export function takeRead(d, at = '') {
  if (!d || typeof d.sessionId !== 'string' || !(d.at > 0) || !take(at + d.sessionId, d.at)) return '';
  const linked = /^hub:([^/]+)\/(.+)$/.exec(d.sessionId);
  return linked ? linked[2] : d.sessionId;
}
/** Up to when `id` was looked at: ms, null for never (or a hub that will not
 *  say), undefined until the hub has answered. */
export function readUpTo(id) {
  const hub = sessionHub.get(id);
  if (!can('sessionRead.get', hub)) return null;
  const key = keyOf(id);
  if (!marks.has(key) && !asked.has(key)) {
    asked.add(key);
    call(ownMethod(hub, 'sessionRead.get'), { sessionId: nameOf(id) }).then((d) => take(key, d && d.at > 0 ? d.at : null), () => take(key, null)).then(() => changed(id));
  }
  return marks.get(key);
}
/** The chat is on screen and seen, up to `at`. */
export function markRead(id, at) {
  const hub = sessionHub.get(id);
  if (!can('sessionRead.mark', hub)) return Promise.resolve();
  return call(ownMethod(hub, 'sessionRead.mark'), { sessionId: nameOf(id), at }).then((d) => takeRead(d, machineKey(hub)));
}
