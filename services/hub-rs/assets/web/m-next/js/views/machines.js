// Machines (from Settings): the ones this phone is paired with besides the one
// this page comes from, each with what it answers now. Add one with a pairing
// link made on it, or remove it.
import { bus, can, machines, offlineLabel } from '../bus.js';
import { add, stateOf, unavailable, homeName } from '../machines.js';
import { distance, sessionHub } from '../store.js';
import { esc, ic, when } from '../util.js';
import { notice, ask, setHtml } from '../ui.js';
import * as push from '../push.js';
import { leave } from '../leave.js';

const ACCESS = { operator: 'Full control', triage: 'Triage', view: 'Read-only' };
const access = (scope) => ACCESS[scope] || scope;

export function mount(root, ctx) {
  const no = unavailable();
  root.innerHTML = `<div class="screen page-screen">
    <div class="pagehead"><button class="ibtn" data-back aria-label="Back">${ic('chevron-left', 's20')}</button><span class="grow"></span></div>
    <div class="page scrolly">
      <div class="ptitle"><h1>Machines</h1></div>
      <p class="sheet-body">Pair this phone with each machine you run Workspacer on. Their sessions are in one list, and one that is off does not stop the others.</p>
      <div class="group" data-list></div>
      <div class="glabel">Add a machine</div>
      ${no ? `<div class="note row">${ic('info', 's16 muted')}<div class="grow">${esc(no)}</div></div>` : `<form data-add data-form>
        <p class="sheet-body">On that machine, open Settings → Remote, create a pairing link and paste it here. The access you choose there is what this phone gets on it.</p>
        <input class="input" type="password" data-link autocomplete="off" autocapitalize="off" spellcheck="false" placeholder="Pairing link" aria-label="Pairing link">
        <p class="small t-error" data-said role="status"></p>
        <button class="btn block primary" data-go>Add machine</button>
        <p class="muted small">This page, from ${esc(homeName())}, can then do on that machine what its access allows, so add machines of your own only.</p>
      </form>`}
    </div>
  </div>`;
  const $ = (sel) => root.querySelector(sel);
  $('[data-back]').onclick = () => ctx.back();

  function update() {
    const count = (hub) => { let n = 0; for (const h of sessionHub.values()) if (h === hub && distance(h) === 0) n++; return n; };
    const line = (m) => {
      const [words, tone] = stateOf(m), n = count(m.key), url = new URL(m.url);
      const said = [words, access(m.scope.name), m.connected ? `${n} session${n === 1 ? '' : 's'}` : m.lastSeen ? `last seen ${when(m.lastSeen)}` : ''].filter(Boolean).join(' · ');
      return `<div class="gi" data-machine="${m.key}"><span class="ico"><span class="dot t-${tone}"></span></span><span class="tx">${esc(m.name)}<span class="s">${esc(said)}</span><span class="s">${esc(url.host)}</span>
          ${m.unpaired ? '<span class="s t-warning">It no longer knows this phone. Paste a new pairing link from it to use it again.</span>' : ''}</span>
        ${m.connected || m.unpaired ? '' : `<button class="btn sm" data-retry="${m.key}">Try again</button>`}
        <button class="ibtn" data-remove="${m.key}" aria-label="${esc(`Remove ${m.name}`)}">${ic('x', 's16')}</button></div>
        ${push.permission() === 'granted' && can('push.subscribe', m.key) ? `<div class="gi"><span class="ico">${ic('bell', 's16')}</span><span class="tx">Notifications from ${esc(m.name)}</span><button class="toggle${push.wantsFrom(m) ? ' on' : ''}" role="switch" aria-checked="${push.wantsFrom(m)}" aria-label="${esc(`Notifications from ${m.name}`)}" data-push="${m.key}"></button></div>` : ''}`;
    };
    setHtml($('[data-list]'), `<div class="gi"><span class="ico"><span class="dot t-${bus.connected ? 'success' : 'warning'}"></span></span><span class="tx">${esc(homeName())}
        <span class="s">${esc([bus.connected ? 'Connected' : bus.machinePaused ? 'Stopped' : offlineLabel(), access(bus.scope.name)].filter(Boolean).join(' · '))}</span><span class="s">This page comes from it</span></span></div>`
      + [...machines.values()].sort((a, b) => a.name.localeCompare(b.name)).map(line).join(''));
  }

  root.addEventListener('click', async (e) => {
    const b = e.target.closest('button');
    if (!b) return;
    if (b.dataset.retry) { machines.get(b.dataset.retry)?.retry(); notice('Trying again…'); }
    else if (b.dataset.push) { const m = machines.get(b.dataset.push); if (m) { const on = !push.wantsFrom(m), why = await push.setWantsFrom(m, on); if (on && why && why !== 'Notifications on') notice(why, 'warning'); update(); } }
    else if (b.dataset.remove) {
      const m = machines.get(b.dataset.remove);
      if (!m || !await ask({ title: `Remove ${m.name}?`, body: 'This phone loses its access there and stops getting its notifications. Its sessions leave this list, with what you wrote to them and did not send. They keep running.', confirm: 'Remove', danger: true })) return;
      b.disabled = true;
      const left = await leave(m);
      notice(left || `Removed ${m.name}`, left ? 'warning' : '');
    }
  });
  const form = $('[data-add]');
  if (form) {
    form.onsubmit = async (e) => {
      e.preventDefault();
      const input = $('[data-link]'), go = $('[data-go]'), said = $('[data-said]');
      if (go.disabled) return;
      go.disabled = true; go.textContent = 'Pairing…'; said.textContent = '';
      const error = await add(input.value);
      go.disabled = false; go.textContent = 'Add machine';
      said.textContent = error;
      if (!error) { input.value = ''; notice('Machine added', 'success'); }
    };
  }
  update();
  return { update };
}
