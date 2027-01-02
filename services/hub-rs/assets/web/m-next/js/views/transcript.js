// A conversation as native's transcript draws it: your messages in bubbles, assistant
// prose (markdown, response cards, worker results), a work row per run of
// tool calls (expandable), spawn-agent cards with their live child, the
// files a turn changed, and "Took 1m 12s" under each finished turn.
// In Simplified chat a turn's calls and the short notes between them are one
// line, "Worked for 4 min", that opens to them (native turn_work.rs).
import { esc, ic, mark, spinner, fmtElapsed, when, oneLine, basename, modelName, providerName } from '../util.js';
import { renderMarkdown, assistantBlocks, namedPictures } from '../markdown.js';
import { parseCard, cardHtml } from '../card.js';
import { placeTurns, toldFiles, filesOf, DURING, BY_OTHERS, within } from '../changes.js';
import { parseAgentMessage, parseFleetMessage, fleetCardHtml, parseLinkUpdate, linkUpdateCardHtml, resultCardHtml } from '../fleet.js';
import { lineWords } from '../lines.js';
import { badgeHtml, reactHtml } from '../reactions.js';
import { sessions, childrenOf, runAgentsOf, childStatus, childActive, providerOf, titleOf, status, parentOf, needsYou, modelOf, hubOf } from '../store.js';

const EDIT = new Set(['edit', 'multiedit', 'write', 'notebookedit', 'apply_patch', 'patch', 'create_file', 'str_replace_based_edit_tool']);
const READ = new Set(['read', 'read_file', 'view']);
const SHELL = new Set(['bash', 'shell', 'exec_command', 'run_command', 'terminal', 'local_shell']);
const SEARCH = new Set(['grep', 'glob', 'search', 'find', 'ls']);
const SPAWN = new Set(['agent', 'task']);

const lower = (n) => String(n || '').toLowerCase().replace(/^mcp__[^_]+__/, '');
const isSpawn = (tc) => SPAWN.has(lower(tc.name)) || /spawn_agent$/.test(String(tc.name || ''));
/** The hub's own tool of this name (native reactions.rs `hub_tool`): Codex
 *  leaves the server out, others put it before the name in their own way;
 *  another server's tool is none. */
function hubTool(name) {
  const n = String(name || '');
  const [, server, tool] = /^mcp__(.+?)__(.+)$/.exec(n) || [];
  return tool === undefined ? n.replace(/^(mcp_workspacer_|workspacer[-_])/, '') : server.startsWith('workspacer') ? tool : '';
}
/** The call that left a reaction. One that failed shows as any call does. */
const isReaction = (tc) => tc.status !== 'failed' && hubTool(tc.name) === 'react';
/** The turn's whole answer was a reaction: no words, and no work anyone would
 *  look for. It leaves nothing but the reaction (native turn_work.rs
 *  `only_reacted`). */
function onlyReacted(turns) {
  const quiet = (tc) => isReaction(tc) || (tc.status !== 'failed' && ['ToolSearch', 'lookout_note'].includes(hubTool(tc.name)));
  const calls = turns.flatMap((t) => t.toolCalls || []);
  return calls.some(isReaction) && calls.every((c) => quiet(c) && !c.decision) && turns.every((t) => !t.decision && !String(t.content || '').trim());
}
function firstString(input) {
  if (!input || typeof input !== 'object') return typeof input === 'string' ? input : '';
  for (const v of Object.values(input)) if (typeof v === 'string' && v) return v;
  return '';
}
const firstLine = (code) => String(code ?? '').split('\n').map((l) => l.trim()).find(Boolean) || '';
/** The icon, verb and target a tool row shows (native transcript.rs names). */
export function toolInfo(tc) {
  const n = lower(tc.name), i = tc.input || {};
  const file = basename(i.file_path || i.path || i.filePath || i.notebook_path || '');
  if (EDIT.has(n)) return { icon: 'pencil', verb: n === 'write' || n === 'create_file' ? 'Write' : 'Edit', arg: file || (Array.isArray(i.changes) ? `${i.changes.length} files` : 'patch') };
  if (READ.has(n)) return { icon: 'file', verb: 'Read', arg: file };
  if (SHELL.has(n)) {
    const raw = i.command ?? i.cmd;
    return { icon: 'square-terminal', verb: 'Command', arg: oneLine(Array.isArray(raw) ? raw.join(' ') : String(raw ?? ''), 120) };
  }
  if (SEARCH.has(n)) return { icon: 'search', verb: n === 'glob' ? 'Glob' : 'Search', arg: String(i.pattern ?? i.query ?? '') };
  if (n === 'webfetch' || n === 'web_fetch') return { icon: 'globe', verb: 'Fetch', arg: String(i.url ?? '') };
  if (n === 'websearch' || n === 'web_search') return { icon: 'globe', verb: 'Web search', arg: String(i.query ?? '') };
  // Codex Persistent mode waiting between checks (no tokens spent).
  if (n === 'sleep') return { icon: 'clock', verb: 'Resting', arg: typeof i.durationMs === 'number' ? fmtElapsed(i.durationMs) : '' };
  if (n === 'todowrite' || n === 'update_plan') return { icon: 'list-todo', verb: 'Plan', arg: 'checklist' };
  // Claude Code's Code Mode: one script whose own calls follow as rows of their own.
  if (n === 'repl' || n === 'eval') return { icon: 'square-terminal', verb: 'Script', arg: oneLine(String(i.description || firstLine(i.code)), 120) };
  if (n === 'skill') return { icon: 'sparkles', verb: 'Skill', arg: String(i.skill ?? i.name ?? '') };
  if (/workflow/.test(n)) return { icon: 'gallery-vertical-end', verb: 'Workflow', arg: String(i.name ?? '') };
  if (isSpawn(tc)) return { icon: 'bot', verb: 'Spawn agent', arg: String(i.description ?? i.label ?? i.title ?? '') };
  return { icon: 'settings', verb: String(tc.name || 'Tool').replace(/^mcp__/, '').replace(/__/g, ' · '), arg: oneLine(firstString(i), 80) };
}

// ── edited-file accounting (lib/turnChanges.ts): estimates from tool input ─
function patchLines(diff) {
  let added = 0, removed = 0;
  const lines = String(diff || '').split('\n');
  for (let i = 0; i < lines.length; i++) {
    const l = lines[i];
    if (l.startsWith('***') || l.startsWith('@@')) continue;
    if (l.startsWith('--- ') && lines[i + 1] && lines[i + 1].startsWith('+++ ')) { i++; continue; }
    if (l.startsWith('+')) added++; else if (l.startsWith('-')) removed++;
  }
  return { added, removed };
}
/** A call that went through. One that was refused or failed changed nothing,
 *  and one still running or waiting has not yet. */
