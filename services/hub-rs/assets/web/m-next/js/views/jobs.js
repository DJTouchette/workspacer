// Jobs (native jobs.rs / ui/jobs.rs), for a phone with Full control: what each
// job does, its runs, pause/resume and run now. Approving, changing and
// removing one are done on the computer, and the hub refuses them from here.
// Pausing is a jobs.upsert of the listed row (live fields stripped) with only
// `enabled` changed.
import { call } from '../bus.js';
import { jobs, jobsError, loadJobs, seesJobs, jobRuns, loadJobRuns } from '../store.js';
import { esc, ic, when, errText, fmtElapsed } from '../util.js';
import { notice } from '../ui.js';
import { accessWire } from '../actions.js';

const LIVE = ['nextRunAt', 'running', 'run', 'lastRun', 'problems', 'access'];
const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
const EVENTS = {
  'pull-request-opened': 'when a pull request is opened',
  'checks-failed': 'when checks fail on your pull request',
  'ticket-assigned': 'when a ticket is assigned to you',
  'session-finished': 'when a session in this project finishes',
};
const spec = (job) => { const s = { ...job }; for (const k of LIVE) delete s[k]; return s; };
const proposed = (j) => !!String(j.proposedBy || '').trim();

function trigger(t) {
  t = t || {};
  if (t.kind === 'interval') { const m = Number(t.everyMinutes) || 0; return m > 0 && m % 60 === 0 ? `every ${m / 60}h` : `every ${m}m`; }
  if (t.kind === 'daily') { const days = (t.days || []).map((d) => DAYS[d]).filter(Boolean); return `daily ${t.at || '?'}${days.length ? ' · ' + days.join(' ') : ''}`; }
  if (t.kind === 'once') return t.once ? `once, ${t.once}` : 'once';
  if (t.kind === 'manual') return 'manual';
  if (t.kind === 'event') return EVENTS[t.event] || `on ${t.event || 'an event'}`;
  return t.kind || '';
}
function action(a) {
  a = a || {};
  if (a.kind === 'spawn') { const n = (a.spawn && a.spawn.context || []).length; return `${n ? `${n} step${n === 1 ? '' : 's'} → ` : ''}agent in ${(a.spawn && a.spawn.cwd) || '?'}`; }
  if (a.kind === 'call') return `call ${(a.call && a.call.method) || '?'}`;
  if (a.kind === 'shell') return `$ ${(a.shell && a.shell.command) || '?'}`;
  return a.kind || '';
}
// What a job's session may do (native fleet/jobs.rs Access::words).
const ACCESS = {
  default: 'Asks before it runs anything, and will wait for you',
  acceptEdits: 'Edits files on its own; will wait for you for the rest',
  auto: 'Runs edits and safe commands on its own; will wait for you for the rest',
  plan: 'Only plans; will wait for you before it changes anything',
  bypassPermissions: 'Full access: runs anything on this computer without asking you',
  'read-only': 'Reads files and runs commands that change nothing; will wait for you before it changes a file or goes online',
  workspace: 'Never asks: changes files in its own folder and the temp folder only. Changes elsewhere, git commits and going online are refused',
};
/** Everything the job will do (there is no editor). */
function details(j) {
  const rows = [['Name', j.name || j.id], ['When', trigger(j.trigger)]];
  for (const problem of j.problems || []) rows.push(['Problem', problem]);
  const a = j.action || {};
  if (a.kind === 'spawn') {
    const s = a.spawn || {};
    rows.push(['Agent in', s.cwd || '']);
    if (s.worktree === true) rows.push(['Worktree', 'In a worktree of its own, not in this folder']);
    const using = ['provider', 'model', 'effort'].map((k) => s[k]).filter(Boolean);
    if (using.length) rows.push(['Using', using.join(' · ')]);
    const mode = j.access && j.access.mode;
    if (mode) rows.push(['Access', ACCESS[mode] || (s.provider === 'codex' && ACCESS[accessWire('codex', mode)]) || `Permission mode “${mode}”; may wait for you`]);
    (s.context || []).forEach((step, i) => rows.push([`Step ${i + 1}`, typeof step === 'string' ? step : JSON.stringify(step)]));
    rows.push(['Prompt', s.prompt || '']);
  } else if (a.kind === 'shell') {
    rows.push(['Runs', `$ ${(a.shell && a.shell.command) || ''}`]);
    if (a.shell && a.shell.cwd) rows.push(['In', a.shell.cwd]);
  } else if (a.kind === 'call') {
    rows.push(['Calls', (a.call && a.call.method) || '']);
    if (a.call && a.call.params != null) rows.push(['Params', JSON.stringify(a.call.params, null, 2)]);
  }
  return rows;
}

