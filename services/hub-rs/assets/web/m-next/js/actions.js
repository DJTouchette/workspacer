// Everything the phone asks a session to do. Each call is hub-qualified for a
// federated session and refused locally when that hub's link is down. Results
// come back as a notice; the snapshot that follows is the real confirmation.
import { call, can, linkFor, machineKey, SEND_ANSWER_MS, SPAWN_ANSWER_MS } from './bus.js';
import { notice } from './ui.js';
import {
  sessions, qualify, hubGone, readOnlyLookout, readOnlyLine, turnsOf, recordResolved, seed, changed, providerOf, modelOf, effortOf,
  permissionOf, isPaused, canResume, isLive, hubDown, setArchived, restoreOnSend, noteReaction, cardId,
} from './store.js';
import { errText, plainError, providerName, shortModel } from './util.js';

/** Refuse (and say why) a control the session's hub cannot take: its link
 *  is down, or it is a linked machine's assistant, which is read-only here. */
const offline = (id) => {
  const s = sessions.get(id);
  if (readOnlyLookout(s)) { notice(readOnlyLine(s), 'warning'); return true; }
  if (hubGone(id)) { notice('That hub is offline', 'warning'); return true; }
  return false;
};

/** Binds a decision to the card the person saw: the daemon refuses one that
 *  names a card no longer waiting, so it cannot land on a newer request. */
const bound = (params, card) => (card ? { ...params, requestId: card } : params);

/** The engine's refusals of a decision on a card that is not up any more. */
const SETTLED = /question is no longer open|no longer the one awaiting|not awaiting approval|not asking a question|no parked decision|does not offer that always/i;
const settledNotice = () => notice('Already settled: it was answered elsewhere, or the agent moved on.', 'warning');
function decisionFailed(e, what) {
  const text = plainError(e);
  if (SETTLED.test(text)) settledNotice();
  else if (sendUnknown(e)) notice('No answer from the hub: that may have gone through. Look at the card again before deciding.', 'warning');
  else notice(`${what}: ${text}`, 'error');
}

/** `card`: the id drawn on the card that was tapped (store.js `cardId`).
 *  `always`: the id of the card's "always allow" choice, with "yes".
 *  `reason`: what the agent is told with a "no". */
export async function approve(id, decision, card, { always = '', reason = '', said } = {}) {
  if (offline(id)) return false;
  const params = { sessionId: id, decision };
  if (always) params.alwaysOption = always;
  if (reason) params.reason = reason;
  try {
    await call(qualify(id, 'sessions.approve'), bound(params, card));
    notice(said || (decision === 'no' ? 'Denied' : always ? 'Allowed for this session' : 'Allowed once'), 'success');
    return true;
  } catch (e) { decisionFailed(e, 'Could not answer'); return false; }
}

/** Answer whether `id`'s browser may open the site it asks for; `ask` is the
 *  question on the card that was tapped. For good is said on the computer. */
export async function decideSite(id, ask, allow) {
  if (offline(id)) return false;
  try {
    await call('browser.decideSite', { sessionId: id, id: ask, allow, remember: false });
    notice(allow ? 'Site allowed' : 'Site not allowed', 'success');
    return true;
  } catch (e) { decisionFailed(e, 'Could not answer'); return false; }
}

/** Leave `emoji` on one of the assistant's messages, or take the reaction
 *  there back (`emoji` empty). Starts no turn and answers no card. */
export async function react(id, messageId, emoji) {
  if (offline(id)) return false;
  try {
    await call(qualify(id, 'sessions.react'), { sessionId: id, messageId, emoji: emoji || null });
    noteReaction(id, messageId, emoji);
    return true;
  } catch (e) { notice('Could not react: ' + errText(e), 'error'); return false; }
}

/** answers: each question's answer in words, a picked option by its label.
 *  Said to be text, so a typed "3" is never read as the third option.
 *  `card` as for `approve`. */
