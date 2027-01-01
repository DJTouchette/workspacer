// Fleet/supervisor wakes and workers' structured results.
//
// [fleet]/[supervisor] wakes reach a manager's conversation through the
// plain-text message endpoint, so they land as an ordinary user turn and are
// recognized from the text alone. The grammar is pinned by
// contracts/fleet-message-cases.json (main/shared/fleetMessages.ts is the
// writer); this parser is ported verbatim from /m and must stay byte-for-byte
// compatible with it. Rendering follows native's fleet_card.rs.
import { esc, ic, oneLine } from './util.js';

const FLEET_HEADERS = {
  'worker-finished': '[fleet] Worker finished:',
  'worker-escalated': '[fleet] Worker escalated — blocked and did not complete:',
  'catch-up': '[fleet] Catch-up — these workers finished while you were idle and you may have missed the wake:',
  blocked: '[supervisor] An agent is now blocked on a decision:',
  threshold: '[fleet] A threshold you asked to be told about has been crossed:',
  progress: '[fleet] Progress update from a worker — it is STILL RUNNING; this is NOT a completion:',
  report: '[fleet] Reports from agents you started:',
};
const FLEET_ALT_HEADERS = { 'worker-finished': '[fleet] Worker FAILED — did not complete:' };
const FLEET_ENDED_HEADERS = { 'worker-finished': '[fleet] Worker ended without finishing its turn:' };
const FLEET_ENTRY_RE =
  /^(.+?) \(session:([\w-]+), (?:cwd (.+?)|(approval|question))\)(?: — (stopped\/killed))?(?: — (stopped by the user(?:: (?:(?! — ).)+)?|its process ended: (?:(?! — ).)+|interrupted when the app closed))?(?: — has (\d+) child(?:ren)? still running)?(?: — FAILED: ((?:(?! — ).)+))?(?: — crossed: ((?:(?! — ).)+))?(?: — (NEEDS A DECISION))?(?: — (?:last reply: (.*)|reports: (.*)))?$/;

function parseFleetEntry(body) {
  const m = FLEET_ENTRY_RE.exec(body);
  if (!m) return null;
  const [, label, sessionId, cwd, blockedOn, stopped, ended, running, failed, crossed, decision, lastReply, note] = m;
  const e = { label, sessionId };
  if (cwd !== undefined) e.cwd = cwd;
  if (blockedOn) e.blockedOn = blockedOn;
  if (stopped) e.stopped = true;
  if (ended) e.ended = ended;
  if (running) e.running = Number(running);
  if (failed) e.failed = failed;
  if (crossed) e.crossed = crossed;
  if (decision) e.needsDecision = true;
  if (lastReply) e.lastReply = lastReply;
  if (note) e.note = note;
  return e;
}

const FLEET_RESULT_RE = /^Structured result — .+? \(session:([\w-]+)\):\n([\s\S]+)$/;
const FLEET_RESULT_MISSING_RE =
  /^Structured result MISSING — .+? \(session:([\w-]+)\): ([\s\S]+?)\. Read the prose report below\/above instead\.$/;
const FLEET_ESCALATION_RE = /^Worker escalation — .+? \(session:([\w-]+)\):\n([\s\S]+)$/;
const FLEET_ESCALATION_INVALID_RE =
  /^Worker escalation INVALID — .+? \(session:([\w-]+)\): ([\s\S]+?)\. The terminal marker was rejected; treat the prose as an ordinary completion or refusal\.$/;
// Every result block precedes the first full-reply block, and a full reply is
// arbitrary worker prose: stop there so its paragraphs cannot forge a result.
const FLEET_FULL_REPLY_MARK = 'Full final message — ';

function attachFleetResultBlocks(tailLines, entries) {
  const byId = new Map(entries.map((e) => [e.sessionId, e]));
  for (const raw of tailLines.join('\n').split('\n\n')) {
    const block = raw.trim();
    if (block.startsWith(FLEET_FULL_REPLY_MARK)) return;
    const ok = FLEET_RESULT_RE.exec(block);
    if (ok) { const entry = byId.get(ok[1]); if (entry) entry.result = ok[2]; continue; }
    const missing = FLEET_RESULT_MISSING_RE.exec(block);
    if (missing) { const entry = byId.get(missing[1]); if (entry) entry.resultError = missing[2]; continue; }
    const escalation = FLEET_ESCALATION_RE.exec(block);
    if (escalation) { const entry = byId.get(escalation[1]); if (entry) entry.escalation = escalation[2]; continue; }
    const invalidEscalation = FLEET_ESCALATION_INVALID_RE.exec(block);
    if (invalidEscalation) { const entry = byId.get(invalidEscalation[1]); if (entry) entry.escalationError = invalidEscalation[2]; }
  }
}

