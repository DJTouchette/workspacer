#!/usr/bin/env node
// Pull requests on the phone (/m-next's js/pulls.js) against a scripted hub:
// what is posted is posted once, a lost answer is not called a failure, the
// newest read wins, and a branch's machine is the one asked to open one.
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const JS = path.join(ROOT, 'services/hub-rs/assets/web/m-next/js');
const calls = [], replies = new Map(), slow = new Map();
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
    if (f.op !== 'call') return;
    calls.push({ method: f.method, params: f.params });
    const fn = replies.get(f.method);
    if (fn === null) return;
    setTimeout(() => { try { this.frame({ op: 'result', id: f.id, result: fn ? fn(f.params) : null }); } catch (e) { this.frame({ op: 'error', id: f.id, error: e.message }); } }, slow.has(f.method) ? slow.get(f.method)() : 0);
  }
  close() { this.readyState = 3; }
}
const target = () => ({ addEventListener() {} });
const kept = new Map();
globalThis.WebSocket = FakeSocket;
globalThis.location = { search: '', hash: '', protocol: 'https:', host: 'hub.example', hostname: 'hub.example', pathname: '/m-next/' };
globalThis.history = { state: null, pushState() {}, back() {} };
globalThis.localStorage = { getItem: (k) => kept.get(k) ?? null, setItem: (k, v) => kept.set(k, v), removeItem: (k) => kept.delete(k) };
globalThis.document = Object.assign(target(), { visibilityState: 'visible', getElementById: () => null, createElement: () => ({}) });
globalThis.window = target();
globalThis.requestAnimationFrame = (fn) => setTimeout(fn, 0);

const settle = () => new Promise((r) => setTimeout(r, 30));
const failures = [];
let checks = 0;
const check = (name, ok, detail = '') => { checks++; if (!ok) failures.push(name + (detail ? ': ' + (typeof detail === 'string' ? detail : JSON.stringify(detail)) : '')); };
const of = (method) => calls.filter((c) => c.method === method).map((c) => c.params);
const load = (name) => import(pathToFileURL(path.join(JS, name)).href);

const { connect, bus } = await load('bus.js');
const { drafts, sessionHub } = await load('store.js');
const pulls = await load('pulls.js');
connect(); await settle();

const url = 'https://github.com/o/r/pull/7';
const pr = { url, provider: 'github', repo: 'o/r', number: 7, title: 'Retry', state: 'open', sourceBranch: 'fix', targetBranch: 'main' };
replies.set('pr.get', () => ({ ...pr }));
replies.set('pr.threads', () => ({ threads: [{ id: 't1', resolvable: true, comments: [] }, null, {}], truncated: true }));
const p = pulls.pullOf(url, 'github');
await pulls.load(p);
check('details and threads are read', p.details.number === 7 && p.threads.list.length === 1 && p.threads.truncated && !p.loading);
check('one address is one pull request', pulls.pullOf('HTTPS://github.com/o/r/pull/7/') === p);
check('and only a web address is one', pulls.web('javascript:alert(1)') === '' && pulls.pullOf('javascript:1').url === '');

// ── posting ───────────────────────────────────────────────────────────────
const draft = pulls.replyDraft(p, 't1');
drafts.set(draft, 'Done');
replies.set('pr.reply', () => { throw new Error('the token may not write'); });
check('a refused reply keeps its text and says why', !await pulls.reply(p, 't1', 'Done') && drafts.get(draft) === 'Done' && /Not posted: the token/.test(p.said.get('t1')[1]));
replies.set('pr.reply', () => { throw new Error('call timed out; outcome is unknown, do not automatically retry'); });
await pulls.reply(p, 't1', 'Done');
check('the hub not knowing is no refusal', p.said.get('t1')[0] === 'warning' && /may have been posted/.test(p.said.get('t1')[1]), p.said.get('t1'));
replies.set('pr.reply', () => ({ ok: true })); calls.length = 0;
const twice = await Promise.all([pulls.reply(p, 't1', 'Done'), pulls.reply(p, 't1', 'Done')]);
check('two taps are one reply', twice.join() === 'true,false' && of('pr.reply').length === 1 && JSON.stringify(of('pr.reply')[0]) === JSON.stringify({ url, provider: 'github', threadId: 't1', body: 'Done' }), of('pr.reply'));
check('its text goes, and what is there is read', !drafts.has(draft) && !p.said.has('t1') && of('pr.threads').length === 1);
drafts.set(pulls.commentDraft(p), 'One, and more'); replies.set('pr.comment', () => ({ ok: true }));
await pulls.comment(p, 'One');
check('what was typed since stays', drafts.get(pulls.commentDraft(p)) === 'One, and more');
drafts.set(draft, 'Slow'); replies.set('pr.reply', null); calls.length = 0;
const going = pulls.reply(p, 't1', 'Slow'); await settle();
socket.readyState = 3; socket.onclose && socket.onclose({}); await going;
check('a lost answer may have been posted', p.said.get('t1')[0] === 'warning' && /may have been posted/.test(p.said.get('t1')[1]) && drafts.get(draft) === 'Slow' && of('pr.reply').length === 1, p.said.get('t1'));
check('what was known is kept offline', p.details.number === 7 && /connection/.test(p.error));
check('offline, nothing is posted and that is said', !await pulls.comment(p, 'Now') && /not connected/.test(p.said.get('comment')[1]) && !of('pr.comment').some((c) => c.body === 'Now'));
connect(); await settle();
check('connected again', bus.connected);