const wentThrough = (tc) => !denied(tc.decision) && tc.status !== 'failed' && tc.status !== 'running';
/** The files these calls edited. */
export function editedFiles(calls) {
  const out = new Map();
  // A newline ends the last line; it does not start another.
  const lineCount = (text) => text.replace(/\n$/, '').split('\n').length;
  const bump = (p, a, r) => { if (!p) return; const e = out.get(p) || { added: 0, removed: 0 }; e.added += a; e.removed += r; out.set(p, e); };
  for (const tc of calls) {
    if (!EDIT.has(lower(tc.name)) || !wentThrough(tc)) continue;
    const i = tc.input || {};
    if (Array.isArray(i.changes)) { for (const ch of i.changes) { const c = patchLines(ch && ch.diff); bump(ch && ch.path, c.added, c.removed); } continue; }
    const p = i.file_path ?? i.path ?? i.filePath ?? i.notebook_path;
    if (!p) continue;
    if (typeof i.diff === 'string') { const c = patchLines(i.diff); bump(p, c.added, c.removed); continue; }
    let added = 0, removed = 0;
    const edits = Array.isArray(i.edits) ? i.edits : [{ old_string: i.old_string, new_string: i.new_string }];
    for (const e of edits) {
      if (typeof (e && e.old_string) === 'string' && e.old_string) removed += lineCount(e.old_string);
      if (typeof (e && e.new_string) === 'string' && e.new_string) added += lineCount(e.new_string);
    }
    if (typeof i.content === 'string' && i.content) added += lineCount(i.content);
    bump(p, added, removed);
  }
  return out;
}
// Other names the engine knows an edit by.
const ALSO_EDIT = new Set(['create', 'replace', 'str_replace', 'write_file', 'edit_file', 'replace_file_content', 'multi_replace_file_content', 'write_to_file', 'filechange']);
/** Whether a call may have changed files, so that its turn is worth a question. */
const mayEdit = (tc) => wentThrough(tc) && (EDIT.has(lower(tc.name)) || ALSO_EDIT.has(lower(tc.name)) || (SHELL.has(lower(tc.name)) && JSON.stringify(tc.input || '').includes('apply_patch')));

/** A sent message without its attachment tags, and the attachments. */
function splitAttachments(content) {
  const files = [];
  const text = String(content || '').replace(/\[(Image|PDF|File):\s*([^\]]+)\]\s*/g, (_, kind, p) => { files.push({ kind, name: basename(p) }); return ''; }).trim();
  return { text, files };
}
/** What you asked, in words: the message, else what it carried. */
export function askText(t) {
  if (t.command) return `/${t.command.name}${t.command.args ? ' ' + t.command.args : ''}`;
  const { text, files } = splitAttachments(t.content);
  return text || files.map((f) => f.name).join(', ');
}

/** The quotes a message opens with, and the rest of it (native
 *  conversation/quotes.rs `split`). */
function splitQuotes(text) {
  const quotes = [];
  let rest = text;
  for (let m; (m = /^(?:>[^\n]*(?:\n|$))+/.exec(rest)) && m[0];) {
    quotes.push(m[0].trimEnd().split('\n').map((l) => l.replace(/^> ?/, '')).join('\n'));
    rest = rest.slice(m[0].length).replace(/^[\r\n]+/, '');
  }
  return { quotes, own: rest };
}
/** Your words as typed, with each closed code fence set apart. Nothing else in
 *  them is read as Markdown (native presentation.rs `sent_parts`). */
