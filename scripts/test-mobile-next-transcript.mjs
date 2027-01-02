#!/usr/bin/env node
// /m-next's Simplified chat (assets/web/m-next/js/views/transcript.js): a turn's
// calls and progress notes are one line, and nothing worth reading is folded
// into it.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

import { localTarget, namedPictures, renderMarkdown } from '../services/hub-rs/assets/web/m-next/js/markdown.js';

const store = new Map();
globalThis.localStorage = { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, String(v)), removeItem: (k) => store.delete(k) };
globalThis.location = { search: '', pathname: '/m-next/', origin: 'http://localhost', host: 'localhost', protocol: 'http:', hash: '' };
globalThis.document ??= { addEventListener() {}, visibilityState: 'visible', hidden: false };
globalThis.window ??= globalThis;
globalThis.addEventListener ??= () => {};

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const { transcriptBlocks, isAside, workedLabel, spawnedId, boardOf, switchHtml } = await import(
  pathToFileURL(path.join(ROOT, 'services/hub-rs/assets/web/m-next/js/views/transcript.js')).href
);

const call = (id, name, input, status = 'completed') => ({ id, name, input, status, startedAt: 1000, completedAt: 3000 });
const says = (content, ...toolCalls) => ({ role: 'assistant', content, toolCalls });
const user = { role: 'user', content: 'Fix it', timestamp: 1000 };
const read = call('r', 'Read', { file_path: '/p/a.rs' });
const edit = call('e', 'Edit', { file_path: '/p/a.rs', old_string: 'a', new_string: 'b\nc' });
const bash = call('b', 'Bash', { command: 'cargo test' });
const render = (turns, more = {}) =>
  transcriptBlocks(turns, { s: { sessionId: 's', cwd: '/p' }, open: new Set(), editedByKey: new Map(), simple: true, ...more });
const lines = (blocks) => blocks.filter((b) => b.startsWith('<div class="workline'));
const label = (blocks) => (/class="h"[^>]*>([^<]*)</.exec(lines(blocks)[0]) || [])[1];

// Another agent's message says who sent it, and is not one of your questions.
const asked = [];
const sentBy = (who) => render([{ role: 'user', content: `[fleet] session:j (${who}) says:\nRun <it> again`, timestamp: 1000 }], { asks: asked })[0];
const fromJuno = sentBy("Juno, the user's assistant");
assert.ok(fromJuno.includes('From Juno') && fromJuno.includes('Run &lt;it&gt; again') && !fromJuno.includes('[fleet]'), fromJuno);
// Its mark is the assistant's alone, whatever another agent is called.
assert.ok(fromJuno.includes('#b-juno') && !fromJuno.includes('the user'), fromJuno);
assert.ok(sentBy('Juno').includes('From Juno') && !sentBy('Juno').includes('#b-juno'));
assert.equal(asked.length, 0);

// A workflow's card has its run's agents, each of which opens; with many, those
// at work first and the rest when asked for.
const agentsOf = (n, run = 'wf_1') => Array.from({ length: n }, (_, k) => ({ id: `${run}-${k}`, workflowRun: run, workflowPhase: 'Review', description: `look ${k}`, startedAt: 1000 + k, status: k === 0 ? 'running' : 'complete' }));
const flow = { ...call('w', 'Workflow', { script: 'x' }), output: 'Workflow launched in background.\nRun ID: wf_1\nMore' };
const flowCard = (workflowAgents, tc = flow, open = new Set()) =>
  render([user, says('', tc)], { simple: false, open, s: { sessionId: 's', cwd: '/p', workflowAgents } }).find((b) => b.includes('data-child-open')) || '';
const few = flowCard([...agentsOf(2), ...agentsOf(1, 'wf_2')]);
assert.deepEqual([...few.matchAll(/data-agent="([^"]*)"/g)].map((m) => m[1]), ['wf_1-0', 'wf_1-1']);
assert.ok(few.includes('1 of 2 working') && few.includes('Review · look 1') && !few.includes('data-toggle'), few);
const many = flowCard(agentsOf(9));
assert.deepEqual([...many.matchAll(/data-agent="([^"]*)"/g)].map((m) => m[1]), ['wf_1-0', 'wf_1-8', 'wf_1-7', 'wf_1-6', 'wf_1-5', 'wf_1-4']);
assert.ok(many.includes('Show all 9'));
const key = /data-toggle="([^"]*)"/.exec(many)[1];
assert.equal([...flowCard(agentsOf(9), flow, new Set([key])).matchAll(/data-agent=/g)].length, 9);
assert.equal(flowCard(agentsOf(2), { ...flow, output: 'it failed' }), '');
assert.equal(flowCard([]), '');
// Resumed, it is on the last of its calls alone.
const again = render([user, says('', flow), says('', { ...flow, id: 'w2' })], { simple: false, s: { sessionId: 's', cwd: '/p', workflowAgents: agentsOf(1) } });
assert.equal(again.filter((b) => b.includes('data-child-open')).length, 1);

// One line for the turn, then its reply.
const turn = [user, says('I will look first.', read), says('Now the edit.', edit), says('Now the tests.', bash), says('All done.')];
let out = render(turn);
assert.equal(lines(out).length, 1, 'one line');
assert.equal(out.length, 5, 'what you said, the line, the reply, the changed files and the clock');
let joined = out.join('');
for (const folded of ['I will look first.', 'Now the edit.', 'cargo test']) assert.ok(!joined.includes(folded), folded);
assert.ok(out[1].includes('Worked for 2 sec') && out[2].includes('All done.'), 'the reply follows the line');

// Opened, the line stands over what the page shows without it.
const plain = render(turn, { simple: false });
assert.equal(lines(plain).length, 0);
out = render(turn, { open: new Set(['s:t:r']) });
assert.match(out[1], /^<div class="workline open"/);
const time = (blocks) => blocks.find((b) => b.startsWith('<div class="meta-line'));
assert.deepEqual([out[0], ...out.slice(2)].filter((b) => b !== time(out)), plain.filter((b) => b !== time(plain)));
assert.ok(time(plain).includes('Took') && !time(out).includes('Took'), 'the line says how long');
// It stays open when an earlier page puts another call first.
assert.match(lines(render([user, says('', call('z', 'Read', {})), ...turn.slice(1)], { open: new Set(['s:t:r']) }))[0], /data-toggle="s:t:r" aria-expanded="true"/);

