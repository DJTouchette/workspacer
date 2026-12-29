// Opening a chat at a message a search found. The hub names it by its time and
// words, not its place, so earlier pages are read until the message its turn
// began with is held, and the words are looked for in that turn.
import { notice } from '../ui.js';
import { countWords, findText, saysAll, wordsIn } from '../search.js';

// Pages read on the way to a match; past them the chat says it is further back.
const MAX_PAGES = 25;
// A message is told this far apart (ms) by the search and the conversation.
const APART = 2000;
const wordsOf = (t) => (t.command ? `/${t.command.name} ${t.command.args}\n${t.command.output || ''}` : String(t.content || ''));

/** `at` (ms, 0 unknown) and `q`: the match. `reveal(mark)`: draw from that
 *  message on; `elementOf(mark)`: its element; `loadOlder()`: false when there
 *  is no page to ask for; `connected()`: whether its machine is; `again()`: call `update` again. */
export function mountMatch({ at, q, scroll, tx, pin, reveal, elementOf, loadOlder, connected, again }) {
  const words = wordsIn(q), since = Date.now();
  let seeking = words.length > 0, landed = false, pages = 0;
  let timer = 0;
  const stop = () => { seeking = false; clearTimeout(timer); };
  // A read that brings nothing new, or fails, draws nothing.
  const wait = () => { clearTimeout(timer); timer = setTimeout(() => { if (seeking) again(); }, 300); };
  // The reader went somewhere themselves.
  for (const type of ['touchmove', 'wheel']) scroll.addEventListener(type, stop, { passive: true });

  /** The words are often said more than once in a turn: the message the match
   *  is in, by its time. Undefined when it is in none: a tool's words. */
  const messageOf = (turns) => turns.filter((t) => t.timestamp && (Math.abs(t.timestamp - at) <= APART || (t.command && t.timestamp < at && saysAll(t.command.output || '', words))) && saysAll(wordsOf(t), words))
    .sort((a, b) => Math.abs(a.timestamp - at) - Math.abs(b.timestamp - at))[0];
  /** The place under `els` that says it: `{el, y}` on the screen. `asked`: the
   *  element of the message the turn began with; the blocks of a reply carry
   *  its time (`data-said`, transcript.js). Null when it is folded away. */
  function find(els, message, asked) {
    let said = els.filter((el) => el.offsetHeight && countWords(el.textContent, words));
    if (at && message && message.role === 'user') said = said.filter((el) => el === asked);
    else if (at) said = said.filter((el) => el !== asked && (el.dataset.said || '') === (message ? String(message.timestamp) : ''));
    // A message's words can be blocks apart: then the block with the most.
    const most = (list, textOf) => list.reduce((best, it) => (countWords(textOf(it), words) > (best ? countWords(textOf(best), words) : 0) ? it : best), null);
    const el = most(said, (it) => it.textContent);
    if (!el || (!message && !saysAll(el.textContent, words))) return null;
    const nodes = [], walk = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    for (let node = walk.nextNode(); node; node = walk.nextNode()) nodes.push(node);
    const drawn = nodes.map((node) => {
      const word = words.find((w) => findText(node.data, w) >= 0);
      if (!word) return null;
      const range = document.createRange(), i = findText(node.data, word);
      range.setStart(node, Math.min(i, node.data.length)); range.setEnd(node, Math.min(i + word.length, node.data.length));
      return { node, box: range.getBoundingClientRect() };
    }).filter((it) => it && it.box.height);
    const best = most(drawn, (it) => it.node.data);
    if (best) return { el: best.node.parentElement.closest('p, li, pre, td, th, h1, h2, h3, h4, .bub') || el, y: best.box.top };
    // Its words run over several pieces of the page (bold, a link).
    return { el, y: el.getBoundingClientRect().top };
  }
  function land({ el, y }) {
    stop();
    landed = true;
    const box = scroll.getBoundingClientRect();
    scroll.scrollTop += y - box.top - box.height / 3;
    pin.sync();
    el.classList.add('found');
    el.addEventListener('animationend', () => el.classList.remove('found'), { once: true });
  }
  /** The elements of the turn that message `i` began (-1: what is before the
   *  first), drawn if they were not. Null when drawing them ended the search. */
  function turn(marks, i) {
    reveal(marks[i] || { block: 0 });
    if (!seeking) return null;   // drawing it came through here again
    const next = marks[i + 1] && elementOf(marks[i + 1]), out = [];
    for (let el = i < 0 ? tx.firstElementChild : elementOf(marks[i]); el && el !== next; el = el.nextElementSibling) out.push(el);
    return out;
  }
  const giveUp = (why) => { stop(); notice(why, 'warning'); };
  return {
    /** The replies' blocks are to say whose they are, for as long as this chat
     *  is open: a block that changes is drawn again. */
    wanted: seeking,
    get seeking() { return seeking; },
    get landed() { return landed; },
    stop,
    /** The transcript was drawn. `marks`: where each turn begins ({block, at});
     *  `st`: the store's paging state; `turns`: what is held. */
    update(marks, st, turns) {
      if (!seeking || !st.loaded || st.loadingOlder) return;
      // Said after this chat was last read: that read is on its way.
      const times = turns.filter((t) => t.timestamp).map((t) => t.timestamp), oldest = times[0] || 0, newest = times.at(-1) || 0;
      if (at > newest && !(st.at > since)) { wait(); return; }
      // An error from before, or of a connection that is coming back.
      const error = st.at > since && st.error !== 'offline' ? st.error : '';
      const i = at ? marks.findLastIndex((m) => m.at && m.at <= at) : -1;
      const hit = !at && find([...tx.children]);
      if (hit) { land(hit); return; }
      if (i < 0 && st.hasOlder) {
        if (error) { giveUp('Could not read back to that message: ' + error); return; }
        if (!connected() || (st.error && !(st.at > since)) || st.error === 'offline') { wait(); return; }
        if (pages < MAX_PAGES) {
          if (!pages++) notice('Finding the message…');
          if (loadOlder()) return;
        }
      }
      if (i < 0 && (!at || st.hasOlder || !oldest || oldest > at)) {
        giveUp(!marks.length && !oldest ? 'That message is not in the conversation any more.' : 'That message is further back than this page reads.');
        return;
      }
      const els = turn(marks, i);
      if (!els) return;
      const message = messageOf(turns);
      let place = find(els, message, i < 0 ? null : els[0]);
      // A message is told a moment apart by its sender and its transcript.
      if (!place && marks[i + 1] && marks[i + 1].at <= at + 1000) {
        const after = turn(marks, i + 1);
        if (!after) return;
        place = find(after, message, after[0]);
      }
      if (place) { land(place); return; }
      const el = i < 0 ? tx.firstElementChild : elementOf(marks[i]);
      if (el) land({ el, y: el.getBoundingClientRect().top }); else stop();
      notice('Opened at that turn. The words are in work that is folded or cut short here.');
    },
    destroy: stop,
  };
}