function sentParts(text) {
  const parts = [], words = (lines) => { const t = lines.join('\n').replace(/^\n+|\n+$/g, ''); if (t.trim()) parts.push({ text: t }); };
  const lines = text.split('\n');
  let from = 0, open = -1;
  lines.forEach((l, i) => {
    if (!l.trimStart().startsWith('```')) return;
    if (open < 0) open = i;
    else if (/^`+$/.test(l.trim())) {
      words(lines.slice(from, open));
      parts.push({ code: lines.slice(open + 1, i).join('\n').replace(/\n+$/, '') });
      from = i + 1; open = -1;
    }
  });
  if (!from) return [{ text }];
  words(lines.slice(from));
  return parts;
}
/** Your message: a bubble as wide as its words, and a quiet line under it.
 *  `under`: what that line says, as markup. `from`: the agent message it is
 *  (parseAgentMessage), when you did not write it. */
export function sentHtml(content, under = '', pending = false, from = null) {
  const { text, files } = splitAttachments(content);
  const { quotes, own } = splitQuotes(text);
  const chips = files.map((f) => `<span class="att">${ic(f.kind === 'Image' ? 'image' : 'file', 's12')}${esc(f.name)}</span>`);
  const said = own ? sentParts(own).map((p) => (p.code === undefined ? `<div class="tx">${esc(p.text)}</div>` : `<pre class="uc">${esc(p.code)}</pre>`)) : [];
  return `<div class="you${pending ? ' pending' : ''}">${from ? `<div class="from">${from.assistant ? mark('juno', 's12') : ''}From ${esc(from.from)}</div>` : ''}<div class="bub">${chips.length ? `<div class="atts">${chips.join('')}</div>` : ''}` +
    `${quotes.map((q) => `<div class="uq">${esc(q)}</div>`).join('')}${said.join('')}</div>${under ? `<div class="under">${under}</div>` : ''}</div>`;
}
function userHtml(t, badge = '', agent = null) {
  const under = badge + (t.timestamp ? `<span>${esc(when(t.timestamp))}</span>` : '');
  if (t.command) {
    const c = t.command;
    return `<div class="cmd"><div class="you"><div class="bub mono">${ic('square-terminal', 's14 t-accent')}<span>/${esc(c.name)}${c.args ? ' ' + esc(c.args) : ''}</span></div>${under ? `<div class="under">${under}</div>` : ''}</div>` +
      (c.output ? `<div class="cmdout"><span>Command output</span><pre class="${c.outputIsError ? 't-error' : ''}">${esc(String(c.output).slice(0, 2000))}</pre></div>` : '') + '</div>';
  }
  return agent ? sentHtml(agent.text, under, false, agent) : sentHtml(t.content, under);
}

// Markdown is the costly part of a render and a turn's text rarely changes
// once written, so each live update re-parses only what is new.
const mdCache = new Map();
function md(text) {
  let html = mdCache.get(text);
  if (html === undefined) {
    if (mdCache.size >= 800) mdCache.clear();
    html = renderMarkdown(text) + namedPictures(text);
    mdCache.set(text, html);
  }
  return html;
}

/** One block per element, so the view can keep the ones that did not change. */
function assistantHtml(text, ctx) {
  return assistantBlocks(text).map((b) => {
    if (b.kind === 'card') {
      const card = parseCard(b.text);
      return card ? cardHtml(card) : `<div class="prose">${md('```wks-html-card\n' + b.text + '\n```')}</div>`;
    }
    if (b.kind === 'result') return resultCardHtml(b.text, '', { openKey: ctx.key('result'), open: ctx.open });
    return `<div class="prose">${md(b.text)}</div>`;
  });
}

// ── decisions (native conversation/decision.rs) ───────────────────────────
const denied = (d) => !!d && ['denied', 'declined', 'blocked'].includes(d.outcome);
/** A question set or a plan reads as a card of its own; a permission belongs
 *  to the call it let through. */
const isReceipt = (d) => !!d && (d.subject === 'plan' || (d.subject === 'question' && d.questions.length > 0));
function verdict(d) {
  if (d.subject === 'plan') return denied(d) ? 'Kept planning' : 'Plan approved';
  if (d.subject === 'question') return d.questions.length > 1 ? `${d.questions.length} questions answered` : 'Question answered';
  return { allowed_always: 'Allowed this session', allowed: 'Allowed once', answered: 'Answered', declined: 'Declined', blocked: 'Blocked' }[d.outcome] || 'Denied';
}
const decisionChip = (d) => (d ? `<span class="dchip${denied(d) ? ' no' : ''}"${d.rule ? ` title="${esc(d.rule)}"` : ''}>${ic(denied(d) ? 'x' : 'shield-check', 's12')}${esc(verdict(d))}</span>` : '');
const noteHtml = (d) => (d && d.note ? `<div class="dnote"><span class="muted">${d.outcome === 'blocked' ? 'Why' : 'Note'}</span><span>${esc(d.note)}</span></div>` : '');
/** One line: a decision no call in view names, or a denial inside closed work. */
function decisionLine(d, tc) {
  const info = tc && toolInfo(tc);
  const about = info ? info.verb : d.subject === 'elicitation' && d.summary ? `MCP server “${d.summary}”` : d.tool;
  const target = info ? info.arg : d.subject === 'approval' ? oneLine(d.summary, 160) : '';
  return `<div class="dline${denied(d) ? ' no' : ''}"><div class="dl">${ic(denied(d) ? 'x' : 'check', 's14')}<b>${esc(verdict(d))}</b>` +
    `${about ? `<span class="muted">${esc(about)}</span>` : ''}<span class="a mono">${esc(target)}</span>${tc ? '' : `<span class="faint">${esc(when(d.at))}</span>`}</div>${noteHtml(d)}</div>`;
}
/** Every denial in a run of calls: closed work never hides one. */
const denials = (calls) => calls.filter((c) => denied(c.decision)).map((c) => decisionLine(c.decision, c)).join('');
const answerText = (q) => q.answer || (q.secret ? 'Answered, not shown' : 'No answer');
/** Whether the answer picked `option`: all of it, or one of the labels a
 *  multiple choice joins with ", ". */
const chose = (q, option) => !!q.answer && (q.answer === option || (q.multi && `, ${q.answer}, `.includes(`, ${option}, `)));
function receiptHtml(d, tc, key, open) {
  const plan = d.subject === 'plan' && tc && tc.input && typeof tc.input.plan === 'string' ? tc.input.plan.trim() : '';
  const folds = d.subject === 'question' || !!plan;
  const isOpen = folds && open.has(key);
  const lines = plan.split('\n').map((l) => l.trim());
  const title = (lines.find((l) => l.startsWith('#')) || lines.find(Boolean) || '').replace(/^#+\s*/, '');
  const named = d.questions.every((q) => q.header && q.header.length <= 24);
  const option = (label, on) => `<div class="ro${on ? ' on' : ''}">${on ? ic('check', 's12 t-success') : '<i></i>'}<span>${esc(label)}</span></div>`;
  const body = d.subject === 'plan'
    ? (isOpen ? `<div class="prose">${md(plan)}</div>` : title ? `<div class="ra">${esc(title)}</div>` : '')
    : isOpen ? d.questions.map((q) => `<div class="rq"><b>${esc(q.question)}</b>${q.options.map((o) => option(o, chose(q, o))).join('')}` +
        `${q.options.some((o) => chose(q, o)) ? '' : option(answerText(q), !!q.answer)}</div>`).join('')
    : d.questions.map((q) => `<div class="rr${named ? ' named' : ''}"><span class="muted">${esc(q.header || q.question)}</span><span class="${q.answer ? 'ra' : 'muted'}">${esc(answerText(q))}</span></div>`).join('');
  const head = `${ic(denied(d) ? 'x' : 'check', denied(d) ? 's14 muted' : 's14 t-success')}<b>${esc(verdict(d))}</b><span class="faint">${esc(when(d.at))}</span>`;
  const note = noteHtml(d);
  return `<div class="receipt">` + (folds
    ? `<button class="h" data-toggle="${esc(key)}" aria-expanded="${isOpen}">${head}<span class="muted sh">${isOpen ? 'Hide' : 'Show'} ${d.subject === 'plan' ? 'plan' : 'questions'}</span></button>`
    : `<div class="h">${head}</div>`) + (body || note ? `<div class="rb">${body}${note}</div>` : '') + '</div>';
}

function toolRow(tc, key, open) {
  const t = toolInfo(tc);
  const no = denied(tc.decision);
  const state = no ? '' : tc.status === 'running' ? spinner() : tc.status === 'failed' ? ic('circle-x', 's14 t-error') : ic('check', 's12 t-success');
  const k = `${key}:${tc.id || t.verb + t.arg}`;
  const isOpen = open.has(k);
  const detail = isOpen ? `<pre class="tout">${esc(tc.output ? String(tc.output) : JSON.stringify(tc.input ?? {}, null, 2).slice(0, 4000))}</pre>` : '';
  return `<button class="toolrow" data-toggle="${esc(k)}">${ic(t.icon, 's14 t-accent')}<span class="v">${esc(t.verb)}</span>` +
    `<span class="a mono">${esc(t.arg)}</span><span class="r">${decisionChip(tc.decision)}${state}</span></button>${no ? noteHtml(tc.decision) : ''}${detail}`;
}

/** A run of tool calls: one row, "Edited 3 files · 7 tools · 1m 12s ›". */
function workHtml(calls, key, open, edited) {
  const shells = calls.filter((c) => SHELL.has(lower(c.name))).length;
  const reads = calls.filter((c) => READ.has(lower(c.name))).length;
  const refused = calls.filter((c) => denied(c.decision)).length;
  const running = calls.some((c) => c.status === 'running' && !denied(c.decision));
  const failed = calls.some((c) => c.status === 'failed' && !denied(c.decision));
  const head = running ? 'Working' : edited ? `Edited ${edited} file${edited === 1 ? '' : 's'}`
    : shells ? `Ran ${shells} command${shells === 1 ? '' : 's'}` : reads ? `Read ${reads} file${reads === 1 ? '' : 's'}`
    : `Used ${calls.length} tool${calls.length === 1 ? '' : 's'}`;
  const start = Math.min(...calls.map((c) => c.startedAt || Infinity));
  const end = Math.max(...calls.map((c) => c.completedAt || c.startedAt || 0));
  const dur = Number.isFinite(start) && end > start ? ' · ' + fmtElapsed(end - start) : '';
  const isOpen = open.has(key);
  const icon = running ? spinner() : failed ? ic('circle-x', 's14 t-error') : refused === calls.length ? ic('x', 's14 t-error') : ic('circle-check', 's14 t-success');
  const chip = calls.length === 1 && !isOpen && !refused ? decisionChip(calls[0].decision) : '';
  return `<div class="work${isOpen ? ' open' : ''}"><button class="workrow" data-toggle="${esc(key)}" aria-expanded="${isOpen}">${icon}<span class="h">${esc(head)}</span>` +
    `<span class="r">${chip}${calls.length} tool${calls.length === 1 ? '' : 's'}${dur} ${ic(isOpen ? 'chevron-down' : 'chevron-right', 's14')}</span></button>` +
    (isOpen ? `<div class="tools">${calls.map((c) => toolRow(c, key, open)).join('')}</div>` : denials(calls)) + '</div>';
}

/** A passing remark ("Now the tests."), which Simplified chat may fold away. An
 *  answer, a card, an error or a usage limit stays in view wherever it comes
 *  (native turn_work.rs `is_aside`). */
export function isAside(content) {
  const text = String(content || '').trim();
  return new TextEncoder().encode(text).length <= 280 && text.split('\n').length <= 3
    && !text.startsWith('⚠️') && !text.includes('```') && !text.endsWith('?')
    && !/\b(hit|reached) your .*limit|limit reached/i.test(text)
    && assistantBlocks(text).every((b) => b.kind !== 'card' && b.kind !== 'result');
}

// ── Simplified chat (native conversation/turn_work.rs) ────────────────────
/** A silence this long after a reply, with no call running, was not work: the
 *  agent was at rest until something woke it. */
const REST_MS = 10 * 60000;
/** How long a turn worked up to the last thing recorded: { ms, last, running },
 *  or null when nothing says when it began. */
function measure(turns, began) {
  if (!began) return null;
  let ms = 0, last = began, running = true;
  turns.forEach((t, i) => {
    const at = t.timestamp || 0;
    if (at > last) { if (running || at - last <= REST_MS) ms += at - last; last = at; }
    // The first answer may be slow to come: that wait is work too.
    if (!i) running = false;
    for (const tc of t.toolCalls || []) {
      if (tc.completedAt > last) { ms += tc.completedAt - last; last = tc.completedAt; }
      if (tc.status === 'running' && !denied(tc.decision)) running = true;
    }
  });
  return { ms, last, running };
}
export function workedLabel(ms) {
  const s = Math.max(1, Math.floor(ms / 1000)), h = Math.floor(s / 3600), m = Math.floor(s / 60) % 60;
  return 'Worked for ' + (h ? `${h} hr${m ? ` ${m} min` : ''}` : m ? `${m} min` : `${s} sec`);
}
/** The one line a turn's work folds behind. Without a `key` nothing is behind
 *  it (a plain reply), so it is no button and has no arrow. While the turn works the page
 *  counts the time up in place (tickWorked), so the line is not redrawn. */
function workedHtml(time, key, isOpen, working, since) {
  const from = working && time ? (time.running ? time.last : Math.max(time.last, since || 0)) - time.ms : 0;
  const label = from ? `<span class="h" data-worked-from="${from}"></span>` : `<span class="h">${time ? workedLabel(time.ms) : 'Worked'}</span>`;
  if (!key) return `<div class="workline"><div class="plain">${label}${working ? spinner() : ''}</div></div>`;
  return `<div class="workline${isOpen ? ' open' : ''}"><button data-toggle="${esc(key)}" aria-expanded="${isOpen}">` +
    `${label}${working ? spinner() : ic(isOpen ? 'chevron-down' : 'chevron-right', 's14')}</button></div>`;
}
/** Bring the running times under `root` up to now. */
export function tickWorked(root) {
  for (const el of root.querySelectorAll('[data-worked-from]')) {
    const label = workedLabel(Date.now() - Number(el.dataset.workedFrom));
    if (el.textContent !== label) el.textContent = label;
  }
}

/** The session a finished `spawn_agent` call started, from its receipt (native
 *  presentation.rs `spawned_session_id`); '' when it names none. */
export function spawnedId(tc) {
  if (hubTool(tc.name).replace(/^.*[-_]spawn_agent$/, 'spawn_agent') !== 'spawn_agent' || tc.status !== 'complete' || !tc.output) return '';
  const idOf = (v) => (v && typeof v === 'object' && typeof v.sessionId === 'string' && /^[^\s]{1,512}$/.test(v.sessionId) ? v.sessionId : '');
  const parse = (text) => { try { return JSON.parse(text); } catch { return null; } };
  const value = parse(tc.output);
  if (!value) {
    // Cut to what the phone keeps, or under Codex's "Wall time" lines.
    const m = /\\?"sessionId\\?"\s*:\s*\\?"([^"\\\s]{1,512})\\?"/.exec(tc.output);
    return m ? m[1] : '';
  }
  if (value.isError === true) return '';
  const blocks = Array.isArray(value) ? value : Array.isArray(value.content) ? value.content : [];
  return idOf(value) || idOf(value.structuredContent) || blocks.map((b) => idOf(b && b.type === 'text' ? parse(b.text) : null)).find(Boolean) || '';
}
/** What a spawn call started: the provider's own subagent, or a session.
 *  `made`: the chat's own word for it (`madeIn`). */
function spawnedBy(tc, s, made) {
  // The receipt names it. The assistant's sessions have no parent, so nothing
  // else tells which they are.
  const id = spawnedId(tc) || (made && made.id);
  if (id) return { child: null, spawned: sessions.get(id) || null };
  const i = tc.input || {};
  const target = String(i.description ?? i.label ?? i.title ?? '');
  const child = childrenOf(s).find((c) => c.toolUseId && c.toolUseId === tc.id) ||
    childrenOf(s).find((c) => !c.toolUseId && c.description && c.description === target);
  // A workspacer spawn_agent tool starts a whole session under this one.
  const spawned = !child && /spawn_agent$/.test(String(tc.name || ''))
    ? [...sessions.values()].find((x) => parentOf(x) === s.sessionId && (x.label === (i.label || i.title) || x.label === target))
    : null;
  return { child, spawned };
}
/** Whether a spawn's card stays in view when its turn's work is folded: what
 *  it started needs you, or is a session the assistant started for you. */
function spawnShows(tc, s) {
  if (s.lookout === true && spawnedId(tc)) return true;
  const { child, spawned } = spawnedBy(tc, s);
  return child ? childStatus(child).tone === 'warning' : !!spawned && needsYou(spawned);
}
/** The card's row of a provider's own agent, which opens its chat. */
function childRow(s, child, name) {
  const st = childStatus(child);
  return `<button class="childrow" data-child-open="${esc(s.sessionId)}" data-agent="${esc(child.id)}">
      <span class="a">${mark(providerOf(s))}${childActive(child) && st.label === 'Working' ? spinner() : ''}<span>${esc(name)}</span><span class="st t-${st.tone}">${esc(st.label)} ${ic('arrow-right', 's12')}</span></span>
      <span class="b">${esc([child.model && modelName(child.model), child.tokens && `${Math.round(child.tokens / 100) / 10}k tokens`, child.lastToolName && `${child.lastToolName}${child.lastToolSummary ? ' · ' + child.lastToolSummary : ''}`].filter(Boolean).join(' · '))}</span></button>`;
}
/** The run a Workflow call started (native presentation.rs `workflow_run_id`);
 *  '' when its receipt names none. */
export function workflowRun(tc) {
  if (!/workflow/.test(lower(tc.name))) return '';
  const m = /^\s*Run ID:\s*(wf_[\w-]+)/m.exec(tc.output || '') || /"run_?[iI]d"\s*:\s*"([^"\\]+)"/.exec(tc.output || '');
  return m ? m[1] : '';
}
/** The call that shows a run's agents: the last, where it was resumed. */
const runCalls = (turns) => new Map(turns.flatMap((t) => t.toolCalls || []).map((tc) => [workflowRun(tc), tc]));
/** A run's agents that are shown without asking for all. */
const RUN_SHOWS = 6;
/** Workflow: its run's agents, those at work first when there are many; ''
 *  while it has none, or the phone knows of none. */
