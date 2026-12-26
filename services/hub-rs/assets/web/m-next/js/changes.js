// What each turn changed, as the engine recorded it with git (native
// sessions/checkpoints.rs): every change on disk counts, a shell command's and
// a committed one included. Only Full control may read these; any other
// pairing keeps the estimate from the tools a turn used (transcript.js).
import { bus, can, call } from './bus.js';
import { qualify, isWorking, isBlocked, hubDown } from './store.js';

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
  return { turns, whole: reply.available === true && reply.enabled !== false && !reply.stalled };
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
      const now = bus.connected && bus.scope.methods.length > 0 && can('sessions.checkpoints') && can('sessions.turnDiff') && !!s && !hubDown(s);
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
