// Reactions on messages: the assistant's on yours, yours on the assistant's.
// The hub sends the whole list whenever it changed (`sessions.conversation`'s
// `reactions`); a turn shows those that name its message.
import { esc, ic } from './util.js';

/** What a reaction can be, in the picker's order, and how it is said
 *  (crates/workspacer-kernel/src/reactions.rs; a hub test compares the two). */
export const REACTIONS = [
  ['👍', 'Thumbs up'],
  ['❤️', 'Heart'],
  ['😄', 'Smile'],
  ['🎉', 'Party'],
  ['🤔', 'Thinking'],
  ['👎', 'Thumbs down'],
];
const nameOf = (emoji) => (REACTIONS.find(([e]) => e === emoji) || [emoji, emoji])[1];

/** message id -> { user?, agent? }: the emoji each side left there. */
export function byMessage(list) {
  const on = new Map();
  for (const r of (list && list.items) || []) {
    if (!r || !r.message_id || !r.emoji) continue;
    on.set(r.message_id, { ...on.get(r.message_id), [r.by === 'user' ? 'user' : 'agent']: r.emoji });
  }
  return on;
}

/** The assistant's reaction, in the line under your message. */
export const badgeHtml = (emoji, name) =>
  (emoji ? `<span class="reacted" role="img" aria-label="${esc(name)} reacted: ${esc(nameOf(emoji))}">${esc(emoji)}</span>` : '');

/** Your reaction under the assistant's message, and the way to leave, change
 *  or take one back. `able`: this message can be reacted to now. */
export function reactHtml(messageId, mine, { able, picking }) {
  if (!able) return mine ? `<div class="react"><span class="mine" role="img" aria-label="You reacted: ${esc(nameOf(mine))}">${esc(mine)}</span></div>` : '';
  const id = esc(messageId);
  if (picking) {
    return `<div class="react picking" role="group" aria-label="React to this message">` + REACTIONS.map(([emoji, name]) =>
      `<button data-react="${id}" data-emoji="${emoji === mine ? '' : emoji}" aria-pressed="${emoji === mine}" aria-label="${emoji === mine ? `Take back ${name}` : `React: ${name}`}">${emoji}</button>`).join('') +
      `<button data-react-pick="${id}" aria-label="Close">${ic('x', 's14')}</button></div>`;
  }
  return `<div class="react"><button data-react-pick="${id}" class="${mine ? 'mine' : 'add'}" aria-expanded="false" ` +
    `aria-label="${mine ? `You reacted: ${esc(nameOf(mine))}. Change or take back` : 'React'}">${mine ? esc(mine) : ic('smile-plus', 's16')}</button></div>`;
}
