// Signing out, one machine at a time: each has its own pairing, notifications
// and unsent messages, and what is let go of one leaves the others alone.
import { machines, machineKey, signOut } from './bus.js';
import { remove } from './machines.js';
import { drafts, sessionHub } from './store.js';
import { clearOutbox } from './outbox.js';
import { stopPush, dropFor } from './push.js';

/** What was written to the sessions of the machine `key` ('': this page's own
 *  and what is linked to it), and not sent. A draft nothing says the machine
 *  of stays, unless no machine does. */
function forgetWritten(key) {
  clearOutbox((id, hub) => machineKey(sessionHub.has(id) ? sessionHub.get(id) : hub) === key);
  for (const id of [...drafts.keys()]) if (drafts.machine(id) === key) drafts.delete(id);
}
/** Leave another machine. Resolves to what is left to do, or ''. */
export async function leave(m) {
  forgetWritten(m.key);
  await dropFor(m);
  return remove(m.key);
}
/** Leave this page's own machine, and with `all` the others too, once that
 *  one is done: none is let go of when it cannot be. `left` says what the
 *  person still has to do. */
export async function signOutHere(all) {
  const error = await signOut();
  if (error) return { error, left: [] };
  forgetWritten('');
  await stopPush();
  const left = all ? (await Promise.all([...machines.values()].map(leave))).filter(Boolean) : [];
  if (!machines.size) { drafts.clear(); clearOutbox(); }
  return { error: '', left };
}