export async function answer(id, answers, labels, card) {
  if (offline(id)) return false;
  const s = sessions.get(id);
  const questions = (s && s.pendingQuestions) || [];
  const anchorLen = s ? turnsOf(s).length : 0;
  try {
    await call(qualify(id, 'sessions.answer'), bound({ sessionId: id, answers, answerKinds: answers.map(() => 'text') }, card));
    recordResolved(id, false, labels, questions, anchorLen);
    notice('Answer sent', 'success');
    changed(id);
    return true;
  } catch (e) { decisionFailed(e, 'Could not send the answer'); return false; }
}

/** Decline the question on `card`. It interrupts the agent, so it must be the
 *  question that was read: checked here, and by the engine as it arrives. */
export async function declineQuestion(id, card) {
  if (offline(id)) return false;
  const s = sessions.get(id);
  const questions = (s && s.pendingQuestions) || [];
  if (!questions.length || cardId(s) !== (card || '')) { settledNotice(); return false; }
  const anchorLen = turnsOf(s).length;
  try {
    await call(qualify(id, 'sessions.signal'), bound({ sessionId: id, signal: 'SIGINT' }, card));
    recordResolved(id, true, null, questions, anchorLen);
    notice('Declined');
    changed(id);
    return true;
  } catch (e) { decisionFailed(e, 'Could not decline'); return false; }
}

/** Archive a session, as native does: a live one's agent is ended first, so
 *  nothing keeps running (or spending) out of sight. Resuming it later
 *  starts a fresh agent. One this phone may not end is not hidden.
 *  Restoring starts nothing. Resolves to an error text or ''. */
export async function archiveSession(id, on) {
  const s = sessions.get(id);
  if (on && isLive(s)) {
    if (hubDown(s)) return 'its machine is offline, so its agent cannot be ended';
    if (!can('sessions.signal', s)) return 'its agent is still running, and this device may not end it';
    try { await call(qualify(id, 'sessions.signal'), { sessionId: id, signal: 'SIGTERM' }); }
    catch (e) { if (isLive(sessions.get(id))) return 'its agent could not be ended: ' + errText(e); }
  }
  return setArchived(id, on);
}

export async function interrupt(id) {
  if (offline(id)) return;
  try { await call(qualify(id, 'sessions.signal'), { sessionId: id, signal: 'SIGINT' }); notice('Interrupted'); }
  catch (e) { notice('Could not interrupt: ' + errText(e), 'error'); }
}

/** SIGTERM: ends the process; the session stays and can be resumed. */
export async function endSession(id) {
  if (offline(id)) return;
  try { await call(qualify(id, 'sessions.signal'), { sessionId: id, signal: 'SIGTERM' }); notice('Session ended'); }
  catch (e) { notice('Could not end the session: ' + errText(e), 'error'); }
}

/** Send to a session. A paused one picks up where it left off with the
 *  message: the hub resumes it (`resumePaused`, as native sends), so that
 *  needs no right to start agents. `uuid`: the message's own id (outbox.js);
 *  `fresh`: the person just sent it, so a session that ended may be started
 *  again for it, `onResume` just before: from there on the hub cannot tell
 *  it by its id. Resolves to one of
 *    {ok, to?, duplicate?}  taken; `to`: the session it went to instead, as a
 *                           message to the assistant whose conversation the hub
 *                           started afresh does (`redirected`);
 *    {refused}              why it was not;
 *    {lost}                 it never left this phone;
 *    {unknown, final?, why?}  nobody can say; `final`: nor will the hub ever;
 *                           `why`: what the hub said went wrong. */