// A plain reply has the time too, on a line that is no button and has no arrow.
{
  const ask = { ...user, timestamp: 1000 }, answer = { ...says('Yes.'), timestamp: 121000 };
  const blocks = render([ask, answer, { ...user, timestamp: 200000 }, says('No time on it.')]);
  assert.equal(label(blocks), 'Worked for 2 min');
  assert.equal(blocks.findIndex((b) => b.startsWith('<div class="workline')), 1, 'between the message and the reply');
  assert.ok(!/button|data-toggle|<svg/.test(lines(blocks)[0]) && !blocks.join('').includes('Took'));
  assert.match(lines(render([ask, answer], { working: true }))[0], /data-worked-from="1000"/, 'it counts while the reply comes');
  assert.equal(lines(render([ask, answer], { simple: false })).length, 0);
  assert.equal(lines(render([answer])).length, 0, 'no line without the message it answers');
  assert.equal(lines(render([ask, says('Yes.')])).length, 0, 'nor without a time on either');
}

// A turn that only reacted leaves the reaction on the message and nothing else
// (native turn_work.rs).
{
  const said = (content, messageId, at) => ({ role: 'user', content, messageId, timestamp: at });
  const react = call('x', 'mcp__workspacer__react', {});
  const reactions = new Map([['u1', { agent: '👍' }]]);
  const quiet = [said('Thanks!', 'u1', 1000), { ...says('', call('s', 'ToolSearch', {})), timestamp: 1500 }, { ...says('', react), timestamp: 2000 }];
  for (const more of [{}, { working: true }]) {
    const blocks = render(quiet, { reactions, ...more });
    assert.equal(blocks.length, 1, 'only what you said');
    assert.ok(blocks[0].includes('👍'));
  }
  // Codex, Antigravity, Copilot, OpenCode.
  for (const name of ['react', 'mcp_workspacer_react', 'workspacer-react', 'workspacer_react']) {
    const note = call('n', name.replace('react', 'lookout_note'), {});
    assert.equal(render([quiet[0], says('', call('y', name, {}), note)], { reactions }).length, 1, name);
  }
  assert.ok(render(quiet, { reactions, simple: false }).join('').includes('class="work"'), 'the normal view keeps every call');
  // Words or work bring the line back; the call itself is neither.
  const worded = render([quiet[0], says('', react), { ...says('On it.'), timestamp: 3000 }], { reactions });
  assert.equal(label(worded), 'Worked for 2 sec');
  assert.ok(!lines(worded)[0].includes('data-toggle'), 'nothing behind it');
  const worked = render([quiet[0], says('', react), says('', bash)], { reactions });
  assert.match(lines(worked)[0], /data-toggle="s:t:b"/);
  // One that failed left no reaction, and another server's is its own.
  for (const other of [call('x', 'mcp__workspacer__react', {}, 'failed'), call('x', 'mcp__other__react', {})]) {
    assert.equal(lines(render([quiet[0], says('', other)])).length, 1);
  }
  // Yours: on finished messages with a name of their own, where allowed.
  const reply = { ...says('Yes.'), messageId: 'm1' };
  const can = (turns, more) => render([user, ...turns], { canReact: true, reactions: new Map(), ...more }).join('').includes('data-react-pick');
  assert.ok(can([reply]));
  assert.ok(!can([reply], { canReact: false }) && !can([says('⚠️ API error')]) && !can([reply], { working: true }));
}

// Text worth reading stays in view, and the turn still has one line.
for (const text of ['Which one?', 'x'.repeat(281), 'a\nb\nc\nd', '```\ncode\n```', '⚠️ API error', "You've hit your weekly limit · resets 3pm"]) {
  assert.equal(isAside(text), false, text.slice(0, 20));
  const blocks = render([user, says('', read), says(text, bash)]);
  assert.equal(lines(blocks).length, 1, text.slice(0, 20));
  assert.equal(blocks.length, 4, text.slice(0, 20));
}
// A turn's last words are its reply once it ends, whatever ran after them.
const trailing = [user, says('', read), says('Fixed.'), says('', call('t', 'TodoWrite', {}))];
assert.ok(render(trailing).join('').includes('Fixed.'));
assert.ok(!render(trailing, { working: true }).join('').includes('Fixed.'));

// Subagents and workflows are tool calls too, unless one waits on you.
const agent = call('a', 'Agent', { description: 'Audit', prompt: 'Read every file.' });
const waiting = (status) => ({ s: { sessionId: 's', cwd: '/p', subagents: [{ id: 'c', toolUseId: 'a', description: 'Audit', status }] } });
const dispatched = [user, says('', read, agent, call('w', 'Workflow', { name: 'w' }), bash)];
assert.equal(render(dispatched, waiting('running')).length, 3);
assert.ok(render(dispatched, waiting('waiting_approval')).join('').includes('Needs approval'));
assert.ok(render(dispatched, { open: new Set(['s:t:r']) }).join('').includes('Read every file.'));

// The time: counted by the page while the turn works, still while it waits
// on you, and without the hours it lay at rest before a background task.
const M = 60000, T = 1e12;
const timed = (id, from, to, status = 'complete') => ({ role: 'assistant', content: '', timestamp: T + from * M, toolCalls: [{ id, name: 'Bash', input: {}, status, startedAt: T + from * M, ...(to ? { completedAt: T + to * M } : {}) }] });
const said = (content, at) => ({ role: 'assistant', content, timestamp: T + at * M });
const go = { ...user, timestamp: T };
const work = [go, timed('b', 1, 12), said('Started it.', 14)];
assert.equal(label(render(work)), 'Worked for 14 min');
assert.ok(!render(work).join('').includes('Took'), 'said once');
const woken = [...work, timed('c', 75, 75), said('It passed.', 76)];
assert.equal(label(render(woken)), 'Worked for 15 min');
const from = (turns, more = {}) => Number(/data-worked-from="(\d+)"/.exec(render(turns, { working: true, ...more }).join(''))[1]);
assert.equal(from(woken), T + 61 * M);
assert.equal(from(woken, { since: T + 200 * M }), T + 185 * M, 'counts on from when it was seen to start');
const asks = [go, timed('b', 1, 0, 'running')];
assert.equal(from(asks, { since: T + 5 * M }), T, 'a running call counts whole');
assert.equal(label(render(asks, { waiting: true })), 'Worked for 1 min');
assert.equal(label(render(woken.slice(1), { partial: true })), 'Worked', 'no time without its start');
for (const [ms, text] of [[0, '1 sec'], [59900, '59 sec'], [4 * M + 59000, '4 min'], [60 * M, '1 hr'], [65 * M, '1 hr 5 min']]) assert.equal(workedLabel(ms), 'Worked for ' + text);

