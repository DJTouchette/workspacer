// The agent's task list (native conversation/plan.rs): Claude's TodoWrite and
// Task tools and Codex's plan tool all reach a client as the same
// last-write-wins plan, a `plan` conversation item and the session row's
// `plan`.
const MAX_STEPS = 64;
const MAX_TEXT = 512;
const text = (v) => (typeof v === 'string' ? v.trim().slice(0, MAX_TEXT) : '');
const STATUS = { in_progress: 'running', inprogress: 'running', 'in-progress': 'running', inProgress: 'running', completed: 'done', complete: 'done', done: 'done' };

/** Steps as [{label, status: 'pending'|'running'|'done'}]; a running one goes
 *  by what it is doing. */
export function stepsOf(plan) {
  const list = Array.isArray(plan) ? plan : (plan && Array.isArray(plan.steps) && plan.steps) || [];
  const out = [];
  for (const s of list) {
    const content = s && (text(s.content) || text(s.step));
    if (!content || out.length >= MAX_STEPS) continue;
    const status = (Object.hasOwn(STATUS, s.status) && STATUS[s.status]) || 'pending';
    out.push({ label: (status === 'running' && text(s.activeForm)) || content, status });
  }
  return out;
}

/** The list to show: the transcript's newest, unless the row's own is newer or
 *  the transcript held here has none. `held`: `{steps, at}`, `at` in ms. */
export function currentPlan(held, row) {
  const mine = held ? stepsOf(held) : [], theirs = stepsOf(row);
  const at = (row && Date.parse(row.updatedAt)) || 0, heldAt = (held && held.at) || 0;
  // An emptied list is news too: the row may still have the one before it.
  const useRow = !held || (at && heldAt ? at > heldAt : !mine.length);
  const steps = useRow ? theirs : mine;
  if (!steps.length) return null;
  return { steps, at: useRow ? at : heldAt, done: steps.filter((s) => s.status === 'done').length, running: steps.find((s) => s.status === 'running') || null };
}
