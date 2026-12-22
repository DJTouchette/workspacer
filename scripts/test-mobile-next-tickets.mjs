#!/usr/bin/env node
// Ticket changes on the phone (docs/tickets.md), /m-next's js/tickets.js and
// js/views/tickets.js against a scripted hub:
//   - the list is read only where the owner lets this device decide; without
//     that the count and where to decide, and no button
//   - Approve sends the revision on the card, once; nothing else is sent
//     while one is under way, and a lost answer reads the list instead of
//     sending again
//   - a right taken away, and a connection lost, end the deciding at once
//   - an agent's text is text: no markup, invisible characters spelled out,
//     and only a web address becomes a link
//   - a decision button takes no tap until it has sat still for a moment
import path from 'node:path';
import { mock } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const JS = path.join(ROOT, 'services/hub-rs/assets/web/m-next/js');
mock.timers.enable({ apis: ['setTimeout', 'setInterval', 'Date'], now: Date.UTC(2026, 11, 17) });

const calls = [], replies = new Map();
const reply = (method, fn) => replies.set(method, fn);
const SILENT = Symbol('no answer');
let socket = null;
class FakeSocket {
  static CONNECTING = 0; static OPEN = 1; static CLOSED = 3;
  constructor() {
    this.readyState = 0; socket = this;
    setTimeout(() => { this.readyState = 1; this.onopen && this.onopen(); this.frame({ op: 'hello', scope: 'operator', methods: ['*'] }); }, 0);
  }
  frame(f) { this.onmessage && this.onmessage({ data: JSON.stringify(f) }); }
  send(text) {
    const f = JSON.parse(text);
    if (f.op === 'subscribe') { this.topics = f.topics; return; }
    if (f.op !== 'call') return;
    calls.push({ method: f.method, params: f.params });
    const fn = replies.get(f.method);
    let out;
    try { const result = fn ? fn(f.params) : null; if (result === SILENT) return; out = { op: 'result', id: f.id, result }; }
    catch (e) { out = { op: 'error', id: f.id, error: e.message }; }
    setTimeout(() => this.frame(out), 0);
  }
  close() { this.readyState = 3; }
}
const target = () => ({ addEventListener() {} });
const kept = new Map();
globalThis.WebSocket = FakeSocket;
globalThis.location = { search: '', hash: '', protocol: 'https:', host: 'hub.example', hostname: 'hub.example', pathname: '/m-next/' };
globalThis.localStorage = { getItem: (k) => (kept.has(k) ? kept.get(k) : null), setItem: (k, v) => kept.set(k, String(v)), removeItem: (k) => kept.delete(k) };
globalThis.document = Object.assign(target(), { visibilityState: 'visible', getElementById: () => null, createElement: () => ({}) });
globalThis.window = target();
globalThis.requestAnimationFrame = (fn) => setTimeout(fn, 16);
const notifications = ['p1', 'gone', ''].map((proposalId) => ({ data: { proposalId }, closed: false, close() { this.closed = true; } }));
Object.defineProperty(globalThis, 'navigator', { configurable: true, value: {
  userAgent: 'iPhone', serviceWorker: { addEventListener() {}, getRegistrations: async () => [{ getNotifications: async () => notifications }] },
} });

const settle = async (ms = 50) => {
  for (let left = ms; left > 0; left -= 10) {
    mock.timers.tick(Math.min(10, left));
    for (let i = 0; i < 5; i++) await new Promise((r) => setImmediate(r));
  }
};
const failures = [];
let checks = 0;
const check = (name, ok, detail = '') => { checks++; if (!ok) failures.push(name + (detail ? ': ' + detail : '')); };
const sent = (method) => calls.filter((c) => c.method === method);
const event = (hub) => socket.frame({ op: 'event', event: { type: 'tickets.proposalsChanged', data: {}, ...(hub ? { hub } : {}) } });

const proposal = (over = {}) => ({
  id: 'p1', revision: 'r1', session: { id: 's1', name: 'fixer', project: 'web' }, reason: 'It is done',
  write: { op: 'comment', key: 'WEB-7', body: 'All good' }, shown: { title: 'Login', url: 'https://jira.example/browse/WEB-7' },
  state: 'pending', created: 1, updated: 1, ...over,
});
let may = false, rows = [proposal(), proposal({ id: 'p0', state: 'withdrawn' })];
const open = () => rows.filter((p) => ['pending', 'failed', 'uncertain'].includes(p.state));
reply('tickets.proposalStatus', () => ({ waiting: open().length, sessions: open().length ? { s1: open().length } : {}, mayDecide: may }));
reply('tickets.proposals', () => { if (!may) throw new Error('not allowed'); return { proposals: rows }; });