/** When a job runs next: "4:30 PM", "tomorrow 9:00 AM", "Jan 4 9:00 AM". */
function ahead(ts) {
  const d = new Date(ts), next = new Date(); next.setDate(next.getDate() + 1);
  const at = d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
  if (d.toDateString() === new Date().toDateString()) return at;
  return `${d.toDateString() === next.toDateString() ? 'tomorrow' : d.toLocaleDateString([], { month: 'short', day: 'numeric' })} ${at}`;
}
const RUN = { ok: ['Finished', 'success'], error: ['Failed', 'error'], skipped: ['Skipped', 'muted'], running: ['Running', 'busy'], waiting: ['Needs approval', 'warning'] };
/** The job's last runs, once they are read. */
function runsHtml(id) {
  const open = ((jobs || []).find((j) => j.id === id) || {}).run;
  const ended = jobRuns.get(id);
  const runs = open && Array.isArray(ended) && !ended.error ? [open, ...ended] : ended;
  if (!runs) return '<div class="muted small">Loading its runs…</div>';
  if (runs.error) return `<div class="t-error small">Could not load its runs: ${esc(runs.error)}</div>`;
  if (!runs.length) return '<div class="muted small">It has not run yet.</div>';
  return `<div class="glabel">Runs</div>` + runs.slice(0, 10).map((r) => {
    const [word, tone] = RUN[r.status] || [r.status || 'Unknown', 'muted'];
    const took = r.finishedAt > r.startedAt ? ` · ${fmtElapsed(r.finishedAt - r.startedAt)}` : '';
    return `<div class="kv run"><span class="muted">${esc(when(r.startedAt))}</span><span><span class="t-${tone}">${esc(word)}</span>${took}${r.detail ? `<span class="rd muted">${esc(String(r.detail).slice(0, 400))}</span>` : ''}</span></div>`;
  }).join('');
}

