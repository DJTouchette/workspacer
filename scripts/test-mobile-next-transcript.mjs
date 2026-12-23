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

console.log('test-mobile-next-transcript: Simple mode folds work and nothing else');
