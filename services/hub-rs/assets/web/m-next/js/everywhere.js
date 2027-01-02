// One question to every machine (`sessions.search`, `sessions.history`): this
// page's hub, which asks the machines linked to it (`linked`), and the machines
// this phone is paired with itself. This hub answers first; one that is slow
// or off is named as missing, and asked again with the next page if it had one
// before. An older release looks at a part of what there is.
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
    if (reply && reply.incomplete) out.behind.push([from.key, reply.incomplete]);
    // Every release that searches all of it answers with the machines.
    if (from.key && method === 'sessions.search' && !(reply && reply.machines)) out.machines.push({ hub: from.key, state: 'partly' });
    for (const m of (reply && reply.machines) || []) {
      if (m.state !== 'unasked') out.machines.push({ hub: m.hub, state: m.state });
      if (m.incomplete) out.behind.push([m.hub, m.incomplete]);
    }
    if (reply && typeof reply.next === 'string' && reply.next) (out.next ||= []).push({ ...from, cursor: reply.next });
  };
  const out = blank(), here = { key: '' };
  let home = null, asks = next && next.filter((from) => !from.missed);
  if (asks) {
    // Those that did not answer the first page are named with each.
    for (const from of next) if (from.missed) out.machines.push({ hub: from.key, state: from.missed });
  } else {
    home = await send(here);
    asks = [...machines.keys()].filter((key) => can(method, key) || !linkFor(key).connected).map((key) => ({ key }));
    if (((home && home.machines) || []).some((m) => m.state === 'unasked')) asks.push({ key: '', linked: true });
    else take(out, here, home);
    if (asks.length && first) { const early = blank(); take(early, here, home); first({ ...early, next: null }); }
  }
  const again = (next || []).filter((from) => from.missed);
  await Promise.all(asks.map(async (from) => {
    try { take(out, from, await send(from)); } catch (e) {
      if (from.key) {
        const state = stateOf(e);
        out.machines.push({ hub: from.key, state });
        if (from.cursor) (out.next ||= []).push(from); else again.push({ key: from.key, missed: state });
      } else if (home) take(out, here, home);
      else throw e;
    }
  }));
  if (out.next) out.next.push(...again);
  // Told by its own machine and by a link to it: the machine's word goes.
  out.rows.sort(([a], [b]) => (a ? 0 : 1) - (b ? 0 : 1));
  return out;
}

const WHY = { off: 'not connected', slow: 'did not answer in time', old: 'needs an update', unlinked: 'no longer linked' };
export const TOO_SHORT = 'Type at least two characters to search in chats.';
/** What an answer goes without, for the reader (workspacer-kernel linked.rs
 *  `Reach::missing`); '' when nothing. `done`: what the missing were not:
 *  "searched". */
export function missing({ machines: asked, behind }, done) {
  const names = (list, name) => list.map(name).join(', ');
  const away = asked.filter((m) => m.state !== 'ok' && m.state !== 'partly'), older = asked.filter((m) => m.state === 'partly');
  const on = ([hub]) => (hub ? machineName(hub) : 'this machine');
  const broken = behind.filter(([, some]) => some.damaged > 0), late = behind.filter(([, some]) => some.chats > 0 || some.importing);
  return [behind.some(([, some]) => some.too_short) ? TOO_SHORT : '',
    away.length ? `Not ${done}: ${names(away, (m) => `${machineName(m.hub)} (${WHY[m.state] || 'could not answer'})`)}.` : '',
    older.length ? `Only partly ${done}: ${names(older, (m) => `${machineName(m.hub)} (older version)`)}.` : '',
    ...behind.filter(([, some]) => some.problem).map((one) => `Saved chats on ${on(one)} could not be searched: ${one[1].problem}.`),
    broken.length ? `Some chats on ${names(broken, on)} are damaged and could not be searched whole.` : '',
    late.length ? `Some chats on ${names(late, on)} are still being prepared for search.` : ''].filter(Boolean).join(' ');
}