function runHtml(tc, s, key, open, calls) {
  const run = workflowRun(tc), agents = run && calls.get(run) === tc ? runAgentsOf(s).filter((c) => c.workflowRun === run) : [];
  if (!agents.length) return '';
  const working = agents.filter(childActive), all = open.has(key) || agents.length <= RUN_SHOWS;
  const shown = all ? agents : [...working, ...agents.filter((c) => !childActive(c)).reverse()].slice(0, RUN_SHOWS);
  const badge = working.length ? `<span class="badge busy">${working.length} of ${agents.length} working</span>`
    : `<span class="badge success">${ic('check', 's12')}${agents.length} done</span>`;
  return `<div class="toolcard"><div class="h">${ic('gallery-vertical-end', 's14 t-accent')}<b>Workflow</b><span class="tg">${esc(toolInfo(tc).arg)}</span>${decisionChip(tc.decision)}${badge}</div>` +
    shown.map((c) => childRow(s, c, [c.workflowPhase, c.description].filter(Boolean).join(' · ') || 'Agent')).join('') +
    (agents.length > RUN_SHOWS ? `<button class="btn sm" data-toggle="${esc(key)}" aria-expanded="${all}">${all ? 'Show fewer' : `Show all ${agents.length}`}</button>` : '') + '</div>';
}
/** Spawn agent: the native tool card with its live child row. */
function spawnHtml(tc, s, made) {
  const i = tc.input || {};
  const target = String(i.description ?? i.label ?? i.title ?? '');
  const prompt = String(i.prompt ?? i.message ?? i.task ?? '');
  const { child, spawned } = spawnedBy(tc, s, made);
  const no = denied(tc.decision);
  const badge = no ? decisionChip(tc.decision) : tc.status === 'failed' ? '<span class="badge error">Failed</span>'
    : tc.status === 'running' && !child && !spawned ? `<span class="badge busy">${ic('loader-circle', 's12 spinning')}Starting</span>`
    : `<span class="badge success">${ic('check', 's12')}Dispatched</span>`;
  let row = '';
  if (child) {
    row = childRow(s, child, child.description || target || 'Subagent');
  } else if (spawned) {
    const st = status(spawned);
    row = `<button class="childrow" data-open="${esc(spawned.sessionId)}"><span class="a">${mark(providerOf(spawned))}<span>${esc(titleOf(spawned))}</span><span class="st t-${st.tone}">${esc(st.label)} ${ic('arrow-right', 's12')}</span></span></button>`;
  } else if (made) {
    row = `<button class="childrow" ${openAttrs(made, s)}><span class="a">${mark(made.provider)}<span>${esc(made.label || target || 'Agent')}</span><span class="st muted">Open ${ic('arrow-right', 's12')}</span></span></button>`;
  }
  const title = `${ic('bot', 's14 t-accent')}<b>Spawn agent</b><span class="tg">${esc(target)}</span>${no ? '' : decisionChip(tc.decision)}${badge}`;
  return `<div class="toolcard"><div class="h">${title}</div>` +
    (prompt ? `<div class="quote">${esc(prompt.length > 280 ? prompt.slice(0, 280).trimEnd() + '…' : prompt)}</div>` : '') + (no ? noteHtml(tc.decision) : '') + row + '</div>';
}

