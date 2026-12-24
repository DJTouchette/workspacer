// A conversation as native's transcript draws it: "You" bubbles, assistant
// prose (markdown, response cards, worker results), a work row per run of
// tool calls (expandable), spawn-agent cards with their live child, the
// files a turn changed, and "Took 1m 12s" under each finished turn.
// In Simple mode a turn's calls and the short notes between them are one line
// (native tool_preview.rs `Grouping::Simple`).
import { esc, ic, mark, spinner, fmtElapsed, when, oneLine, basename, modelName } from '../util.js';
import { renderMarkdown, assistantBlocks } from '../markdown.js';
import { parseCard, cardHtml } from '../card.js';
import { parseFleetMessage, fleetCardHtml, parseLinkUpdate, linkUpdateCardHtml, resultCardHtml } from '../fleet.js';
import { sessions, childrenOf, childStatus, childActive, providerOf, titleOf, status, parentOf } from '../store.js';

const EDIT = new Set(['edit', 'multiedit', 'write', 'notebookedit', 'apply_patch', 'patch', 'create_file', 'str_replace_based_edit_tool']);
const READ = new Set(['read', 'read_file', 'view']);
const SHELL = new Set(['bash', 'shell', 'exec_command', 'run_command', 'terminal', 'local_shell']);
const SEARCH = new Set(['grep', 'glob', 'search', 'find', 'ls']);
const SPAWN = new Set(['agent', 'task']);

const lower = (n) => String(n || '').toLowerCase().replace(/^mcp__[^_]+__/, '');
const isWorkflow = (tc) => /workflow/.test(lower(tc.name));
const isSpawn = (tc) => SPAWN.has(lower(tc.name)) || /spawn_agent$/.test(String(tc.name || ''));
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
export function editedFiles(calls) {
  const out = new Map();
  const bump = (p, a, r) => { if (!p) return; const e = out.get(p) || { added: 0, removed: 0 }; e.added += a; e.removed += r; out.set(p, e); };
  for (const tc of calls) {
    if (!EDIT.has(lower(tc.name))) continue;
    const i = tc.input || {};
    if (Array.isArray(i.changes)) { for (const ch of i.changes) { const c = patchLines(ch && ch.diff); bump(ch && ch.path, c.added, c.removed); } continue; }
    const p = i.file_path ?? i.path ?? i.filePath ?? i.notebook_path;
    if (!p) continue;
    if (typeof i.diff === 'string') { const c = patchLines(i.diff); bump(p, c.added, c.removed); continue; }
    let added = 0, removed = 0;
    const edits = Array.isArray(i.edits) ? i.edits : [{ old_string: i.old_string, new_string: i.new_string }];
    for (const e of edits) {
      if (typeof (e && e.old_string) === 'string' && e.old_string) removed += e.old_string.split('\n').length;
      if (typeof (e && e.new_string) === 'string' && e.new_string) added += e.new_string.split('\n').length;
    }
    if (typeof i.content === 'string' && i.content) added += i.content.split('\n').length;
    bump(p, added, removed);
  }
  return out;
}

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

function userHtml(t) {
  if (t.command) {
    const c = t.command;
    return `<div class="cmd"><div class="h">${ic('square-terminal', 's14 t-accent')}<b class="mono">/${esc(c.name)}${c.args ? ' ' + esc(c.args) : ''}</b></div>` +
      (c.output ? `<pre class="${c.outputIsError ? 't-error' : ''}">${esc(String(c.output).slice(0, 2000))}</pre>` : '') + '</div>';
  }
  const { text, files } = splitAttachments(t.content);
  const tags = files.map((f) => `<span class="att">${ic(f.kind === 'Image' ? 'image' : 'file', 's12')}${esc(f.name)}</span>`);
  return `<div class="you"><div class="lbl">You</div>${tags.length ? `<div class="atts">${tags.join('')}</div>` : ''}<div class="tx">${esc(text)}</div></div>`;
}

