#!/usr/bin/env node
// The file list of the timeline plugin (plugins/examples/transcript-timeline) in
// a real browser, against a scripted bus: what `file` items, an answer of
// sessions.changedFiles and, without either, the calls themselves say, at each
// position of the scrubber.
//
// Needs Playwright with a Chromium it can launch; without one it says so and
// exits 0, so it is not part of `make` targets that run everywhere.
// SHOTS=<dir> also saves a screenshot.
import fs from 'node:fs';
import http from 'node:http';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const PAGE = path.join(ROOT, 'plugins/examples/transcript-timeline/ui/index.html');
let chromium;
try { ({ chromium } = createRequire(import.meta.url)('playwright')); }
catch { console.log('test-timeline-files: playwright is not installed; skipped'); process.exit(0); }

const failures = [];
let checks = 0;
const check = (ok, what, detail) => { checks++; if (!ok) failures.push(what + (detail === undefined ? '' : ': ' + JSON.stringify(detail))); };
const same = (got, want, what) => check(JSON.stringify(got) === JSON.stringify(want), what, { got, want });

// ── the chats ──────────────────────────────────────────────────────────────
const at = (s) => new Date(Date.UTC(2027, 0, 2, 10, 0, s)).toISOString();
const user = (text, s) => ({ kind: 'user_message', text, timestamp: at(s) });
const say = (text, s) => ({ kind: 'assistant_text', text, timestamp: at(s) });
const use = (id, name, input, s) => ({ kind: 'tool_use', id, name, input, timestamp: at(s) });
const result = (id, content, s, is_error = false) => ({ kind: 'tool_result', tool_use_id: id, content, is_error, timestamp: at(s) });
const file = (p, change, s, more = {}) => ({ kind: 'file', id: p, path: p, change, link: { open: 'file', target: p }, by: { who: 'agent', tool_use_id: more.call }, via: more.call ? 'tool' : 'folder', timestamp: at(s), ...more, call: undefined });