/** The board a finished `publish_board` call made (native
 *  conversation/boards.rs), or null. */
export function boardOf(tc) {
  if (!/(^|[-_])publish_board$/.test(hubTool(tc.name)) || tc.status !== 'complete') return null;
  let out = String(tc.output || '');
  if (out.startsWith('Wall time:') && out.includes('\nOutput:\n')) out = out.slice(out.indexOf('\nOutput:\n') + 9);
  const texts = [out];
  try {
    const v = JSON.parse(out);
    for (const b of Array.isArray(v) ? v : (v && Array.isArray(v.content) && v.content) || []) if (b && typeof b.text === 'string') texts.push(b.text);
  } catch { /* the reply as it is */ }
  for (const text of texts) {
    const lines = text.split('\n'), line = (key) => ((lines.find((l) => l.startsWith(key)) || '').slice(key.length)).trim();
    if (!lines[0].startsWith('published') || !/^[0-9a-f]{32}$/i.test(line('id: '))) continue;
    const version = Number((/^published version (\d+)/.exec(lines[0]) || [])[1]) || 1;
    const summary = tc.input && typeof tc.input.summary === 'string' ? tc.input.summary.trim() : '';
    return { id: line('id: ').toLowerCase(), title: line('title: ').slice(0, 180) || 'Board', summary: summary.slice(0, 400), version };
  }
  return null;
}
/** Its page is served to the computer alone, so the phone says where it is. */
const boardHtml = (b) => `<div class="toolcard board"><div class="h">${ic('gallery-vertical-end', 's14 t-accent')}<b class="bt">${esc(b.title)}</b><span class="badge neutral">${b.version > 1 ? `Board · version ${b.version}` : 'Board'}</span></div>` +
  `${b.summary ? `<div class="bs">${esc(b.summary)}</div>` : ''}<div class="muted small">Open it on your computer.</div></div>`;

// ── what the chat itself says was made (store.js `madeOf`) ────────────────
/** A session in no list is looked for in the history of the machine this chat
 *  is on. */
const openAttrs = (m, s) => `data-open="${esc(m.id)}"${!sessions.has(m.id) && hubOf(s) ? ` data-on="${esc(hubOf(s))}"` : ''}`;
/** Whether it has a card. What was only mentioned, or done in a way of a later
 *  version, has none. */
const hasCard = (m) => m.kind === 'board' || m.kind === 'agent' || (m.kind === 'pull_request' ? ['created', 'attached'].includes(m.action) : m.kind === 'ticket' && m.action === 'attached');
/** Each thing made shows once: on the call that made it while that is in view
 *  (`at`: call -> the item; null for a board an earlier call shows), else beside
 *  the turn it came after (`beside`). */