export async function send(id, text, { uuid, fresh = false, onResume } = {}) {
  if (readOnlyLookout(sessions.get(id))) return { refused: readOnlyLine(sessions.get(id)) };
  if (hubGone(id)) return { lost: true };
  const before = sessions.get(id), paused = isPaused(before);
  try {
    const sent = await call(qualify(id, 'sessions.sendMessage'), { sessionId: id, text, resumePaused: true, messageUuid: uuid }, SEND_ANSWER_MS);
    const moved = redirectedTo(id, sent);
    broughtBack(moved || id);
    if (paused && !moved) { notice('Picking up where it left off', 'success'); seed(); }
    return { ok: true, to: moved, duplicate: !!(sent && sent.duplicate) };
  } catch (e) {
    if (sendUnknown(e)) {
      const final = /was sent before and may have arrived/i.test(errText(e));
      return { unknown: true, final, why: /resuming the paused session failed/i.test(errText(e)) ? errText(e) : '' };
    }
    if (errText(e) === 'offline') return { lost: true };
    // The hub would not bring it back itself (it stopped some other way):
    // it is resumed from here, as native does, where this phone may. Never the
    // assistant or a manager: the hub decides where their messages go.
    if (fresh && before && !isLive(before) && endedRefusal(e)) {
      const why = before.lookout === true || before.isWakeTarget ? 'This session has ended.' : cannotResume(before);
      if (why) return { refused: why };
      if (onResume) onResume();
      const said = {}, to = await resumeWith(id, text, said);
      if (to === null || said.unknown) return { unknown: true, final: true };
      if (said.refused) return { refused: said.refused };
      return to ? { ok: true, to: to === id ? '' : to } : { refused: 'the session could not be resumed. Check it before trying again.' };
    }
    return { refused: plainError(e) };
  }
}
/** The hub refused a message because its session has ended or is no longer
 *  held (kernel `refusal`); an older hub says the first in words only. */
const endedRefusal = (e) => !!e && (e.code ? e.code === 'ended' || e.code === 'gone' : /has ended and cannot accept/i.test(errText(e)));

/** Why this phone cannot start stopped `s` again itself, in words; '' when
 *  it can (`resumeWith`). */
function cannotResume(s) {
  if (!canResume(s)) return 'This session has ended.';
  if (!can('launch.spawn', s)) return 'This session has ended, and this phone can’t start it again. Resume it on your computer, or pair this phone with Full control.';
  const { scope } = linkFor(s);
  if (scope.name && !scope.fullAccess && fullAccess(accessWire(providerOf(s), permissionOf(s)))) {
    return 'This session had full access, which this phone can’t give it. Resume it on your computer.';
  }
  return '';
}
/** Why a message to `s` would be refused, in words; '' when it may be sent.
 *  Only a session the user ended needs the right to start agents. */
export function cannotSend(s) {
  if (!isLive(s) && !isPaused(s)) return cannotResume(s);
  if (can('sessions.sendMessage', s)) return '';
  return isLive(s) ? 'This phone can only read.'
    : 'This phone can only read. Send a message from your computer to pick up where it left off, or pair this phone with Triage or Full control.';
}

/** Whether a failed send may still have gone through: the connection dropped
 *  after it left (bus.js `sent`), or no answer in time, the phone's wait or
 *  the hub's own ("call timed out; outcome is unknown"). Never "Not sent"
 *  then. */
export function sendUnknown(e) {
  if (e && e.sent) return true;
  const text = errText(e);
  return text === 'timeout' || /outcome is unknown/i.test(text);
}
/** The session a send went to instead of `id`, from its reply; '' if none. */
export function redirectedTo(id, sent) {
  const to = sent && sent.redirected === true && typeof sent.sessionId === 'string' ? sent.sessionId : '';
  return to && to !== id ? to : '';
}
/** The user wrote into `id`'s lineage: one they marked Done comes back
 *  (the hub only brings it back by itself when it needs them). */
function broughtBack(id) {
  restoreOnSend(id).then((err) => { if (err) notice('Could not bring the session back: ' + err, 'error'); });
}

/** Providers that speak Claude Code's permission modes (Antigravity and ACP
 *  agents through the hub, which maps them): native's `claude_permissions`. */
export const claudeModes = (provider) => ['claude', 'antigravity', 'acp'].includes(provider || 'claude');
/** A Codex session's access level (kernel `CodexAccess::read`): a word this
 *  page does not know, from a newer release, is the least one. */
