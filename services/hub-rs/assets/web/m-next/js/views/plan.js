// The agent's task list over the composer: one line with where it is, and the
// whole list on a tap.
import { esc, ic } from '../util.js';
import { sessions, convOf } from '../store.js';
import { currentPlan } from '../plan.js';
import { sheet, sheetRoot } from '../ui.js';

export const planFor = (s) => currentPlan(convOf(s.sessionId).plan, s.plan);

/** The line, or ''. `lastAsk`: when the user last wrote (ms); a finished list
 *  from before that is over. */
export function planLine(plan, lastAsk) {
  if (!plan) return '';
  const { steps, done, running, at } = plan, all = done === steps.length;
  if (all && at && lastAsk > at) return '';
  const next = running || steps.find((s) => s.status !== 'done');
  return `<button class="planline" data-plan ><span class="sr">Task list, ${done} of ${steps.length} done:</span>${ic(all ? 'circle-check' : 'list-todo', `s16 ${all ? 't-success' : 'muted'}`)}` +
    `<span class="tx">${esc(all ? 'All tasks done' : next.label)}</span><span class="n" aria-hidden="true">${done}/${steps.length}</span>${ic('chevron-right', 's14 muted')}</button>`;
}

const ICON = { done: ['circle-check', 't-success', 'Done'], running: ['play', 't-busy', 'In progress'], pending: ['square', 'faint', 'To do'] };
const body = (plan) => `<div class="group planlist scrolly">${plan ? plan.steps.map((s) => {
  const [icon, tone, says] = ICON[s.status];
  return `<div class="pstep ${s.status}">${ic(icon, `s16 ${tone}`)}<span class="tx">${esc(s.label)}</span><span class="sr">${says}</span></div>`;
}).join('') : '<div class="empty"><p>No tasks.</p></div>'}</div>`;
const count = (plan) => (plan ? `${plan.done} of ${plan.steps.length} done` : '');
let shown = null;
export function openPlan(id) {
  const plan = planFor(sessions.get(id));
  sheet(`<div class="sh"><h3>Task list</h3><span class="muted small" data-plan-count>${count(plan)}</span><button class="ibtn" data-close aria-label="Close">${ic('x', 's18')}</button></div><div data-plan-body>${body(plan)}</div>`,
    { label: 'Task list', onClose: () => { shown = null; } });
  shown = { id, html: body(plan) };
}
/** Keep an open list with the agent. */
export function refreshPlan(s) {
  if (!shown || shown.id !== s.sessionId || !sheetRoot()) return;
  const plan = planFor(s), html = body(plan);
  if (html === shown.html) return;
  shown.html = html;
  const el = sheetRoot(), box = el.querySelector('[data-plan-body]');
  if (!box) return;
  const top = box.firstElementChild.scrollTop;
  box.innerHTML = html;
  box.firstElementChild.scrollTop = top;
  el.querySelector('[data-plan-count]').textContent = count(plan);
}