const T = await import(pathToFileURL(path.join(JS, 'tickets.js')).href);
const V = await import(pathToFileURL(path.join(JS, 'views/tickets.js')).href);
const { connect, bus } = await import(pathToFileURL(path.join(JS, 'bus.js')).href);
const buttons = (html) => (html.match(/<button/g) || []).length;

// 1. Without the right: that one waits and where, never a button.
connect();
await settle();
check('the change topic is subscribed', socket.topics.includes('tickets.proposalsChanged'));
check('the count is known', T.waiting() === 1 && T.waitingIn('s1') === 1 && !T.mayDecide());
check('the proposals are not asked for', sent('tickets.proposals').length === 0);
check('it says where to decide', /1 ticket change waits/.test(V.whereHtml()) && /desktop app/.test(V.whereHtml()) && buttons(V.whereHtml()) === 0);
bus.scope.name = 'triage';
check('a triage phone hears it needs Full control', /Full control/.test(V.whereHtml()));
bus.scope.name = 'operator';

// 2. The owner grants it: the hub says so and the list appears.
may = true;
event('peer');
await settle();
check('a linked machine\'s event is not ours', !T.mayDecide());
event();
await settle();
check('a grant shows the list', T.mayDecide() && T.list.length === 2 && T.list.at(-1).id === 'p1');
check('a notification about what no longer waits leaves the screen', notifications[1].closed && !notifications[0].closed && !notifications[2].closed);
const card = V.cardHtml(T.find('p1'));
check('the card says all', /Comment on WEB-7/.test(card) && /All good/.test(card) && /It is done/.test(card) && /fixer · web/.test(card) && /Approve and post/.test(card), card);

// 3. Approve: what the card shows, once, and nothing beside it.
reply('tickets.approveProposal', () => SILENT);
const button = (dataset, held) => ({ dataset, hasAttribute: (a) => (a === 'data-tk-held' ? !!held : a.replace(/^data-/, '').replace(/-(\w)/g, (_, c) => c.toUpperCase()) in dataset) });
let stays = '';
check('a held button takes no tap', V.cardClick(button({ id: 'p1', tkApprove: 'r1' }, true), (id) => { stays = id; }) && sent('tickets.approveProposal').length === 0 && !stays);
V.cardClick(button({ id: 'p1', tkApprove: 'r1' }), (id) => { stays = id; });
V.cardClick(button({ id: 'p1', tkApprove: 'r1' }), () => {});
await settle();
check('one approve, of the revision shown', JSON.stringify(sent('tickets.approveProposal').map((c) => c.params)) === '[{"id":"p1","revision":"r1"}]' && stays === 'p1');
check('no button while it is sent', buttons(V.cardHtml(T.find('p1'))) === 0 && /Sending to Jira/.test(V.cardHtml(T.find('p1'))));
check('nothing else is sent meanwhile', (await T.reject('p1', 'no')) === false && sent('tickets.rejectProposal').length === 0);

// 4. The connection goes before the answer: read, never sent again.
rows = [proposal({ state: 'applied', outcome: { outcome: 'done', key: 'WEB-7', url: 'https://jira.example/c/1' }, decidedBy: { by: 'device', name: 'iPhone (paired 3 Dec 2026)' } })];
socket.onclose({ code: 1006 });
await settle(10);
check('a lost answer says so', /Nothing is sent again/.test(T.notes.get('p1') || ''));
check('nothing can be decided offline', T.stale && (await T.approve('p1', 'r1')) === false);
connect();
await settle();
check('reconnected: read again, not sent again', sent('tickets.approveProposal').length === 1 && T.find('p1').state === 'applied');
const done = V.cardHtml(T.find('p1'), { more: 1 });
check('the outcome, who decided, and the link', /Posted on WEB-7/.test(done) && /Decided from iPhone \(paired 3 Dec 2026\)/.test(done) && /href="https:\/\/jira\.example\/c\/1"/.test(done), done);
check('and no old alarm beside it', !/role="alert"/.test(done));
check('the next one waits for a press', /data-tk-next/.test(done) && !/data-tk-approve/.test(done));