const CODEX_ASKS = ['', 'ask', 'default', 'manual', 'acceptEdits', 'auto', 'plan', 'dontAsk'];
function codexAccess(mode) {
  if (mode === 'yolo' || mode === 'bypassPermissions') return 'yolo';
  if (mode === 'workspace') return mode;
  return CODEX_ASKS.includes(mode || '') ? 'ask' : 'read-only';
}
/** The two levels only Codex has, both less than `ask`. */
export const sandboxed = (mode) => mode === 'read-only' || mode === 'workspace';
/** Native's permission vocabulary on the spawn wire. */
export function accessWire(provider, mode) {
  if (provider === 'codex') return codexAccess(mode);
  const claude = claudeModes(provider);
  if (mode === 'bypassPermissions' || mode === 'yolo' || mode === 'full') return claude ? 'bypassPermissions' : 'yolo';
  if (claude && mode === 'accept-edits') return 'acceptEdits';
  if (claude && (mode === 'acceptEdits' || mode === 'auto' || mode === 'plan')) return mode;
  return claude ? 'default' : 'ask';
}
export const fullAccess = (mode) => mode === 'bypassPermissions' || mode === 'yolo';

/** Resume a stopped session with `text` as its next message: the same
 *  session (same id and conversation) on its provider, folder, model, effort
 *  and access — native kept.rs `resume_with`. Resolves to its id, false when
 *  it was not resumed, null when nobody can say. `said` learns when the
 *  session resumed and `text` did not reach it: `refused` (why) or `unknown`. */
export async function resumeWith(id, text, said = {}) {
  const s = sessions.get(id);
  if (!s || offline(id)) return false;
  const why = cannotResume(s);
  if (why) { notice(why, 'warning'); return false; }
  const provider = providerOf(s);
  const mode = accessWire(provider, permissionOf(s));
  const params = { provider, cwd: s.cwd, transport: 'stream', resumeSessionId: id };
  // The history does not say its access, and the hub keeps what it had.
  if (!s.past) Object.assign(params, { permissionMode: mode, skipPermissions: fullAccess(mode) });
  const model = !s.past && modelOf(s);
  if (model) params.model = model;
  const effort = effortOf(s);
  if (effort) params.effort = effort;
  if (s.label) params.label = s.label;
  if (text) params.message = text;
  try {
    const r = await call(qualify(id, 'launch.spawn'), params, SPAWN_ANSWER_MS);
    if (text && !(r && r.messageQueued) && r && r.sessionId) {
      try { await call(qualify(r.sessionId, 'sessions.sendMessage'), { sessionId: r.sessionId, text }, SEND_ANSWER_MS); }
      catch (e) {
        if (sendUnknown(e)) said.unknown = true; else said.refused = plainError(e);
        notice(sendUnknown(e)
          ? 'Resumed, but no answer to the message in time: check the conversation before sending it again.'
          : 'Resumed, but the message was not sent: ' + errText(e), 'warning');
      }
    }
    if (text) broughtBack(id);
    notice(isPaused(s) ? 'Picking up where it left off' : 'Resumed', 'success');
    await seed();
    return (r && r.sessionId) || id;
  } catch (e) {
    if (sendUnknown(e)) notice('No answer from the hub: the session may have resumed' + (text ? ' with your message' : '') + '. Check before trying again.', 'warning');
    if (sendUnknown(e)) return null;
    notice('Could not resume this session: ' + errText(e), 'error');
    return false;
  }
}