export function mount(root, ctx) {
  root.innerHTML = `<div class="screen page-screen">
    <div class="pagehead"><button class="ibtn" data-back aria-label="Back">${ic('chevron-left', 's20')}</button><span class="grow"></span>
      <button class="ibtn" data-refresh aria-label="Refresh">${ic('refresh-cw', 's18')}</button></div>
    <div class="page scrolly">
      <div class="ptitle"><span class="overline">Workspace</span><h1>Jobs</h1><p>Work the hub runs on a schedule. Agents propose jobs, and you approve them on your computer. Here you can pause a job or run it.</p></div>
      <div data-list></div>
    </div>
  </div>`;
  const $ = (s) => root.querySelector(s);
  $('[data-back]').onclick = () => ctx.back();
  $('[data-refresh]').onclick = () => loadJobs();
  const open = new Set();
  $('[data-list]').onclick = async (e) => {
    const b = e.target.closest('button');
    if (!b) return;
    const j = (jobs || []).find((x) => x.id === b.dataset.id);
    if (!j) return;
    const run = async (label, fn) => {
      b.disabled = true;
      try { await fn(); notice(label, 'success'); } catch (err) { notice(errText(err), 'error'); }
      await loadJobs();
    };
    if (b.hasAttribute('data-toggle-job')) { if (open.has(j.id)) open.delete(j.id); else { open.add(j.id); if (!proposed(j)) loadJobRuns(j.id); } update(); }
    else if (b.hasAttribute('data-pause')) {
      const s = spec(j); s.enabled = !j.enabled;
      run(j.enabled ? 'Paused' : 'Resumed', () => call('jobs.upsert', s));
    } else if (b.hasAttribute('data-run')) {
      run('Started', async () => { const r = await call('jobs.run', { id: j.id }); if (r && r.started !== true) throw new Error('The job did not run: ' + ((r && r.reason) || 'it did not start')); });
    }
  };
  function update() {
    if (!seesJobs()) { $('[data-list]').innerHTML = `<div class="empty"><b>Jobs need Full control</b><p>Pair this phone again with Full control, or see them on your computer.</p></div>`; return; }
    if (jobs === null && jobsError) {
      $('[data-list]').innerHTML = `<div class="empty">${ic('triangle-alert', 's20 muted')}<b>Could not load jobs</b><p>${esc(jobsError === 'offline' ? 'The connection to the hub dropped. They load when it is back.' : jobsError === 'timeout' ? 'The hub did not answer in time. Refresh to try again.' : jobsError)}</p></div>`;
      return;
    }
    if (jobs === null) { $('[data-list]').innerHTML = `<div class="empty"><p>Loading jobs…</p></div>`; return; }
    const list = [...jobs].sort((a, b) => Number(proposed(b)) - Number(proposed(a)));
    if (!list.length) { $('[data-list]').innerHTML = `<div class="empty">${ic('calendar', 's20 muted')}<b>No jobs</b><p>Ask an agent to schedule recurring work.</p></div>`; return; }
    $('[data-list]').innerHTML = list.map((j) => {
      const isProp = proposed(j);
      const last = j.lastRun && j.lastRun.startedAt ? `${j.lastRun.status === 'ok' ? 'finished' : j.lastRun.status === 'skipped' ? 'skipped' : 'failed'} ${when(j.lastRun.startedAt)}` : '';
      const st = isProp ? '<span class="badge warning">Proposed</span>' : j.run && j.run.status === 'waiting' ? '<span class="badge warning">Needs approval</span>' : j.running ? '<span class="badge busy">Running</span>' : j.enabled ? '<span class="badge success">On</span>' : '<span class="badge neutral">Paused</span>';
      const isOpen = open.has(j.id) || isProp;
      return `<div class="card job${isProp ? ' prop' : ''}" data-job="${esc(j.id)}">
        <button class="jh" data-toggle-job data-id="${esc(j.id)}">${ic('calendar', 's16 t-accent')}<span class="tx"><span class="n">${esc(j.name || j.id)}</span>
          <span class="m">${esc(trigger(j.trigger))} · ${esc(action(j.action))}</span>
          ${isProp ? `<span class="m t-warning">${j.replaces ? `Proposes a change to ${esc(j.replaces)} · ` : ''}from ${esc(j.proposedBy)}</span>` : `<span class="m">${j.nextRunAt ? `Next ${esc(ahead(j.nextRunAt))}` : ''}${last ? `${j.nextRunAt ? ' · last' : 'Last'} ${esc(last)}` : ''}</span>`}</span>${st}</button>
        ${isOpen ? `<div class="jd">${details(j).map(([k, v]) => `<div class="kv"><span class="muted">${esc(k)}</span><span class="${k === 'Params' || k === 'Runs' ? 'mono' : ''}">${esc(v)}</span></div>`).join('')}${isProp ? '' : runsHtml(j.id)}</div>` : ''}
        <div class="ja">${isProp
          ? `<span class="muted small grow">${j.replaces ? 'Approve this change on your computer.' : 'It won’t run until you approve it on your computer.'}</span>`
          : `<button class="btn sm" data-pause data-id="${esc(j.id)}">${j.enabled ? 'Pause' : 'Resume'}</button><button class="btn sm" data-run data-id="${esc(j.id)}"${j.running ? ' disabled' : ''}>${ic('play', 's14')}Run now</button>`}</div>
      </div>`;
    }).join('');
  }
  loadJobs();
  update();
  return { update };
}
