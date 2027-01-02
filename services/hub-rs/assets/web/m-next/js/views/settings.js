// Settings (native ui/settings.rs, phone-sized): Appearance (the eight native
// themes rendered from their real tokens, Match the phone, text size, reduce
// motion), Notifications (push prefs, shared with /m), Workspace (hub,
// machine power, projects, jobs, briefs, history) and About.
import { bus, machines, can, isOperator, stopMachine, machineIdleText, reconnectNow, offlineLabel } from '../bus.js';
import { peers, proposals, seesJobs, sessions, refresh,
  lookout, assistantName, canRenameAssistant, renameAssistant, MAX_ASSISTANT_NAME,
  summariesOn, setSummaries, ASSISTANT_DEFAULT_FOLDER, FRESH_AFTER_IDLE_CHOICES,
  assistantFolder, setAssistantFolder, freshAfterIdleHours, setFreshAfterIdleHours,
  assistantAgent, assistantAgents, setAssistantAgent,
  userSkills, canReadSkills, canRemoveSkills, loadSkills, removeSkill, skillAuthor } from '../store.js';
import { sidebar, rowOf } from '../sidebar.js';
import { esc, ic, errText, providerName } from '../util.js';
import { notice, pick, ask, sheet, setHtml } from '../ui.js';
import { THEMES, pref, setPref, textSize, setTextSize, reduceMotion, setReduceMotion, resolved } from '../theme.js';
import { simpleChat, simpleShared, setSimpleChat } from '../simple.js';
import * as push from '../push.js';
import { homeName } from '../machines.js';
import { signOutHere } from '../leave.js';
import * as tickets from '../tickets.js';

