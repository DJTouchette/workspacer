// The two lines a chat draws between its messages: where a new day starts, and
// where what you have not seen starts. Native draws them by the same rules
// (conversation/chat_lines.rs); both are held to
// apps/native/tests/fixtures/chat-lines.json, so change them together.

const DAY_MS = 86400000;
/** The local day a time falls on, as a number that counts days; NaN for none.
 *  Not a division of the time: a day may be 23 or 25 hours long. */
export function dayOf(at) {
  if (!at) return NaN;
  const d = new Date(at);
  return Date.UTC(d.getFullYear(), d.getMonth(), d.getDate()) / DAY_MS;
}
const words = (options) => new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', ...options });
const WEEKDAY = words({ weekday: 'long' });
const DATE = words({ weekday: 'short', month: 'short', day: 'numeric' });
const DATE_YEAR = words({ weekday: 'short', month: 'short', day: 'numeric', year: 'numeric' });
/** "Today", "Yesterday", "Monday" for the rest of the last week, then "Mon,
 *  Oct 14", with the year once it differs (native timing.rs `day_name`). */
export function dayName(day, today) {
  const ago = today - day, date = new Date(day * DAY_MS);
  if (ago === 0) return 'Today';
  if (ago === 1) return 'Yesterday';
  if (ago > 1 && ago < 7) return WEEKDAY.format(date);
  return (date.getUTCFullYear() === new Date(today * DAY_MS).getUTCFullYear() ? DATE : DATE_YEAR).format(date);
}

/** Where the line for message `ix` goes: over the work that led to it, as far
 *  as that work belongs on this side, and never inside what is drawn as one. */
function place(rows, ix, belongs) {
  let at = ix;
  while (at > 0 && rows[at - 1].kind === 'quiet' && (!rows[at - 1].at || belongs(rows[at - 1].at))) at--;
  while (at < ix && rows[at].joined) at++;
  return at;
}
/** The rows lines go above: Map of index -> { day?, unseen? }. A row is
 *  { kind, at, joined }: `kind` is 'mine', 'message' (a reply in view, a
 *  worker's report) or 'quiet' (calls, notices, remarks folded away), `at` its
 *  own time or 0, `joined` whether it is drawn as one with the row before it.
 *  `before` is what comes first: undefined for nothing, 'unread' for older
 *  messages not read yet, else the day the part before ended on. `unseen` is
 *  Reading's; there it is a count, or 'some' when a message has no time. */
export function chatLines(rows, { before, unseen, today = dayOf(Date.now()) } = {}) {
  const lines = new Map();
  const line = (at) => { if (!lines.has(at)) lines.set(at, {}); return lines.get(at); };
  let latest = typeof before === 'number' ? before : NaN;
  rows.forEach((row, ix) => {
    if (row.kind === 'quiet') return;
    const day = dayOf(row.at);
    // A clock that ran back starts no day again.
    if (Number.isNaN(day) || day <= latest) return;
    // The first day: not when it is today, and not when older messages may be
    // from it too.
    const starts = Number.isNaN(latest) ? before === undefined && day !== today : true;
    latest = day;
    if (starts) line(place(rows, ix, (at) => dayOf(at) === day)).day = day;
  });
  if (unseen) {
    const [from, until] = unseen;
    let first = -1, count = 0, untimed = false;
    rows.forEach((row, ix) => {
      if (row.kind !== 'message') return;
      if (!row.at) untimed = untimed || first >= 0;
      else if (row.at > from && (until === null || row.at <= until)) { if (first < 0) first = ix; count++; }
    });
    if (first >= 0) line(place(rows, first, (at) => at > from)).unseen = untimed ? 'some' : count;
  }
  return lines;
}
/** What a line says: [the day, what is new], '' for what it does not. */
export const lineWords = (l, today = dayOf(Date.now())) =>
  [l.day === undefined ? '' : dayName(l.day, today), !l.unseen ? '' : l.unseen === 'some' ? 'New' : `${l.unseen} new`];
/** Whether the rows held reach back to something seen at `from`: else the
 *  first unseen message may be on an older page. */
export function reaches(rows, from) {
  const first = rows.find((r) => r.at);
  return !!first && first.at <= from;
}

/** What you have seen of the open chat, and where its line stands (native
 *  `Reading`). The line stays where it was put while you read: only a message
 *  that comes after you have reached the end, unwatched, moves it. */
export function reading() {
  let opened = false, seen = 0, from = null, until = null, noticed = false;
  return {
    get opened() { return opened; },
    /** Everything up to here has been looked at (ms). */
    get seen() { return seen; },
    get unseen() { return from === null ? null : [from, until]; },
    /** On screen and read. `hub`: up to when any client had looked at it, null
     *  when none ever has. */
    open(hub, newest, message) {
      opened = true; noticed = true; until = null;
      seen = Math.max(newest, hub || 0);
      from = hub !== null && message > hub ? hub : null;
    },
    /** `watching`: its end is on a screen looked at; `front`: the page is. */
    look(newest, message, watching, front) {
      if (!opened) return;
      if (watching) {
        if (from !== null && until === null) until = newest;
        seen = Math.max(seen, newest);
        noticed = true;
      } else if (message > seen && (from === null || until !== null)) {
        from = seen; until = null; noticed = front;
      }
    },
    /** Back on the page. True when something new came meanwhile, to be shown
     *  its start; a line read to the end of goes, unless it was a glance. */
    back(newest, glance) {
      if (!opened) return false;
      if (from !== null && !noticed) { noticed = true; seen = Math.max(seen, newest); return true; }
      if (until !== null && !glance) from = until = null;
      return false;
    },
    sent(newest) { from = until = null; seen = Math.max(seen, newest); },
    /** A client (this one too) had looked up to `at`. */
    elsewhere(at) {
      if (from !== null && !noticed) from = Math.max(from, at);
      seen = Math.max(seen, at);
    },
  };
}
