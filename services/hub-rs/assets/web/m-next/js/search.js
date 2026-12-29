// Text said in any session (`sessions.search`; native sessions/search.rs):
// what History lists under Messages, and the way to a match in its chat.
import { call, can } from './bus.js';

export const SEARCH_LIMIT = 30, MIN_QUERY = 2;
const MAX_QUERY_BYTES = 200;
const SPEAKER = { user: 'You', assistant: 'Agent', tool: 'Tool call', result: 'Tool output', command: 'Command', reference: 'Attached' };
export const speaker = (kind) => (Object.hasOwn(SPEAKER, kind) ? SPEAKER[kind] : 'Message');

/** The query as the hub takes it: trimmed, and no longer than it allows. */
export function queryOf(text) {
  let q = String(text || '').trim();
  while (new TextEncoder().encode(q).length > MAX_QUERY_BYTES) q = [...q].slice(0, -1).join('');
  return q;
}
export const searchable = (text) => can('sessions.search') && [...queryOf(text)].length >= MIN_QUERY;

/** The places `text` was said, newest sessions first: `{hits, more}`. */
export async function searchMessages(text) {
  const r = await call('sessions.search', { query: queryOf(text), limit: SEARCH_LIMIT }, 60000);
  const word = (v) => (typeof v === 'string' ? v : '');
  const hits = ((r && r.results) || []).filter((h) => h && word(h.session_id))
    .map((h) => ({ id: h.session_id, cwd: word(h.cwd), title: word(h.title), kind: word(h.kind), snippet: word(h.snippet), at: Date.parse(h.timestamp) || 0 }));
  return { hits, more: !!(r && r.truncated) };
}
/** A chat's address that opens at a match. What is attached to a session was
 *  said nowhere in it. */
export const matchHash = (hit, text) => `#/s/${encodeURIComponent(hit.id)}` + (hit.kind === 'reference' ? '' : `?${new URLSearchParams({ q: queryOf(text), ...(hit.at ? { at: hit.at } : {}) })}`);

/** What is looked for in a text, as the engine does (claudemon search.rs
 *  `needle_of`, `find_match`): any case, "#12" also as "PR 12", and a number
 *  only as a whole one. */
export const needleOf = (query) => queryOf(query).toLowerCase().replace(/^#(?=\d)/, '');
/** Where `needle` is in `text` from `from` on, or -1. */
export function findText(text, needle, from = 0) {
  const low = text.toLowerCase(), digit = (c) => c >= '0' && c <= '9';
  if (!needle) return -1;
  for (let i = low.indexOf(needle, from); i >= 0; i = low.indexOf(needle, i + 1)) {
    const end = i + needle.length;
    if (!(digit(needle[0]) && digit(low[i - 1] || '')) && !(digit(needle.at(-1)) && digit(low[end] || ''))) return i;
  }
  return -1;
}

/** `text` split where `query` is in it, as [words, is a match], in any case. */
export function marked(text, query) {
  const out = [], q = needleOf(query);
  // Some letters change their length with their case: then nothing is marked.
  if (!q || text.toLowerCase().length !== text.length) return [[text, false]];
  let from = 0;
  for (let i = findText(text, q); i >= 0; i = findText(text, q, from)) {
    if (i > from) out.push([text.slice(from, i), false]);
    out.push([text.slice(i, i + q.length), true]);
    from = i + q.length;
  }
  if (from < text.length) out.push([text.slice(from), false]);
  return out;
}
