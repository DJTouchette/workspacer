// Text said in any session (`sessions.search`; native sessions/search.rs):
// what History lists under Messages, and the way to a match in its chat.
import { can } from './bus.js';
import { askEverywhere, missing, TOO_SHORT } from './everywhere.js';

export const SEARCH_LIMIT = 30;
const MAX_QUERY_BYTES = 200;
const SPEAKER = { user: 'You', assistant: 'Agent', reference: 'Attached' };
export const speaker = (kind) => SPEAKER[kind];

/** The query as the hub takes it: trimmed, and no longer than it allows. */
export function queryOf(text) {
  let q = String(text || '').trim();
  while (new TextEncoder().encode(q).length > MAX_QUERY_BYTES) q = [...q].slice(0, -1).join('');
  return q;
}
/** Whether there is enough to look for: two characters, or one that can be a
 *  word (workspacer-kernel search_text.rs `is_enough`). */
const isEnough = (text) => { const all = wordsIn(text).join(''); return [...all].length >= 2 || all >= '\u2000'; };
/** Of two that are not, such as "#1", the hub knows a ticket. */
export const searchable = (text) => can('sessions.search') && ([...queryOf(text)].length >= 2 || isEnough(text));
/** Why nothing is found by so little, else ''. */
export const tooShort = (text) => (can('sessions.search') && queryOf(text) && !isEnough(text) ? TOO_SHORT : '');

const word = (v) => (typeof v === 'string' ? v : '');
/** `text` said anywhere, the best matches first: `{hits, next, missing}`. `next`
 *  asks for more; `first` gets what this hub has itself, before the others. */
export async function searchMessages(text, { next, first } = {}) {
  const read = (answer) => {
    const hits = [], seen = new Set();
    for (const [key, r] of answer.rows) {
      for (const h of (r && r.results) || []) {
        // An older release also finds what tools were given and answered.
        if (!h || !word(h.session_id) || !Object.hasOwn(SPEAKER, h.kind)) continue;
        const hit = { id: h.session_id, hub: key || word(h.hub), agent: word(h.agent_id), cwd: word(h.cwd), title: word(h.title), kind: word(h.kind), snippet: word(h.snippet), at: Date.parse(h.timestamp) || 0,
          more: h.more === true, rank: h.kind === 'reference' ? Infinity : Number(h.rank) || 0 };
        hit.key = JSON.stringify([hit.id, hit.agent, hit.kind, h.item ?? hit.snippet]);
        if (!seen.has(hit.key)) { seen.add(hit.key); hits.push(hit); }
      }
    }
    // An answer of one hub is in its order already.
    if (answer.rows.length > 1) hits.sort((a, b) => (b.rank === a.rank ? 0 : b.rank - a.rank));
    return { hits, next: answer.next, missing: missing(answer, 'searched') };
  };
  const params = { query: queryOf(text), limit: SEARCH_LIMIT };
  return read(await askEverywhere('sessions.search', params, { next, first: first && ((early) => first(read(early))) }));
}
/** A chat's address. `hub`: the machine it is on, for a session in no list. */
export const chatHash = (id, hub, more = {}) => {
  const params = new URLSearchParams({ ...(hub ? { on: hub } : {}), ...more }).toString();
  return `#/s/${encodeURIComponent(id)}${params ? '?' + params : ''}`;
};
/** The address of a subagent's chat. */
export const childHash = (id, agent, hub, more) => chatHash(id, hub, more).replace(/(?=\?|$)/, `/a/${encodeURIComponent(agent)}`);
/** A chat's address that opens at a match. What is attached to a session was
 *  said nowhere in it. */
export const matchHash = (hit, text) => {
  const at = hit.kind === 'reference' ? {} : { q: queryOf(text), ...(hit.at ? { at: hit.at } : {}) };
  return hit.agent ? childHash(hit.id, hit.agent, hit.hub, at) : chatHash(hit.id, hit.hub, at);
};