function madeIn(turns) {
  const at = new Map(), taken = new Set();
  const made = turns.flatMap((t) => t.made || []).filter((m) => m.kind === 'board' || m.kind === 'agent');
  if (made.length) for (const t of turns) for (const tc of t.toolCalls || []) {
    const spawn = isSpawn(tc), board = spawn ? null : boardOf(tc);
    // A question's or a plan's receipt is drawn in place of its call.
    if ((!spawn && !board) || isReceipt(tc.decision)) continue;
    const id = spawn ? spawnedId(tc) : board.id, all = made.filter((m) => m.kind === (spawn ? 'agent' : 'board'));
    const m = all.find((x) => x.call && x.call === tc.id)
      || all.find((x) => (spawn ? x.id === id : x.id.replace(/-/g, '').toLowerCase() === id && x.revision === board.version))
      // The hub names no call, and its word can come before the receipt.
      || (spawn && !id && /spawn_agent$/.test(String(tc.name)) && tc.status !== 'failed' && !denied(tc.decision)
        && all.find((x) => !taken.has(x) && !x.call && x.label && x.label === (tc.input || {}).label));
    if (!m) continue;
    at.set(tc, board && taken.has(m) ? null : m);
    taken.add(m);
  }
  return { at, beside: (t) => (t.made || []).filter((m) => hasCard(m) && !taken.has(m)) };
}
function madeHtml(m, s) {
  if (m.kind === 'board') return boardHtml({ title: m.title || 'Board', summary: m.summary, version: m.revision });
  const card = (icon, title, right, under, end, open) => `<${open || 'div'} class="toolcard made"><span class="h">${icon}<b class="bt">${esc(title)}</b>${right}</span>` +
    `<span class="mu"><span>${esc(under)}</span>${end}</span></${(open || 'div').split(' ')[0]}>`;
  if (m.kind === 'agent') {
    const known = sessions.get(m.id), st = known ? status(known) : { label: 'Open', tone: 'muted' }, provider = known ? providerOf(known) : m.provider;
    return card(mark(provider, 's14'), known ? titleOf(known) : m.label || 'Agent', `<span class="st t-${st.tone}">${esc(st.label)}</span>`,
      provider ? `Agent · ${providerName(provider)}` : 'Agent', ic('arrow-right', 's14'), `button ${openAttrs(m, s)}`);
  }
  const url = m.url, pr = m.kind === 'pull_request', name = !pr ? m.ticket : m.repo && m.number ? `${m.repo} #${m.number}` : m.id;
  return card(ic(pr ? 'git-pull-request' : 'ticket', 's14 t-accent'), m.title || name, `<span class="badge neutral">${m.action === 'created' ? 'Created' : 'Attached'}</span>`,
    m.title ? name : pr ? 'Pull request' : 'Ticket', url ? ic('external-link', 's14') : '', url && `a href="${esc(url)}" target="_blank" rel="noopener noreferrer"`);
}
/** An error that says what it is; one that does not reads as its text. */
const errorHtml = (e) => `<div class="toolcard errcard"><div class="h">${ic('circle-x', 's14 t-error')}<b>${e.scope === 'turn' ? 'Turn failed' : e.scope === 'session' ? 'Session error' : 'Error'}</b></div><div class="bs">${esc(e.message)}</div></div>`;

/** The card of the files a turn changed. `lines`: {added, removed}, when they
 *  are known; `files`: those there is something to say of, without the
 *  `more` that the chat only counts. */
function filesHtml({ attrs, count, more = 0, lines, files, cwd }) {
  const strip = (p) => within(p, cwd) || basename(p);
  const names = files.slice(0, 3).map((f) => (f.change === 'renamed' && f.oldPath ? `${strip(f.oldPath)} → ${strip(f.path)}` : strip(f.path))).join(' · ') + (files.length && count > Math.min(3, files.length) ? ` · +${count - Math.min(3, files.length)}` : '');
  const during = files.filter((f) => f.during);
  const who = more ? 'Some of them' : during.length === 1 ? basename(during[0].path) : during.length < count ? `${during.length} of them` : 'All';
  return `<button class="files" ${attrs}><span class="a">${count} file${count === 1 ? '' : 's'} changed` +
    `<span class="r">${lines ? `<span class="t-success">+${lines.added}</span><span class="t-error">−${lines.removed}</span>` : ''}<span class="muted cl">${ic('arrow-right', 's12')}Changes</span></span></span>` +
    `${names ? `<span class="names muted">${esc(names)}</span>` : ''}${during.length ? `<span class="during muted">${esc(`${who} ${DURING}${during.some((f) => f.shared) ? BY_OTHERS : ''}`)}</span>` : ''}</button>`;
}

function traceHtml(r) {
  if (r.declined) return `<div class="trace no">${ic('circle-x', 's14')}<span>You declined to answer — the turn was cancelled.</span></div>`;
  return `<div class="trace">${ic('circle-check', 's14 t-success')}<div>${r.questions.map((q, i) =>
    `<div class="q">${esc(q.question)}</div><div class="a">↳ ${esc((r.answers && r.answers[i]) || '—')}</div>`).join('')}</div></div>`;
}

/** The message a provider switch sends its new agent (kernel TAKEOVER_LEAD). */
const TAKEOVER_LEAD = 'You are taking over an in-progress session from another AI coding agent.';
const isTakeover = (t) => String(t.content || '').startsWith(TAKEOVER_LEAD);
/** The line between a session and the one that carries it on in another
 *  provider: what it switched to. */
export function switchHtml(s) {
  const model = modelName(modelOf(s));
  return `<div class="divider" role="separator"><span>${ic('replace', 's12')}Switched to ${esc(providerName(providerOf(s)))}${model ? ' · ' + esc(model) : ''}</span></div>`;
}

/** The turns as the day and unseen lines see them (lines.js): what each is,
 *  when it was said, and whether it is drawn as one with the turn before it.
 *  Native's `read_places`, by the same folds foldTurn makes below. */
export function chatRows(turns, { simple, working, waiting, switched } = {}) {
  const rows = [], made = madeIn(turns);
  for (let start = 0; start <= turns.length;) {
    let end = start;
    while (end < turns.length && turns[end].role !== 'user') end++;
    const group = turns.slice(start, end), quiet = simple && onlyReacted(group);
    const live = end === turns.length && !!(working || waiting);
    const said = (t) => !t.decision && !t.notice && !!String(t.content || '').trim();
    const calls = (t) => (t.toolCalls || []).filter((c) => !(simple && (quiet || isReaction(c))));
    const folds = (t) => calls(t).some((c) => !isReceipt(c.decision) && !boardOf(c));
    const lastWork = simple ? group.findLastIndex(folds) : -1, reply = group.findLastIndex(said);
    let folded = false, run = false;
    group.forEach((t, i) => {
      const aside = said(t) && i <= lastWork && !t.error && isAside(t.content) && (live || i !== reply);
      const shows = said(t) && !aside;
      // The first thing folded carries the turn's line.
      const inFold = i <= lastWork && (aside || folds(t)), work = !said(t) && !t.decision && !t.notice && folds(t);
      rows.push({
        kind: shows ? 'message' : 'quiet', at: t.begunAt || t.timestamp || 0,
        joined: quiet || (simple ? !shows && inFold && folded : work && run),
      });
      folded = folded || inFold;
      run = folds(t) && !made.beside(t).length;
    });
    if (end < turns.length) {
      const t = turns[end], hidden = switched && isTakeover(t);
      const told = !t.command && (parseFleetMessage(t.content) || parseLinkUpdate(t.content) || parseAgentMessage(t.content));
      rows.push({ kind: hidden ? 'quiet' : told ? 'message' : 'mine', at: t.timestamp || 0, joined: !!hidden });
    }
    start = end + 1;
  }
  return rows;
}
/** The line over a turn: a day, what is unseen, or both in one. */
function chatLineHtml(line, today) {
  const [day, unseen] = lineWords(line, today).map(esc);
  return `<div class="chatline${unseen ? ' new' : ''}" role="separator"><span>${day}${day && unseen ? ' · ' : ''}${unseen ? `<b>${unseen}</b>` : ''}</span></div>`;
}
/** Whether a block is the unseen line. */
export const isNewLine = (html) => html.startsWith('<div class="chatline new"');

/** Render turns as one string. See transcriptBlocks. */
export function transcriptHtml(turns, ctx) {
  return transcriptBlocks(turns, ctx).join('');
}

