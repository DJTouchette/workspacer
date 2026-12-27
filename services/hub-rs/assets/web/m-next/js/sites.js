// "Allow this site?": an agent's browser holds a page on a new site until
// someone allows it (docs/architecture/browser.md). The question is on the
// session's row (store.js `siteAsk`). It is answered on the computer, and on a
// phone paired with Full control that the owner lets do it: the hub says
// which this is (`remote.pairingInfo`), and checks it again for each answer.
import { bus, call, isOperator, on as onBus } from './bus.js';
import { changed } from './store.js';

/** Whether the owner lets this phone answer. */
export let mayDecide = false;

let reads = 0;
export async function loadRight() {
  const read = ++reads;
  let now = false;
  // No other pairing can be given it.
  if (isOperator()) {
    try { now = ((await call('remote.pairingInfo', {})) || {}).decidesSites === true; }
    catch { if (!bus.connected) return; }
  }
  if (read !== reads || now === mayDecide) return;
  mayDecide = now;
  changed();
}
onBus('hello', loadRight);
// The hub's one word for "what a paired device may decide has changed".
onBus('event', (ev) => { if (ev.type === 'tickets.proposalsChanged' && !ev.hub) loadRight(); });