const PLAIN = { 'ß': 'ss', 'đ': 'd', 'ł': 'l', 'ø': 'o', 'ı': 'i', 'ς': 'σ', '\u2018': "'", '\u2019': "'", '\u201c': '"', '\u201d': '"', '\u201e': '"', '\u058a': '-', '\u05be': '-', '\u2212': '-' };
for (let c = 0x2010; c <= 0x2015; c++) PLAIN[String.fromCharCode(c)] = '-';
const ACCENTS = /^[\u0300-\u036f]*$/;
// A character with what joins it: marks, the rest of a Korean syllable, a
// half-width Japanese voice mark.
const CHARACTER = /[^][\p{M}\u1160-\u11ff\uff9e\uff9f]*/gu;
const WIDE = /[\ufb00-\ufdff\ufe10-\uffef]/, SPACE = /^(?:[^\S\ufeff]|[\0\x85])$/;
const INVISIBLE = /[\xad\u061c\u180b-\u180f\u200b-\u200f\u202a-\u202e\u2060-\u206f\ufe00-\ufe0f\ufeff\u{e0000}-\u{e0fff}]/u;
/** `text` as words are looked for in it (workspacer-kernel search_text.rs
 *  `fold`), and for each unit of that where in `text` it is from. */
function fold(text) {
  let low = '', at = 0, inSpace = false;
  const from = [];
  const push = (c) => { for (let i = 0; i < c.length; i++) from.push(at); low += c; };
  for (const [character] of text.matchAll(CHARACTER)) {
    for (const c of character < '\x80' ? character : character.normalize(WIDE.test(character) ? 'NFKC' : 'NFC')) {
      if (INVISIBLE.test(c) || ACCENTS.test(c)) continue;
      const space = SPACE.test(c);
      if (space) { if (!inSpace) push(' '); }
      else if (c < '\x80') push(c.toLowerCase());
      else for (const l of c.toLowerCase()) {
        if (ACCENTS.test(l)) continue;
        const [letter, ...marks] = l.normalize('NFD');
        push(ACCENTS.test(marks.join('')) ? PLAIN[letter] || letter : l);
      }
      inSpace = space;
    }
    at += character.length;
  }
  from.push(text.length);
  return { low, from };
}

/** What is looked for in a text, as the engine does (workspacer-kernel
 *  search_text.rs): every word, in any order and any case; words in quotes
 *  stay together, "#12" is also "PR 12", and a number is only a whole one. */
export function wordsIn(query) {
  const typed = [...fold(queryOf(query)).low.matchAll(/"([^"]*)"?|(\S+)/g)];
  return [...new Set(typed.map((m) => (m[1] ?? m[2]).replace(/^#(?=\d)/, '')).filter((w) => w.trim()))];
}
/** Where `word` is in the folded `low` from `from` on, or -1. */
function find(low, word, from = 0) {
  const digit = (c) => c >= '0' && c <= '9';
  if (!word) return -1;
  for (let i = low.indexOf(word, from); i >= 0; i = low.indexOf(word, i + 1)) {
    const end = i + word.length;
    if (!(digit(word[0]) && digit(low[i - 1] || '')) && !(digit(word.at(-1)) && digit(low[end] || ''))) return i;
  }
  return -1;
}
/** How many of `words` are in `text`. */
export function countWords(text, words) {
  const { low } = fold(text);
  return words.filter((w) => find(low, w) >= 0).length;
}
export const saysAll = (text, words) => words.length > 0 && countWords(text, words) === words.length;

/** Where any of `words` is in `text`, in order, as [from, to]. */
export function placesOf(text, words) {
  const { low, from } = fold(text), places = [];
  // One character can be several in `low` ("ß").
  const after = (end) => { const last = from[end - 1]; while (from[end] === last) end++; return from[end]; };
  for (const w of words) for (let i = find(low, w); i >= 0; i = find(low, w, i + w.length)) places.push([from[i], after(i + w.length)]);
  places.sort((a, b) => a[0] - b[0] || b[1] - a[1]);
  const joined = [];
  for (const [a, b] of places) {
    const last = joined.at(-1);
    if (last && a < last[1]) last[1] = Math.max(last[1], b); else joined.push([a, b]);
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