// ── live switches (model / effort / access) ──────────────────────────────
const switchUnsupported = new Set();   // machines without it
export const canSwitch = (s) => !switchUnsupported.has(machineKey(s)) && can('sessions.setModel', s);
function switchFailed(e, id) {
  const m = errText(e);
  if (/no provider|unknown method|not authorized/i.test(m)) switchUnsupported.add(machineKey(sessions.get(id)));
  notice('Not changed: ' + m, 'error');
}
/** The hub kept the change for a stopped session's next start. */
const nextStart = (r) => !!r && r.disposition === 'next-start';
export async function setModel(id, model, identity, contextWindow) {
  if (offline(id)) return;
  const params = { sessionId: id, model };
  if (identity) params.modelIdentity = identity;
  if (contextWindow != null) params.contextWindow = contextWindow;
  try {
    const r = await call(qualify(id, 'sessions.setModel'), params);
    if (r && r.ok === false) { notice(r.error || 'Model change refused', 'error'); return; }
    const queued = r && (r.queued === true || r.disposition === 'queued');
    const label = shortModel((r && (r.model || (r.requestedSelection && r.requestedSelection.model))) || model);
    if (nextStart(r)) { notice(`Resumes with ${label}`, 'success'); return; }
    notice(queued ? `Switches to ${label} when this turn ends` : `Model: ${label}`, 'success');
  } catch (e) { switchFailed(e, id); }
}
export async function setEffort(id, effort) {
  if (offline(id)) return;
  const s = sessions.get(id);
  try {
    const r = providerOf(s) === 'claude'
      ? await call(qualify(id, 'sessions.setEffort'), { sessionId: id, effort })
      : await call(qualify(id, 'sessions.setModel'), { sessionId: id, effort });
    if (r && r.ok === false) { notice(r.error || 'Effort change refused', 'error'); return; }
    notice(nextStart(r) ? `Resumes with ${effortLabel(effort)} effort` : 'Effort: ' + effortLabel(effort), 'success');
  } catch (e) { switchFailed(e, id); }
}
export async function setAccess(id, mode) {
  if (offline(id)) return;
  try {
    const r = await call(qualify(id, 'sessions.setPermissionMode'), { sessionId: id, mode });
    if (r && r.ok === false) { notice(r.error || 'Access change refused', 'error'); return; }
    notice('Access: ' + accessLabel(mode), 'success');
  } catch (e) { switchFailed(e, id); }
}

// The provider a new agent starts with: the hub's setting, or Claude unless
// `rows` (launch.providers) says only Codex is installed. The hub says Claude
// too while nobody set one.
export function startProvider(chosen, rows) {
  if (chosen === 'codex') return chosen;
  const found = (p) => (rows || []).find((r) => r && r.provider === p)?.found;
  return found('claude') === false && found('codex') === true ? 'codex' : 'claude';
}

export const CLAUDE_MODES = [
  { id: 'default', label: 'Ask to approve', detail: 'The agent asks when a tool needs approval.' },
  { id: 'acceptEdits', label: 'Accept edits', detail: 'Allow file edits; other tools may still need approval.' },
  { id: 'auto', label: 'Auto', detail: 'Approve edits and safe commands; ask before irreversible actions.' },
  { id: 'plan', label: 'Plan mode', detail: 'Explore and plan before making changes.' },
  { id: 'bypassPermissions', label: 'Full access', detail: 'Run tools without approval prompts.' },
];
export const MANAGED_MODES = [
  { id: 'ask', label: 'Ask to approve', detail: 'The agent asks when a tool needs approval.' },
  { id: 'yolo', label: 'Full access', detail: 'Run tools without approval prompts.' },
];
export const CODEX_MODES = [
  { id: 'read-only', label: 'Read only', detail: 'Reads files and runs commands that change nothing. Asks before it changes a file or goes online.' },
  { id: 'workspace', label: 'Own folder only', detail: 'Never asks. Can read everything and change files in its own folder and the temp folder. Changes elsewhere, git commits and going online are refused.' },
  ...MANAGED_MODES,
];
/** What a running session can be moved to; an older engine refuses Codex's
 *  two extra levels itself. */
export const modesFor = (provider) => (provider === 'codex' ? CODEX_MODES : claudeModes(provider) ? CLAUDE_MODES : MANAGED_MODES);
/** What a new agent can start with: of the two, those the hub's
 *  `launch.providers` (`rows`) lists on its Codex row. */
export function launchModes(provider, rows) {
  if (provider !== 'codex') return modesFor(provider);
  const listed = (rows || []).find((r) => r && r.provider === 'codex')?.codexAccess;
  return CODEX_MODES.filter((m) => !sandboxed(m.id) || (Array.isArray(listed) && listed.includes(m.id)));
}
export const accessLabel = (mode, provider) =>
  [...CLAUDE_MODES, ...CODEX_MODES].find((m) => m.id === (provider === 'codex' && sandboxed(codexAccess(mode)) ? codexAccess(mode) : mode))?.label || ({ 'accept-edits': 'Accept edits', dontAsk: "Don't ask" })[mode] || 'Ask to approve';