const HOSTILE = '/w/<img src=x onerror="window.__hacked=1">\'&\u202egnp.exe\n.js';
const UPDATED = 'The file has been updated successfully.';
const chats = {
  // A new engine's chat, with the tools of several providers.
  items: [
    user('Make the parser strict', 1), // 1
    use('r1', 'Read', { file_path: '/w/src/parse.rs' }, 2), result('r1', 'fn parse() {}', 3), // 3
    use('e1', 'Write', { file_path: '/w/src/strict.rs', content: 'let a = 1;\n' }, 4), result('e1', 'File created successfully', 5), file('/w/src/strict.rs', 'added', 5, { call: 'e1' }), // 6
    use('e2', 'Edit', { file_path: '/w/src/parse.rs', old_string: 'nope', new_string: 'x' }, 6), result('e2', 'String not found', 7, true), // 8
    use('e3', 'Edit', { file_path: '/w/src/strict.rs', old_string: '1', new_string: "$& + '2'" }, 8), result('e3', UPDATED, 9), file('/w/src/strict.rs', 'modified', 9, { call: 'e3' }), // 11
    use('e4', 'edit', { filePath: 'src/other.rs', oldString: 'two', newString: 'TWO' }, 10), result('e4', 'Edit applied successfully.', 11), file('/w/src/other.rs', 'modified', 11, { call: 'e4' }), // 14
    use('e5', 'apply_patch', { path: '/w/a.txt', changes: [{ path: '/w/a.txt', kind: { type: 'update', move_path: '/w/b.txt' }, diff: '@@ -1 +1 @@\n-one\n+ONE\n\nMoved to: /w/b.txt' }, { path: '/w/gone.txt', kind: { type: 'delete' }, diff: 'bye\n' }] }, 12), // 15
    result('e5', 'completed', 13), file('/w/b.txt', 'renamed', 13, { call: 'e5', old_path: '/w/a.txt' }), file('/w/gone.txt', 'deleted', 13, { call: 'e5' }), // 18
    use('c1', 'Bash', { command: 'make gen' }, 14), result('c1', 'ok', 15), say('Done.', 16), // 21
    user('And now the docs', 20), // 22
    { kind: 'board', id: 'b1', title: 'Load test', revision: 1, link: { open: 'board', target: 'b1' }, by: { who: 'agent' }, via: 'hub' }, // 23
    // Of the first turn, though the second has begun.
    file('/w/gen/out.rs', 'added', 15, { shared: true }), file('/w/src/strict.rs', 'modified', 15, { more: 3 }), // 25
    { kind: 'later_kind', anything: [1] }, // 26
    use('e6', 'Write', { file_path: HOSTILE, content: '<img src=x onerror="window.__hacked=2">' }, 21), result('e6', 'File created', 22), file(HOSTILE, 'added', 22, { call: 'e6' }), // 29
    use('e7', 'Delegate', {}, 23), result('e7', 'ok', 24), file('/w/docs/a.md', 'unknown', 24, { call: 'e7' }), // 32
  ],
  // Older ones have no `file` items.
  old: [
    user('Hi', 1),
    use('o1', 'edit', { path: 'x.txt', edits: [{ oldText: 'a', newText: 'b' }] }, 2), result('o1', 'Successfully replaced 1 block(s)', 3), // 3
    use('o2', 'apply_patch', '*** Begin Patch\n*** Add File: y.txt\n+hello\n*** End Patch\n', 4), result('o2', 'Success', 5), // 5
    use('o3', 'edit', { path: 'x.txt', edits: [{ oldText: 'b', newText: 'c' }] }, 6), result('o3', 'Successfully replaced 1 block(s)', 7), // 7
    use('o4', 'apply_patch', '*** Begin Patch\n*** Add File: z.txt\n+no\n*** End Patch\n', 8), result('o4', 'patch rejected by user', 9), // 9
  ],
  // An older hub: nobody answers.
  none: [
    user('Hi', 1),
    use('n1', 'Write', { file_path: '/w/n.txt', content: 'n\n' }, 2), result('n1', 'File created successfully', 3), // 3
    use('n2', 'Edit', { file_path: '/w/fail.txt', old_string: 'a', new_string: 'b' }, 4), result('n2', 'The user denied this tool use.', 5, true),
    use('n3', 'Edit', { file_path: '/w/running.txt', old_string: 'a', new_string: 'b' }, 6),
  ],
};
// Begun with an older engine, gone on with a new one.
chats.mixed = [...chats.old, user('More', 10), use('m1', 'write', { path: 'y.txt', content: 'bye' }, 11), result('m1', 'ok', 12), file('/w/y.txt', 'modified', 12, { call: 'm1' })];
// A chat of one patch, and what the files of it are.
const patched = (input, files) => [user('Hi', 1), use('p1', 'apply_patch', input, 2), result('p1', 'Success', 3), ...files.map(([p, change, more]) => file(p, change, 3, { call: 'p1', ...more }))];
chats.twins = patched('*** Begin Patch\n*** Update File: package.json\n+root\n*** Update File: x/package.json\n+short\n*** Update File: apps/x/package.json\n+app\n*** End Patch\n',
  [['/w/package.json', 'modified'], ['/w/apps/x/package.json', 'modified'], ['/w/sub/apps/x/package.json', 'modified']]);
chats.odd = patched({ changes: [{ path: '/w/odd.txt', kind: { type: 'update', move_path: 5 }, diff: '+odd' }, { path: '/w/b.txt', kind: 'add', diff: 'b' }] }, [['/w/other.txt', 'modified'], ['/w/odd.txt', 'modified']]);
chats.windows = patched('*** Begin Patch\n*** Update File: src/a.txt\n+a\n*** Update File: lib\\..\\src/b.txt\n+b\n*** End Patch\n', [['C:\\w\\src\\a.txt', 'modified'], ['C:\\w\\src\\b.txt', 'modified']]);
chats.again = [user('Hi', 1), use('g1', 'Bash', {}, 2), result('g1', 'ok', 3), file('/w/g.txt', 'deleted', 3, { call: 'g1' }), file('/w/g.txt', 'added', 4)];
chats.rejected = [...chats.old.slice(0, 5), use('j1', 'apply_patch', '*** Begin Patch\n*** Update File: y.txt\n+no\n*** End Patch\n', 6), result('j1', 'patch rejected by user', 7)];
chats.twice = [...chats.old, use('w1', 'edit', { path: 'x.txt', oldText: 'c', newText: 'd' }, 10), result('w1', 'ok', 11), file('/w/x.txt', 'modified', 11, { call: 'w1' }), result('w1', 'ok', 12)];
chats.saved = chats.items.slice(); // it is over
chats.stream = [user('Hi', 1)];
chats.passing = chats.old.slice(0, 3);
chats.flaky = chats.old.slice();
chats.plan = [{ kind: 'plan', steps: [{ content: 'Run the tests', status: 'in_progress' }] }];
// Only as the messages of a Claude transcript.
const messages = [
  { role: 'user', content: 'Hi', raw: { timestamp: at(1) } },
  { role: 'assistant', content: [{ type: 'tool_use', id: 't1', name: 'Write', input: { file_path: '/w/t.txt', content: 't' } }], raw: { timestamp: at(2) } },
  { role: 'user', content: [{ type: 'tool_result', tool_use_id: 't1', content: 'File created' }], raw: { timestamp: at(3) } },
  { role: 'assistant', content: 'Done', raw: { timestamp: at(4) } },
];