/** Recognize an injected wake; null unless EVERY bullet parses. */
export function parseFleetMessage(text) {
  const trimmed = String(text || '').trim();
  for (const kind of Object.keys(FLEET_HEADERS)) {
    const header = [FLEET_HEADERS[kind], FLEET_ALT_HEADERS[kind], FLEET_ENDED_HEADERS[kind]].find((h) => h && trimmed.startsWith(h));
    if (!header) continue;
    const rest = trimmed.slice(header.length);
    if (!rest.startsWith('\n')) return null;
    const lines = rest.split('\n').slice(1);
    const entries = [];
    let i = 0;
    for (; i < lines.length; i++) {
      if (!lines[i].startsWith('- ')) break;
      const e = parseFleetEntry(lines[i].slice(2));
      if (!e) return null;
      entries.push(e);
    }
    if (entries.length === 0) return null;
    attachFleetResultBlocks(lines.slice(i), entries);
    return { kind, entries };
  }
  return null;
}

// A message another agent sent, as { session, from, assistant, text }: the hub
// names who wrote it on the line above it, and whether that is the user's
// assistant (Juno, by default). The grammar is workspacer-kernel's
// agent_message.rs, pinned by contracts/agent-message-cases.json.
export function parseAgentMessage(text) {
  const m = /^\s*\[fleet\] session:([\w-]+)(?: \(([^\n]*)\))? says:\r?\n([\s\S]*\S[\s\S]*)$/.exec(String(text || ''));
  if (!m) return null;
  const name = (m[2] || '').replace(/, the user's assistant$/, '');
  return { session: m[1], from: name || 'another agent', assistant: name !== (m[2] || ''), text: m[3] };
}

// ── a worker's structured result (structuredResultFields.ts) ──────────────
// Fields are classified by VALUE SHAPE, not key: a boolean is a badge, a
// number a counter, a SHA-shaped string a commit, path-shaped strings a file
// list, records key/value rows. Empty values say so; no field is dropped.
const RESULT_KNOWN_ORDER = ['merged', 'commit', 'caveats', 'filesChanged', 'checksRun', 'followUps'];
const RESULT_CAVEAT_KEYS = new Set(['caveat', 'caveats']);
const RESULT_SHA_RE = /^[0-9a-f]{7,40}$/i;
const RESULT_COMMIT_KEY_RE = /(^|[^a-z])(commit|sha|revision|rev)s?$/i;
const RESULT_PATH_RE = /^[^\s:]*[/\\][^\s]*$/;
const TEXT_CLAMP = 280, CAVEATS_CLAMP = 700;

function humanizeKey(key) {
  const words = key.replace(/[_-]+/g, ' ').replace(/([a-z0-9])([A-Z])/g, '$1 $2')
    .replace(/([A-Z]+)([A-Z][a-z])/g, '$1 $2').trim();
  return words ? words.toLowerCase() : key;
}
function looksLikeCommit(key, value) {
  if (typeof value !== 'string') return false;
  const v = value.trim();
  if (!v) return false;
  if (RESULT_COMMIT_KEY_RE.test(key)) return v.length <= 64 && !/\s/.test(v);
  return RESULT_SHA_RE.test(v);
}
const isObj = (v) => typeof v === 'object' && v !== null && !Array.isArray(v);
const isScalar = (v) => typeof v === 'string' || typeof v === 'number' || typeof v === 'boolean';
function classify(key, value) {
  if (value === null || value === undefined) return 'empty';
  if (typeof value === 'boolean') return 'boolean';
  if (typeof value === 'number') return Number.isFinite(value) ? 'number' : 'empty';
  if (typeof value === 'string') return !value.trim() ? 'empty' : looksLikeCommit(key, value) ? 'commit' : 'text';
  if (Array.isArray(value)) {
    if (!value.length) return 'empty';
    if (!value.every(isScalar)) return 'list';
    return value.every((v) => typeof v === 'string' && RESULT_PATH_RE.test(v)) ? 'paths' : 'strings';
  }
  if (isObj(value)) return Object.keys(value).length ? 'object' : 'empty';
  return 'empty';
}
function slotFor(key, kind) {
  if (RESULT_CAVEAT_KEYS.has(key.toLowerCase())) return 'caveats';
  return kind === 'boolean' || kind === 'number' || kind === 'commit' ? 'summary' : 'body';
}
const describe = (key, value) => { const kind = classify(key, value); return { key, label: humanizeKey(key), kind, value, slot: slotFor(key, kind) }; };
function orderKeys(keys) {
  const rank = (k) => { const i = RESULT_KNOWN_ORDER.indexOf(k); return i < 0 ? RESULT_KNOWN_ORDER.length : i; };
  return keys.map((k, i) => ({ k, i })).sort((a, b) => rank(a.k) - rank(b.k) || a.i - b.i).map((x) => x.k);
}
/** Never throws: unparseable JSON comes back as a fallback with its reason. */
export function buildResultView(json) {
  const text = String(json ?? '').trim();
  if (!text) return { fields: [], fallback: { text: '', reason: 'the result block was empty' } };
  let parsed;
  try { parsed = JSON.parse(text); } catch {
    return { fields: [], fallback: { text, reason: /\[truncated:/.test(text) ? 'the result was too large for the wake and arrived truncated' : 'the result is not valid JSON' } };
  }
  if (!isObj(parsed)) return { fields: [describe('result', parsed)] };
  return { fields: orderKeys(Object.keys(parsed)).map((k) => describe(k, parsed[k])) };
}
const itemText = (item) => typeof item === 'string' ? item : isScalar(item) ? String(item) :
  item == null ? '—' : (() => { try { return JSON.stringify(item); } catch { return String(item); } })();
const clampText = (t, n) => { t = String(t ?? ''); return t.length > n ? t.slice(0, n).trimEnd() + '…' : t; };
const emptyLabel = (v) => Array.isArray(v) ? 'none' : v == null ? 'not reported' : typeof v === 'string' ? 'empty' : 'none';

function chipHtml(f) {
  if (f.kind === 'boolean') {
    const yes = f.value === true;
    return `<span class="badge ${yes ? 'success' : 'neutral'}">${ic(yes ? 'check' : 'x', 's12')}${esc(f.label)}</span>`;
  }
  if (f.kind === 'number') return `<span class="badge neutral"><b>${esc(Number.isInteger(f.value) ? f.value.toLocaleString('en-US') : String(f.value))}</b> ${esc(f.label)}</span>`;
  const full = String(f.value).trim();
  const short = RESULT_SHA_RE.test(full) && full.length > 12 ? full.slice(0, 8) : full;
  return `<button class="badge neutral mono" data-copy="${esc(full)}">${ic('git-branch', 's12')}${esc(short)}${f.key !== 'commit' ? ' ' + esc(f.label) : ''}</button>`;
}
function bodyFieldHtml(f, openKey, open) {
  let inner;
  if (f.kind === 'empty') inner = `<span class="faint">${esc(emptyLabel(f.value))}</span>`;
  else if (f.kind === 'text') inner = `<span>${esc(clampText(f.value, TEXT_CLAMP))}</span>`;
  else if (f.kind === 'paths') {
    const key = `${openKey}:p:${f.key}`;
    inner = `<button class="disc" data-toggle="${esc(key)}">${ic(open.has(key) ? 'chevron-down' : 'chevron-right', 's12')}<b>${f.value.length}</b> ${esc(f.label)}</button>` +
      (open.has(key) ? `<div class="paths">${f.value.map((p) => `<div class="mono">${esc(p)}</div>`).join('')}</div>` : '');
    return `<div class="rf">${inner}</div>`;
  } else if (f.kind === 'strings' || f.kind === 'list') {
    const key = `${openKey}:l:${f.key}`;
    const long = f.value.length >= 5 && !open.has(key);
    const shown = long ? f.value.slice(0, 3) : f.value;
    inner = `<ul>${shown.map((v) => `<li>${esc(clampText(itemText(v), TEXT_CLAMP))}</li>`).join('')}</ul>` +
      (f.value.length >= 5 ? `<button class="more" data-toggle="${esc(key)}">${long ? `+${f.value.length - 3} more` : 'Show fewer'}</button>` : '');
  } else {
    inner = Object.entries(f.value).map(([k, v]) => `<div class="kv"><span class="muted">${esc(k)}</span><span>${esc(clampText(itemText(v), TEXT_CLAMP))}</span></div>`).join('');
  }
  return `<div class="rf"><div class="overline">${esc(f.label)}</div>${inner}</div>`;
}

/** Native's "Structured result" card. `escalation` renders the worker's
 *  terminal escalation block instead. `openKey` scopes disclosures. */
export function resultCardHtml(json, error, { title = 'Structured result', openKey = '', open = new Set(), escalation = false } = {}) {
  if (!json && !error) return '';
  const view = json ? buildResultView(json) : { fields: [] };
  const summary = view.fields.filter((f) => f.slot === 'summary');
  const caveats = view.fields.filter((f) => f.slot === 'caveats');
  const body = view.fields.filter((f) => f.slot === 'body');
  const key = `${openKey}:${escalation ? 'escalation' : 'result'}`;
  let html = `<div class="result${escalation ? ' escalation' : ''}"><div class="rh">${ic(escalation ? 'triangle-alert' : 'list-checks', 's14')}<b>${esc(title)}</b></div>` +
    `<div class="rsub">Worker-reported · checks and outcomes have no host verification</div>`;
  if (error) html += `<div class="rwarn">${ic('triangle-alert', 's14')}<span>${escalation ? 'Invalid worker escalation' : 'No structured result'} — ${esc(error)}</span></div>`;
  if (view.fallback) {
    html += `<div class="rwarn">${ic('triangle-alert', 's14')}<span>${esc(view.fallback.reason)} — shown as it arrived</span></div>`;
    if (view.fallback.text) html += `<pre class="raw">${esc(view.fallback.text)}</pre>`;
  }
  if (summary.length) html += `<div class="chips">${summary.map(chipHtml).join('')}</div>`;
  for (const f of caveats) {
    html += `<div class="caveats"><div class="overline">${ic('triangle-alert', 's12')}${esc(f.label)}</div><div>${esc(
      f.kind === 'empty' ? (f.value == null ? 'not reported' : 'none reported') : clampText(itemText(f.value), CAVEATS_CLAMP))}</div></div>`;
  }
  if (body.length) html += `<div class="rbody">${body.map((f) => bodyFieldHtml(f, key, open)).join('')}</div>`;
  return html + '</div>';
}

// ── the wake card (native fleet_card.rs) ──────────────────────────────────
const KIND = {
  'worker-finished': { title: ['Fleet · worker finished', 'Fleet · workers finished'], tone: 'success', icon: 'circle-check' },
  'worker-escalated': { title: ['Fleet · worker escalated', 'Fleet · workers escalated'], tone: 'warning', icon: 'triangle-alert' },
  'catch-up': { title: ['Fleet · catch-up', 'Fleet · catch-up'], tone: 'success', icon: 'history' },
  threshold: { title: ['Fleet · threshold crossed', 'Fleet · thresholds crossed'], tone: 'warning', icon: 'triangle-alert' },
  progress: { title: ['Fleet · progress update', 'Fleet · progress updates'], tone: 'accent', icon: 'megaphone' },
  report: { title: ['Fleet · agent report', 'Fleet · agent reports'], tone: 'accent', icon: 'megaphone' },
  blocked: { title: ['Supervisor · decision needed', 'Supervisor · decisions needed'], tone: 'warning', icon: 'triangle-alert' },
};
const FAILED = { title: ['Fleet · worker failed', 'Fleet · workers failed'], tone: 'error', icon: 'circle-x' };
const ENDED = { title: ['Fleet · worker ended', 'Fleet · workers ended'], tone: 'warning', icon: 'triangle-alert' };
const MOMENT = { title: ['Fleet · watched agent', 'Fleet · watched agents'], tone: 'success', icon: 'circle-check' };

/** How a session ended, as a wake or a watch says it. Null when it did not. */
const endingBadge = (words) => {
  if (words.startsWith('stopped by the user')) return ['Stopped by you', 'muted'];
  if (words.startsWith('its process ended')) return ['Process ended', 'error'];
  if (words.startsWith('interrupted')) return ['Interrupted', 'warning'];
  return null;
};

/** The moment a watch was asked for (`notify_when` with `on`), said as the hub
 *  words it. Null when a number was crossed. */
const watchedMoment = (e) => {
  const c = e.crossed || '';
  if (c.startsWith('finished its turn')) return ['Finished', 'success'];
  if (c.startsWith('failed: ')) return ['Failed', 'error'];
  if (c.startsWith('waiting for ')) return ['Waiting', 'warning'];
  if (/^(ended;|gone from the hub;)/.test(c)) return ['Ended', 'muted'];
  return endingBadge(c);
};

export function fleetCardHtml(msg, { openKey = '', open = new Set(), known = () => false } = {}) {
  const allFailed = msg.kind === 'worker-finished' && msg.entries.every((e) => e.failed);
  const moments = msg.kind === 'threshold' ? msg.entries.map(watchedMoment) : [];
  const watched = moments.length > 0 && moments.every(Boolean);
  const allEnded = msg.kind === 'worker-finished' && msg.entries.every((e) => e.ended);
  const saw = (tone) => moments.some((m) => m[1] === tone);
  const meta = allFailed ? FAILED : allEnded ? ENDED : !watched ? KIND[msg.kind]
    : saw('error') ? { ...MOMENT, tone: 'error', icon: 'circle-x' }
      : saw('warning') ? { ...MOMENT, tone: 'warning', icon: 'triangle-alert' }
        : saw('success') ? MOMENT : { ...MOMENT, tone: 'muted' };
  const plural = msg.entries.length > 1;
  const rows = msg.entries.map((e) => {
    const badges = [];
    if (e.stopped) badges.push('<span class="badge error">Stopped</span>');
    if (e.failed) badges.push(`<span class="badge error" title="${esc(e.failed)}">Failed</span>`);
    else if (e.ended) { const [name, tone] = endingBadge(e.ended); badges.push(`<span class="badge ${tone}">${name}</span>`); }
    else if (e.running) badges.push(`<span class="badge">${e.running === 1 ? '1 child' : `${e.running} children`} still running</span>`);
    else if (msg.kind === 'worker-finished' || msg.kind === 'catch-up') badges.push('<span class="badge success">Finished</span>');
    else if (msg.kind === 'report' && !e.stopped && !e.needsDecision && !e.blockedOn) badges.push(e.note ? '<span class="badge">Reported</span>' : '<span class="badge success">Finished</span>');
    const moment = watchedMoment(e);
    if (moment) badges.push(`<span class="badge ${moment[1]}">${moment[0]}</span>`);
    else if (e.crossed) badges.push(`<span class="badge warning">${esc(oneLine(e.crossed, 40))}</span>`);
    if (e.needsDecision) badges.push('<span class="badge warning">Needs a decision</span>');
    if (e.blockedOn) badges.push(`<span class="badge warning">${e.blockedOn === 'approval' ? 'Needs approval' : 'Needs your input'}</span>`);
    const id = e.sessionId.length > 10 ? e.sessionId.slice(0, 8) + '…' : e.sessionId;
    const replyKey = `${openKey}:${e.sessionId}:reply`;
    const detail = [
      e.failed ? `<div class="fr-note t-error">${esc(e.failed)}</div>` : '',
      e.ended ? `<div class="fr-note">${esc(e.ended)}</div>` : '',
      moment ? `<div class="fr-note">${esc(e.crossed)}</div>` : '',
      e.note ? `<div class="fr-note">${esc(e.note)}</div>` : '',
      resultCardHtml(e.result, e.resultError, { openKey: `${openKey}:${e.sessionId}`, open }),
      resultCardHtml(e.escalation, e.escalationError, { title: 'Worker escalation', openKey: `${openKey}:${e.sessionId}`, open, escalation: true }),
      e.lastReply ? `<button class="disc" data-toggle="${esc(replyKey)}">${ic(open.has(replyKey) ? 'chevron-down' : 'chevron-right', 's12')}Last reply</button>` +
        (open.has(replyKey) ? `<div class="fr-note">${esc(e.lastReply)}</div>` : '') : '',
    ].join('');
    return `<div class="fr">
      <div class="fr-a"><span class="fr-nm">${esc(e.label)}</span>${badges.join('')}
        <span class="acts">${known(e.sessionId) ? `<button class="ibtn sm" data-open="${esc(e.sessionId)}" aria-label="Open ${esc(e.label)}">${ic('arrow-right', 's16')}</button>` : ''}
        <button class="ibtn sm" data-mention="${esc(e.sessionId)}" aria-label="Reply about ${esc(e.label)}">${ic('reply', 's16')}</button></span></div>
      <div class="fr-m mono">session:${esc(id)}${e.cwd && e.cwd !== '?' ? ` · ${esc(e.cwd.replace(/[/\\]+$/, '').split(/[/\\]/).pop())}` : ''}</div>
      ${detail}
    </div>`;
  }).join('');
  return `<div class="fleet" style="--tone:var(--wks-${meta.tone})">
    <div class="fh">${ic(meta.icon, `s16 t-${meta.tone}`)}<span class="overline" style="color:var(--wks-${meta.tone})">${esc(meta.title[plural ? 1 : 0])}${plural ? ` · ${msg.entries.length}` : ''}</span></div>
    ${rows}
  </div>`;
}

// ── link updates: news on a pull request or ticket, a ticket decision ────
// Same idea as a wake: the hub (sessions/link_updates.rs) writes plain text,
// recognized by its header. Every line of a comment or review is quoted
// ("  > "), so nothing it says can pass for another part. Pinned by
// contracts/link-update-message-cases.json; mobile.html and m-next/js/fleet.js
// carry the same parser.
const LINK_UPDATE_HEADERS = {
  'pull-request': { comments: '[pull request] New review comments on ', updates: '[pull request] Updates on ' },
  ticket: { updates: '[ticket] Updates on ' },
  'ticket-proposal': { decision: '[ticket proposal] The user decided on ' },
};

/** Recognize a link update; null when malformed. A message cut short still
 *  gives what arrived whole, marked `truncated`. */
export function parseLinkUpdate(text) {
  const trimmed = String(text || '').trim();
  const [source, header] = Object.entries(LINK_UPDATE_HEADERS)
    .flatMap(([k, texts]) => Object.values(texts).map((h) => [k, h]))
    .find(([, h]) => trimmed.startsWith(h)) || [];
  if (!source) return null;
  const lines = trimmed.split('\n').map((l) => l.replace(/\r$/, ''));
  const head = /^(.+) (https?:\/\/\S+?)(?: \((\d+) new\))?:$/.exec(lines[0].slice(header.length));
  if (!head) return null;
  let entries = [];
  let truncated = true, comment = null;
  for (let i = 1; i < lines.length; i++) {
    const line = lines[i];
    if (!line.trim()) continue;
    if (/^\s*…/.test(line)) break;
    // Something that happened, or a discussion.
    const event = /^- (.+) \(event ([a-z-]+)\)$/.exec(line);
    const thread = event || /^- (.+) \(thread .*\)$/.exec(line);
    if (thread) { entries.push({ place: thread[1], event: event ? event[2] : null, comments: [] }); comment = null; continue; }
    const entry = entries[entries.length - 1];
    if (entry && line.startsWith('  >')) {
      let body = line.slice(3).replace(/^ /, '');
      if (comment) { comment.lines.push(body); continue; }
      // An event's text is nobody's comment. A discussion's is the first
      // release's format: the author led the quote.
      const at = entry.event ? -1 : body.indexOf(': ');
      const author = at >= 0 ? body.slice(0, at) : '';
      if (at >= 0) body = body.slice(at + 2);
      comment = { author, lines: [body] };
      entry.comments.push(comment);
      continue;
    }
    const author = /^ {2}([^ ].*):$/.exec(line);
    if (entry && author) { comment = { author: author[1], lines: [] }; entry.comments.push(comment); continue; }
    if (!/^[ -]/.test(line)) { truncated = false; break; }
    // Only a last line may be broken: the text was cut in the middle of it.
    const next = lines.slice(i + 1).find((l) => l.trim());
    if (next && !/^\s*…/.test(next)) return null;
    break;
  }
  entries = entries.map((e) => ({ place: e.place, event: e.event, comments: e.comments.map((c) => ({ author: c.author, body: c.lines.join('\n') })) }));
  const last = entries[entries.length - 1];
  if (truncated && last && last.comments.length && !last.comments[last.comments.length - 1].body) last.comments.pop();
  entries = entries.filter((e) => e.event || e.comments.length);
  const shown = entries.reduce((n, e) => n + (e.event ? 1 : e.comments.length), 0);
  if (!shown) return null;
  return { source, subject: head[1], url: head[2], count: head[3] === undefined ? shown : Number(head[3]), truncated, entries };
}

/** "3 new comments", or "updates" when something else happened too. */
function linkCount(msg) {
  const what = msg.entries.some((e) => e.event) ? 'update' : 'new comment';
  return `${msg.count} ${what}${msg.count === 1 ? '' : 's'}`;
}

/** What of a long comment shows before it is opened. */
function clampComment(body) {
  const short = body.split('\n').slice(0, 6).join('\n').slice(0, 280).trimEnd();
  return short.length < body.trimEnd().length ? short + '…' : body;
}

const LINK_FACE = {
  'pull-request': { title: 'Workspacer · pull request update', open: 'Open pull request', rest: 'The rest are on the pull request.', tone: 'accent', icon: 'git-pull-request' },
  ticket: { title: 'Workspacer · ticket update', open: 'Open ticket', rest: 'The rest is on the ticket.', tone: 'accent', icon: 'ticket' },
  'ticket-proposal': { title: 'Workspacer · your decision on a ticket', open: 'Open ticket', rest: 'The rest is on the ticket.', tone: 'accent', icon: 'ticket' },
};

/** An event's colour. A kind from a newer hub is drawn in the plain one. */
const EVENT_TONE = {
  'ci-failed': 'error', 'changes-requested': 'warning', closed: 'warning',
  approved: 'success', 'ci-recovered': 'success', merged: 'accent',
  'ticket-done': 'success', 'ticket-reopened': 'warning',
  rejected: 'warning', dismissed: 'warning',
};

/** The wake card's shell for a link update: one row per event or discussion. */
export function linkUpdateCardHtml(msg, { openKey = '', open = new Set() } = {}) {
  const face = LINK_FACE[msg.source];
  const rows = msg.entries.map((e, i) => {
    const comments = e.comments.map((c, j) => {
      const key = `${openKey}:link:${i}.${j}`;
      const short = clampComment(c.body), isOpen = open.has(key);
      const by = c.author || (e.event ? '' : 'Comment');
      return `<div class="fr-c">${by ? `<div class="fr-by">${esc(by)}</div>` : ''}
        <div class="fr-note">${c.body.trim() ? esc(isOpen ? c.body : short) : '<span class="faint">No text</span>'}</div>
        ${short !== c.body ? `<button class="disc" data-toggle="${esc(key)}">${ic(isOpen ? 'chevron-down' : 'chevron-right', 's12')}${e.event ? 'Full text' : 'Full comment'}</button>` : ''}</div>`;
    }).join('');
    const tone = e.event && EVENT_TONE[e.event];
    const place = e.event
      ? `<div class="fr-by"${tone ? ` style="color:var(--wks-${tone})"` : ''}>${esc(e.place)}</div>`
      : `<div class="fr-m mono">${esc(e.place)}</div>`;
    return `<div class="fr">${place}${comments}</div>`;
  }).join('');
  return `<div class="fleet" style="--tone:var(--wks-${face.tone})">
    <div class="fh">${ic(face.icon, `s16 t-${face.tone}`)}<span class="overline" style="color:var(--wks-${face.tone})">${esc(face.title)}</span></div>
    <div class="fr"><div class="fr-a"><span class="fr-nm">${esc(msg.subject)}</span><span class="badge ${face.tone}">${linkCount(msg)}</span>
      <span class="acts"><a class="ibtn sm" href="${esc(msg.url)}" target="_blank" rel="noopener noreferrer" aria-label="${esc(`${face.open} ${msg.subject}`)}">${ic('external-link', 's16')}</a></span></div></div>
    ${rows}
    ${msg.truncated ? `<div class="fr"><div class="fr-m">This message was shortened. ${esc(face.rest)}</div></div>` : ''}
  </div>`;
}