// Settled cards: a permission is a chip on its call, a denial keeps its note
// in view even in closed work, questions and plans are receipts.
const { applyItems } = await import(pathToFileURL(path.join(ROOT, 'services/hub-rs/assets/web/m-next/js/store.js')).href);
const fold = (items, provider = 'claude') => {
  const st = { turns: [], tools: new Map() };
  applyItems(st, items, { transport: 'stream', provider });
  return st.turns;
};
// What an agent made or touched, and kinds of a later version, come anywhere
// and change nothing of what was said.
const cases = JSON.parse(fs.readFileSync(path.join(ROOT, 'contracts/schemas/chat-item-cases.json'), 'utf8'));
const beside = [...cases.cases.map((c) => c.item).filter((it) => it.link), ...cases.unknown];
assert.ok(beside.length > 5);
fold([...cases.cases.map((c) => c.item), ...cases.unknown, ...cases.unknownFields]);
for (const stream of cases.streams) {
  const says = stream.says.map(({ by, text }) => [by === 'user' ? 'user' : 'assistant', text]);
  for (const other of beside) {
    const turns = fold(stream.items.map((it) => (it.kind === '*' ? other : it)));
    assert.deepEqual(turns.map((t) => [t.role, t.content]), says, `${stream.name}: ${other.kind}`);
  }
}
const stamp = (s) => `2026-01-01T00:00:0${s}Z`;
const use = { kind: 'tool_use', id: 't1', name: 'Bash', input: { command: 'git push -f' }, timestamp: stamp(1) };
const settledBy = (over) => ({ kind: 'decision', subject: 'approval', outcome: 'allowed', tool_use_id: 't1', request_id: 'r1', timestamp: stamp(2), ...over });
const refusedBy = settledBy({ outcome: 'denied', note: 'Open a <PR>' });
const result = { kind: 'tool_result', tool_use_id: 't1', content: 'no', is_error: true, timestamp: stamp(3) };
for (const simple of [true, false]) {
  for (const items of [[use, refusedBy, result], [refusedBy, use, result], [use, result, refusedBy, refusedBy]]) {
    const turns = fold(items);
    assert.equal(turns.length, 1, 'a decision folds into its call, whichever came first');
    const closed = render(turns, { simple }).join('');
    assert.ok(closed.includes('Denied') && closed.includes('Open a &lt;PR&gt;') && closed.includes('git push -f'), 'closed work shows a denial and its note');
    assert.ok(!closed.includes('failed') && !closed.includes('circle-x'), 'a denied call did not fail');
  }
  // Nobody was asked: the provider refused it by itself, and says why.
  const blocked = render(fold([use, settledBy({ outcome: 'blocked', note: 'Auto mode: skips review' }), result]), { simple }).join('');
  assert.ok(blocked.includes('Blocked') && blocked.includes('Why') && blocked.includes('Auto mode: skips review'), 'closed work shows what was blocked and why');
  assert.ok(!blocked.includes('failed') && !blocked.includes('Allowed'), 'a blocked call neither failed nor went ahead');
  const open = new Set(['s:t:t1', 's:w:t1:t1', 's:w:t1']);
  const opened = render(fold([use, settledBy({ outcome: 'allowed_always', rule: 'git push' })]), { simple, open }).join('');
  assert.match(opened, /class="dchip" title="git push">.*Allowed this session/s);
}
// No call names it: a line of its own, once, and no reply runs into it.
let turns = fold([settledBy({ tool_use_id: undefined, tool: 'Bash', summary: 'ls' }), settledBy({ tool_use_id: undefined, tool: 'Bash', summary: 'ls' }), { kind: 'assistant_text', text: 'Done.' }]);
assert.equal(turns.length, 2);
assert.match(render(turns).join(''), /class="dline".*Allowed once.*ls.*class="prose".*Done\./s);
assert.equal(fold([settledBy({ outcome: 'deferred' })]).length, 0, 'an outcome this page cannot word is left out');

const answered = { kind: 'decision', subject: 'question', outcome: 'answered', tool_use_id: 'q', request_id: 'r2', timestamp: stamp(2),
  questions: [{ question: 'Which checks?', header: 'Checks', multi_select: true, options: ['Tests', 'Lint', 'Format'], answer: 'Tests, Lint' }, { question: 'Token?', header: 'Token', secret: true }] };
turns = fold([{ kind: 'tool_use', id: 'q', name: 'AskUserQuestion', input: {}, timestamp: stamp(1) }, answered]);
let receipt = render(turns).join('');
assert.ok(receipt.startsWith('<div class="receipt"') && receipt.includes('2 questions answered') && receipt.includes('Tests, Lint') && receipt.includes('Answered, not shown'));
receipt = render(turns, { open: new Set(['s:d:q']) }).join('');
assert.equal(receipt.match(/class="ro on"/g).length, 2, 'the chosen options are lit');
// The page's own trace of an answer gives way to the receipt, not to an
// older one with the same questions.
const trace = { sig: 'Which checks?\u0000Token?', questions: answered.questions, answers: ['Tests', 'x'] };
assert.ok(!render(turns, { resolved: [{ ...trace, anchorLen: 1 }] }).join('').includes('class="trace"'));
assert.ok(render([...turns, user, user, user, user], { resolved: [{ ...trace, anchorLen: 5 }] }).join('').includes('class="trace"'));

const planned = fold([{ kind: 'tool_use', id: 'p', name: 'ExitPlanMode', input: { plan: 'Intro\n\n## Move it\n\nSteps' } },
  { kind: 'decision', subject: 'plan', outcome: 'denied', tool_use_id: 'p', note: 'Split it' }]);
assert.match(render(planned).join(''), /Kept planning.*Move it.*Split it/s);
assert.match(render(planned, { open: new Set(['s:d:p']) }).join(''), /Hide plan.*Steps/s);

