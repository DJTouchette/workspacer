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

const spaces = ' '.repeat(60000), wide = 20000;
for (const [what, words] of [['a heading', `# a${spaces}b`], ['a heading of #s', `# ${'#'.repeat(30000)} ${'#'.repeat(30000)}x`], ['a table', `${'|'.repeat(wide)}\n|${'-|'.repeat(wide - 2)}\n${'|\n'.repeat(wide)}`], ['a line under a bar', `a|\n${spaces}x`], ['a line under a bar, with a dash', `a|\n-${spaces}x`],
  ['a rule', `- -${spaces}x`], ['stars', '**a '.repeat(16000)], ['brackets', '[a]('.repeat(16000)], ['ticks', '`a '.repeat(2700) + '\n\n' + '~~a_*'.repeat(1600)], ['lists', Array.from({ length: 340 }, (_, i) => `${' '.repeat(i)}- x`).join('\n')]]) {
  const from = performance.now(), html = renderMarkdown(words), took = performance.now() - from;
  check(`${what} cannot stop the page`, took < 1500 && html.length < 4e6, `${Math.round(took)} ms, ${html.length} long`);
}
check('headings and tables still are', renderMarkdown('## One ##') === '<h2>One</h2>' && renderMarkdown('# C#') === '<h1>C#</h1>' && (renderMarkdown('|a|b|\n|-|:-:|\n|1|').match(/<td/g) || []).length === 2 && !renderMarkdown('a|b\n-').includes('<table'));

// ── words ─────────────────────────────────────────────────────────────────
const stand = (more) => pulls.standing({ ...pr, ...more }).map((r) => r[1]).join('; ');
check('how it stands', stand({ checks: { state: 'failing', failed: 1, total: 2, pending: 1 }, reviewDecision: 'approved', mergeable: 'clean' }) === '1 of 2 checks failed, 1 still running; Approved; No conflicts with main');
check('a merged one conflicts with nothing', stand({ state: 'merged', mergeable: 'conflicts' }) === '');
check('GitLab counts with !', pulls.short({ provider: 'gitlab', number: 3 }) === '!3');
const brief = pulls.brief(pr, [{ id: 't1', path: 'a.js', line: 4, comments: [{ author: 'sam', body: 'Why?\nReally' }] }]);
check('a thread is quoted for the agent', brief.includes('- a.js:4 (thread t1)\n  > sam: Why?\n  > Really\n'), brief);
drafts.set('s1', 'Begun'); pulls.handOver('s1', brief);
check('under what is in its message box', drafts.get('s1').startsWith('Begun\n\nPlease address'));

// ── opening one, on the session's machine ─────────────────────────────────
sessionHub.set('far', 'studio');
const far = { sessionId: 'far', cwd: '/r', hub: 'studio' };
replies.set('hub:studio/pr.create', () => ({ created: true, pullRequest: pr })); calls.length = 0;
await pulls.create(far, { branch: 'fix', title: 'T', body: '', base: '', draft: false });
check('opened where the branch is, naming it', JSON.stringify(calls) === JSON.stringify([{ method: 'hub:studio/pr.create', params: { cwd: '/r', branch: 'fix', title: 'T', body: '', sessionId: 'far' } }]), calls);

if (failures.length) { console.error(`test-mobile-next-pulls: ${failures.length} of ${checks} checks failed:\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-pulls: ${checks} checks: posted once, lost answers, the newest read, words for the agent, a linked machine`);
process.exit(0);