export const effortsFor = (provider) =>
  provider === 'claude' ? ['low', 'medium', 'high', 'xhigh', 'max'] : provider === 'codex' ? ['low', 'medium', 'high', 'xhigh'] : [];
const EFFORT_LABELS = {
  none: 'None', minimal: 'Minimal', low: 'Low', medium: 'Medium', high: 'High',
  xhigh: 'Extra high', max: 'Max', ultra: 'Ultra',
  // Codex Persistent mode: the model keeps working toward the goal
  // (checking, resting, resuming) without another prompt.
  persistent: '∞ Persistent',
};
/** An effort id as people read it ('' for none). */
export const effortLabel = (id) => EFFORT_LABELS[id] || (id ? id.charAt(0).toUpperCase() + id.slice(1) : '');
/** A live managed session's levels from its model's catalog row (Codex's
 *  `persistent` among them), else the fixed ladder. */
export async function liveEffortsFor(s) {
  const provider = providerOf(s);
  const fallback = effortsFor(provider);
  if (provider === 'claude') return fallback;
  try {
    const list = await call(qualify(s.sessionId, 'launch.models'), { provider, cwd: s.cwd });
    const rows = Array.isArray(list) ? list : [];
    const current = (s.settings && s.settings.model) || '';
    const row = rows.find((m) => m && m.id === current) || rows.find((m) => m && m.default);
    if (row && Array.isArray(row.effortLevels) && row.effortLevels.length) return row.effortLevels;
  } catch { /* keep the fixed ladder */ }
  return fallback;
}

/** Pair-aware Claude catalog value (legacy `[1m]` marker ↔ canonical id + window). */
export function claudeModelWire(model, contextWindow) {
  let identity = typeof model === 'string' ? model.trim() : '';
  if (!identity) return null;
  let markerWindow = null;
  while (/(?:\[1m\]|-1m)$/i.test(identity)) { identity = identity.replace(/(?:\[1m\]|-1m)$/i, '').trimEnd(); markerWindow = 1000000; }
  if (!identity || (contextWindow != null && contextWindow <= 0)) return null;
  if (markerWindow != null && contextWindow != null && markerWindow !== contextWindow) return null;
  const window = contextWindow == null ? markerWindow : contextWindow;
  const native1m = /(?:fable|mythos)/i.test(identity);
  return { id: identity, legacy: window === 1000000 && !native1m ? identity + '[1m]' : identity, contextWindow: window };
}

/** A provider's model catalog as [{id, legacy, contextWindow, label}].
 *  `acpAgent`: which custom agent, where the provider is `acp`. */
export async function listModels(provider, cwd, sessionId, acpAgent) {
  const method = (m) => (sessionId ? qualify(sessionId, m) : m);
  if (provider === 'claude') {
    // The list is the account's: a session's own, else the default one.
    const r = await call(method('launch.models'), sessionId ? { sessionId } : {});
    const rows = [
      ...((r && r.aliases) || []).map((a) => ({ value: a.model || a.value, cw: a.contextWindow ?? null, legacy: a.value, label: a.label })),
      ...((r && r.seen) || []).map((value) => ({ value, cw: null })),
    ];
    const seen = new Set(), labels = new Set(), out = [];
    for (const m of rows) {
      let sel = claudeModelWire(m.value, m.cw);
      if (sel && sel.contextWindow == null && m.legacy) {
        const compat = claudeModelWire(m.legacy, null);
        if (compat && compat.id.toLowerCase() === sel.id.toLowerCase()) sel = compat;
      }
      if (!sel) continue;
      const key = sel.id + '\u0000' + sel.contextWindow;
      const label = m.label || shortModel(sel.legacy) || sel.id;
      if (seen.has(key) || labels.has(label)) continue;
      seen.add(key); labels.add(label);
      out.push({ ...sel, label });
    }
    return out;
  }
  const list = await call(method('launch.models'), { provider, cwd, ...(acpAgent && { acpAgent }) });
  return (Array.isArray(list) ? list : []).filter((m) => m && typeof m.id === 'string')
    .map((m) => ({ id: m.id, legacy: m.id, contextWindow: m.contextWindow ?? null, label: m.label || m.id }));
}