// What the engine makes of the chat `old`, each file once as of `before`.
function oldFiles({ beforeSeq = 1e9 }) {
  const x = (item, call) => ({ path: '/w/x.txt', change: 'modified', via: 'tool', item, turn: 1, tool_use_id: call, timestamp: at(item) });
  const y = { path: '/w/y.txt', change: 'added', via: 'tool', item: 5, turn: 1, tool_use_id: 'o2', timestamp: at(5) };
  const files = beforeSeq > 7 ? [y, x(7, 'o3')] : beforeSeq > 5 ? [x(3, 'o1'), y] : beforeSeq > 3 ? [x(3, 'o1')] : [];
  return { seq: 9, first_seq: 1, files, more: 0, commands: { checked: null, reason: null } };
}

const asks = [];
const control = { hold: null, seqs: {}, stream: null, flaky: 0, checked: false, polls: 0, most: 0 };
async function answer(method, p) {
  const live = [...Object.keys(chats), 'transcript'].filter((id) => id !== 'saved').map((sessionId) => ({ sessionId, cwd: sessionId === 'windows' ? 'C:\\w' : '/w', state: 'idle' }));
  if (method === 'sessions.snapshots') return live;
  if (method === 'sessions.forDirectory') return p.cwd === '/w' ? [{ sessionId: 'saved' }] : [];
  if (method === 'sessions.conversation') {
    if (p.sessionId === 'stream' && p.sinceSeq) {
      // Slower than the page asks, and a message that grows is one item.
      control.most = Math.max(control.most, ++control.polls);
      await new Promise((done) => setTimeout(done, 100));
      control.polls--;
      if (control.stream) return { seq: control.stream.length + 1, items: [say(control.stream, 2)], item_ids: [2] };
    }
    const all = chats[p.sessionId] || [];
    const ids = all.map((_, i) => i + 1).filter((id) => id > (p.sinceSeq || 0));
    const reply = { seq: control.seqs[p.sessionId] ?? all.length, first_seq: 1, items: ids.map((id) => all[id - 1]), item_ids: ids };
    if (control.hold && control.hold.is(p)) { control.hold.reached(); await control.hold.released; }
    return reply;
  }
  if (method === 'sessions.transcript') return { messages };
  if (method === 'sessions.changedFiles') {
    asks.push(p);
    if (p.sessionId === 'none') throw new Error('no provider for sessions.changedFiles');
    if (p.sessionId === 'items') return { files: [], more: 0, commands: { checked: null } };
    if (p.sessionId === 'flaky' && control.flaky-- > 0) throw new Error('timed out');
    if (p.sessionId === 'passing') return { ...oldFiles(p), commands: { checked: control.checked, reason: 'the turn is not over' } };
    return oldFiles(p);
  }
  throw new Error(`no provider for ${method}`);
}

const server = http.createServer((req, res) => { res.setHeader('content-type', 'text/html'); res.end(fs.readFileSync(PAGE)); });
await new Promise((done) => server.listen(0, '127.0.0.1', done));
const url = `http://127.0.0.1:${server.address().port}/`;

let browser;
try { browser = await chromium.launch(); }
catch (e) { server.close(); console.log(`test-timeline-files: no Chromium to launch (${String(e.message).split('\n')[0]}); skipped`); process.exit(0); }