// ── reads ─────────────────────────────────────────────────────────────────
let asked = 0, drawn = '';
p.redraw = () => { drawn = p.details.title; };
slow.set('pr.get', () => (asked === 0 ? 40 : 0));
const old = pulls.load(p); asked = 1;
replies.set('pr.get', () => ({ ...pr, title: asked++ === 1 ? 'New' : 'Old' }));
await Promise.all([old, pulls.load(p)]);
check('what is drawn is what is known', drawn === 'New', drawn);
check('the newest read is shown', p.details.title === 'New' && !p.error && !p.loading);

// ── a stranger's text ─────────────────────────────────────────────────────
const { renderMarkdown } = await load('markdown.js');
check('quotes in quotes end somewhere', renderMarkdown('>'.repeat(20000) + ' deep').includes('deep') && renderMarkdown('> > two').split('<blockquote>').length === 3);

// ── finishing one ─────────────────────────────────────────────────────────
const fin = await load('finish.js');
const merge = { head: 'a'.repeat(40), target: 'main', state: 'ready', methods: ['squash', 'merge'], canSchedule: false, queue: false };
const whole = { ...pr, headCommit: 'a'.repeat(40), merge };
replies.set('pr.get', () => JSON.parse(JSON.stringify(whole)));
const m = pulls.pullOf('https://github.com/o/r/pull/8', 'github');
await pulls.load(m);
const f = fin.finishOf(m);
f.asked = fin.mergeNow(m);
check('a merge is asked about first', fin.askedStill(m).method === 'squash' && fin.askedStill(m).target === 'main');
for (const [what, change] of [['commit', { headCommit: 'b'.repeat(40) }], ['target', { merge: { ...merge, target: 'next' } }], ['checks', { merge: { ...merge, state: 'checks' } }], ['obstacle', { merge: { ...merge, state: 'conflicts' } }]]) {
  const was = m.details; m.details = { ...was, ...change };
  check(`the question goes when its ${what} changed`, !fin.askedStill(m));
  m.details = was;
}
calls.length = 0; replies.set('pr.merge', () => ({ status: 'merged' }));
await Promise.all([fin.finish(m, fin.askedStill(m)), fin.finish(m, fin.mergeNow(m))]);
const sent = of('pr.merge');
check('two taps are one merge, of the commit shown', sent.length === 1 && sent[0].commit === 'a'.repeat(40) && sent[0].method === 'squash' && sent[0].target === 'main' && sent[0].overChecks === false && sent[0].action === 'now' && /^[0-9a-f-]{36}$/.test(sent[0].requestId), sent);
check('and it is read again', f.note[1] === 'Merged.' && of('pr.get').length === 1 && !f.busy);
replies.set('pr.merge', () => ({ status: 'moved', head: 'c'.repeat(40) }));
await fin.finish(m, fin.mergeNow(m));
check('a commit pushed meanwhile stops it', /Nothing was done: new commits arrived, and its head is ccccccc now/.test(f.note[1]) && !f.unsure, f.note);
for (const [what, answer] of [['a lost answer', () => { throw new Error('call timed out; outcome is unknown, do not automatically retry'); }], ['one this page does not know', () => ({ status: 'other' })]]) {
  replies.set('pr.merge', answer); calls.length = 0;
  await fin.finish(m, fin.mergeNow(m));
  check(`${what} is not called a failure`, f.unsure && /not certain/.test(f.note[1]) && !fin.mayAct(m), f.note);
  await fin.finish(m, fin.mergeNow(m));
  check('and nothing more is sent until somebody looks', of('pr.merge').length === 1);
  await fin.lookAgain(m);
  check('looking again gives the buttons back', !f.unsure && !f.note && fin.mayAct(m));
}
replies.set('pr.merge', () => { throw new Error('the branch is protected'); });
await fin.finish(m, fin.mergeNow(m));
check('a refusal says why', f.note[0] === 'error' && /Nothing was done: the branch is protected/.test(f.note[1]));
check('a queue is not merged past', !fin.mergeNow({ ...m, details: { ...whole, merge: { ...merge, queue: true } } }) && !fin.offers({ ...whole, state: 'merged' }));

