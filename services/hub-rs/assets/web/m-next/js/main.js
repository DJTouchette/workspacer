// /m-next entry: the router, the viewport plumbing ported from /m, and the
// wiring between the bus, the store and whichever screen is showing.
//
// Routes (hash, so the phone's back gesture works):
//   #/                    Sessions        #/new[?cwd=]   New agent
//   #/s/<id>              Chat            #/history      Session history
//   #/s/<id>/a/<agent>    Subagent view   #/projects  #/jobs  #/settings  #/briefs
//   #/machines            Other machines this phone is paired with
//   #/tickets[/<id>]      Ticket changes agents propose
//   #/pr?u=<address>[&s=<id>]  A pull request    #/pr/new?s=<id>  Open one
//   #/prs                 Pull requests that wait for you, and yours
import { bus, start, on as onBus, machines } from './bus.js';
import * as others from './machines.js';
import { onChange, changed, seeded, sessions, peers, isBlocked, siteAsk, isLive, online, linkedAs, hubOf, upToDate } from './store.js';
import { apply as applyTheme } from './theme.js';
import { registerSW, onOpenAgent, onOpenTicket, onShellUpdate, closeSettled, sameMachines } from './push.js';
import { closeSheet, closeOverlay, popped, backSteps, nav } from './ui.js';
import * as sessionsView from './views/sessions.js';
import * as chatView from './views/chat.js';
import * as childView from './views/child.js';
import * as newView from './views/newagent.js';
import * as historyView from './views/history.js';
import * as projectsView from './views/projects.js';
import * as jobsView from './views/jobs.js';
import * as ticketsView from './views/tickets.js';
import * as pullView from './views/pull.js';
import * as newPullView from './views/newpull.js';
import * as pullsView from './views/pulls.js';
import * as settingsView from './views/settings.js';
import * as briefsView from './views/briefs.js';
import * as machinesView from './views/machines.js';
import { tokenGate, machineGate } from './views/gate.js';

applyTheme();
const app = document.getElementById('app');
let view = null;
let viewKey = '';
let depth = 0;   // in-app navigations this session, so Back never leaves the app

