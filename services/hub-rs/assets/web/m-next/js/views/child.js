// A provider-native subagent (Claude's Task/Agent child), parent-scoped and
// read-only (native ui/children.rs): its own transcript through
// sessions.subagentConversation, the task its parent gave it, and a dock that
// says subagents take instructions from the parent.
import { linkFor } from '../bus.js';
import { sessions, childrenOf, childStatus, childActive, childConvOf, fetchChild, titleOf, providerOf, watchConversation } from '../store.js';
import { chatHash, childHash } from '../search.js';
import { esc, ic, mark, spinner, fmtElapsed, modelName } from '../util.js';
import { chatRows, transcriptBlocks, tickWorked } from './transcript.js';
import { chatLines, dayOf } from '../lines.js';
import { simpleChat } from '../simple.js';
import { stickToBottom, patchBlocks } from '../ui.js';
import { mountMatch } from './match.js';
import { openChanges } from './island.js';

export function mount(root, ctx, parentId, agentId, params) {
  root.innerHTML = `<div class="screen chat child">
    <div class="chattop">
      <button class="ibtn round" data-back aria-label="Back">${ic('chevron-left', 's20')}</button>
      <div class="island" data-island></div>
      <span class="ibtn round ghost"></span>
    </div>
    <div class="transcript scrolly" data-scroll><div class="thread" data-tx></div></div>
    <div class="dock" data-dock>
      <div class="note row">${ic('info', 's16 muted')}<div class="nb grow">Subagents take their instructions from the parent session.</div><button class="btn sm primary" data-parent>Open parent</button></div>
      <div class="dockline" data-line></div>
    </div>
  </div>`;
  const $ = (s) => root.querySelector(s);
  const scroll = $('[data-scroll]');
  const pin = stickToBottom(scroll);
  const open = new Set(), editedByKey = new Map();
  const ro = new ResizeObserver(() => { scroll.style.setProperty('--dock-h', $('[data-dock]').offsetHeight + 'px'); pin.after(); });
  ro.observe($('[data-dock]'));
  // A parent in no list is held as its open chat would be, with its machine.
  const on = params.get('on') || '', held = !sessions.has(parentId);
  if (held) watchConversation(parentId, on);
  const goParent = () => ctx.go(chatHash(parentId, on), true);
  const above = 2;   // what is drawn before the transcript's first block
  const tx = $('[data-tx]');
  const match = mountMatch({ at: Number(params.get('at')) || 0, q: params.get('q') || '', scroll, tx, pin, elementOf: (mark) => tx.children[mark.block + above], reveal: () => {}, loadOlder: () => false, connected: () => linkFor(sessions.get(parentId)).connected, again: () => render() });
  if (match.seeking) history.replaceState(history.state, '', childHash(parentId, agentId, on));
  $('[data-back]').onclick = () => ctx.back();
  $('[data-parent]').onclick = goParent;
  root.addEventListener('click', (e) => {
    const f = e.target.closest('[data-changes]'), parent = sessions.get(parentId);
    if (f && parent) { openChanges(parent, editedByKey.get(f.dataset.changes)); return; }
    const t = e.target.closest('[data-toggle]');
    if (t) { open.has(t.dataset.toggle) ? open.delete(t.dataset.toggle) : open.add(t.dataset.toggle); render(); return; }
    const o = e.target.closest('[data-open]');
    if (o) { ctx.go(chatHash(o.dataset.open, o.dataset.on)); return; }
    const p = e.target.closest('[data-goparent]');
    if (p) goParent();
  });

  function render() {
    const parent = sessions.get(parentId);
    const child = parent && childrenOf(parent).find((c) => c.id === agentId);
    const conv = childConvOf(parentId, agentId);
    const st = child ? childStatus(child) : { label: conv.turns.length ? 'Ended' : 'Unavailable', tone: 'muted' };
    const name = (child && (child.description || child.type)) || 'Subagent';
    $('[data-island]').innerHTML = `<span class="dot t-${st.tone}"></span><span class="tt"><span class="pj">↳ </span>${esc(name)}</span>` +
      (child && child.model ? `<span class="mchip">${mark(parent ? providerOf(parent) : 'claude', 's12')}${esc(modelName(child.model).split(' ')[0])}</span>` : '');
    const crumb = `<button class="crumb" data-goparent><span class="peer">${ic('bot', 's12')}Subagent</span>of <b>${esc(parent ? titleOf(parent) : 'its parent')}</b>${ic('chevron-right', 's12')}</button>`;
    const task = child && (child.prompt || child.description)
      ? `<div class="toolcard"><div class="overline">Task from parent</div><div class="quote big">${esc(child.prompt || child.description)}</div></div>` : '<div hidden></div>';
    const shape = { working: child && childActive(child) && st.tone !== 'warning', waiting: st.tone === 'warning', simple: simpleChat() };
    const today = dayOf(Date.now()), marks = [];
    const body = transcriptBlocks(conv.turns, { ...shape, s: { sessionId: parentId + '/' + agentId, cwd: parent && parent.cwd, hub: parent && parent.hub }, open, marks, said: match.wanted, editedByKey, lines: chatLines(chatRows(conv.turns, shape), { today }), today });
    if (!body.length) body.push(conv.loaded ? `<div class="empty"><p>${esc(conv.error || 'Nothing to show yet.')}</p></div>` : `<div class="empty">${spinner()}<p>Loading…</p></div>`);
    patchBlocks(tx, [crumb, task, ...body]);
    tickWorked(tx);
    pin.after();
    const elapsed = child && child.startedAt ? fmtElapsed((child.completedAt || Date.now()) - child.startedAt) : '';
    $('[data-line]').innerHTML = child && childActive(child) && st.label === 'Working'
      ? `${spinner()}<span>Working${elapsed ? ' · ' + esc(elapsed) : ''}</span><span class="r">Clear when finished</span>`
      : `<span class="t-${st.tone}">${esc(st.label)}</span>${elapsed ? `<span>· ${esc(elapsed)}</span>` : ''}`;
    if (match.seeking) match.update(marks, { loaded: conv.loaded, error: conv.error, at: conv.at }, conv.turns);
  }

  let timer = null, dead = false;
  const poll = async () => {
    await fetchChild(parentId, agentId);
    if (dead) return;
    const parent = sessions.get(parentId);
    const child = parent && childrenOf(parent).find((c) => c.id === agentId);
    timer = setTimeout(poll, child && childActive(child) ? 1500 : 10000);
  };
  const tick = setInterval(() => tickWorked(tx), 1000);
  poll();
  render();
  if (!match.landed) pin.pin();
  return {
    update(ids) { if (ids.has('*') || ids.has(parentId)) render(); },
    destroy() { dead = true; clearTimeout(timer); clearInterval(tick); match.destroy(); ro.disconnect(); if (held) watchConversation(''); },
  };
}