/** Render turns as a list of blocks, each one element's markup, in order.
 *  `ctx`: { s, open:Set, resolved:[], pending:[], editedByKey:Map, readOnly,
 *  working, waiting, simple, partial, since, asks? }. In Simplified chat
 *  (`simple`) `waiting` says the last turn waits on an answer, `partial` that
 *  earlier turns are not loaded, and `since` when the session was seen to
 *  start working, if it was. `asks` is filled with what you said, not the
 *  wakes and updates the hub delivers as your turns: { block (its index),
 *  text, answer (the last thing said to it) }. `reactions` is what each message
 *  carries (reactions.js `byMessage`), `canReact` whether the reader may react
 *  to the agent's, and `picking` the message whose picker is open. `recorded`
 *  is what the engine recorded of each turn's changes (changes.js), or null;
 *  `older` what it answered of turns the chat does not say (`askFiles`), and
 *  `unknown` is filled with those to ask about: { since, before, command, block }.
 *  `switched`: the session carries on another in a new provider. `lines` are
 *  the lines over the turns (lines.js `chatLines` of `chatRows`), `today` the
 *  day they are named from. */
export function transcriptBlocks(turns, ctx) {
  const { s, open, simple } = ctx;
  const reactions = (id) => (id && ctx.reactions && ctx.reactions.get(id)) || {};
  if (!turns.length) return [];
  const out = [];
  // `work` is the run of calls so far.
  let work = [], groupCalls = [], group = 0, seq = 0, groupStart = 0, groupEnd = 0, sawAssistant = false;
  // Simplified chat: the turn's blocks that may fold, by their place in `out`,
  // and what each still shows folded.
  let folds = [], first = 0, top = 0, reply = -1, quiet = false;
  /** Whether the turn that begins at `at` only reacted. */
  const isQuiet = (at) => {
    if (!simple) return false;
    const next = turns.findIndex((t, i) => i >= at && t.role === 'user');
    return onlyReacted(turns.slice(at, next < 0 ? turns.length : next));
  };
  const recorded = ctx.recorded ? placeTurns(ctx.recorded.turns, turns) : new Map();
  const made = madeIn(turns), runs = runCalls(turns), anchors = new Map();
  // What the chat says each turn changed, by `group`; `carried` is of the part
  // before, when a message was sent into a turn that is recorded as one.
  const byTurn = toldFiles(turns);
  let carried = [];
  // This page's own trace of an answer stands in only until the conversation
  // carries it: same questions, answered at that place or after.
  const asked = [];
  turns.forEach((t, i) => {
    for (const d of [t.decision, ...(t.toolCalls || []).map((c) => c.decision)]) {
      if (d && d.questions.length) asked.push({ i, sig: d.questions.map((q) => q.question).join('\u0000') });
    }
  });
  for (const r of ctx.resolved || []) {
    const kept = r.declined ? -1 : asked.findIndex((a) => a.sig === r.sig && a.i >= r.anchorLen - 3);
    if (kept >= 0) { asked.splice(kept, 1); continue; }
    const a = Math.max(0, Math.min(r.anchorLen, turns.length));
    if (!anchors.has(a)) anchors.set(a, []);
    anchors.get(a).push(r);
  }
  const flushWork = () => {
    if (!work.length) return;
    const key = `${s.sessionId}:w:${work[0].id || group + '.' + seq}`;
    seq++;
    folds.push({ at: out.length, shows: denials(work) });
    const { told, tells } = byTurn[group], ids = new Set(work.map((c) => c.id));
    out.push(workHtml(work, key, open, tells ? new Set(told.filter((m) => m.call && ids.has(m.call)).map((m) => m.path)).size : editedFiles(work).size));
    work = [];
  };
  /** Put the turn's work behind one line; a plain reply gets the line alone. */
  const foldTurn = (end, last) => {
    const lastWork = folds.findLast((f) => !f.note);
    if (!lastWork) {
      // It has only its time to tell, so no line without one.
      const said = turns.slice(first, end);
      if (reply < 0 || !groupStart || !((last && ctx.working) || said.some((t) => t.timestamp))) return false;
      out.splice(top, 0, workedHtml(measure(said, groupStart), '', false, last && !!ctx.working, ctx.since));
      return true;
    }
    const live = last && !!(ctx.working || ctx.waiting);
    // Work after it does not make an ended turn's last words a remark on the way.
    const gone = folds.filter((f) => !f.note || (f.at < lastWork.at && (live || f.i !== reply)));
    // An earlier page may put another call first: any of them names the turn.
    const keys = groupCalls.map((c, i) => `${s.sessionId}:t:${c.id || group + '.' + i}`);
    const opened = keys.find((k) => open.has(k));
    const span = turns.slice(first, end);
    const began = groupStart || (first === 0 && !ctx.partial ? (span.find((t) => t.timestamp) || {}).timestamp : 0);
    const line = workedHtml(measure(span, began), opened || keys[0], !!opened, last && !!ctx.working, ctx.since);
    if (!opened) for (const f of gone) out.fill(f.shows || '', f.at, f.at + (f.count || 1));
    out.splice(gone[0].at, 0, line);
    for (let i = out.length - 1; i > gone[0].at; i--) if (!out[i]) out.splice(i, 1);
    return true;
  };
  /** The card of what the turn changed: one, from the best there is. What was
   *  recorded, what the chat says, what is answered when asked, an estimate. */
  const putFiles = (end, last) => {
    const span = turns.slice(first, end);
    // Of a turn that none of is held, or only its files.
    if (!end || (ctx.partial && span.length && span.every((t) => t.holder))) return;
    const { told, tells } = byTurn[group], all = [...carried, ...told], records = recorded.get(end) || [];
    const over = span.reduce((at, t) => Math.max(at, t.timestamp || 0), 0);
    const next = records.length ? null : [...recorded].filter(([at]) => at > end).sort((a, b) => a[0] - b[0])[0];
    if (next && next[1][0].startedAt < over) { carried = all; return; }
    carried = [];
    records.forEach((r, n) => {
      const root = ctx.recorded.root, key = `${s.sessionId}:r:${r.turn}`;
      const own = filesOf(all.filter((m) => Math.max(0, records.findLastIndex((x) => x.startedAt <= m.at)) === n));
      ctx.editedByKey.set(key, { ...own, root });
      // Git leaves out what it ignores and what was put back. With more told of
      // than it recorded, only what the folder showed is sure to be among them.
      const here = own.files.filter((f) => !root || within(f.path, root)), named = here.length > r.files ? here.filter((f) => f.during) : here;
      out.push(filesHtml({ attrs: `data-turn="${esc(r.turn)}" data-changes="${esc(key)}"`, count: r.files, lines: { added: Number(r.insertions) || 0, removed: Number(r.deletions) || 0 },
        more: own.more, files: named.slice(0, r.files), cwd: s.cwd }));
    });
    if (records.length) return;
    let known = all.length ? filesOf(all) : null, edited = null;
    if (!known && groupCalls.some(mayEdit)) {
      const since = (turns[first - 1] || {}).seq, before = (turns[end] || {}).seq;
      if (ctx.older && since && (last ? !ctx.working && !ctx.waiting : before)) {
        known = ctx.older.get(since);
        if (known === undefined && ctx.unknown) ctx.unknown.push({ since, before, command: !!turns[first - 1].command, block: out.length });
      }
      // Where the engine tells or records, nothing said is nothing changed.
      if (!known && !tells && !(ctx.recorded && ctx.recorded.whole)) edited = editedFiles(groupCalls);
    }
    const key = `${s.sessionId}:g:${group}`, attrs = `data-changes="${esc(key)}"`;
    if (known && known.files.length) {
      ctx.editedByKey.set(key, known);
      out.push(filesHtml({ attrs, count: known.files.length + known.more, more: known.more, files: known.files, cwd: s.cwd }));
    } else if (edited && edited.size) {
      const lines = { added: 0, removed: 0 };
      for (const e of edited.values()) { lines.added += e.added; lines.removed += e.removed; }
      ctx.editedByKey.set(key, edited);
      out.push(filesHtml({ attrs, count: edited.size, lines, files: [...edited.keys()].map((path) => ({ path })), cwd: s.cwd }));
    }
  };
  const flushGroup = (end) => {
    const last = end === turns.length;
    flushWork();
    const folded = simple && foldTurn(end, last);
    // "Took" only for a finished turn: not the live one.
    if (!quiet && sawAssistant && groupStart && groupEnd > groupStart && !(last && (ctx.working || (folded && ctx.waiting)))) {
      const line = `<span>${esc(when(groupEnd))}</span>${folded ? '' : `<span>Took ${esc(fmtElapsed(groupEnd - groupStart))}</span>`}`;
      // Your reaction to the last message, or the way to leave one, shares it.
      const react = (out.at(-1) || '').startsWith('<div class="react">') ? out.pop() : '';
      out.push(`<div class="meta-line">${line}${react}</div>`);
    }
    putFiles(end, last);
    groupCalls = []; folds = []; reply = -1; first = end + 1; group++; seq = 0; sawAssistant = false;
  };
  /** What was made by the end of turn `i` stays in view, whatever folds. */
  const putMade = (i) => {
    const all = i < 0 ? [] : made.beside(turns[i]);
    if (!all.length) return;
    flushWork();
    for (const m of all) out.push(madeHtml(m, s));
    // The time of a plain reply goes over the reply.
    if (turns[i].role === 'user') top = out.length;
  };
  quiet = isQuiet(0);
  const keyFor = (i) => (kind) => `${s.sessionId}:${i}:${kind}`;
  for (let i = 0; i < turns.length; i++) {
    putMade(i - 1);
    for (const r of anchors.get(i) || []) { flushWork(); out.push(traceHtml(r)); }
    const t = turns[i], line = ctx.lines && ctx.lines.get(i);
    if (t.role === 'user') {
      flushGroup(i);
      if (line) out.push(chatLineHtml(line, ctx.today));
      groupStart = t.timestamp || 0; groupEnd = groupStart;
      // What a provider switch told the new agent: the divider above says it.
      if (ctx.switched && isTakeover(t)) { top = out.length; quiet = isQuiet(i + 1); continue; }
      const fleet = !t.command && parseFleetMessage(t.content);
      const link = !fleet && !t.command && parseLinkUpdate(t.content);
      const agent = !fleet && !link && !t.command && parseAgentMessage(t.content);
      if (ctx.asks && !fleet && !link && !agent) ctx.asks.push({ block: out.length, text: askText(t), answer: '' });
      if (ctx.marks) ctx.marks.push({ block: out.length, at: t.timestamp || 0 });
      out.push(fleet ? fleetCardHtml(fleet, { openKey: `${s.sessionId}:${i}`, open, known: (id) => sessions.has(id) })
        : link ? linkUpdateCardHtml(link, { openKey: `${s.sessionId}:${i}`, open }) : userHtml(t, badgeHtml(reactions(t.messageId).agent, titleOf(s)), agent));
      top = out.length;
      quiet = isQuiet(i + 1);
      continue;
    }
    if (line) {
      flushWork();
      // Over the line a plain reply gets for its time, too.
      if (out.length === top) top++;
      out.push(chatLineHtml(line, ctx.today));
    }
    sawAssistant = true;
    if (t.timestamp) groupEnd = Math.max(groupEnd, t.timestamp);
    if (t.decision) {
      flushWork();
      out.push(isReceipt(t.decision) ? receiptHtml(t.decision, null, `${s.sessionId}:d:${t.decision.requestId || i}`, open) : decisionLine(t.decision));
      continue;
    }
    if (t.notice) {
      // Something the agent's own program says, not the agent (native does the same).
      flushWork();
      out.push(`<div class="noticeline">${ic('info', 's14')}<span>${esc(t.content)}</span></div>`);
      continue;
    }
    const text = String(t.content || '').trim();
    if (text && ctx.asks && ctx.asks.length) ctx.asks.at(-1).answer = (t.error && t.error.message) || text;
    if (text) {
      flushWork();
      let blocks = t.error && t.error.message ? [errorHtml(t.error)] : assistantHtml(t.content, { key: keyFor(i), open });
      if (ctx.said && t.timestamp) blocks = blocks.map((b) => b.replace(/^<\w+/, `$& data-said="${Number(t.timestamp)}"`));
      // Not while it is still being written.
      const able = !!ctx.canReact && !!t.messageId && !(ctx.working && i === turns.length - 1);
      const mine = reactHtml(t.messageId, reactions(t.messageId).user, { able, picking: ctx.picking === t.messageId });
      if (mine) blocks.push(mine);
      if (!t.error && isAside(text)) folds.push({ at: out.length, count: blocks.length, note: true, i });
      reply = i;
      out.push(...blocks);
    }
    for (const tc of t.toolCalls || []) {
      // It shows on the message.
      if (simple && (quiet || isReaction(tc))) continue;
      groupCalls.push(tc);
      if (tc.completedAt) groupEnd = Math.max(groupEnd, tc.completedAt);
      if (isReceipt(tc.decision)) { flushWork(); out.push(receiptHtml(tc.decision, tc, `${s.sessionId}:d:${tc.id || i}`, open)); continue; }
      if (isSpawn(tc)) {
        flushWork();
        const agent = made.at.get(tc), html = spawnHtml(tc, s, agent);
        folds.push({ at: out.length, shows: spawnShows(tc, s) || (agent && tc.status === 'failed') ? html : agent ? madeHtml(agent, s) : denials([tc]) });
        out.push(html);
        continue;
      }
      const run = runHtml(tc, s, `${s.sessionId}:run:${tc.id || i}`, open, runs);
      if (run) {
        flushWork();
        folds.push({ at: out.length, shows: denials([tc]) });
        out.push(run);
        continue;
      }
      const board = boardOf(tc);
      if (board) {
        const told = made.at.get(tc);
        flushWork();
        if (told !== null) out.push(told ? madeHtml({ ...told, title: told.title || board.title, summary: told.summary || board.summary }, s) : boardHtml(board));
        continue;
      }
      work.push(tc);
    }
  }
  putMade(turns.length - 1);
  flushGroup(turns.length);
  for (const r of anchors.get(turns.length) || []) out.push(traceHtml(r));
  return out;
}