// Your message: its words, what it carries, and the time under it.
const sent = (content, more) => render([{ ...user, content, ...more }])[0];
assert.match(sent('Hi'), /^<div class="you"><div class="bub"><div class="tx">Hi<\/div><\/div><div class="under"><span>[^<]+<\/span><\/div><\/div>$/);
assert.ok(!sent('Hi', { timestamp: 0 }).includes('under'), 'no time, no line');
const code = sent('Fails:\n\n```rust\n  a < b\n\n```\nWhat does **that** mean?');
assert.ok(code.includes('<div class="tx">Fails:</div><pre class="uc">  a &lt; b</pre><div class="tx">What does **that** mean?</div>'), code);
assert.ok(sent('```\nleft open').includes('<div class="tx">```\nleft open</div>'), 'a fence left open stays as typed');
const quoted = sent('> one\n> two\n\n> three\n\nYes. > no quote');
assert.ok(quoted.includes('<div class="uq">one\ntwo</div><div class="uq">three</div><div class="tx">Yes. &gt; no quote</div>'), quoted);
assert.match(sent('[Image: /a/shot.png]\nSee'), /class="atts">.*shot\.png<\/span><\/div><div class="tx">See</);
// What a command printed is a card of its own, below it.
const ran = render([{ ...user, content: '', command: { name: 'cost', args: '', output: '$0.42' } }]);
assert.ok(ran.length === 1 && /<div class="you">.*\/cost.*<div class="cmdout">.*\$0\.42/s.test(ran[0]));
// One line under a reply: its time, then your reaction; the files come after.
const line = render([user, says('Now.', edit), { ...says('Done.'), messageId: 'm', timestamp: 9000 }], { canReact: true }).slice(-2);
assert.match(line[0], /^<div class="meta-line"><span>[^<]+<\/span><div class="react"><button data-react-pick="m"/);
assert.ok(line[1].startsWith('<button class="files"'));

