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

/** What is looked for in a text, as the engine does (workspacer-kernel
 *  search_text.rs): every word, in any order and any case; words in quotes
 *  stay together, "#12" is also "PR 12", and a number is only a whole one. */
export function wordsIn(query) {
  const typed = [...queryOf(query).toLowerCase().matchAll(/"([^"]*)"?|(\S+)/g)];
  return [...new Set(typed.map((m) => (m[1] ?? m[2]).replace(/^#(?=\d)/, '')).filter((w) => w.trim()))];
}
/** Where `word` is in `text` from `from` on, or -1. */
export function findText(text, word, from = 0) {
  const low = text.toLowerCase(), digit = (c) => c >= '0' && c <= '9';
  if (!word) return -1;
  for (let i = low.indexOf(word, from); i >= 0; i = low.indexOf(word, i + 1)) {
    const end = i + word.length;
    if (!(digit(word[0]) && digit(low[i - 1] || '')) && !(digit(word.at(-1)) && digit(low[end] || ''))) return i;
  }
  return -1;
}
/** How many of `words` are in `text`. */
export const countWords = (text, words) => words.filter((w) => findText(text, w) >= 0).length;
export const saysAll = (text, words) => words.length > 0 && countWords(text, words) === words.length;

/** Where any of `words` is in `text`, in order, as [from, to]. */
export function placesOf(text, words) {
  // Some letters change their length with their case: then no place is known.
  if (text.toLowerCase().length !== text.length) return [];
  const places = [];
  for (const w of words) for (let i = findText(text, w); i >= 0; i = findText(text, w, i + w.length)) places.push([i, i + w.length]);
  places.sort((a, b) => a[0] - b[0] || b[1] - a[1]);
  const joined = [];
  for (const [from, to] of places) {
    const last = joined.at(-1);
    if (last && from < last[1]) last[1] = Math.max(last[1], to); else joined.push([from, to]);
  }
  return joined;
}

/** `text` split where the words of `query` are in it, as [words, is a match]. */
export function marked(text, query) {
  const out = [];
  let from = 0;
  for (const [a, b] of placesOf(text, wordsIn(query))) {
    if (a > from) out.push([text.slice(from, a), false]);
    out.push([text.slice(a, b), true]);
    from = b;
  }
  if (from < text.length || !out.length) out.push([text.slice(from), false]);
  return out;
}