export function mount(root, ctx) {
  root.innerHTML = `<div class="screen page-screen">
    <div class="pagehead"><button class="ibtn" data-back aria-label="Back">${ic('chevron-left', 's20')}</button><span class="grow"></span></div>
    <div class="page scrolly" data-page></div>
  </div>`;
  const page = root.querySelector('[data-page]');
  root.querySelector('[data-back]').onclick = () => ctx.back();

  // The assistant (the hub's Lookout role) by its name: renamed here where
  // this token may save the hub's config, else read-only.
  const assistantRow = () => {
    if (!lookout) return '';
    const name = esc(assistantName());
    return canRenameAssistant()
      ? `<button class="gi" data-assistant-name><span class="tx">Assistant<span class="s">Shown at the top of the sidebar, on every device</span></span><span class="v">${name} ${ic('chevron-right', 's14')}</span></button>`
      : `<div class="gi" data-assistant-name-readonly><span class="tx">Assistant: ${name}<span class="s">Rename it in the desktop app</span></span></div>`;
  };
  const renameSheet = () => sheet(`<div class="sh"><h3>Assistant name</h3><button class="ibtn" data-close aria-label="Close">${ic('x', 's18')}</button></div>
      <p class="sheet-body">Letters, digits, spaces, hyphens and apostrophes, up to ${MAX_ASSISTANT_NAME}. Leave it blank for Juno.</p>
      <input class="input" data-assistant-input maxlength="${MAX_ASSISTANT_NAME}" value="${esc(assistantName())}" aria-label="Assistant name">
      <div class="row2"><button class="btn block" data-close>Cancel</button><button class="btn block primary" data-assistant-save>Save</button></div>`, {
    label: 'Assistant name',
    bind(el, close) {
      el.querySelector('[data-assistant-save]').onclick = async () => {
        const err = await renameAssistant(el.querySelector('[data-assistant-input]').value);
        if (err) { notice(err, 'error'); return; }
        close();
        notice(`Renamed to ${assistantName()}`);
        update();
      };
    },
  });

  // Running summaries (`agents.lookout.summaries`): switched where the
  // assistant may be renamed, else shown.
  const summariesRow = () => {
    if (!lookout) return '';
    const on = summariesOn();
    const hint = 'Uses the summary model’s tokens; off, the assistant reads threads directly';
    return canRenameAssistant()
      ? `<div class="gi"><span class="tx">Running summaries<span class="s">${hint}</span></span>${toggle(on, 'data-summaries', 'Running summaries')}</div>`
      : `<div class="gi" data-summaries-readonly><span class="tx">Running summaries: ${on ? 'on' : 'off'}<span class="s">${hint}</span></span></div>`;
  };

  // What the assistant runs on: a provider, or a custom agent of the hub's.
  const agentName = ({ provider, acpAgent }) => (provider === 'acp' && acpAgent) || providerName(provider);
  const agentRow = () => {
    if (!lookout) return '';
    const name = esc(agentName(assistantAgent()));
    const hint = 'From its next fresh conversation. An installed agent takes over from Claude where Claude Code is missing.';
    return canRenameAssistant() && can('launch.providers')
      ? `<button class="gi" data-assistant-agent><span class="tx">Runs on<span class="s">${hint}</span></span><span class="v">${name} ${ic('chevron-right', 's14')}</span></button>`
      : `<div class="gi" data-assistant-agent-readonly><span class="tx">Runs on: ${name}<span class="s">${hint}</span></span></div>`;
  };
  const pickAgent = async () => {
    const now = assistantAgent();
    const rows = await assistantAgents();
    const v = await pick('Runs on', rows.map((r) => ({
      value: { provider: r.provider, acpAgent: r.acpAgent || '' },
      label: r.name || agentName(r),
      detail: r.found ? '' : 'Not installed on the hub',
      disabled: !r.found,
      on: r.provider === now.provider && (r.acpAgent || '') === now.acpAgent,
    })));
    if (v === undefined) return;
    const err = await setAssistantAgent(v);
    if (err) notice(err, 'error');
    else update();
  };

  // The assistant's own folder (`agents.lookout.cwd`) and when a quiet
  // conversation starts afresh (`agents.lookout.freshAfterIdleHours`):
  // changed where the assistant may be renamed, else shown.
  const idleLabel = (hours) => (hours ? `After ${hours} h` : 'Never');
  const memoryRows = () => {
    if (!lookout) return '';
    const folder = assistantFolder();
    const shown = esc(folder || ASSISTANT_DEFAULT_FOLDER);
    const folderHint = 'Where the assistant works. A folder that does not exist falls back to the default.';
    const idleHint = 'Since your last message to it. It keeps your notes and a recap.';
    return canRenameAssistant()
      ? `<button class="gi" data-assistant-folder><span class="tx">Assistant folder<span class="s">${folderHint}</span></span><span class="v">${shown} ${ic('chevron-right', 's14')}</span></button>
        <button class="gi" data-fresh-after><span class="tx">Fresh conversation<span class="s">${idleHint}</span></span><span class="v">${idleLabel(freshAfterIdleHours())} ${ic('chevron-right', 's14')}</span></button>`
      : `<div class="gi" data-assistant-folder-readonly><span class="tx">Assistant folder: ${shown}<span class="s">${folderHint}</span></span></div>
        <div class="gi" data-fresh-after-readonly><span class="tx">Fresh conversation: ${idleLabel(freshAfterIdleHours()).toLowerCase()}<span class="s">${idleHint}</span></span></div>`;
  };
  const folderSheet = () => sheet(`<div class="sh"><h3>Assistant folder</h3><button class="ibtn" data-close aria-label="Close">${ic('x', 's18')}</button></div>
      <p class="sheet-body">An absolute path, or one starting with ~. Leave it blank for ${esc(ASSISTANT_DEFAULT_FOLDER)}. Changing it starts a fresh conversation.</p>
      <input class="input" data-folder-input value="${esc(assistantFolder())}" placeholder="${esc(ASSISTANT_DEFAULT_FOLDER)}" aria-label="Assistant folder">
      <div class="row2"><button class="btn block" data-close>Cancel</button><button class="btn block primary" data-folder-save>Save</button></div>`, {
    label: 'Assistant folder',
    bind(el, close) {
      el.querySelector('[data-folder-save]').onclick = async () => {
        const err = await setAssistantFolder(el.querySelector('[data-folder-input]').value);
        if (err) { notice(err, 'error'); return; }
        close();
        notice('Assistant folder saved');
        update();
      };
    },
  });

  // The user's own skills (`lookout.skills`): every new session loads them
  // and the assistant writes them when asked. Listed read-only; deleted with
  // a confirmation where this token may.
  const skillRows = () => {
    if (!canReadSkills()) return '';
    const list = userSkills();
    const hint = `Every new session loads these. Ask ${esc(assistantName())} to write or change one.`;
    if (!list) return `<div class="gi" data-skills-loading><span class="tx">Skills<span class="s">Loading…</span></span></div>`;
    if (list.error && !list.skills.length) return `<div class="gi" data-skills-error><span class="tx">Skills<span class="s">${esc(list.error)}</span></span></div>`;
    if (!list.skills.length) return `<div class="gi" data-skills-empty><span class="tx">Skills: none yet<span class="s">${hint}</span></span></div>`;
    const remove = canRemoveSkills();
    return `<div class="gi" data-skills-head><span class="tx">Skills<span class="s">${hint}</span></span></div>`
      + list.skills.map((sk) => {
        const author = skillAuthor(sk);
        return `<div class="gi" data-skill-row="${esc(sk.name)}"><span class="tx">${esc(sk.name)}<span class="s">${esc(sk.description)}${author ? ` · ${esc(author)}` : ''}</span></span>${remove
          ? `<button class="ibtn" data-skill-remove="${esc(sk.name)}" aria-label="${esc(`Delete ${sk.name}`)}">${ic('x', 's16')}</button>` : ''}</div>`;
      }).join('');
  };

  // Quiet hours and the sessions muted from their menu: this phone's own.
  const quietRows = () => {
    const q = push.quietHours();
    return `<div class="gi"><span class="ico">${ic('clock', 's16')}</span><span class="tx">Quiet hours<span class="s">Nothing is sent then. What waits for you is still in the app</span></span>${toggle(q.on, 'data-quiet', 'Quiet hours')}</div>
        ${q.on ? `<button class="gi" data-quiet-times><span class="ico">${ic('clock', 's16')}</span><span class="tx">From and to<span class="s">On this phone’s clock</span></span><span class="v">${q.from} – ${q.to} ${ic('chevron-right', 's14')}</span></button>` : ''}`;
  };
  const quietSheet = () => {
    const q = push.quietHours();
    sheet(`<div class="sh"><h3>Quiet hours</h3><button class="ibtn" data-close aria-label="Close">${ic('x', 's18')}</button></div>
      <label class="sheet-body">From<input class="input" type="time" required data-quiet-from value="${q.from}"></label>
      <label class="sheet-body">To<input class="input" type="time" required data-quiet-to value="${q.to}"></label>
      <div class="row2"><button class="btn block" data-close>Cancel</button><button class="btn block primary" data-quiet-save>Save</button></div>`, {
      label: 'Quiet hours',
      bind(el, close) {
        el.querySelector('[data-quiet-save]').onclick = () => {
          const from = el.querySelector('[data-quiet-from]').value.slice(0, 5), to = el.querySelector('[data-quiet-to]').value.slice(0, 5);
          if (!from || !to) { notice('Enter both times', 'warning'); return; }
          if (from === to) { notice('Enter two different times', 'warning'); return; }
          push.savePrefs({ ...push.prefs, quiet: { on: true, from, to } });
          close();
          update();
        };
      },
    });
  };
  const mutedRows = () => push.mutedSessions().map((id) => {
    const row = rowOf(id);
    // One the hub no longer lists sends nothing either.
    return row ? `<div class="gi"><span class="ico">${ic('bell', 's16')}</span><span class="tx">${esc(row.title)}<span class="s">Muted on this phone</span></span><button class="btn sm" data-unmute="${esc(id)}">Unmute</button></div>` : '';
  }).join('');

  const toggle = (on, attr, label) => `<button class="toggle${on ? ' on' : ''}" role="switch" aria-checked="${on}" aria-label="${esc(label)}" ${attr}></button>`;
  function update() {
    // Read once the token may (lookout.status can arrive after this view
    // mounts); the store re-reads on a change and calls back here.
    if (canReadSkills() && userSkills() === null) loadSkills();
    const p = pref();
    const current = resolved();
    const perm = push.permission();
    const after = push.FINISHED_CHOICES.find((c) => c.sec === push.finishedAfter()) || push.FINISHED_CHOICES[1];
    const scope = bus.scope.name || 'operator';
    const props = proposals().length;
    setHtml(page, `
      <div class="ptitle"><span class="overline">Make it yours</span><h1>Settings</h1></div>
      <div class="glabel">Appearance</div>
      <div class="group">
        <div class="themes" role="radiogroup" aria-label="Theme">${THEMES.map((t) => `<button class="tt-tile${!p.match && p.theme === t.slug ? ' on' : p.match && current === t.slug ? ' sys' : ''}" data-theme-pick="${t.slug}" role="radio" aria-checked="${!p.match && p.theme === t.slug}" aria-label="${esc(t.label)}">
          <span class="sw" data-theme="${t.slug}"><span class="sb"></span><span class="mn"><i></i><i></i><b></b></span></span><span>${esc(t.label.replace('Catppuccin ', ''))}</span></button>`).join('')}</div>
        <div class="gi"><span class="tx">Match the phone<span class="s">Dark and Light follow the system setting</span></span>${toggle(p.match, 'data-match', 'Match the phone')}</div>
        <button class="gi" data-size><span class="tx">Text size<span class="s">Conversation text</span></span><span class="v">${textSize()} ${ic('chevron-right', 's14')}</span></button>
        <div class="gi"><span class="tx">Reduce motion<span class="s">Sheets and the island change at once</span></span>${toggle(reduceMotion(), 'data-motion', 'Reduce motion')}</div>
        <div class="gi"><span class="tx">Simplified chat<span class="s">How long each reply took, as “Worked for 4 min”. Tap it for the turn’s tool calls and progress notes. ${simpleShared() ? 'Shared with your other devices' : 'Saved on this phone'}</span></span>${toggle(simpleChat(), 'data-simple', 'Simplified chat')}</div>
        ${assistantRow()}
        ${summariesRow()}
        ${agentRow()}${memoryRows()}
        ${skillRows()}
      </div>

      <div class="glabel">Notifications</div>
      <div class="group">
        ${perm === 'granted' ? '' : `<div class="gi"><span class="ico">${ic('bell', 's16')}</span><span class="tx">${perm === 'unsupported' ? 'Add Workspacer to your Home Screen' : perm === 'denied' ? 'Notifications are blocked' : 'Notifications are off'}
          <span class="s">${perm === 'unsupported' ? 'Phones only deliver web notifications to installed apps (and over HTTPS).' : perm === 'denied' ? 'Allow them for this site in the system settings.' : 'Approvals and questions reach you even when the app is closed.'}</span></span>
          ${perm === 'default' ? '<button class="btn sm primary" data-enable>Turn on</button>' : ''}</div>`}
        <div class="gi"><span class="ico">${ic('bell', 's16')}</span><span class="tx">Needs you<span class="s">Approvals and questions</span></span>${toggle(push.prefOn('needs'), 'data-pref="needs"', 'Needs you')}</div>
        <div class="gi"><span class="ico">${ic('circle-check', 's16')}</span><span class="tx">Finished turns</span>${toggle(push.prefOn('finished'), 'data-pref="finished"', 'Finished turns')}</div>
        <button class="gi" data-after${push.prefOn('finished') ? '' : ' disabled'}><span class="ico">${ic('clock', 's16')}</span><span class="tx">Only when a turn ran</span><span class="v">${esc(after.label)} ${ic('chevron-right', 's14')}</span></button>
        <div class="gi"><span class="ico">${ic('circle-stop', 's16')}</span><span class="tx">Session ends</span>${toggle(push.prefOn('ended'), 'data-pref="ended"', 'Session ends')}</div>
        <div class="gi"><span class="ico">${ic('loader-circle', 's16')}</span><span class="tx">Still working<span class="s">A ping at 10 and 30 minutes</span></span>${toggle(push.prefOn('checkpoints'), 'data-pref="checkpoints"', 'Still working')}</div>
        ${tickets.mayDecide() ? `<div class="gi"><span class="ico">${ic('ticket', 's16')}</span><span class="tx">Ticket changes<span class="s">When an agent proposes one: who and which ticket, not the text</span></span>${toggle(push.prefOn('tickets'), 'data-pref="tickets"', 'Ticket changes')}</div>` : ''}
        <div class="gi"><span class="ico">${ic('message-square-plus', 's16')}</span><span class="tx">Show message contents</span>${toggle(push.prefOn('preview'), 'data-pref="preview"', 'Show message contents')}</div>
        <div class="gi"><span class="ico">${ic('bell', 's16')}</span><span class="tx">Sound</span>${toggle(push.prefOn('sound'), 'data-pref="sound"', 'Sound')}</div>
        ${quietRows()}
        ${mutedRows()}
        ${perm === 'granted' && can('push.test') ? `<button class="gi" data-test><span class="ico">${ic('megaphone', 's16')}</span><span class="tx">Send a test notification</span></button>` : ''}
      </div>

      <div class="glabel">Workspace</div>
      <div class="group">
        <button class="gi" data-hub><span class="ico">${ic('server', 's16')}</span><span class="tx">${esc(location.host)}
          <span class="s">${bus.connected ? 'Connected' : offlineLabel()} · ${esc(scope)} token${peers.length ? ` · ${peers.length} peer${peers.length === 1 ? '' : 's'}` : ''} · ${sessions.size} session${sessions.size === 1 ? '' : 's'}</span></span>
          <span class="v">${bus.connected ? 'Refresh' : 'Retry'}</span></button>
        <button class="gi" data-go="#/machines"><span class="ico">${ic('globe', 's16')}</span><span class="tx">Machines<span class="s">${machines.size ? esc([...machines.values()].map((m) => `${m.name}${m.connected ? '' : ' (not connected)'}`).join(', ')) : 'Show another machine’s sessions here too'}</span></span><span class="v">${ic('chevron-right', 's14')}</span></button>
        ${bus.machinePower && bus.machinePower.idleMode && bus.machinePower.idleMode !== 'off' ? `<button class="gi" data-idle><span class="ico">${ic('clock', 's16')}</span><span class="tx">Idle mode<span class="s">${esc(bus.machinePower.idleMode)}</span></span><span class="v">${ic('chevron-right', 's14')}</span></button>` : ''}
        ${bus.machineCanStop ? `<button class="gi danger" data-stop-machine><span class="ico">${ic('power', 's16')}</span><span class="tx">Stop this server<span class="s">Ends running work and disconnects everyone</span></span></button>` : ''}
        <button class="gi" data-go="#/projects"><span class="ico">${ic('folder', 's16')}</span><span class="tx">Projects</span><span class="v">${ic('chevron-right', 's14')}</span></button>
        ${seesJobs() ? `<button class="gi" data-go="#/jobs"><span class="ico">${ic('calendar', 's16')}</span><span class="tx">Jobs<span class="s">${props ? `${props} proposed job${props === 1 ? '' : 's'} to approve on your computer` : 'Scheduled work on this hub'}</span></span><span class="v">${props ? '<span class="dot t-warning"></span>' : ''}${ic('chevron-right', 's14')}</span></button>` : ''}
        ${tickets.status ? `<button class="gi" data-go="#/tickets"><span class="ico">${ic('ticket', 's16')}</span><span class="tx">Ticket changes<span class="s">${tickets.waiting() ? `${tickets.waiting()} waiting for a decision` : 'What agents want to change'}</span></span><span class="v">${ic('chevron-right', 's14')}</span></button>` : ''}
        ${isOperator() && can('pr.inbox') ? `<button class="gi" data-go="#/prs"><span class="ico">${ic('git-pull-request', 's16')}</span><span class="tx">Pull requests<span class="s">Waiting for your review, and your own</span></span><span class="v">${ic('chevron-right', 's14')}</span></button>` : ''}
        ${can('fs.read') && isOperator() ? `<button class="gi" data-go="#/briefs"><span class="ico">${ic('file-text', 's16')}</span><span class="tx">Briefs<span class="s">Each project’s living brief, read-only</span></span><span class="v">${ic('chevron-right', 's14')}</span></button>` : ''}
        <button class="gi" data-go="#/history"><span class="ico">${ic('history', 's16')}</span><span class="tx">Session history</span><span class="v">${ic('chevron-right', 's14')}</span></button>
      </div>

      <div class="glabel">About</div>
      <div class="group">
        <div class="gi"><span class="ico">${ic('smartphone', 's16')}</span><span class="tx">Workspacer for phones<span class="s">The native-aligned client (/m-next). The previous one stays at /m.</span></span></div>
        <button class="gi" data-diag><span class="ico">${ic('info', 's16')}</span><span class="tx">Viewport diagnostics</span><span class="v">${ic('copy', 's14')}</span></button>
        <button class="gi danger" data-signout><span class="ico">${ic('x', 's16')}</span><span class="tx">Sign out on this phone<span class="s">Removes its access and what it keeps here</span></span></button>
      </div>`);
  }

  page.addEventListener('click', async (e) => {
    const b = e.target.closest('button');
    if (!b) return;
    if (b.dataset.themePick) setPref({ match: false, theme: b.dataset.themePick });
    else if (b.hasAttribute('data-match')) { const p = pref(); setPref({ match: !p.match, theme: p.match ? resolved() : p.theme }); }
    else if (b.hasAttribute('data-size')) {
      const v = await pick('Text size', [14, 15, 16, 17, 18, 20].map((n) => ({ value: n, label: `${n}${n === 16 ? ' (default)' : ''}`, on: textSize() === n })));
      if (v) setTextSize(v);
    } else if (b.hasAttribute('data-motion')) setReduceMotion(!reduceMotion());
    else if (b.hasAttribute('data-simple')) {
      const err = await setSimpleChat(!simpleChat());
      if (err) notice(err, 'error');
    }
    else if (b.hasAttribute('data-assistant-name')) renameSheet();
    else if (b.hasAttribute('data-summaries')) {
      const err = await setSummaries(!summariesOn());
      if (err) notice(err, 'error');
      else notice(summariesOn() ? 'Running summaries on' : 'Running summaries off');
    }
    else if (b.hasAttribute('data-assistant-folder')) folderSheet();
    else if (b.hasAttribute('data-assistant-agent')) await pickAgent().catch((e) => notice(errText(e), 'error'));
    else if (b.hasAttribute('data-fresh-after')) {
      const v = await pick('Fresh conversation', FRESH_AFTER_IDLE_CHOICES.map((h) => ({ value: String(h), label: idleLabel(h), on: h === freshAfterIdleHours() })));
      if (v !== undefined) {
        const err = await setFreshAfterIdleHours(Number(v));
        if (err) notice(err, 'error');
        else update();
      }
    }
    else if (b.dataset.skillRemove) {
      const name = b.dataset.skillRemove;
      if (await ask({ title: `Delete the skill ${name}?`, body: 'New sessions stop loading it. Sessions already running keep it until they end.', confirm: 'Delete', danger: true })) {
        const err = await removeSkill(name);
        if (err) notice(err, 'error');
        else notice(`Deleted ${name}`);
      }
    }
    else if (b.hasAttribute('data-enable')) notice((await push.ensurePush(false)) || 'Notifications on');
    else if (b.dataset.pref) push.savePrefs({ ...push.prefs, [b.dataset.pref]: !push.prefOn(b.dataset.pref) });
    else if (b.dataset.unmute) push.setMuted(b.dataset.unmute, false);
    else if (b.hasAttribute('data-quiet')) { const q = push.quietHours(); push.savePrefs({ ...push.prefs, quiet: { ...q, on: !q.on } }); }
    else if (b.hasAttribute('data-quiet-times')) quietSheet();
    else if (b.hasAttribute('data-after')) {
      const v = await pick('Notify when a turn ran', push.FINISHED_CHOICES.map((c) => ({ value: String(c.sec), label: c.label, on: c.sec === push.finishedAfter() })));
      if (v !== undefined) push.savePrefs({ ...push.prefs, finishedAfterSec: Number(v) });
    } else if (b.hasAttribute('data-test')) notice(await push.testPush());
    else if (b.hasAttribute('data-hub')) {
      if (!bus.connected) { reconnectNow(); notice('Reconnecting…'); }
      else { notice('Refreshing…'); tickets.loadTickets(); refresh().then(() => notice('Up to date')); }
    }
    else if (b.hasAttribute('data-idle')) { try { alert(await machineIdleText()); } catch (err) { notice(errText(err), 'error'); } }
    else if (b.hasAttribute('data-stop-machine')) stopMachine();
    else if (b.dataset.go) ctx.go(b.dataset.go);
    else if (b.hasAttribute('data-diag')) {
      const vv = window.visualViewport;
      const d = { standalone: navigator.standalone === true || matchMedia('(display-mode: standalone)').matches, screen: `${screen.width}x${screen.height}`,
        inner: `${innerWidth}x${innerHeight}`, vv: vv ? `${Math.round(vv.width)}x${Math.round(vv.height)} off=${Math.round(vv.offsetTop)}` : 'none',
        vh: getComputedStyle(document.documentElement).getPropertyValue('--vh').trim(), ua: navigator.userAgent };
      try { await navigator.clipboard.writeText('Viewport diagnostics: ' + JSON.stringify(d)); notice('Copied — paste it to an agent'); }
      catch { alert(JSON.stringify(d, null, 2)); }
    } else if (b.hasAttribute('data-signout')) {
      const all = !machines.size || await pick('Sign out on this phone', [
        { value: 'here', label: `Only ${homeName()}`, detail: `The others stay paired and still notify you. Their sessions show here again once you pair with ${homeName()}.` },
        { value: 'all', label: 'All machines' }]);
      if (all && await ask({ title: machines.size ? `Sign out of ${all === 'here' ? homeName() : 'all machines'}?` : 'Sign out on this phone?', body: 'It loses access and stops getting notifications, and unsent messages on it are deleted. To use it again, open a new pairing link from your computer.', confirm: 'Sign out', danger: true })) {
        const { error, left } = await signOutHere(all === 'all');
        if (error) notice('Still signed in: ' + error, 'error');
        else {
          if (left.length) alert(left.join('\n\n'));
          location.replace(location.pathname); return; }
      }
    }
    update();
  });
  update();
  return { update };
}