const r = fin.reviewOf(m), rkey = fin.reviewDraft(m);
check('a comment needs words, an approval none', !fin.maySubmit(m) && ((r.verdict = 'approve'), fin.maySubmit(m)));
r.verdict = 'request-changes'; drafts.set(rkey, 'One leak');
m.details = { ...m.details, headCommit: 'b'.repeat(40) };
check('new commits have to be looked at first', !fin.maySubmit(m) && fin.movedTo(m) === 'b'.repeat(40));
whole.headCommit = 'b'.repeat(40);
fin.reviewNewest(m);
calls.length = 0; replies.set('pr.submitReview', () => { throw new Error('call timed out; outcome is unknown, do not automatically retry'); });
await fin.submitReview(m);
const review = of('pr.submitReview')[0];
check('a review names the commit it is for', review.commit === 'b'.repeat(40) && review.verdict === 'request-changes' && review.body === 'One leak');
check('one without an answer is kept, and not sent again', fin.unanswered(m) === review.requestId && drafts.get(rkey) === 'One leak' && !fin.maySubmit(m) && kept.get('wks.m-next.reviews-sent').includes(review.requestId));
await fin.submitReview(m);
check('not by another tap either', of('pr.submitReview').length === 1);
replies.set('pr.submitReview', () => ({ status: 'unknown' }));
await fin.checkReview(m);
check('the hub is asked about that one', of('pr.submitReview')[1].check === true && of('pr.submitReview')[1].requestId === review.requestId && r.ask && !!fin.unanswered(m));
replies.set('pr.submitReview', () => ({ status: 'submitted' }));
await fin.checkReview(m);
check('and once it is there the words go', !fin.unanswered(m) && !drafts.has(rkey) && r.note[0] === 'success');
drafts.set(rkey, 'Again'); replies.set('pr.submitReview', () => ({ status: 'moved', head: 'd'.repeat(40) }));
await fin.submitReview(m);
check('a review of an older commit is not submitted', !fin.unanswered(m) && drafts.get(rkey) === 'Again' && fin.movedTo(m) === 'd'.repeat(40));
const spaces = ' '.repeat(60000), wide = 20000;
for (const [what, words] of [['a heading', `# a${spaces}b`], ['a heading of #s', `# ${'#'.repeat(30000)} ${'#'.repeat(30000)}x`], ['a table', `${'|'.repeat(wide)}\n|${'-|'.repeat(wide - 2)}\n${'|\n'.repeat(wide)}`], ['a line under a bar', `a|\n${spaces}x`], ['a line under a bar, with a dash', `a|\n-${spaces}x`],
  ['a rule', `- -${spaces}x`], ['stars', '**a '.repeat(16000)], ['brackets', '[a]('.repeat(16000)], ['ticks', '`a '.repeat(2700) + '\n\n' + '~~a_*'.repeat(1600)], ['lists', Array.from({ length: 340 }, (_, i) => `${' '.repeat(i)}- x`).join('\n')]]) {
  const from = performance.now(), html = renderMarkdown(words), took = performance.now() - from;
  check(`${what} cannot stop the page`, took < 1500 && html.length < 4e6, `${Math.round(took)} ms, ${html.length} long`);
}
check('headings and tables still are', renderMarkdown('## One ##') === '<h2>One</h2>' && renderMarkdown('# C#') === '<h1>C#</h1>' && (renderMarkdown('|a|b|\n|-|:-:|\n|1|').match(/<td/g) || []).length === 2 && !renderMarkdown('a|b\n-').includes('<table'));