// ── the files a turn changed, as the chat says (`file` items) ─────────────
{
  const at = (sec) => new Date(Date.parse('2026-01-01T00:00:00Z') + sec * 1000).toISOString();
  const you = (text, sec) => ({ kind: 'user_message', text, message_id: `u${sec}`, seq: sec, timestamp: at(sec) });
  const reply = (text, sec) => ({ kind: 'assistant_text', text, message_id: `m${sec}`, timestamp: at(sec) });
  const file = (name, change, sec, more) => ({ kind: 'file', id: `/p/${name}`, path: `/p/${name}`, change, link: { open: 'file', target: `/p/${name}` }, by: { who: 'agent' }, via: 'folder', timestamp: at(sec), ...more });
  const used = (id, name, input, sec, more) => [{ kind: 'tool_use', id, name, input, timestamp: at(sec) }, { kind: 'tool_result', tool_use_id: id, content: 'ok', timestamp: at(sec), ...more }];
  const did = (id, name, input, sec, ...files) => [...used(id, name, input, sec), ...files.map(([path, change, more]) => file(path, change, sec, { via: 'tool', by: { who: 'agent', tool_use_id: id }, ...more }))];
  const edit = (id, path, sec, change = 'modified') => did(id, 'Edit', { file_path: `/p/${path}`, old_string: 'a', new_string: 'b\nc' }, sec, [path, change]);
  const draw = (items, more) => { const held = new Map(); const blocks = render(fold(items.flat()), { editedByKey: held, ...more }); return { blocks, held: [...held.values()], cards: blocks.filter((b) => b.startsWith('<button class="files"')) }; };
  const words = (card) => card.replace(/<svg.*?<\/svg>/g, '').replace(/<[^>]+>/g, '|').replace(/\|+/g, '|').replace(/^\||\|$/g, '');

  // Of tools, and of a command: each once. How many lines is not said.
  let got = draw([you('Go', 1), edit('a', 'a.rs', 2), edit('b', 'a.rs', 3), reply('Done.', 4)]);
  assert.deepEqual(got.cards.map(words), ['1 file changed|Changes|a.rs']);
  got = draw([you('Go', 1), edit('a', 'a.rs', 2), reply('Done.', 4), file('Cargo.lock', 'modified', 3)]);
  assert.deepEqual(got.cards.map(words), ['2 files changed|Changes|a.rs · Cargo.lock|Cargo.lock changed during this turn']);
  assert.deepEqual(got.held[0].files.map((f) => [f.path, f.during]), [['/p/a.rs', false], ['/p/Cargo.lock', true]]);
  assert.match(words(draw([you('Go', 1), file('a', 'added', 2, { shared: true }), file('b', 'deleted', 2, { shared: true, more: 7 })]).cards[0]), /^9 files changed\|Changes\|a · b · \+7\|Some of them changed during this turn, maybe by another agent$/);
  // The folder only shows what a tool did too: no mark.
  assert.deepEqual(draw([you('Go', 1), edit('a', 'a.rs', 2), file('a.rs', 'modified', 3, { shared: true })]).cards.map(words), ['1 file changed|Changes|a.rs']);

  // The folder is looked at when the next message may be there already.
  got = draw([you('One', 1), edit('a', 'a.rs', 2), reply('Done.', 4), you('Two', 10), file('gen.rs', 'added', 3), reply('Yes.', 12), you('Three', 20), file('late.rs', 'added', 11)]);
  assert.deepEqual(got.cards.map((c) => words(c).split('|')[2]), ['a.rs · gen.rs', 'late.rs']);
  assert.ok(got.blocks.findIndex((b) => b.includes('gen.rs')) < got.blocks.findIndex((b) => b.includes('>Two<')), 'above the next message');
  // One of a turn that is not loaded waits for it; told twice, it is there once.
  assert.equal(draw([you('Two', 10), file('gen.rs', 'added', 3), reply('Yes.', 12)], { partial: true }).cards.length, 0);
  assert.equal(draw([you('One', 1), file('gen.rs', 'added', 3), file('gen.rs', 'added', 3)]).held[0].files.length, 1);

  // A message that only files came of has them, with the chat's start loaded or not.
  for (const partial of [true, false]) assert.equal(draw([you('One', 1), reply('Done.', 4), you('Also', 6), file('gen.rs', 'added', 7), you('Next', 10)], { partial }).cards.length, 1, String(partial));

  // What became of a file that changed more than once (native changed.rs).
  const became = (...files) => draw([you('Go', 1), ...files.map(([path, change, old], i) => file(path, change, 2 + i, old && { old_path: `/p/${old}` }))]).held[0].files.map((f) => `${f.change} ${f.oldPath.slice(3)}>${f.path.slice(3)}`);
  for (const [files, want] of [
    [[['a', 'deleted'], ['a', 'added']], 'modified >a'], [[['a', 'added'], ['a', 'deleted']], 'deleted >a'], [[['a', 'modified'], ['a', 'unknown']], 'modified >a'],
    [[['b', 'renamed', 'a'], ['c', 'renamed', 'b']], 'renamed a>c'], [[['b', 'renamed', 'a'], ['a', 'renamed', 'b']], 'modified >a'], [[['a', 'added'], ['b', 'renamed', 'a']], 'added >b'],
    [[['a', 'renamed', 'b'], ['a', 'modified']], 'renamed b>a'], [[['a', 'renamed', 'b'], ['a', 'deleted']], 'deleted b>a'], [[['a', 'unknown']], 'unknown >a'],
  ]) assert.deepEqual(became(...files), [want]);
  assert.match(words(draw([you('Go', 1), did('m', 'apply_patch', { changes: [{ path: '/p/a', kind: { type: 'update', move_path: '/p/b' }, diff: '@@ -1 +1 @@\n-x\n+y\n\n\nMoved to: /p/b' }, { path: '/p/n', kind: { type: 'add' }, diff: '- one\n- two\n' }] }, 2, ['b', 'renamed', { old_path: '/p/a' }], ['n', 'added'])]).cards[0]), /\|Changes\|a → b · n$/);

  // A failed edit is none; nor is there an estimate once the engine tells.
  const fails = used('f', 'Edit', { file_path: '/p/no.rs', old_string: 'x', new_string: 'y' }, 3);
  got = draw([you('Go', 1), edit('a', 'a.rs', 2), fails, reply('Done.', 4), you('Again', 5), used('g', 'Edit', { file_path: '/p/no.rs', old_string: 'x', new_string: 'y' }, 6)], { simple: false });
  assert.deepEqual(got.cards.map(words), ['1 file changed|Changes|a.rs']);
  assert.ok(got.blocks.join('').includes('Edited 1 file<') && got.blocks.join('').includes('Used 1 tool<'), 'the rows of work agree');
  // A live turn: each file as soon as its call is over.
  assert.deepEqual(draw([you('Go', 1), edit('a', 'a.rs', 2), used('b', 'Bash', {}, 3)[0]], { working: true }).cards.map(words), ['1 file changed|Changes|a.rs']);

  // Recorded with git: that card, with the names and marks of the chat's.
  const base = Date.parse(at(0)), record = (turn, sec, more) => ({ turn, startedAt: base + sec * 1000, files: 3, insertions: 9, deletions: 4, ...more });
  const said = [you('Go', 1), edit('a', 'a.rs', 2), reply('Done.', 4), you('Next', 10), file('Cargo.lock', 'modified', 3), reply('Yes.', 11)];
  got = draw(said, { recorded: { turns: [record(7, 1)], whole: true, root: '/p' } });
  assert.deepEqual(got.cards.map(words), ['3 files changed|+9|−4|Changes|a.rs · Cargo.lock · +1|Cargo.lock changed during this turn']);
  assert.ok(got.cards[0].includes('data-turn="7"') && got.held[0].root === '/p');
  assert.equal(draw(said, { recorded: { turns: [], whole: true, root: '/p' } }).cards.length, 1, 'not recorded: what the chat says');
  // A message sent into it: recorded as one turn, so one card.
  got = draw([you('Go', 1), edit('a', 'a.rs', 2), reply('Half.', 8), you('And b', 9), edit('b', 'b.rs', 12), reply('Done.', 14)], { recorded: { turns: [record(7, 1, { anchorAt: base + 14000, files: 2 })], whole: true, root: '/p' } });
  assert.deepEqual(got.cards.map(words), ['2 files changed|+9|−4|Changes|a.rs · b.rs']);

  // Git records no ignored file: told of more than it has, only what the folder showed is named.
  got = draw([you('Go', 1), edit('e', '.env', 2), edit('a', 'a.rs', 3), file('gen.rs', 'added', 4), reply('Done.', 5)], { recorded: { turns: [record(7, 1, { files: 2 })], whole: true, root: '/p' } });
  assert.deepEqual(got.cards.map(words), ['2 files changed|+9|−4|Changes|gen.rs · +1|gen.rs changed during this turn']);
  // On Windows git writes a path another way than the engine.
  got = draw([you('Go', 1), file('x', 'added', 2, { path: 'C:\\w\\app\\src\\gen.rs' }), reply('Done.', 5)], { recorded: { turns: [record(7, 1, { files: 1 })], whole: true, root: 'c:/w/app' } });
  assert.deepEqual(got.cards.map(words), ['1 file changed|+9|−4|Changes|gen.rs|gen.rs changed during this turn']);

  // From before the chat had them: asked, with the estimate until there is an answer.
  const older = [you('One', 1), used('a', 'Edit', { file_path: '/p/a.rs', old_string: 'a', new_string: 'b' }, 2), you('Two', 5), used('b', 'Edit', { file_path: '/p/b.rs', old_string: 'a', new_string: 'b' }, 6), you('Three', 9), edit('c', 'c.rs', 10), you('Four', 12), used('d', 'Bash', { command: 'ls' }, 13)];
  const answers = new Map(), ask = (more) => { const unknown = []; const r = draw(older, { older: answers, unknown, ...more }); return { ...r, unknown: unknown.map((u) => [u.since, u.before]) }; };
  assert.deepEqual([ask().unknown, ask().cards.map((c) => words(c).split('|').pop())], [[[1, 5], [5, 9]], ['a.rs', 'b.rs', 'c.rs']]);
  {
    const unknown = [], first = you('/fix', 1);
    draw([{ ...first, kind: 'slash_command', name: 'fix', text: undefined }, ...older.slice(1)], { older: answers, unknown });
    assert.deepEqual(unknown.map((u) => u.command), [true, false], 'which of them a slash command began');
  }
  answers.set(1, { more: 0, files: [{ path: '/p/a.rs', oldPath: '', change: 'modified' }, { path: '/p/x.rs', oldPath: '', change: 'modified' }] });
  answers.set(5, { more: 0, files: [] });
  assert.deepEqual([ask().unknown, ask().cards.map(words)], [[], ['2 files changed|Changes|a.rs · x.rs', '1 file changed|Changes|c.rs']]);
  answers.set(5, null);
  assert.ok(words(ask().cards[1]).endsWith('b.rs') && !ask().unknown.length, 'no answer: the estimate, and not asked again');
}
// The words of a quiet line come first, then its arrow.
assert.ok(lines(out)[0].indexOf('class="h"') < lines(out)[0].indexOf('<svg'));
// The agent's program speaking is no reply.
turns = fold([{ kind: 'assistant_text', notice: true, text: 'Reconnected.' }, { kind: 'assistant_text', text: 'Done.' }]);
assert.match(render(turns).join(''), /class="noticeline".*Reconnected\..*class="prose".*Done\./s);
assert.ok(renderMarkdown('| a | b |\n|-|:-:|\n| 1 | 2 |').includes('<table>'), 'one dash makes a table');