// ── handoff: "Continue with…" and "Start fresh from a summary" ────────────
/** The takeover message staged in the successor's composer (native/desktop wording). */
export const successorPrompt = (path) =>
  `You are taking over an in-progress session from another AI coding agent. First read the handoff brief at ${path}, ` +
  "then continue the work from where it left off — don't start over or redo completed steps. Reply with a one-paragraph " +
  'summary of the state and your next step.';
export const BRIEF_METHOD = { agent: 'launch.handoffAgentBrief', summary: 'launch.handoffSummaryBrief', mechanical: 'launch.handoffBrief' };

/** Whether another agent may take `s` over, running or stopped. */
export const canHandOff = (s) => !readOnlyLookout(s) && !s.isWakeTarget && can('launch.spawn', s) && !!s.cwd;
const STARTS = ['claude', 'codex', 'antigravity', 'copilot', 'opencode', 'pi'];
const acpAgentOf = (s) => (s.settings && s.settings.acpAgent) || '';
/** The agent `s` itself runs, as one to start again; null where the hub
 *  cannot, or does not know which custom agent it was. */
export function sameAgent(s) {
  const provider = providerOf(s), acpAgent = acpAgentOf(s);
  if (provider === 'acp' ? !acpAgent : !STARTS.includes(provider)) return null;
  return { key: provider + ':' + acpAgent, provider, acpAgent, name: (provider === 'acp' && s.settings.acpAgentName) || providerName(provider) };
}
/** The agents that can take `s` over, its own left out: those its machine has
 *  (`rows`, its `launch.providers`), Codex first, or Claude after Codex. */
export function otherAgents(s, rows) {
  const own = sameAgent(s), first = providerOf(s) === 'codex' ? 'claude' : 'codex';
  const agent = (provider, acpAgent = '', name = '') => ({ key: provider + ':' + acpAgent, provider, acpAgent, name: name || providerName(provider) });
  const found = (Array.isArray(rows) ? rows : []).filter((r) => r && r.found && (r.provider === 'acp' ? r.acpAgent : STARTS.includes(r.provider)))
    .map((r) => agent(r.provider, r.provider === 'acp' ? r.acpAgent : '', r.provider === 'acp' ? r.name || r.acpAgent : ''));
  const all = (found.length ? found : [agent('claude'), agent('codex')]).filter((a) => !own || a.key !== own.key);
  return all.sort((a, b) => (b.provider === first) - (a.provider === first));
}
export const agentsOf = (s) => call(qualify(s.sessionId, 'launch.providers'), {});

/** Write a brief on the source's hub, then start the successor in the
 *  source's exact folder with no message sent. Resolves {sessionId, prompt}
 *  or null; reports honestly about fallbacks and orphaned briefs. */
