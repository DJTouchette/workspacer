#!/usr/bin/env node
// /m-next's Simple mode (assets/web/m-next/js/views/transcript.js): a turn's
// calls and the short notes between them are one line, and nothing worth
// reading is folded into it.
import assert from 'node:assert/strict';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const store = new Map();
globalThis.localStorage = { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, String(v)), removeItem: (k) => store.delete(k) };
globalThis.location = { search: '', pathname: '/m-next/', origin: 'http://localhost', host: 'localhost', protocol: 'http:', hash: '' };
globalThis.document ??= { addEventListener() {}, visibilityState: 'visible', hidden: false };
globalThis.window ??= globalThis;
globalThis.addEventListener ??= () => {};

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const { transcriptBlocks, isAside } = await import(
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

const turn = [user, says('I will look first.', read), says('Now the edit.', edit), says('Now the tests.', bash), says('All done.')];
let out = render(turn);
assert.equal(lines(out).length, 1, 'one line for the turn');
assert.match(lines(out)[0], /3 steps.*1 file changed · read 1 · 1 command.*\+2.*−1/s);
const joined = out.join('');
assert.ok(joined.includes('I will look first.') && joined.includes('All done.'), 'text before and after the work stays');
assert.ok(!joined.includes('Now the edit.') && !joined.includes('Now the tests.'), 'notes between calls fold');
assert.ok(joined.indexOf('workline') < joined.indexOf('All done.'), 'the reply follows the line');

// Opened, it holds the calls and the notes in order.
const opened = lines(render(turn, { open: new Set(['s:w:r']) }))[0];
const at = ['>Read<', 'Now the edit.', '>Edit<', 'Now the tests.', '>Command<'].map((t) => opened.indexOf(t));
assert.ok(at.every((n, i) => n > 0 && (!i || n > at[i - 1])), `in order: ${at}`);

// Off, the page is as it was: a card per run of calls and every note in view.
out = render(turn, { simple: false });
assert.equal(lines(out).length, 0);
assert.equal(out.filter((b) => b.startsWith('<div class="work"')).length, 3);

// Running: the line names the running call, then waits as "Working".
const running = call('x', 'Bash', { command: 'cargo build' }, 'running');
assert.match(lines(render([user, says('', read, running)], { working: true }))[0], /class="h">Command<.*cargo build/s);
assert.match(lines(render([user, says('', read)], { working: true }))[0], /class="h">Working</);
assert.match(lines(render([user, says('', read)]))[0], /class="h">1 step</);
assert.match(lines(render([user, says('', { ...bash, status: 'failed' })]))[0], /1 failed/);

// Text worth reading, subagents and workflows split the work.
for (const text of ['Which one?', 'x'.repeat(281), 'a\nb\nc\nd', '```\ncode\n```', '⚠️ API error', "You've hit your weekly limit · resets 3pm"]) {
  assert.equal(isAside(text), false, text.slice(0, 20));
  const blocks = render([user, says('', read), says(text, bash)]);
  assert.equal(lines(blocks).length, 2, text.slice(0, 20));
}
assert.equal(lines(render([user, says('', read, call('w', 'Workflow', { name: 'w' }), bash)])).length, 2);
const agent = call('a', 'Agent', { description: 'Audit', prompt: 'Read every file.' });
assert.ok(!render([user, says('', agent)]).join('').includes('Read every file.'), 'a brief waits for its card');
assert.ok(render([user, says('', agent)], { open: new Set(['s:a:a']) }).join('').includes('Read every file.'));
assert.ok(render([user, says('', agent)], { simple: false }).join('').includes('Read every file.'));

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
  const key = 's:w:t1';
  const opened = render(fold([use, settledBy({ outcome: 'allowed_always', rule: 'git push' })]), { simple, open: new Set([key]) }).join('');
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

console.log('test-mobile-next-transcript: Simple mode folds work and nothing else, settled cards read as chips, lines and receipts');