// ── after a review or a merge ─────────────────────────────────────────────
// Said once it is there, by the hub or the user.
r.verdict = 'approve'; r.commit = ''; r.head = ''; drafts.set(rkey, 'First'); replies.set('pr.submitReview', () => { throw new Error('timeout'); });
await fin.submitReview(m);
check('one lost is known by any spelling of its address', !!fin.unanswered({ url: m.url.toUpperCase().replace('HTTPS', 'https') + '/' }));
drafts.set(rkey, 'Second thoughts'); fin.settledByUser(m, true);
check('what was written since is kept', drafts.get(rkey) === 'Second thoughts' && !fin.unanswered(m));
drafts.delete(rkey); replies.set('pr.submitReview', () => ({ status: 'submitted' })); r.verdict = 'approve'; calls.length = 0;
fin.reviewOf(m); await fin.submitReview(m); await fin.submitReview(m);
check('one more tap is not a second approval', of('pr.submitReview').length === 1 && r.verdict === 'comment' && !fin.maySubmit(m), of('pr.submitReview'));
r.verdict = 'approve'; replies.set('pr.submitReview', () => { throw new Error('timeout'); });
const pinned = r.commit; await fin.submitReview(m);
whole.headCommit = 'e'.repeat(40); await pulls.load(m); fin.settledByUser(m, true); r.verdict = 'approve';
check('commits that came meanwhile are looked at first', r.commit === pinned && fin.movedTo(m) === 'e'.repeat(40) && !fin.maySubmit(m), r);
replies.set('pr.merge', () => ({ status: 'scheduled' })); await fin.finish(m, { ...fin.mergeNow(m), action: 'when-ready' });
check('what came of an order is said', !!fin.finishOf(m).note);
await pulls.load(m);
check('until it is read again', !fin.finishOf(m).note);

// ── words ─────────────────────────────────────────────────────────────────
const stand = (more) => pulls.standing({ ...pr, ...more }).map((r) => r[1]).join('; ');
check('how it stands', stand({ checks: { state: 'failing', failed: 1, total: 2, pending: 1 }, reviewDecision: 'approved', mergeable: 'clean' }) === '1 of 2 checks failed, 1 still running; Approved; No conflicts with main');
check('a merged one conflicts with nothing', stand({ state: 'merged', mergeable: 'conflicts' }) === '');
check('a list says how its checks went, not how many', stand({ checks: { state: 'failing', failed: 0, total: 3, pending: 0 } }) === 'Checks failed' && stand({ checks: { state: 'pending', failed: 0, total: 3, pending: 0 } }) === 'Checks running');
check('what could not be read is not called none', pulls.standing({ ...pr, checks: { state: 'none' } }, true).length === 0 && stand({ checks: { state: 'none' } }) === 'No checks' && pulls.standing({ ...pr, checks: { state: 'failing', failed: 1, total: 1 } }, true).length === 1);
check('GitLab counts with !', pulls.short({ provider: 'gitlab', number: 3 }) === '!3');
const brief = pulls.brief(pr, [{ id: 't1', path: 'a.js', line: 4, comments: [{ author: 'sam', body: 'Why?\nReally' }] }]);
check('a thread is quoted for the agent', brief.includes('- a.js:4 (thread t1)\n  > sam: Why?\n  > Really\n'), brief);
drafts.set('s1', 'Begun'); pulls.handOver('s1', brief);
check('under what is in its message box', drafts.get('s1').startsWith('Begun\n\nPlease address'));
pulls.handOver('s2', brief);
check('which the chat shows, once, when something was begun', pulls.wasAdded('s1') && !pulls.wasAdded('s1') && !pulls.wasAdded('s2'));

// ── opening one, on the session's machine ─────────────────────────────────
sessionHub.set('far', 'studio');
const far = { sessionId: 'far', cwd: '/r', hub: 'studio' };
replies.set('hub:studio/pr.create', () => ({ created: true, pullRequest: pr })); calls.length = 0;
await pulls.create(far, { branch: 'fix', title: 'T', body: '', base: '', draft: false });
check('opened where the branch is, naming it', JSON.stringify(calls) === JSON.stringify([{ method: 'hub:studio/pr.create', params: { cwd: '/r', branch: 'fix', title: 'T', body: '', sessionId: 'far' } }]), calls);

if (failures.length) { console.error(`test-mobile-next-pulls: ${failures.length} of ${checks} checks failed:\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-pulls: ${checks} checks: posted once, lost answers, the newest read, words for the agent, a linked machine`);
process.exit(0);
