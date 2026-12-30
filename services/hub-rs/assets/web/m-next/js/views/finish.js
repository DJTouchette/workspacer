// The cards of a pull request that act for the user: Merge, and Your review
// (native pr_merge.rs, pr_inbox.rs). What they do is in js/finish.js.
import { bus } from '../bus.js';
import { esc, errText, spinner } from '../util.js';
import { closeSheet, notice } from '../ui.js';
import * as pulls from '../pulls.js';
import * as fin from '../finish.js';
import { diffSheet, filesSheet, waiting } from './island.js';

const noted = ([tone, words]) => `<div class="small t-${tone} says" role="${tone === 'error' ? 'alert' : 'status'}">${esc(words)}</div>`;
const line = (words) => `<div class="muted small">${esc(words)}</div>`;
/** Held for a moment when it appears or moves (`settler`), so that a tap meant
 *  for what was there does not merge or submit. */
const act = (id, words, off, tone = '') => `<button class="btn block ${tone}" data-act="${id}" data-tk-settle data-tk-resolve="${id}"${off ? ' disabled' : ''}>${words}</button>`;

export function mergeHtml(p) {
  const pr = p.details, m = pr.merge, f = fin.finishOf(p), off = !fin.mayAct(p), where = pulls.provider(pr);
  const into = m.target || 'its target branch', all = fin.methodsOf(m), why = fin.obstacle(m), asked = fin.askedStill(p);
  const said = [], does = [];
  if (m.problem) said.push(noted(['warning', `Couldn’t read whether it can be merged: ${m.problem}`]));
  if (asked) {
    const verb = fin.METHOD[asked.method][1];
    said.push(noted([asked.overChecks ? 'warning' : 'muted', `${asked.overChecks ? 'Not every check has passed. ' : ''}${verb} ${fin.commitName(asked.commit)} into ${into}?`]));
    does.push(`<div class="row2"><button class="btn block" data-act="back">Back</button>${act('confirm', verb, off, 'primary')}</div>`);
  } else {
    const push = m.pushCancels ? 'unless somebody pushes first' : 'with any commits pushed until then';
    if (m.scheduled) {
      const by = m.scheduled.by ? ` Set by ${m.scheduled.by}.` : '', how = fin.METHOD[m.scheduled.method] ? ` (${fin.METHOD[m.scheduled.method][0].toLowerCase()})` : '';
      said.push(line(m.queue ? `${where} merges it through the branch’s queue.${by}` : `${where} merges it by itself${how} once its required checks and reviews are in, ${push}.${by}`));
      does.push(act('cancel', 'Don’t merge by itself', off));
    } else if (all.length) {
      const now = fin.mergeNow(p), picked = all.includes(f.method) ? f.method : all[0];
      if (all.length > 1 && !m.queue && m.state !== 'draft') said.push(`<div class="seg wide" role="tablist">${all.map((x) => `<button role="tab" class="${x === picked ? 'on' : ''}" aria-selected="${x === picked}" data-method="${x}"${f.busy ? ' disabled' : ''}>${fin.METHOD[x][0]}</button>`).join('')}</div>`);
      if (why) said.push(line(why)); else if (m.state === 'checks') said.push(noted(['warning', 'Not every check has passed.']));
      if (m.canSchedule) {
        said.push(line(m.queue ? 'The target branch merges through a queue, which also picks the way.' : `Left to ${where}, it is merged once its required checks and reviews are in, ${push}.`));
        does.push(act('when-ready', m.queue ? 'Add to the merge queue' : 'Merge when checks pass', off, now ? '' : 'primary'));
      } else if (m.scheduleProblem) said.push(line(m.scheduleProblem));
      if (now) does.push(act('now', 'Merge now…', off, 'primary'));
    } else if (m.state === 'draft') said.push(line(fin.obstacle(m)));
    if (m.canMarkReady) does.push(act('ready', 'Ready for review', off, 'primary'));
  }
  return `<div class="card prcard" data-tk-key="merge"><b>${m.state === 'draft' ? 'Draft' : 'Merge'}</b>
    ${line(pr.headCommit ? `Commit ${fin.commitName(pr.headCommit)} into ${into}, on ${where} as you.` : 'The commit at its head could not be read, so nothing can be done from here.')}
    ${said.join('')}${does.join('')}${f.note ? noted(f.note) : ''}
    ${f.unsure ? `<button class="btn block" data-act="look"${f.busy || p.loading || !bus.connected ? ' disabled' : ''}>Look again</button>` : ''}</div>`;
}
/** A tap on one of its buttons; whether it was one. */
export function mergeClick(p, t) {
  if (t.hasAttribute('data-tk-held')) return true;
  const f = fin.finishOf(p), pr = p.details || {}, m = pr.merge || {}, all = fin.methodsOf(m);
  if (t.dataset.method) { f.method = t.dataset.method; f.asked = null; p.redraw(); return true; }
  const order = { commit: pr.headCommit, target: m.target || '', method: all.includes(f.method) ? f.method : all[0] };
  switch (t.dataset.act) {
    case 'now': f.asked = fin.mergeNow(p); f.note = null; p.redraw(); return true;
    case 'back': f.asked = null; p.redraw(); return true;
    case 'confirm': { const asked = fin.askedStill(p); if (asked) fin.finish(p, asked); return true; }
    case 'when-ready': case 'cancel': case 'ready': fin.finish(p, { ...order, action: t.dataset.act }); return true;
    case 'look': fin.lookAgain(p); return true;
    default: return false;
  }
}

