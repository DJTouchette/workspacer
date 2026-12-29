// Signing out, one machine at a time: each has its own pairing, notifications
// and unsent messages, and what is let go of one leaves the others alone.
import { machines, machineKey, signOut } from './bus.js';
import { remove } from './machines.js';
import { drafts, sessionHub } from './store.js';
import { clearOutbox } from './outbox.js';
import { stopPush, dropFor } from './push.js';

/** What was written to the sessions of the machine `key` ('': this page's own
 *  and what is linked to it), and not sent. */
function forgetWritten(key) {
  const mine = (id, hub) => machineKey(sessionHub.has(id) ? sessionHub.get(id) : hub) === key;
  clearOutbox(mine);
  for (const id of [...drafts.keys()]) {
    const [, hub] = /^prnew:(@[^:]*)?/.exec(id) || [];
    if (mine(id, hub || '')) drafts.delete(id);
  }
}
/** Leave another machine. Resolves to what is left to do, or ''. */
export async function leave(m) {
  forgetWritten(m.key);
  await dropFor(m);
  return remove(m.key);
}
/** Leave this page's own machine, and with `all` the others too. Resolves to
 *  why it could not be, or ''. */
export async function signOutHere(all) {
  if (all) for (const m of [...machines.values()]) await leave(m);
  const error = await signOut();
  if (error) return error;
  forgetWritten('');
  if (!machines.size) { drafts.clear(); clearOutbox(); }
  await stopPush();
  return '';
}
