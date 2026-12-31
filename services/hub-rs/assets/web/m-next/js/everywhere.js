// One question to every machine (`sessions.search`, `sessions.history`): this
// page's hub, which asks the machines linked to it (`linked`), and the machines
// this phone is paired with itself. This hub answers first; one that is slow,
// off or of an older release only is named as missing.
import { call, can, linkFor, machineName, machines, ownMethod } from './bus.js';

const HOME_MS = 60000, AWAY_MS = 5000;
const stateOf = (e) => (e.message === 'timeout' ? 'slow' : /no provider for/.test(e.message) ? 'old' : e.message === 'offline' ? 'off' : 'failed');

/** `{rows: [[hub, reply]], next, machines, behind}`. `next`: what a further
 *  page is asked with, null at the end; `first(answer)` gets what this hub has
 *  itself while others are asked. Throws when this hub does not answer. */
export async function askEverywhere(method, params, { next = null, first } = {}) {
  const blank = () => ({ rows: [], next: null, machines: [], behind: [] });
  const send = ({ key, linked, cursor }) => call(ownMethod(key, method), { ...params, ...(cursor ? { cursor } : {}), ...(linked ? { linked: true } : {}) }, key ? AWAY_MS : HOME_MS);
  const take = (out, from, reply) => {
    out.rows.push([from.key, reply]);
    if (reply && reply.incomplete) out.behind.push(from.key);
    for (const m of (reply && reply.machines) || []) {
      if (m.state !== 'unasked') out.machines.push({ hub: m.hub, state: m.state });
      if (m.incomplete) out.behind.push(m.hub);
    }
    if (reply && typeof reply.next === 'string' && reply.next) (out.next ||= []).push({ ...from, cursor: reply.next });
  };
  const out = blank(), here = { key: '' };
  let home = null, asks = next;
  if (!asks) {
    home = await send(here);
    asks = [...machines.keys()].filter((key) => can(method, key) || !linkFor(key).connected).map((key) => ({ key }));
    if (((home && home.machines) || []).some((m) => m.state === 'unasked')) asks.push({ key: '', linked: true });
    else take(out, here, home);
    if (asks.length && first) { const early = blank(); take(early, here, home); first({ ...early, next: null }); }
  }
  await Promise.all(asks.map(async (from) => {
    try { take(out, from, await send(from)); } catch (e) {
      if (from.key) out.machines.push({ hub: from.key, state: stateOf(e) });
      else if (home) take(out, here, home);
      else throw e;
    }
  }));
  // Told by its own machine and by a link to it: the machine's word goes.
  out.rows.sort(([a], [b]) => (a ? 0 : 1) - (b ? 0 : 1));
  return out;
}

const WHY = { off: 'not connected', slow: 'did not answer in time', old: 'needs an update' };
/** What an answer goes without, for the reader; '' when nothing. `done`: what
 *  the missing were not: "searched". */
export function missing({ machines: asked, behind }, done) {
  const away = asked.filter((m) => m.state !== 'ok').map((m) => `${machineName(m.hub)} (${WHY[m.state] || 'could not answer'})`);
  const late = behind.map((hub) => (hub ? machineName(hub) : 'this machine'));
  return [away.length ? `Not ${done}: ${away.join(', ')}.` : '',
    late.length ? `Older chats on ${late.join(', ')} are still being prepared for search.` : ''].filter(Boolean).join(' ');
}
