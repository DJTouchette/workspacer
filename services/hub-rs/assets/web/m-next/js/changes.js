// What each turn changed. The engine records it with git (native
// sessions/checkpoints.rs), which only Full control may read, and says it in the
// chat (`file` items, native conversation/changed.rs). Of a turn from before it
// did, it is asked (`sessions.changedFiles`); where that is refused or not
// known, there is the estimate from the tools a turn used (transcript.js).
import { linkFor, can, call } from './bus.js';
import { qualify, isWorking, isBlocked, online, hubOf, linked } from './store.js';

/** Slack for the engine's clock against the transcript's, for a recorded turn
 *  that names no place in the conversation. */
const CLOCK_SKEW_MS = 2000;
/** The second read after a turn ends: the engine records the end once the
 *  session has been quiet for a moment. */
const REREAD_MS = 2000;

/** `sessions.checkpoints`: the finished turns that changed something, oldest
 *  first. `whole`: turns are being recorded, so one without a record changed
 *  nothing and is not estimated either. Null when there is no answer. */
export function parseTurns(reply) {
  if (!reply || !Array.isArray(reply.turns)) return null;
  const turns = reply.turns.filter((t) => t && t.complete === true && t.files > 0 && Number.isFinite(t.turn)).sort((a, b) => a.turn - b.turn);
  return { turns, whole: reply.available === true && reply.enabled !== false && !reply.stalled, root: typeof reply.repo === 'string' ? reply.repo : '' };
}

/** Which recorded turns go under which turn of the transcript: the index just
 *  past its last message -> its records. One goes on the last turn that began
 *  at or before it; one from before everything loaded goes nowhere. */
export function placeTurns(recorded, transcript) {
  const ends = [], placed = new Map();
  let started = Infinity, answered = false;
  transcript.forEach((t, i) => {
    started = Math.min(started, t.timestamp || Infinity, ...(t.toolCalls || []).map((c) => c.startedAt || Infinity));
    if (t.role !== 'user') answered = true;
    if (i + 1 < transcript.length && transcript[i + 1].role !== 'user') return;
    if (answered && started < Infinity) ends.push({ end: i + 1, started });
    started = Infinity; answered = false;
  });
  for (const r of recorded) {
    const at = r.anchorAt || (r.startedAt ? r.startedAt + CLOCK_SKEW_MS : 0);
    const under = ends.filter((e) => e.started <= at).reduce((a, b) => (a && a.started > b.started ? a : b), null);
    if (under) placed.set(under.end, [...(placed.get(under.end) || []), r]);
  }
  return placed;
}

/** One file's part of a turn's patch; '' when the patch was cut before it. */
export function filePatch(files, patch, index) {
  const parts = String(patch || '').split(/^(?=diff --git )/m).filter((p) => p.startsWith('diff --git '));
  const f = files[index];
  const head = `diff --git a/${f.oldPath || f.path} b/${f.path}\n`;
  // Git quotes unusual names: those are found by their place.
  return parts.find((p) => p.startsWith(head)) || (parts.length === files.length ? parts[index] : '');
}

/** Read `sessionId`'s recorded turns while its chat is open: once the
 *  connection says this phone may, and each time a turn ends. `turns` is
 *  null until there is an answer. */
export function followTurns(sessionId, redraw) {
  let ready = false, busy = false, timer = null, seq = 0, over = false;
  const it = {
    turns: null,
    sync(s) {
      const now = !!s && online(s) && linkFor(s).scope.methods.length > 0 && can('sessions.checkpoints', s) && can('sessions.turnDiff', s);
      const working = !!s && (isWorking(s) || isBlocked(s));
      if (now && !ready) read();
      else if (now && busy && !working) { read(); clearTimeout(timer); timer = setTimeout(read, REREAD_MS); }
      ready = now; busy = working;
    },
    stop() { over = true; clearTimeout(timer); },
  };
  async function read() {
    const mine = ++seq;
    let got;
    try { got = parseTurns(await call(qualify(sessionId, 'sessions.checkpoints'), { sessionId })); } catch { return; }
    if (over || mine !== seq) return;
    it.turns = got;
    redraw();
  }
  return it;
}

/** `path` as seen from `folder`, or '' when it is not in it. On Windows git
 *  writes C:/w where the engine writes C:\w. */
export function within(path, folder) {
  const plain = (p) => (/^([a-z]:[\\/]|\\\\)/i.test(p) ? p.replace(/\\/g, '/').replace(/^\w:/, (d) => d.toUpperCase()) : p);
  const base = plain(String(folder || '')).replace(/\/+$/, ''), full = plain(path);
  return base && full.startsWith(base + '/') ? full.slice(base.length + 1) : '';
}

// ── what the chat says changed ────────────────────────────────────────────
/** A file that no tool call names was only different after the turn. */
export const DURING = 'changed during this turn', BY_OTHERS = ', maybe by another agent';
export const noteOf = (f) => (!f.during ? '' : DURING + (f.shared ? BY_OTHERS : ''));
/** Whether any of `files` is one of those, in words. */
export const duringNote = (files) => (files.some((f) => f.during) ? `“${DURING[0].toUpperCase()}${DURING.slice(1)}”: no tool of the agent’s names the file, so a command may have changed it.` : '');
/** What became of it; `strip` shortens a path. */
export const changeWords = (f, strip) => ({ added: 'added', modified: 'modified', deleted: 'deleted', renamed: f.oldPath ? `renamed from ${strip(f.oldPath)}` : 'renamed' }[f.change] || (f.during ? '' : 'changed'));

