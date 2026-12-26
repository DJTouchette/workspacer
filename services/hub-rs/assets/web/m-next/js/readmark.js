// Up to when a chat was looked at, on any client: the hub keeps one time per
// session (`sessionRead`), so this page and the app put the "New" line in the
// same place. What it is for is lines.js `reading`.
import { call, can, on } from './bus.js';
import { changed, sessionHub } from './store.js';

/** What this connection has heard: key -> ms, null when none ever looked. */
const marks = new Map(), asked = new Set();
/** The hub keeps a linked machine's sessions under the key the app uses. */
const keyOf = (id) => { const hub = sessionHub.get(id); return hub ? `hub:${hub}/${id}` : id; };
on('open', () => { marks.clear(); asked.clear(); });

/** Marks only move forward: a reply that lands late takes none back. */
function take(key, at) {
  const held = marks.get(key);
  if (held !== undefined && (held || 0) >= (at || 0)) return false;
  marks.set(key, at);
  return true;
}
/** A `sessionRead.changed`: the session it moved, '' for none. */
export function takeRead(d) {
  if (!d || typeof d.sessionId !== 'string' || !(d.at > 0) || !take(d.sessionId, d.at)) return '';
  const linked = /^hub:([^/]+)\/(.+)$/.exec(d.sessionId);
  return linked ? linked[2] : d.sessionId;
}
/** Up to when `id` was looked at: ms, null for never (or a hub that will not
 *  say), undefined until the hub has answered. */
export function readUpTo(id) {
  if (!can('sessionRead.get')) return null;
  const key = keyOf(id);
  if (!marks.has(key) && !asked.has(key)) {
    asked.add(key);
    call('sessionRead.get', { sessionId: key }).then((d) => take(key, d && d.at > 0 ? d.at : null), () => take(key, null)).then(() => changed(id));
  }
  return marks.get(key);
}
/** The chat is on screen and seen, up to `at`. */
export function markRead(id, at) {
  if (!can('sessionRead.mark')) return Promise.resolve();
  return call('sessionRead.mark', { sessionId: keyOf(id), at }).then(takeRead);
}