function parse() {
  const raw = location.hash.replace(/^#/, '') || '/';
  const [path, query = ''] = raw.split('?');
  const parts = path.split('/').filter(Boolean).map(decodeURIComponent);
  return { parts, params: new URLSearchParams(query), key: raw };
}

const ctx = {
  go(hash, replace = false) {
    closeSheet();
    if (replace) { location.replace(location.pathname + location.search + hash); return; }
    depth++;
    location.hash = hash;
  },
  back() {
    closeSheet();
    if (depth > 0) { depth--; history.go(-backSteps()); }
    else location.replace(location.pathname + location.search + '#/');
  },
};
nav.go = ctx.go;

function route() {
  closeOverlay();
  if (bus.machinePaused && !machines.size) { destroy(); viewKey = 'machine'; machineGate(app); return; }
  if (!bus.token) { destroy(); viewKey = 'gate'; tokenGate(app); return; }
  const { parts, params, key } = parse();
  if (key === viewKey && view) return;
  destroy();
  viewKey = key;
  const [head, id, sub, agent] = parts;
  // Each screen in an element of its own, which goes with it: a listener it
  // left on a shared one would act for a chat that is no longer open.
  const place = document.createElement('div');
  app.replaceChildren(place);
  if (head === 's' && id && sub === 'a' && agent) view = childView.mount(place, ctx, id, agent, params);
  else if (head === 's' && id) view = chatView.mount(place, ctx, id, params);
  else if (head === 'new') view = newView.mount(place, ctx, params);
  else if (head === 'history') view = historyView.mount(place, ctx, params);
  else if (head === 'projects') view = projectsView.mount(place, ctx);
  else if (head === 'jobs') view = jobsView.mount(place, ctx);
  else if (head === 'tickets') view = ticketsView.mount(place, ctx, id || '');
  else if (head === 'pr') view = (id === 'new' ? newPullView : pullView).mount(place, ctx, params);
  else if (head === 'prs') view = pullsView.mount(place, ctx);
  else if (head === 'settings') view = settingsView.mount(place, ctx);
  else if (head === 'machines') view = machinesView.mount(place, ctx);
  else if (head === 'briefs') view = briefsView.mount(place, ctx);
  else view = sessionsView.mount(place, ctx);
}
function destroy() {
  if (view && view.destroy) view.destroy();
  view = null;
}

window.addEventListener('popstate', popped);
window.addEventListener('hashchange', () => { popped(); route(); });
// Escape closes whatever sits on top (a sheet, or the expanded island).
document.addEventListener('keydown', (e) => {
  if (e.key !== 'Escape') return;
  const overlay = document.getElementById('overlay');
  if (!overlay || overlay.hidden) return;
  e.preventDefault();
  if (overlay.classList.contains('menu')) overlay.querySelector('[data-x]')?.click();
  else closeSheet();
});
onChange((ids) => { if (view && view.update) view.update(ids); });
/** Whether session `id` waits on nobody any more, as far as this phone can
 *  tell now: one it does not have may be a linked machine's. */
function settled(id) {
  const s = sessions.get(id);
  if (!s) return bus.connected && seeded && !peers.length && !machines.size;
  return online(s) && upToDate(hubOf(s)) && !(isLive(s) && (isBlocked(s) || siteAsk(s) || String(s.ambientState || '').startsWith('waiting')));
}
onChange(() => { if (seeded || machines.size) closeSettled(settled); if (machines.size) sameMachines(linkedAs); });
// The others are used through this page: not without its own machine's say.
onBus('unauthorized', () => { others.stop(); route(); });
onBus('hello', () => others.start());
onBus('paused', route);
// Known only once read: with one of them there is more to show than the gate.
onBus('other', () => { if (viewKey === 'machine' && machines.size) route(); });
onBus('state', () => { if (!view) route(); });
onBus('hello', () => changed());

// A notification tap (or /m-next/?agent=<id>) names a session to open.
const qs = new URLSearchParams(location.search);
// One about a proposed ticket change (?ticket=<id>) opens that instead.
let pendingAgent = qs.get('agent') || '';
let pendingTicket = qs.get('ticket') || '';
function openPending() {
  if (pendingTicket && bus.token) {
    const id = pendingTicket; pendingTicket = pendingAgent = '';
    ctx.go('#/tickets/' + encodeURIComponent(id));
    return;
  }
  if (!pendingAgent || !bus.token) return;
  const id = pendingAgent; pendingAgent = '';
  ctx.go('#/s/' + encodeURIComponent(id));
}
onOpenAgent((id) => { pendingAgent = id; openPending(); });
onOpenTicket((id) => { pendingTicket = id; openPending(); });
if (pendingAgent || pendingTicket) {
  // Drop ?agent= and ?ticket= so a reload does not reopen it.
  qs.delete('agent');
  qs.delete('ticket');
  // The screen it names is where this start opens, so what that screen shows
  // is read with the first connection rather than after it.
  const at = pendingTicket ? '#/tickets/' + encodeURIComponent(pendingTicket) : '#/s/' + encodeURIComponent(pendingAgent);
  pendingAgent = pendingTicket = '';
  history.replaceState(null, '', location.pathname + (qs.toString() ? '?' + qs : '') + at);
}

// ── viewport (ported from /m) ─────────────────────────────────────────────
// --vh is the VISUAL viewport height: excludes stale standalone chrome and the
// software keyboard; when iOS scrolls the window to reveal a focused input we
// follow that offset instead of leaving a keyboard-shaped void. The iOS 26
// standalone "dead strip" below the paintable area zeroes the bottom safe area.
const standalone = navigator.standalone === true || (window.matchMedia && matchMedia('(display-mode: standalone)').matches);
let lvhCache = { key: '', v: 0 };
const probeLvh = () => {
  const key = innerWidth + 'x' + innerHeight;
  if (lvhCache.key !== key) {
    const p = document.createElement('div');
    p.style.cssText = 'position:fixed;left:-9999px;top:0;width:10px;height:100lvh;visibility:hidden;';
    document.body.appendChild(p);
    lvhCache = { key, v: p.offsetHeight };
    p.remove();
  }
  return lvhCache.v;
};
let maxVH = innerHeight;
function applyViewport() {
  const vv = window.visualViewport;
  maxVH = Math.max(maxVH, innerHeight);
  const h = Math.round(vv ? vv.height : innerHeight);
  const off = vv ? Math.max(0, Math.round(vv.offsetTop)) : 0;
  const deadStrip = standalone ? Math.max(0, probeLvh() - innerHeight) : 0;
  document.body.classList.toggle('dead-strip', deadStrip > 20);
  document.documentElement.style.setProperty('--vh', h + 'px');
  app.style.transform = off ? `translateY(${off}px)` : '';
  document.body.classList.toggle('kb', innerHeight - h > 80);
}
// WebKit standalone bug: the first keyboard can leave the viewport ~80pt short
// until a synchronous reflow of the full-height shell makes it re-measure.
function healViewport() {
  if (!standalone) return;
  const vv = window.visualViewport;
  if (vv && innerHeight - vv.height > 80) return;
  if (maxVH - innerHeight <= 4) return;
  const scrollers = [...app.querySelectorAll('.scrolly')].map((el) => [el, el.scrollTop]);
  app.style.display = 'none';
  void app.offsetHeight;
  app.style.display = '';
  for (const [el, top] of scrollers) el.scrollTop = top;
  applyViewport();
}
document.addEventListener('focusout', () => setTimeout(healViewport, 140));
addEventListener('resize', applyViewport);
addEventListener('orientationchange', applyViewport);
if (window.visualViewport) {
  visualViewport.addEventListener('resize', applyViewport);
  visualViewport.addEventListener('scroll', applyViewport);
}
const remeasure = () => { applyViewport(); setTimeout(applyViewport, 350); setTimeout(healViewport, 400); };
document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'visible') remeasure(); });
addEventListener('pageshow', remeasure);
applyViewport();

// A new shell is installed: load it at a moment nobody is looking, so the
// next time the app is opened it is simply the new client. Never over
// something half-written (a message to a session is kept, see `drafts`).
let shellStale = false;
function reloadIfUnseen() {
  if (!shellStale || document.visibilityState !== 'hidden') return;
  const el = document.activeElement;
  if (el && (el.tagName === 'TEXTAREA' || el.tagName === 'INPUT') && el.value) return;
  location.reload();
}
onShellUpdate(() => { shellStale = true; reloadIfUnseen(); });
document.addEventListener('visibilitychange', reloadIfUnseen);

registerSW();
route();
// They wait for nothing here: this page's own machine may be the one that is off.
if (bus.token) others.start();
start().then((error) => {
  route();
  if (bus.token) others.start(); else others.stop();
  if (error) document.querySelector('[data-error]')?.replaceChildren(error);
});
onBus('open', openPending);