// The pictures and files an agent names (files.js draws them).
assert.deepEqual(localTarget('src/a.rs:12:4'), { path: 'src/a.rs', line: 12 });
assert.deepEqual(localTarget('file:///w/my%20notes.md#L7'), { path: '/w/my notes.md', line: 7 });
assert.deepEqual(localTarget('C:\\w\\a.ts'), { path: 'C:\\w\\a.ts', line: 0 });
for (const no of ['', '#here', 'javascript:alert(1)', 'data:text/html,x', 'vscode://file/a', 'mailto:a@b.c']) assert.equal(localTarget(no), null, no);
{
  const html = renderMarkdown('![The page](shots/home.png) and [the parser](src/a.rs:3), not [this](javascript:alert(1)).');
  assert.ok(html.includes('data-img="shots/home.png" data-alt="The page"') && html.includes('data-path="src/a.rs:3">the parser</button>') && !html.includes('javascript'), html);
  // A picture on the web is a link: drawing it would tell its server you looked.
  assert.ok(!/data-img|<img/.test(renderMarkdown('![x](https://a.example/x.png)')) && renderMarkdown('![x](https://a.example/x.png)').includes('href="https://a.example/x.png"'));
  assert.ok(!/data-img|<img/.test(renderMarkdown('`![x](a.png)`')), 'code stays code');
  const quote = renderMarkdown('![a" onerror="x](b"c.png)');
  assert.ok(!/ onerror="/.test(quote), quote);
  assert.equal((namedPictures('Saved `/w/a.png`, /w/b.jpg. and ![c](/w/c.png), https://x.example/d.png, e.png').match(/data-img/g) || []).length, 2, 'full paths, once each');
}

// What the assistant started: its receipt names the session, no parent does.
{
  const receipt = { sessionId: 'w1', cwd: '/p' };
  const spawn = (output, more) => ({ ...call('sp', 'mcp__workspacer__spawn_agent', { cwd: '/p', label: 'Worker' }, 'complete'), output, ...more });
  const text = JSON.stringify(receipt, null, 2);
  for (const output of [text, JSON.stringify([{ type: 'text', text }]), JSON.stringify({ content: [{ type: 'text', text }] }), JSON.stringify({ structuredContent: receipt }), `Wall time: 1 s\nOutput:\n${text}`, text.slice(0, 30)]) {
    assert.equal(spawnedId(spawn(output)), 'w1', output);
  }
  assert.equal(spawnedId(spawn(text, { name: 'workspacer-spawn_agent' })), 'w1', 'as Copilot names it');
  for (const no of [spawn(text, { status: 'error' }), spawn(JSON.stringify({ isError: true, sessionId: 'w1' })), spawn('no room for it'), spawn(''), spawn(text, { name: 'Bash' })]) assert.equal(spawnedId(no), '');
  const { sessions } = await import(pathToFileURL(path.join(ROOT, 'services/hub-rs/assets/web/m-next/js/store.js')).href);
  sessions.set('w1', { sessionId: 'w1', label: 'Another name', cwd: '/p', status: 'active' });
  sessions.set('w2', { sessionId: 'w2', label: 'Worker', cwd: '/p', status: 'active' });
  const work = [user, says('', read), says('', spawn(text)), says('On it.')];
  const own = render(work, { s: { sessionId: 's', cwd: '/p', lookout: true } });
  assert.ok(lines(own).length === 1 && own.some((b) => b.includes('data-open="w1"') && b.includes('Another name')), 'the assistant’s stay out of the fold: ' + own.join(''));
  assert.ok(!own.join('').includes('w2'), 'not one with its label');
  assert.ok(!render(work).join('').includes("data-open=\"w1"), 'an agent’s own are part of its work');
  sessions.clear();
}

// A board has a card, which stands out of the fold.
{
  const id = '0123456789abcdef0123456789abcdef';
  const publish = (output, more) => ({ ...call('bd', 'mcp__workspacer__publish_board', { summary: ' Two layouts. ', body: '<b>x</b>' }, 'complete'), output, ...more });
  const said = `published version 2\nid: ${id}\ntitle: Where the button goes <x>\n`;
  assert.deepEqual(boardOf(publish(said)), { id, title: 'Where the button goes <x>', summary: 'Two layouts.', version: 2 });
  assert.equal(boardOf(publish(JSON.stringify([{ type: 'text', text: said }]))).version, 2);
  assert.equal(boardOf(publish(`Wall time: 1 s\nOutput:\n${said}`)).title, 'Where the button goes <x>');
  for (const no of [publish('published\nid: ../../x\ntitle: t'), publish('could not publish'), publish(said, { status: 'error' }), publish(said, { name: 'Bash' })]) assert.equal(boardOf(no), null);
  const blocks = render([user, says('', read), says('', publish(said)), says('See the board.')]);
  const card = blocks.find((b) => b.includes('board'));
  assert.ok(lines(blocks).length === 1 && card && card.includes('Where the button goes &lt;x&gt;') && card.includes('Open it on your computer') && !card.includes('<x>'), blocks.join(''));
}

// What the chat itself says was made, attached or started, and its errors.
{
  const { sessions } = await import(pathToFileURL(path.join(ROOT, 'services/hub-rs/assets/web/m-next/js/store.js')).href);
  const named = (name) => cases.cases.find((c) => c.name === name).item;
  const user = { kind: 'user_message', text: 'Go', message_id: 'u1' }, hel = { kind: 'assistant_text', text: 'Hel', message_id: 'm1' }, lo = { ...hel, text: 'lo' };
  const count = (html, what) => html.split(what).length - 1;
  const both = (items, more) => [true, false].map((simple) => render(fold(items), { simple, ...more }));
  const same = (blocks) => blocks.map((b) => b.replace(/^(<\w+ class="meta-line").*/s, '$1'));
  const shows = {
    board: ['Load test', 'Board · version 2', 'Open it on your computer.'],
    pull_request: ['o/r #12', 'Created', 'href="https://github.com/o/r/pull/12" target="_blank" rel="noopener noreferrer"'],
    ticket: ['PROJ-7', 'Attached', 'href="https://acme.atlassian.net/browse/PROJ-7" target="_blank" rel="noopener noreferrer"'],
    agent: ['Review', 'Agent · Codex', 'data-open="5b1c"', 'b-openai'],
    file: ['class="files" data-changes', 'a.rs'],
  };
  const without = both([user, hel, lo]);
  for (const { name, item } of cases.cases.filter((c) => c.item.link)) {
    both([user, hel, item, lo]).forEach((blocks, i) => {
      const want = shows[item.kind], rest = blocks.filter((b) => !/class="(toolcard|files")/.test(b));
      assert.deepEqual(same(rest), same(without[i]), `${name}: nothing else changes`);
      assert.equal(blocks.length - rest.length, want ? 1 : 0, name);
      for (const part of want || []) assert.ok(blocks.join('').includes(part), `${name}: ${part} in ${blocks.join('')}`);
    });
    assert.equal(fold([user, item, item, hel, lo, item]).flatMap((t) => t.made || []).length, 1, `${name}: told again`);
    // Only mentioned, or done in a way this page does not know: no trace.
    if (!item.action) continue;
    for (const action of ['mentioned', 'merged', undefined]) both([user, hel, { ...item, action }, lo]).forEach((blocks, i) => assert.deepEqual(blocks, without[i], `${name}: ${action}`));
  }
  assert.ok(both([named('pull_request')])[0].join('').includes('Faster start') && both([named('ticket')])[0].join('').includes('Slow start'), 'before anything was said');
  for (const other of cases.unknown) both([user, hel, other, lo]).forEach((blocks, i) => assert.deepEqual(blocks, without[i]));

  // A stronger action is another card, in the order it happened.
  const pr = named('pull_request'), ticket = named('ticket'), agent = named('agent'), board = named('board');
  const order = (items, ...words) => { for (const blocks of both(items)) { const at = words.map((w) => blocks.findIndex((b) => b.includes(w))); assert.deepEqual(at, [...at].sort((a, b) => a - b), at.join()); assert.ok(at[0] >= 0); } };
  order([user, ticket, hel, { ...pr, action: 'mentioned' }, { ...pr, action: 'attached' }, { ...hel, message_id: 'm2', text: 'Two' }, pr], '>Go<', 'PROJ-7', 'Hel', 'Attached</span></span><span class="mu"><span>o/r', 'Two', 'Created');
  // The time of a plain reply stays over the reply.
  const timed = (it, s) => ({ ...it, timestamp: stamp(s) });
  const plainReply = render(fold([timed(user, 1), timed(ticket, 2), timed(hel, 5)]));
  assert.ok(plainReply[1].includes('PROJ-7') && plainReply[2].startsWith('<div class="workline') && plainReply[3].includes('Hel'), plainReply.join('\n'));

  // Folded work keeps one line and every card.
  const tool = (id, name = 'Bash', input = { command: 'ls' }) => ({ kind: 'tool_use', id, name, input, timestamp: stamp(1) });
  const done = (id, content = 'ok') => ({ kind: 'tool_result', tool_use_id: id, content, timestamp: stamp(2) });
  const busy = [user, tool('a'), done('a'), board, { kind: 'assistant_text', text: 'Now the rest.' }, pr, tool('b'), ticket, done('b'), agent, named('file'), { kind: 'assistant_text', text: 'All set.', message_id: 'm9' }];
  const closed = render(fold(busy));
  assert.equal(lines(closed).length, 1);
  assert.equal(closed.length, 8, closed.join('\n'));
  assert.ok(!closed.join('').includes('Now the rest.') && closed.at(-2).includes('All set.') && closed.at(-1).startsWith('<button class="files"'));
  assert.equal(count(render(fold(busy), { open: new Set(['s:t:a']) }).join(''), 'class="toolcard'), 4);
  // The rows the day and unseen lines go by are still one for each turn, and a card ends a run of work.
  const { chatRows } = await import(pathToFileURL(path.join(ROOT, 'services/hub-rs/assets/web/m-next/js/views/transcript.js')).href);
  const run = (...between) => chatRows(fold([user, tool('a'), done('a'), ...between, tool('b'), done('b')]), { simple: false }).map((r) => r.joined);
  assert.deepEqual([run(), run({ ...pr, action: 'mentioned' }), run(named('file')), run(pr)], [[false, false, true], [false, false, true], [false, false, true], [false, false, false]]);
  // A turn that only reacted stays quiet, with its card.
  const reacting = render(fold([user, ticket, tool('x', 'mcp__workspacer__react', {}), done('x')]), { reactions: new Map([['u1', { agent: '👍' }]]) });
  assert.ok(reacting.length === 2 && reacting[1].includes('PROJ-7'), reacting.join('\n'));
  // A terminal agent's decision, moved onto its call, leaves what came after it.
  const moved = fold([user, { kind: 'decision', subject: 'approval', outcome: 'allowed', tool_use_id: 't9' }, pr, tool('t9')]);
  assert.ok(moved.length === 2 && moved.some((t) => (t.made || []).length === 1));

  // One card for a board and for an agent, from the call's words and the chat's.
  const hex = '0123456789abcdef0123456789abcdef', dashed = '01234567-89AB-cdef-0123-456789abcdef';
  const publish = tool('p', 'mcp__workspacer__publish_board', { summary: 'From the call' }), receipt = done('p', `published version 2\nid: ${hex}\ntitle: The call’s\n`);
  const late = [{ kind: 'assistant_text', text: 'It is up.', message_id: 'm3' }, tool('q'), done('q')];
  for (const id of [hex, dashed]) for (const items of [[publish, receipt, { ...board, id }], [publish, { ...board, id }, receipt], [publish, receipt, ...late, { ...board, id }]]) {
    for (const html of both([user, ...items]).map((b) => b.join(''))) {
      assert.ok(count(html, 'toolcard board') === 1 && html.includes('Load test') && html.includes('p95 by route') && !html.includes('The call’s'), html);
    }
  }
  const boards = (...items) => both([user, publish, receipt, ...items]).map((b) => count(b.join(''), 'toolcard board'));
  assert.deepEqual(boards(), [1, 1], 'an old chat');
  assert.deepEqual(boards({ ...board, id: hex, revision: 3 }), [2, 2], 'another version');
  assert.deepEqual(boards({ ...board, by: { who: 'agent', tool_use_id: 'p' } }), [1, 1], 'the call names it');
  assert.deepEqual(boards({ ...board, id: hex }, { ...publish, id: 'p2' }, { ...receipt, tool_use_id: 'p2' }), [1, 1], 'published once more, the same');

  sessions.set('5b1c', { sessionId: '5b1c', label: 'Reviewer <b>', cwd: '/p', provider: 'codex', status: 'active', mode: 'responding' });
  const spawn = tool('sp', 'mcp__workspacer__spawn_agent', { label: 'Worker', prompt: 'Read it all' });
  const started = { ...agent, by: { who: 'agent', tool_use_id: 'sp' } };
  for (const items of [[spawn, started, done('sp', 'no room for it')], [spawn, done('sp', '{"sessionId":"5b1c"}'), ...late, agent]]) {
    for (const html of both([user, ...items]).map((b) => b.join(''))) {
      assert.ok(count(html, 'class="toolcard') === 1 && count(html, 'data-open="5b1c"') === 1 && html.includes('Read it all') === !html.includes('class="workline"') && html.includes('Reviewer &lt;b&gt;'), html);
    }
  }
  for (const b of both([user, spawn, started, { ...done('sp', 'no room for it'), is_error: true }])) assert.ok(b.join('').includes('>Failed<'), 'a failed start says so: ' + b.join(''));
  // The hub's word comes before the receipt, and names no call.
  const early = { ...agent, by: { who: 'agent' }, label: 'Worker' };
  for (const b of both([user, spawn, early])) assert.equal(count(b.join(''), 'data-open="5b1c"'), 1, b.join(''));
  for (const b of both([user, spawn, early])) assert.equal(count(b.join(''), 'class="toolcard'), 1, b.join(''));
  for (const b of both([user, spawn, { ...done('sp', 'no'), is_error: true }, { ...spawn, id: 'sp2' }, early, done('sp2', '{"sessionId":"5b1c"}')])) assert.equal(count(b.join(''), 'data-open="5b1c"'), 1, b.join(''));
  // A question's receipt stands in place of its call, not of what came of it.
  const answered = (id) => ({ kind: 'decision', subject: 'question', outcome: 'answered', tool_use_id: id, questions: [{ question: 'Q?', answer: 'a' }] });
  for (const b of both([user, spawn, answered('sp'), started, done('sp', '{"sessionId":"5b1c"}')])) assert.equal(count(b.join(''), 'data-open="5b1c"'), 1, b.join(''));
  for (const b of both([user, publish, answered('p'), receipt, { ...board, id: hex }])) assert.equal(count(b.join(''), 'toolcard board'), 1, b.join(''));
  // What hung on a decision at the start of the window stays before what came next.
  const first = render(fold([answered('sp'), pr, user, spawn])).join('');
  assert.ok(first.indexOf('toolcard made') >= 0 && first.indexOf('toolcard made') < first.indexOf('class="you"'), first);
  const alone = render(fold([user, agent])).join('');
  assert.ok(alone.includes('Reviewer &lt;b&gt;') && alone.includes('Working') && !alone.includes('Review<'), 'a known session by its own name and state: ' + alone);
  sessions.clear();
  const away = render(fold([user, agent, spawn, { ...started, id: 'else' }]), { s: { sessionId: 's', cwd: '/p', hub: 'mac' } }).join('');
  assert.ok(away.includes('data-open="5b1c" data-on="mac"') && away.includes('data-open="else" data-on="mac"'), away);

  // Nothing in an item becomes markup, and only web addresses are links.
  const evil = '"><img src=x onerror=alert(1)>';
  for (const target of ['javascript:alert(1)', ' javascript:alert(1)', 'JAVASCRIPT:alert(1)//https://x', 'data:text/html,x', '//x.example', 'file:///etc/passwd', '', 7, null, {}]) {
    const html = render(fold([user, { ...pr, link: { open: 'url', target } }, { ...ticket, link: { open: 'url', target } }])).join('');
    assert.ok(!html.includes('<a ') && !html.includes('javascript') && count(html, 'class="toolcard made"') === 2, String(target));
  }
  assert.ok(!render(fold([user, { ...pr, link: { open: 'portal', target: 'https://x.example' } }])).join('').includes('<a '));
  const hostile = [user, ...[board, pr, ticket, agent].map((it) => ({ ...it, id: it.id + evil, title: evil, summary: evil, repo: evil, key: evil, label: evil, provider: evil, link: { ...it.link, target: 'https://x/' + evil } })),
    { ...named('error'), error: { ...named('error').error, message: evil, scope: evil } }];
  for (const html of both(hostile).map((b) => b.join(''))) assert.ok(!html.includes('<img') && count(html, '&lt;img') >= 5, html);
  // Of a wrong shape: no card or a plain one, never a broken page.
  for (const it of [board, pr, ticket, agent, named('file')]) {
    for (const bad of [null, 7, {}, [], '']) {
      for (const field of [...Object.keys(it), 'label', 'key']) if (field !== 'kind') both([user, { ...it, [field]: bad }, hel]);
      both([user, { ...Object.fromEntries(Object.keys(it).map((k) => [k, bad])), kind: it.kind }]);
    }
    both([user, { kind: it.kind }]);
  }
  assert.ok(render(fold([user, { ...pr, repo: undefined, number: 'x' }])).join('').includes('github.com/o/r#12'));

  // An error is a card of its own words, in view whatever folds; one that does not say reads as before.
  for (const scope of ['turn', 'session', 'galaxy']) {
    const error = { ...named('error'), error: { ...named('error').error, scope } };
    for (const blocks of both([user, tool('a'), done('a'), error, error, tool('b'), done('b'), { ...error, text: 'still', error: { ...error.error, id: 'e2', message: 'Still <b>' } }, hel])) {
      const cards = blocks.filter((b) => b.includes('errcard'));
      assert.ok(cards.length === 2 && cards[0].includes('rate limited') && cards[1].includes('Still &lt;b&gt;') && !blocks.join('').includes('⚠️'), blocks.join('\n'));
      assert.ok(cards[0].includes({ turn: 'Turn failed', session: 'Session error', galaxy: '>Error<' }[scope]));
    }
  }
  for (const error of [true, {}, { message: '' }, { message: 7 }, 'x', undefined]) {
    for (const html of both([user, { ...named('error'), error }]).map((b) => b.join(''))) assert.ok(html.includes('⚠️ Error: rate limited') && !html.includes('errcard'), html);
  }
}

// A session that switched provider: its instructions are the divider's to tell.
{
  const lead = { role: 'user', content: 'You are taking over an in-progress session from another AI coding agent.\n\nRead the brief.', timestamp: 1000 };
  const turns = [lead, says('I have the brief.'), user, says('Fixed.')];
  assert.ok(!render(turns, { switched: true }).join('').includes('taking over') && render(turns).join('').includes('taking over'));
  assert.match(switchHtml({ provider: 'codex', settings: { model: '<gpt>' } }), /Switched to Codex · .*&lt;gpt&gt;/);
}

console.log('test-mobile-next-transcript: Simplified chat folds work and nothing else, settled cards read as chips, lines and receipts, and what was made has one card each');