// Markdown is the costly part of a render and a turn's text rarely changes
// once written, so each live update re-parses only what is new.
const mdCache = new Map();
function md(text) {
  let html = mdCache.get(text);
  if (html === undefined) {
    if (mdCache.size >= 800) mdCache.clear();
    html = renderMarkdown(text);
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
const denied = (d) => !!d && (d.outcome === 'denied' || d.outcome === 'declined');
/** A question set or a plan reads as a card of its own; a permission belongs
 *  to the call it let through. */
const isReceipt = (d) => !!d && (d.subject === 'plan' || (d.subject === 'question' && d.questions.length > 0));
function verdict(d) {
  if (d.subject === 'plan') return denied(d) ? 'Kept planning' : 'Plan approved';
  if (d.subject === 'question') return d.questions.length > 1 ? `${d.questions.length} questions answered` : 'Question answered';
  return { allowed_always: 'Allowed this session', allowed: 'Allowed once', answered: 'Answered', declined: 'Declined' }[d.outcome] || 'Denied';
}
const decisionChip = (d) => (d ? `<span class="dchip${denied(d) ? ' no' : ''}"${d.rule ? ` title="${esc(d.rule)}"` : ''}>${ic(denied(d) ? 'x' : 'shield-check', 's12')}${esc(verdict(d))}</span>` : '');
const noteHtml = (d) => (d && d.note ? `<div class="dnote"><span class="muted">Note</span><span>${esc(d.note)}</span></div>` : '');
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
function workHtml(calls, key, open) {
  const edited = editedFiles(calls);
  const shells = calls.filter((c) => SHELL.has(lower(c.name))).length;
  const reads = calls.filter((c) => READ.has(lower(c.name))).length;
  const refused = calls.filter((c) => denied(c.decision)).length;
  const running = calls.some((c) => c.status === 'running' && !denied(c.decision));
  const failed = calls.some((c) => c.status === 'failed' && !denied(c.decision));
  const head = running ? 'Working' : edited.size ? `Edited ${edited.size} file${edited.size === 1 ? '' : 's'}`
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

/** A passing remark ("Now the tests."), which Simple mode may fold away. An
 *  answer, a card, an error or a usage limit stays in view wherever it comes
 *  (native tool_preview.rs `is_aside`). */
export function isAside(content) {
  const text = String(content || '').trim();
  return new TextEncoder().encode(text).length <= 280 && text.split('\n').length <= 3
    && !text.startsWith('⚠️') && !text.includes('```') && !text.endsWith('?')
    && !/\b(hit|reached) your .*limit|limit reached/i.test(text)
    && assistantBlocks(text).every((b) => b.kind !== 'card' && b.kind !== 'result');
}

/** Simple mode: a turn's work as one line, "4 steps · 1 file changed · read 2".
 *  While the turn runs it says what is running now. `items` are its calls and
 *  the notes between them, in order. */
function workLineHtml(items, key, open, live) {
  const calls = items.filter((it) => it.tc).map((it) => it.tc);
  const n = (count, one, many = one + 's') => `${count} ${count === 1 ? one : many}`;
  const edited = editedFiles(calls);
  let added = 0, removed = 0;
  for (const e of edited.values()) { added += e.added; removed += e.removed; }
  const count = (set) => calls.filter((c) => set.has(lower(c.name))).length;
  const reads = count(READ), shells = count(SHELL), searches = count(SEARCH);
  const other = calls.filter((c) => ![EDIT, READ, SHELL, SEARCH].some((set) => set.has(lower(c.name)))).length;
  const failed = calls.filter((c) => c.status === 'failed' && !denied(c.decision)).length;
  const current = calls.findLast((c) => c.status === 'running' && !denied(c.decision));
  const running = live || !!current;
  const now = current && toolInfo(current);
  const head = now ? now.verb : running ? 'Working' : n(calls.length, 'step');
  const detail = now ? now.arg : [edited.size && `${n(edited.size, 'file')} changed`, reads && `read ${reads}`,
    shells && n(shells, 'command'), searches && n(searches, 'search', 'searches'), other && n(other, 'other tool')].filter(Boolean).join(' · ');
  const start = Math.min(...calls.map((c) => c.startedAt || Infinity));
  const end = Math.max(...calls.map((c) => c.completedAt || c.startedAt || 0));
  const right = [added || removed ? `<span class="t-success">+${added}</span><span class="t-error">−${removed}</span>` : '',
    failed ? `<span class="t-error">${failed} failed</span>` : '',
    !running && Number.isFinite(start) && end > start ? `<span>${esc(fmtElapsed(end - start))}</span>` : ''].join('');
  const isOpen = open.has(key);
  const rows = isOpen ? items.map((it) => (it.tc ? toolRow(it.tc, key, open) : `<div class="prose aside">${md(it.text)}</div>`)).join('') : '';
  return `<div class="workline${isOpen ? ' open' : ''}"><button data-toggle="${esc(key)}" aria-expanded="${isOpen}">` +
    `${running ? spinner() : ic(isOpen ? 'chevron-down' : 'chevron-right', 's14')}<span class="h">${esc(head)}</span>` +
    `<span class="d${now ? ' mono' : ''}">${esc(detail)}</span><span class="r">${right}</span></button>` +
    (isOpen ? `<div class="work"><div class="tools">${rows}</div></div>` : denials(calls)) + '</div>';
}

/** Spawn agent: the native tool card with its live child row. In Simple mode
 *  the brief waits until the card's title is tapped. */
function spawnHtml(tc, s, { simple, open, key }) {
  const i = tc.input || {};
  const target = String(i.description ?? i.label ?? i.title ?? '');
  const prompt = String(i.prompt ?? i.message ?? i.task ?? '');
  const child = childrenOf(s).find((c) => c.toolUseId && c.toolUseId === tc.id) ||
    childrenOf(s).find((c) => !c.toolUseId && c.description && c.description === target);
  // A workspacer spawn_agent tool starts a whole session under this one.
  const spawned = !child && /spawn_agent$/.test(String(tc.name || ''))
    ? [...sessions.values()].find((x) => parentOf(x) === s.sessionId && (x.label === (i.label || i.title) || x.label === target))
    : null;
  const no = denied(tc.decision);
  const badge = no ? decisionChip(tc.decision) : tc.status === 'failed' ? '<span class="badge error">Failed</span>'
    : tc.status === 'running' && !child && !spawned ? `<span class="badge busy">${ic('loader-circle', 's12 spinning')}Starting</span>`
    : `<span class="badge success">${ic('check', 's12')}Dispatched</span>`;
  let row = '';
  if (child) {
    const st = childStatus(child);
    row = `<button class="childrow" data-child-open="${esc(s.sessionId)}" data-agent="${esc(child.id)}">
      <span class="a">${mark(providerOf(s))}${childActive(child) && st.label === 'Working' ? spinner() : ''}<span>${esc(child.description || target || 'Subagent')}</span><span class="st t-${st.tone}">${esc(st.label)} ${ic('arrow-right', 's12')}</span></span>
      <span class="b">${esc([child.model && modelName(child.model), child.tokens && `${Math.round(child.tokens / 100) / 10}k tokens`, child.lastToolName && `${child.lastToolName}${child.lastToolSummary ? ' · ' + child.lastToolSummary : ''}`].filter(Boolean).join(' · '))}</span></button>`;
  } else if (spawned) {
    const st = status(spawned);
    row = `<button class="childrow" data-open="${esc(spawned.sessionId)}"><span class="a">${mark(providerOf(spawned))}<span>${esc(titleOf(spawned))}</span><span class="st t-${st.tone}">${esc(st.label)} ${ic('arrow-right', 's12')}</span></span></button>`;
  }
  const title = `${ic('bot', 's14 t-accent')}<b>Spawn agent</b><span class="tg">${esc(target)}</span>${no ? '' : decisionChip(tc.decision)}${badge}`;
  const folds = simple && prompt;
  return `<div class="toolcard">` + (folds
    ? `<button class="h" data-toggle="${esc(key)}" aria-expanded="${open.has(key)}">${title}${ic(open.has(key) ? 'chevron-down' : 'chevron-right', 's14')}</button>`
    : `<div class="h">${title}</div>`) +
    (prompt && (!folds || open.has(key)) ? `<div class="quote">${esc(prompt.length > 280 ? prompt.slice(0, 280).trimEnd() + '…' : prompt)}</div>` : '') + (no ? noteHtml(tc.decision) : '') + row + '</div>';
}

function filesHtml(edited, cwd, key) {
  let added = 0, removed = 0;
  for (const e of edited.values()) { added += e.added; removed += e.removed; }
  const strip = (p) => { const c = String(cwd || '').replace(/\/+$/, ''); return c && p.startsWith(c + '/') ? p.slice(c.length + 1) : basename(p); };
  const names = [...edited.keys()].slice(0, 3).map(strip).join(' · ') + (edited.size > 3 ? ` · +${edited.size - 3}` : '');
  return `<button class="files" data-changes="${esc(key)}"><span class="a">${edited.size} file${edited.size === 1 ? '' : 's'} changed` +
    `<span class="r"><span class="t-success">+${added}</span><span class="t-error">−${removed}</span><span class="muted cl">${ic('arrow-right', 's12')}Changes</span></span></span>` +
    `<span class="names muted">${esc(names)}</span></button>`;
}

function traceHtml(r) {
  if (r.declined) return `<div class="trace no">${ic('circle-x', 's14')}<span>You declined to answer — the turn was cancelled.</span></div>`;
  return `<div class="trace">${ic('circle-check', 's14 t-success')}<div>${r.questions.map((q, i) =>
    `<div class="q">${esc(q.question)}</div><div class="a">↳ ${esc((r.answers && r.answers[i]) || '—')}</div>`).join('')}</div></div>`;
}

/** Render turns as one string. See transcriptBlocks. */
export function transcriptHtml(turns, ctx) {
  return transcriptBlocks(turns, ctx).join('');
}

/** Render turns as a list of blocks, each one element's markup, in order.
 *  `ctx`: { s, open:Set, resolved:[], pending:[], editedByKey:Map, readOnly,
 *  working, simple, asks? }. `asks` is filled with what you said, not the
 *  wakes and updates the hub delivers as your turns: { block (its index),
 *  text, answer (the last thing said to it) }. */
export function transcriptBlocks(turns, ctx) {
  const { s, open, simple } = ctx;
  if (!turns.length) return [];
  const out = [];
  // `work` is the run of calls so far; in Simple mode also the notes between
  // them, and `notes` those not yet known to have a call after them.
  let work = [], notes = [], groupCalls = [], group = 0, seq = 0, groupStart = 0, groupEnd = 0, sawAssistant = false;
  const anchors = new Map();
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
  const flushWork = (live = false) => {
    if (!work.length) return;
    const first = simple ? work[0].tc : work[0];
    const key = `${s.sessionId}:w:${first.id || group + '.' + seq}`;
    seq++;
    out.push(simple ? workLineHtml(work, key, open, live && !notes.length) : workHtml(work, key, open));
    work = [];
    for (const note of notes) out.push(...assistantHtml(note.text, { key: keyFor(note.i), open }));
    notes = [];
  };
  const addWork = (tc) => {
    if (!simple) { work.push(tc); return; }
    work.push(...notes, { tc });
    notes = [];
  };
  const flushGroup = (last) => {
    flushWork(last && !!ctx.working);
    const edited = editedFiles(groupCalls);
    if (edited.size) {
      const key = `${s.sessionId}:g:${group}`;
      ctx.editedByKey.set(key, edited);
      out.push(filesHtml(edited, s.cwd, key));
    }
    // "Took" only for a finished turn: not the live one.
    if (sawAssistant && groupStart && groupEnd > groupStart && !(last && ctx.working)) {
      out.push(`<div class="meta-line"><span>Took ${esc(fmtElapsed(groupEnd - groupStart))}</span><span>${esc(when(groupEnd))}</span></div>`);
    }
    groupCalls = []; group++; seq = 0; sawAssistant = false;
  };
  const keyFor = (i) => (kind) => `${s.sessionId}:${i}:${kind}`;
  for (let i = 0; i < turns.length; i++) {
    for (const r of anchors.get(i) || []) { flushWork(); out.push(traceHtml(r)); }
    const t = turns[i];
    if (t.role === 'user') {
      flushGroup(false);
      groupStart = t.timestamp || 0; groupEnd = groupStart;
      const fleet = !t.command && parseFleetMessage(t.content);
      const link = !fleet && !t.command && parseLinkUpdate(t.content);
      if (ctx.asks && !fleet && !link) ctx.asks.push({ block: out.length, text: askText(t), answer: '' });
      out.push(fleet ? fleetCardHtml(fleet, { openKey: `${s.sessionId}:${i}`, open, known: (id) => sessions.has(id) })
        : link ? linkUpdateCardHtml(link, { openKey: `${s.sessionId}:${i}`, open }) : userHtml(t));
      continue;
    }
    sawAssistant = true;
    if (t.timestamp) groupEnd = Math.max(groupEnd, t.timestamp);
    if (t.decision) {
      flushWork();
      out.push(isReceipt(t.decision) ? receiptHtml(t.decision, null, `${s.sessionId}:d:${t.decision.requestId || i}`, open) : decisionLine(t.decision));
      continue;
    }
    const text = String(t.content || '').trim();
    if (text && ctx.asks && ctx.asks.length) ctx.asks.at(-1).answer = text;
    if (text && simple && work.length && isAside(text)) notes.push({ text: t.content, i });
    else if (text) { flushWork(); out.push(...assistantHtml(t.content, { key: keyFor(i), open })); }
    for (const tc of t.toolCalls || []) {
      groupCalls.push(tc);
      if (tc.completedAt) groupEnd = Math.max(groupEnd, tc.completedAt);
      if (isReceipt(tc.decision)) { flushWork(); out.push(receiptHtml(tc.decision, tc, `${s.sessionId}:d:${tc.id || i}`, open)); continue; }
      if (isSpawn(tc)) { flushWork(); out.push(spawnHtml(tc, s, { simple, open, key: `${s.sessionId}:a:${tc.id || i}` })); continue; }
      if (simple && isWorkflow(tc)) { flushWork(); out.push(workHtml([tc], `${s.sessionId}:w:${tc.id || i}`, open)); continue; }
      addWork(tc);
    }
  }
  flushGroup(true);
  for (const r of anchors.get(turns.length) || []) out.push(traceHtml(r));
  return out;
}