/** Your review, above and below the box its text is written in. */
export function reviewHtml(p) {
  const r = fin.reviewOf(p), moved = fin.movedTo(p), waits = !r.busy && fin.unanswered(p), busy = !!r.busy;
  const top = `<b>Your review</b>
    ${line(r.commit ? `For commit ${fin.commitName(r.commit)}. Posted to ${pulls.provider(p.details)} as you.` : 'The commit at its head could not be read, so a review cannot be submitted from here.')}
    <div class="seg wide" role="tablist">${Object.entries(fin.VERDICT).map(([v, [name]]) => `<button role="tab" class="${v === r.verdict ? 'on' : ''}" aria-selected="${v === r.verdict}" data-verdict="${v}"${busy ? ' disabled' : ''}>${name}</button>`).join('')}</div>`;
  const under = `${moved && !waits ? `${noted(['warning', `New commits arrived: its head is ${fin.commitName(moved)} now. Look at them before you submit.`])}<button class="btn block" data-act="newest"${busy ? ' disabled' : ''}>Review the new head</button>` : ''}
    ${r.note ? noted(r.note) : waits ? noted(['warning', 'A review was sent from this phone, and no answer came back.']) : ''}
    ${waits && !r.ask ? `<button class="btn block" data-act="check"${bus.connected ? '' : ' disabled'}>Check whether it arrived</button>` : ''}
    ${waits && r.ask ? `${act('there', 'It is there', false)}${act('again', 'It isn’t there, let me submit again', false)}` : ''}
    ${waits ? '' : act('submit', busy ? `${spinner()}${r.busy === 'check' ? 'Checking…' : 'Submitting…'}` : fin.VERDICT[r.verdict][1], !fin.maySubmit(p), 'primary')}`;
  return [top, under];
}
export function reviewClick(p, t) {
  if (t.hasAttribute('data-tk-held')) return true;
  if (t.dataset.verdict) { fin.reviewOf(p).verdict = t.dataset.verdict; p.redraw(); return true; }
  switch (t.dataset.act) {
    case 'newest': fin.reviewNewest(p); return true;
    case 'check': fin.checkReview(p); return true;
    case 'there': fin.settledByUser(p, true); return true;
    case 'again': fin.settledByUser(p, false); return true;
    case 'submit': fin.submitReview(p); return true;
    default: return false;
  }
}

/** The files it changes, and each one's diff. */
const STATUS = { A: 'new', D: 'deleted', C: 'copied' };
export async function openFiles(p) {
  const up = waiting('<h3>Changes</h3>', 'Reading its changes…');
  let d;
  try { d = (await fin.readDiff(p)) || {}; }
  catch (e) { if (up()) closeSheet(); notice(`Could not read its changes: ${errText(e)}`, 'error'); return; }
  if (!up()) return;
  const files = (Array.isArray(d.files) ? d.files : []).filter((f) => f && f.path), at = (p.details || {}).headCommit || '';
  const show = () => filesSheet({
    source: `Commit ${fin.commitName(d.head)}${at && d.head !== at ? `, newer than the page behind this shows (${fin.commitName(at)})` : ''}`,
    rows: files.map((f) => ({ path: f.path, status: f.oldPath ? `renamed from ${f.oldPath}` : STATUS[f.status] || '', ...(f.added == null ? {} : { added: f.added, removed: f.deleted || 0 }) })),
    note: d.truncated ? 'Not every file is listed. The rest are on its page.' : '', empty: 'It changes no files.',
    open(row, n) { const f = files[n]; diffSheet(f.path, f.patch ? [f.patch] : [], { empty: fin.MISSING[f.missing] || 'Nothing to show for this file.', back: show }); },
  });
  show();
}