try {
  const page = await browser.newPage({ viewport: { width: 1200, height: 720 } });
  page.setDefaultTimeout(5000);
  page.on('pageerror', (e) => e.message.includes('on purpose') || failures.push(`page error: ${e.message}`));
  await page.addInitScript(() => { const every = window.setInterval; window.setInterval = (f, ms) => every(f, ms === 1500 ? 40 : ms); });
  await page.routeWebSocket(/\/bus/, (ws) => ws.onMessage(async (text) => {
    const f = JSON.parse(text);
    if (f.op !== 'call') return;
    let reply;
    try { reply = { op: 'result', id: f.id, result: await answer(f.method, f.params) }; }
    catch (e) { reply = { op: 'error', id: f.id, error: e.message }; }
    ws.send(JSON.stringify(reply));
  }));

  const open = async (sessionId) => {
    await page.goto(`${url}?sessionId=${sessionId}`);
    await page.waitForFunction(() => document.querySelector('#slider').max > 0);
    await page.waitForFunction(() => !asked.busy);
  };
  const scrub = async (n) => {
    await page.evaluate((n) => { const s = document.querySelector('#slider'); s.value = n; s.dispatchEvent(new Event('input')); }, n);
    await page.waitForFunction(() => !asked.busy);
  };
  const rows = () => page.$$eval('.frow', (all) => all.map((row) => [
    row.querySelector('.badge').textContent, row.querySelector('.n').textContent,
    ...[...row.querySelectorAll('.was, .mark')].map((e) => e.textContent)].join(' | ')));
  const text = (sel) => page.$eval(sel, (e) => e.textContent);
  const view = () => text('#fileView');
  const pick = (name) => page.locator('.frow', { hasText: name }).first().click();
  const touched = async () => /files touched (\d+)/.exec(await text('#stats'))[1];
  const FOLDER = 'changed during this turn';

  // ── a chat with `file` items ──
  await open('items');
  const end = [
    'modified | /w/src/other.rs', 'renamed | /w/b.txt | was /w/a.txt', 'deleted | /w/gone.txt',
    `added | /w/gen/out.rs | ${FOLDER}, in a folder shared with other agents`, 'added | /w/src/strict.rs',
    'added | /w/<img src=x onerror="window.__hacked=1">\'&\\u{202e}gnp.exe\\u{a}.js', 'written | /w/docs/a.md',
  ];
  same(await rows(), end, 'the list at the end');
  check(!(await text('#fileList')).includes('/w/src/parse.rs'), 'a failed edit is no change');
  same(await text('#moreFiles'), 'and 3 more files', 'the files there were too many of');
  same(await touched(), '10', 'files touched');
  if (process.env.SHOTS) { await pick('b.txt'); await page.screenshot({ path: path.join(process.env.SHOTS, 'timeline.png') }); await pick('a.md'); }
  check((await view()).includes('does not have the content'), 'a call that says no text', await view());
  await pick('onerror');
  check((await view()).includes('window.__hacked=2'), 'the text of a hostile file is shown as text');
  await pick('b.txt');
  check((await view()).includes('-one') && (await view()).includes('+ONE') && !(await view()).includes('bye'), 'a patch shows the part of its file', await view());
  await pick('gone.txt');
  check((await view()).includes('bye'), 'what a deleted file had', await view());
  await pick('strict.rs');
  check((await view()).includes('changes so far') && (await view()).includes('does not have the content'), 'a file the folder changed is not put together', await view());

  await scrub(0);
  same([await rows(), await touched()], [[], '0'], 'nothing at the beginning');
  await scrub(3);
  same(await rows(), [], 'a file that was read');
  await scrub(5);
  same(await rows(), [], 'a call that wrote counts from its item on');
  await scrub(6);
  same(await rows(), ['added | /w/src/strict.rs'], 'the first file');
  await scrub(8);
  same([await rows(), await touched()], [['added | /w/src/strict.rs'], '1'], 'after the failed edit');
  await scrub(11);
  same(await rows(), ['added | /w/src/strict.rs'], 'a file that was added stays so');
  await pick('strict.rs');
  check((await text('.fullfile')) === "let a = $& + '2';\n" && (await text('.hl')) === "$& + '2'", 'the file as its calls left it', await view());
  await scrub(14);
  await pick('other.rs');
  check((await text('.diff-old')) === 'two' && (await text('.diff-new')) === 'TWO', 'another provider’s edit', await view());
  await scrub(20);
  check(!(await rows()).join().includes('gen/out.rs'), 'the turn is not over');
  await scrub(21);
  check((await rows()).join().includes('gen/out.rs'), 'a file of the turn that is behind the next message', await rows());
  const atTurnEnd = await rows();
  await scrub(25);
  same(await rows(), atTurnEnd, 'and nothing new where the item is');
  await scrub(26);
  same(await page.$$eval('#chat .item', (all) => all.filter((e) => !e.textContent.trim()).length), 0, 'no empty rows');
  same(await page.$$eval('#chat .item', (all) => all.length), 17, 'kinds without a row leave the others as they are');
  await scrub(chats.items.length);
  same(await rows(), end, 'forward again');
  same(await page.evaluate(() => window.__hacked), undefined, 'nothing in a path or a file runs');
  same(await page.$$eval('#ticks .tick', (all) => all.filter((t) => t.style.background.includes('127, 206, 140')).length), 8, 'green ticks: six calls and two of the folder');

  // ── an item that comes while it is watched ──
  const length = chats.items.length;
  chats.items.push(file('/w/live.txt', 'added', 30));
  await page.waitForFunction(() => document.querySelector('#fileList').textContent.includes('/w/live.txt'));
  check((await rows()).at(-1) === `added | /w/live.txt | ${FOLDER}`, 'a live file', await rows());
  chats.items.length = length;

  // ── an older chat ──
  await open('old');
  const oldRows = ['added | /w/y.txt', 'modified | /w/x.txt'];
  same(await rows(), oldRows, 'the answer of sessions.changedFiles');
  check((await text('#filesNote')).includes('commands changed may be missing'), 'and what it does not know');
  check((await view()).includes('a') && (await page.$$eval('.diff-new', (all) => all.map((e) => e.textContent))).join() === 'b,c', 'both edits of a file', await view());
  await scrub(3);
  same(await rows(), ['modified | /w/x.txt'], 'a file that changed again later');
  same(await page.$$eval('.diff-new', (all) => all.map((e) => e.textContent)), ['b'], 'and only its first edit');
  await scrub(5);
  same(await rows(), ['modified | /w/x.txt', 'added | /w/y.txt'], 'between the two');
  await scrub(2);
  same(await rows(), [], 'before the first result');
  const before = asks.length;
  await scrub(9); await scrub(3);
  same(asks.length, before, 'a position is asked for once');

  await open('mixed');
  same(await rows(), ['modified | /w/x.txt', 'added | /w/y.txt'], 'the old part and the items');
  same(await page.$('#filesNote'), null, 'a chat with file items has no note on commands');
  await scrub(chats.old.length);
  same(await rows(), oldRows, 'the old part alone');

  await open('transcript');
  same([await rows(), await touched()], [['added | /w/t.txt'], '1'], 'a transcript');
  await scrub(2);
  same(await rows(), [], 'a transcript, before the result');
  check(!asks.some((p) => p.sessionId === 'transcript'), 'a transcript has no positions to ask for');

  // ── nobody to ask ──
  await open('none');
  same([await rows(), await touched()], [['added | /w/n.txt'], '1'], 'only Claude’s calls that succeeded');
  check((await text('#filesNote')).startsWith('Only the edits of Claude’s own tools'), 'and it says so');
  await scrub(2);
  same(await rows(), [], 'a call without a result');
  await scrub(5); await scrub(3);
  same(asks.filter((p) => p.sessionId === 'none').length, 1, 'an old hub is asked once');

  // ── answers that fail or pass ──
  const asked = (id) => asks.filter((p) => p.sessionId === id).length;
  control.flaky = 1;
  await open('flaky');
  await page.waitForTimeout(200);
  same([await rows(), asked('flaky')], [[], 1], 'a request that failed is not made again by itself');
  await scrub(9);
  same([await rows(), asked('flaky')], [oldRows, 2], 'but at the next scrub');
  await open('passing');
  check((await text('#filesNote')).includes('the turn is not over'), 'a turn that is not over');
  const once = asked('passing');
  for (const words of ['Do', 'Don']) {
    chats.passing.push(say(words, 5));
    await page.waitForFunction((words) => [...document.querySelectorAll('.assistant .bubble')].at(-1)?.textContent === words, words);
  }
  same(asked('passing'), once, 'not asked again at each piece of news');
  control.checked = true;
  chats.passing.push(say('Done', 5));
  await page.waitForFunction(() => !document.querySelector('#filesNote') && !asked.busy, null, { timeout: 20000 });
  same(asked('passing'), once + 1, 'but once some time has passed');
  same(await rows(), ['modified | /w/x.txt'], 'the answer after it');

  // ── what calls say ──
  await open('twins');
  const added = () => page.$$eval('.diff-new', (all) => all.map((e) => e.textContent).join());
  const diffs = {};
  for (const [i, name] of ['/w/package.json', '/w/apps/x/package.json', '/w/sub/apps/x/package.json'].entries()) { await page.locator('.frow').nth(i).click(); diffs[name] = await added(); }
  same(diffs, { '/w/package.json': '+root', '/w/apps/x/package.json': '+app', '/w/sub/apps/x/package.json': '+app' }, 'paths that end the same');
  await open('rejected');
  await pick('y.txt');
  same([await added(), await page.$$eval('.frow .c', (all) => all.length)], ['+hello', 0], 'a rejected patch is no change');
  await open('again');
  same(await rows(), [`modified | /w/g.txt | ${FOLDER}; a tool edited it before`], 'deleted by a tool, and there again');
  await open('odd');
  await pick('odd.txt');
  same(await added(), '+odd', 'a new name that is none');
  await open('windows');
  await pick('a.txt');
  same([await rows(), await added()], [['modified | C:\\w\\src\\a.txt', 'modified | C:\\w\\src\\b.txt'], '+a'], 'Windows paths');
  await pick('b.txt');
  same(await added(), '+b', 'a Windows path with both separators');
  await open('twice');
  check((await page.evaluate(() => known().oldEnd)) === 10, 'a result told twice');
  await open('plan');
  check((await text('.plan')).includes('Run the tests'), 'the steps of a plan');

  // ── streaming, and switching chats ──
  await open('stream');
  for (const words of ['He', 'Hel', 'Hell']) {
    control.stream = words;
    await page.waitForFunction((words) => [...document.querySelectorAll('.assistant .bubble')].at(-1)?.textContent === words, words);
  }
  await page.waitForTimeout(300);
  same([await page.$$eval('.assistant .bubble', (all) => all.length), control.most], [1, 1], 'a growing message is one, and polls do not overlap');

  const hold = (is) => {
    const h = { is };
    h.reach = new Promise((done) => { h.reached = done; });
    h.released = new Promise((done) => { h.release = done; });
    return (control.hold = h);
  };
  const settled = async (h) => {
    await page.selectOption('#picker', 'saved');
    await page.waitForFunction((n) => document.querySelector('#slider').max == n, chats.items.length);
    h.release(); control.hold = null;
    await page.waitForTimeout(150);
    return [await page.evaluate(() => items.length), (await rows()).length];
  };
  const own = [chats.items.length, end.length];
  let h = hold((p) => p.sessionId === 'old');
  await page.goto(`${url}?sessionId=old`);
  await h.reach;
  same(await settled(h), own, 'a chat that loads after another was picked');
  await open('mixed');
  h = hold((p) => p.sessionId === 'mixed' && p.sinceSeq);
  chats.mixed.push(say('late', 20));
  await h.reach;
  same(await settled(h), own, 'a late poll');
  await open('mixed');
  h = hold((p) => p.sessionId === 'mixed' && !p.sinceSeq);
  control.seqs.mixed = 1;
  await h.reach;
  same(await settled(h), own, 'a late whole read');
  delete control.seqs.mixed;

  // ── an error in drawing ──
  await open('items');
  await page.evaluate(() => { window.draws = renderFiles; renderFiles = () => { throw new Error('on purpose'); }; });
  await page.selectOption('#picker', 'mixed');
  await page.waitForFunction((n) => items.length === n, chats.mixed.length);
  await page.evaluate(() => { renderFiles = window.draws; });
  chats.mixed.push(file('/w/after.txt', 'added', 30));
  await page.waitForFunction(() => document.querySelector('#fileList').textContent.includes('after.txt'));
  check(true, 'polling goes on after an error in drawing');
} finally {
  await browser.close();
  server.close();
}

if (failures.length) { console.error(`test-timeline-files: ${failures.length} of ${checks} checks failed:\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-timeline-files: ok (${checks} checks)`);