export async function handoff(sourceId, { provider, acpAgent, brief, model, contextWindow, effort, mode }) {
  const s = sessions.get(sourceId);
  if (!s || offline(sourceId)) return null;
  let reply;
  try { reply = await call(qualify(sourceId, BRIEF_METHOD[brief]), { sessionId: sourceId }, 180000); }
  catch (e) { notice('Could not prepare the handoff brief: ' + errText(e), 'error'); return null; }
  if (!reply || reply.ok === false || !reply.path) {
    notice('Could not prepare the handoff brief: ' + ((reply && reply.error) || 'the hub wrote no brief'), 'error');
    return null;
  }
  const wire = accessWire(provider, mode);
  const params = { provider, cwd: s.cwd, transport: 'stream', permissionMode: wire, skipPermissions: fullAccess(wire), autoTitle: true, accountFrom: sourceId };
  if (acpAgent) params.acpAgent = acpAgent;
  if (model) params.model = model;
  if (contextWindow != null) params.contextWindow = contextWindow;
  if (effort) params.effort = effort;
  try {
    const r = await call(qualify(sourceId, 'launch.spawn'), params, SPAWN_ANSWER_MS);
    const id = r && r.sessionId;
    if (!id) throw new Error('the hub returned no session');
    const who = brief === 'agent' ? 'The source agent' : brief === 'summary' ? 'The summary model' : 'The hub';
    notice(reply.fallback
      ? `Handoff ready with a fallback brief: ${who} did not write it, so the hub's summary was used.`
      : 'Handoff ready: review the message, then send it.', reply.fallback ? 'warning' : 'success');
    await seed();
    return { sessionId: id, prompt: successorPrompt(reply.path) };
  } catch (e) {
    notice(`The brief was written to ${reply.path}, but the new agent could not start: ${errText(e)}`, 'error');
    return null;
  }
}

// ── background tasks ─────────────────────────────────────────────────────
export async function taskOutput(sessionId, taskId, offset) {
  const params = { sessionId, taskId, maxBytes: 256 * 1024 };
  if (offset != null) params.offset = offset;
  const r = await call(qualify(sessionId, 'sessions.taskOutput'), params);
  if (!r || r.task_id !== taskId) throw new Error('The log belongs to another task');
  return r;
}
export async function stopTask(sessionId, taskId) {
  if (offline(sessionId)) return false;
  try { await call(qualify(sessionId, 'sessions.taskStop'), { sessionId, taskId }); notice('Stop requested'); return true; }
  catch (e) { notice('Could not stop the task: ' + errText(e), 'error'); return false; }
}

// ── attachments ──────────────────────────────────────────────────────────
const UPLOAD_MAX_EDGE = 2048, PASSTHRU_BYTES = 2 * 1024 * 1024;
/** Decode via <img> (Safari decodes HEIC), bound the long edge, re-encode
 *  JPEG; small PNG/JPEG pass through so screenshots keep crisp text. */
export function normalizeImage(file) {
  return new Promise((resolve, reject) => {
    const passthru = (file.type === 'image/png' || file.type === 'image/jpeg') && file.size <= PASSTHRU_BYTES;
    const url = URL.createObjectURL(file);
    const img = new Image();
    img.onload = () => {
      const draw = (edge, type, q) => {
        const k = Math.min(1, edge / Math.max(img.naturalWidth, img.naturalHeight));
        const c = document.createElement('canvas');
        c.width = Math.max(1, Math.round(img.naturalWidth * k));
        c.height = Math.max(1, Math.round(img.naturalHeight * k));
        c.getContext('2d').drawImage(img, 0, 0, c.width, c.height);
        return c.toDataURL(type, q);
      };
      const thumb = draw(88, 'image/jpeg', 0.7);
      if (passthru) {
        const r = new FileReader();
        r.onload = () => { URL.revokeObjectURL(url); resolve({ name: file.name, dataUrl: r.result, thumb }); };
        r.onerror = () => { URL.revokeObjectURL(url); reject(new Error('read failed')); };
        r.readAsDataURL(file);
        return;
      }
      const dataUrl = draw(UPLOAD_MAX_EDGE, 'image/jpeg', 0.85);
      URL.revokeObjectURL(url);
      resolve({ name: ((file.name || 'photo').replace(/\.[^.]*$/, '') || 'photo') + '.jpg', dataUrl, thumb });
    };
    img.onerror = () => { URL.revokeObjectURL(url); reject(new Error("couldn't decode " + (file.name || 'image'))); };
    img.src = url;
  });
}
/** Upload to the machine RUNNING the agent (files.upload federates). */
export async function upload(sessionId, name, dataUrl) {
  const res = await call(qualify(sessionId, 'files.upload'), { name, dataBase64: dataUrl.slice(dataUrl.indexOf(',') + 1) }, 90000);
  if (!res || !res.path) throw new Error('no path returned');
  return res.path;
}