// 5. Changed meanwhile: refused, and the new content is what stands there.
rows = [proposal()];
event();
await settle();
reply('tickets.approveProposal', () => { rows = [proposal({ revision: 'r2', edited: true, write: { op: 'comment', key: 'WEB-7', body: 'Other words' } })]; throw new Error('this proposal changed; look at it again'); });
await Promise.all([T.approve('p1', 'r1'), settle()]);
const changedCard = V.cardHtml(T.find('p1'));
check('the changed proposal is shown with why', /Other words/.test(changedCard) && /changed; look/.test(changedCard) && /data-tk-approve="r2"/.test(changedCard), changedCard);

// 6. Reject with a reason.
reply('tickets.rejectProposal', (p) => { rows = [proposal({ state: 'rejected', rejection: p.reason, decidedBy: { by: 'computer' } })]; return rows[0]; });
await Promise.all([T.reject('p1', 'too early'), settle()]);
const rejected = V.cardHtml(T.find('p1'));
check('the reason goes along', sent('tickets.rejectProposal')[0].params.reason === 'too early' && /The agent is told: too early/.test(rejected) && /Decided on the computer/.test(rejected));

// 7. An uncertain one is looked up, not approved again.
const unsure = V.cardHtml(proposal({ state: 'uncertain', outcome: { outcome: 'uncertain', message: 'No answer', url: '' } }));
check('uncertain: no approve', /It is in Jira/.test(unsure) && /Put away/.test(unsure) && !/data-tk-approve/.test(unsure));

// 8. The agent's text is data.
const nasty = V.cardHtml(proposal({
  reason: '<img src=x onerror=alert(1)>', session: { id: 's1', name: '"><script>x</script>' },
  write: { op: 'create', project: 'WEB', issueType: '1', title: 'pay \u202eevil', description: '[a](javascript:alert(1)) \u{E0041}\u200b', fields: {} },
  shown: { url: 'javascript:alert(1)', issueType: 'Bug', fields: [{ name: '<b>Team</b>', value: '<i>x</i>\n\ttab' }] },
}));
check('no markup of its own', !/<img|<script|<b>Team|<i>x/.test(nasty), nasty);
check('what is not seen is spelled out', /\[U\+202E\]/.test(nasty) && /\[U\+E0041\]/.test(nasty) && /\[U\+200B\]/.test(nasty));
check('only a web address is a link', !/href=/.test(nasty));
check('every field', /Team/.test(nasty) && /Create a Bug in WEB/.test(nasty) && /Title/.test(nasty) && /Description/.test(nasty));
const moved = V.cardHtml(proposal({ write: { op: 'transition', key: 'WEB-7', transitionId: '31' }, shown: { from: 'To do', to: 'Done', url: '' } }));
check('from and to', /To do/.test(moved) && /<b>Done<\/b>/.test(moved) && /Move WEB-7 to Done/.test(moved));

// 9. The right is taken away while the card is open.
rows = [proposal()];
event();
await settle();
check('it waits again', T.mayDecide() && !!T.next('s1'));
may = false;
event();
await settle();
check('revoked: nothing left to press', !T.mayDecide() && T.list === null && T.next('s1') === undefined && T.waiting() === 1);

// 10. A button that has just appeared, or moved, is held for a moment.
{
  const at = { top: 100, left: 0 }, held = new Set();
  const b = {
    dataset: { tkApprove: 'r1' }, disabled: false, classList: { add() {}, remove() {} },
    closest: () => ({ dataset: { tkKey: 'p1 r1' } }), getBoundingClientRect: () => ({ ...at }),
    setAttribute: (a) => held.add(a), removeAttribute: (a) => held.delete(a),
  };
  const s = V.settler({ querySelectorAll: () => [b] });
  s.after();
  check('new: held', held.size === 1);
  await settle(800);
  check('sat still: free', held.size === 0);
  s.after();
  check('unmoved: stays free', held.size === 0);
  at.top = 40; s.after();
  check('moved: held again', held.size === 1);
  s.stop();
}

if (failures.length) { console.error('test-mobile-next-tickets: FAIL\n  ' + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-tickets: ok (${checks} checks)`);
process.exit(0);
