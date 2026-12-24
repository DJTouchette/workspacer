// What a permission card shows of the call it lets through: a plan to read, an
// edit as the lines it takes and puts, anything else in its own words.
import { esc } from '../util.js';
import { renderMarkdown } from '../markdown.js';

const MAX_LINES = 400;

/** `ExitPlanMode`'s plan: the card is the plan to approve ('' for others). */
export const planOf = (approval) => {
  const plan = approval && approval.toolName === 'ExitPlanMode' && approval.toolInput && approval.toolInput.plan;
  return typeof plan === 'string' ? plan.trim() : '';
};

const lines = (text) => (text ? String(text).replace(/\n$/, '').split('\n') : []);
/** One replacement as diff lines, with the lines both sides share at either
 *  end shown once. */
function replaced(before, after) {
  const a = lines(before), b = lines(after);
  let head = 0, tail = 0;
  while (head < a.length && head < b.length && a[head] === b[head]) head++;
  while (tail < a.length - head && tail < b.length - head && a[a.length - 1 - tail] === b[b.length - 1 - tail]) tail++;
  const same = (l) => ({ kind: '', text: '  ' + l });
  return [
    ...a.slice(0, head).map(same),
    ...a.slice(head, a.length - tail).map((l) => ({ kind: 'del', text: '- ' + l })),
    ...b.slice(head, b.length - tail).map((l) => ({ kind: 'add', text: '+ ' + l })),
    ...a.slice(a.length - tail).map(same),
  ];
}
const patch = (diff) => lines(diff).map((l) => ({ kind: l.startsWith('@@') ? 'hunk' : /^\+(?!\+\+ )/.test(l) ? 'add' : /^-(?!-- )/.test(l) ? 'del' : '', text: l }));

/** The files a call would write, each as diff lines; [] when it edits none in
 *  a shape known here. */
export function editsOf(input) {
  if (!input || typeof input !== 'object') return [];
  if (Array.isArray(input.changes)) {
    return input.changes.filter((c) => c && typeof c.diff === 'string').map((c) => ({ path: String(c.path || ''), lines: patch(c.diff) }));
  }
  const path = input.file_path ?? input.path ?? input.filePath ?? input.notebook_path;
  if (typeof path !== 'string' || !path) return [];
  if (typeof input.diff === 'string') return [{ path, lines: patch(input.diff) }];
  const edits = Array.isArray(input.edits) ? input.edits : typeof input.new_string === 'string' || typeof input.old_string === 'string' ? [input] : [];
  if (edits.length) {
    return [{ path, all: edits.some((e) => e && e.replace_all === true),
      lines: edits.flatMap((e, i) => [...(i ? [{ kind: 'hunk', text: '⋯' }] : []), ...replaced(e && e.old_string, e && e.new_string)]) }];
  }
  const written = typeof input.content === 'string' ? input.content : input.new_source;
  return typeof written === 'string' ? [{ path, lines: lines(written).map((l) => ({ kind: 'add', text: '+ ' + l })) }] : [];
}

function summarize(input) {
  if (input == null) return '';
  if (typeof input === 'string') return input;
  if (input.command) return Array.isArray(input.command) ? input.command.join(' ') : String(input.command);
  for (const key of ['file_path', 'path', 'url', 'pattern']) if (input[key]) return String(input[key]);
  try { const text = JSON.stringify(input, null, 2); return text === '{}' ? '' : text.length > 600 ? text.slice(0, 600) + '\n… the rest is under Details' : text; } catch { return String(input); }
}

export function approvalBody(approval) {
  const plan = planOf(approval);
  if (plan) return `<div class="prose plan">${renderMarkdown(plan)}</div>`;
  const input = approval.toolInput || {};
  const edits = editsOf(input);
  if (!edits.length) {
    const text = summarize(input);
    return text ? `<div class="codeblock"><pre>${esc(text)}</pre></div>` : '';
  }
  let room = MAX_LINES;
  return edits.map((f) => {
    const shown = f.lines.slice(0, Math.max(0, room)), rest = f.lines.length - shown.length;
    room -= shown.length;
    return `<div class="edit"><div class="mono small ep">${esc(f.path)}${f.all ? ' <span class="muted">· every match</span>' : ''}</div>` +
      `<div class="diff">${shown.map((l) => `<div class="${l.kind}">${esc(l.text) || ' '}</div>`).join('')}` +
      `${rest ? `<div class="muted">… ${rest} more line${rest === 1 ? '' : 's'}, all under Details</div>` : ''}</div></div>`;
  }).join('');
}