/** Each file `told` of once, in the order they were last changed (native
 *  `Turn::add`, and claudemon's changed_files.rs, which answers for older
 *  chats). */
export function eachOnce(told) {
  const all = new Map();
  const take = (path) => { const f = all.get(path); all.delete(path); return f; };
  for (const m of told) {
    const f = { path: m.path, oldPath: m.oldPath, change: m.change, during: m.via === 'folder', shared: m.shared };
    const before = take(f.path), old = f.change === 'renamed' && f.oldPath ? take(f.oldPath) : undefined;
    if (f.change === 'renamed') {
      // It came to be here, or had yet another name.
      if (old && old.change === 'added') { f.change = before && before.change !== 'added' ? 'modified' : 'added'; f.oldPath = ''; }
      else if (old && old.change === 'renamed') f.oldPath = old.oldPath;
      if (f.oldPath === f.path) { f.change = 'modified'; f.oldPath = ''; }
    } else if (before) {
      // Its first name is gone too.
      if (before.change === 'renamed') { f.oldPath = before.oldPath; if (f.change !== 'deleted') f.change = 'renamed'; }
      else if (f.change === 'deleted') { /* gone, whatever it was */ }
      else if (before.change === 'deleted') f.change = 'modified';
      // "Added" can be written over what was there.
      else if (before.change === 'added' || !['modified', 'deleted'].includes(f.change)) f.change = before.change;
    }
    for (const was of [before, old]) if (was) {
      // The folder may only show what a tool did to it.
      f.during = f.during && was.during;
    }
    f.shared = f.shared && f.during;
    all.set(f.path, f);
  }
  return [...all.values()];
}
const moreOf = (told) => told.reduce((n, m) => n + (m.more || 0), 0);
export const filesOf = (told) => ({ files: eachOnce(told), more: moreOf(told) });

/** The `file` items of each turn of the transcript, and of what comes before
 *  its first message: [{ told, tells }]. What the folder showed may have landed
 *  behind the next message: it goes by its time. `tells`: an engine that writes
 *  these was at work by then, so a turn without any changed nothing it knows of. */
export function toldFiles(transcript) {
  const turns = [{ sent: 0, told: [], tells: false }];
  let tells = false;
  for (const t of transcript) {
    if (t.role === 'user') turns.push({ sent: t.timestamp || 0, told: [], tells });
    for (const m of t.made || []) {
      if (m.kind !== 'file') continue;
      let to = turns.length - 1;
      if (m.via === 'folder' && m.at) while (to && turns[to].sent > m.at) to--;
      turns[to].told.push(m);
      if (!tells) { tells = true; for (const later of turns.slice(to)) later.tells = true; }
    }
  }
  return turns;
}

/** A `sessions.changedFiles` reply, or null. What a command of the turn before
 *  did may have landed in the one that began at `since`: the engine says which
 *  message it is of. */
export function parseFiles(reply, since = 0) {
  if (!reply || !Array.isArray(reply.files)) return null;
  const text = (v) => (typeof v === 'string' ? v : '');
  return {
    more: Number.isSafeInteger(reply.more) && reply.more > 0 ? reply.more : 0,
    files: reply.files.filter((f) => f && text(f.path) && !(f.via === 'folder' && typeof f.turn === 'number' && f.turn < since)).map((f) => {
      // A tool of the agent's may have changed it before.
      const during = f.via === 'folder' && f.edited !== true;
      return { path: f.path, oldPath: text(f.old_path), change: text(f.change), during, shared: during && f.shared === true };
    }),
  };
}

/** Ask about older turns while a chat is open: one at a time, newest first,
 *  each once. Nothing more is asked over a connection that refused or failed
 *  one, as an older engine does. */
export function askFiles(sessionId, redraw) {
  const told = new Map();   // where the message is that a turn began with -> what it changed
  let space = null, busy = false, refused = '', over = false;
  return {
    /** Undefined while nobody has asked, null where there was no answer. */
    get: (since) => told.get(since),
    /** `turns`: [{ since, before, command }], those in view that nothing is
     *  known of. `command`: a slash command began it, which the engine counts
     *  to the message before.
     *  `at`: the sequence space their numbers count in. */
    async want(s, at, turns) {
      if (at !== space) { told.clear(); space = at; }
      const next = turns.at(-1), on = s && linked(hubOf(s));
      if (!next || busy || refused === on || !online(s) || !linkFor(s).scope.methods.length || !can('sessions.changedFiles', s)) return;
      busy = true;
      let got;
      try { got = parseFiles(await call(qualify(sessionId, 'sessions.changedFiles'), { sessionId, sinceSeq: next.since, ...(next.before && { beforeSeq: next.before }) }), next.command ? 0 : next.since); } catch { refused = on; }
      busy = false;
      if (over) return;
      if (got !== undefined && at === space) told.set(next.since, got);
      redraw();
    },
    stop() { over = true; },
  };
}
