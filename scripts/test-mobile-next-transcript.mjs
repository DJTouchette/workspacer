#!/usr/bin/env node
// /m-next's Simplified chat (assets/web/m-next/js/views/transcript.js): a turn's
// calls and progress notes are one line, and nothing worth reading is folded
// into it.
import assert from 'node:assert/strict';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

import { renderMarkdown } from '../services/hub-rs/assets/web/m-next/js/markdown.js';

const store = new Map();
globalThis.localStorage = { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, String(v)), removeItem: (k) => store.delete(k) };
globalThis.location = { search: '', pathname: '/m-next/', origin: 'http://localhost', host: 'localhost', protocol: 'http:', hash: '' };
globalThis.document ??= { addEventListener() {}, visibilityState: 'visible', hidden: false };
globalThis.window ??= globalThis;
globalThis.addEventListener ??= () => {};

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const { transcriptBlocks, isAside, workedLabel } = await import(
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
  const react = call('x', 'mcp__workspacer__react', {}), codex = call('y', 'react', {});
  const reactions = new Map([['u1', { agent: '👍' }]]);
  const quiet = [said('Thanks!', 'u1', 1000), { ...says('', call('s', 'ToolSearch', {})), timestamp: 1500 }, { ...says('', react), timestamp: 2000 }];
  for (const more of [{}, { working: true }]) {
    const blocks = render(quiet, { reactions, ...more });
    assert.equal(blocks.length, 1, 'only what you said');
    assert.ok(blocks[0].includes('👍'));
  }
  assert.equal(render([quiet[0], says('', codex)], { reactions }).length, 1, 'Codex names no server');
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
// The words of a quiet line come first, then its arrow.
assert.ok(lines(out)[0].indexOf('class="h"') < lines(out)[0].indexOf('<svg'));
// The agent's program speaking is no reply.
turns = fold([{ kind: 'assistant_text', notice: true, text: 'Reconnected.' }, { kind: 'assistant_text', text: 'Done.' }]);
assert.match(render(turns).join(''), /class="noticeline".*Reconnected\..*class="prose".*Done\./s);
assert.ok(renderMarkdown('| a | b |\n|-|:-:|\n| 1 | 2 |').includes('<table>'), 'one dash makes a table');

console.log('test-mobile-next-transcript: Simplified chat folds work and nothing else, settled cards read as chips, lines and receipts');
