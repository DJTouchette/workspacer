#!/usr/bin/env node
// The phone's Changes list and a file's diff (/m-next's js/views/island.js)
// against a scripted hub: a file's state is said in words, an unchanged
// column says nothing, and the diff asks for what git says is there (new,
// staged, not staged, or both) under the session's folder. The Branch view
// shows what is committed too, and a turn's card and diffs come from what the
// engine recorded or the chat says (js/changes.js), or from an estimate without
// the calls that changed nothing. Older turns are asked about.
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const JS = path.join(ROOT, 'services/hub-rs/assets/web/m-next/js');
const calls = [], replies = new Map();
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
    setTimeout(() => { let result; try { result = fn ? fn(f.params) : null; } catch (e) { this.frame({ op: 'error', id: f.id, error: e.message }); return; } this.frame({ op: 'result', id: f.id, result }); }, 0);
  }
  close() { this.readyState = 3; }
}
// The overlay as a sheet uses it: its markup, and buttons to press.
const buttons = [];
const node = () => ({ classList: { add() {}, remove() {} }, dataset: {}, querySelector: () => node(),
  querySelectorAll: (q) => { if (q !== '[data-i]') return []; buttons.length = 0; for (const [, i] of overlay.innerHTML.matchAll(/data-i="(\d+)"/g)) buttons.push({ dataset: { i } }); return buttons; } });
const overlay = Object.assign(node(), { innerHTML: '' });
const target = () => ({ addEventListener() {} });
globalThis.WebSocket = FakeSocket;
globalThis.location = { search: '', hash: '', protocol: 'https:', host: 'hub.example', hostname: 'hub.example', pathname: '/m-next/' };
globalThis.history = { state: null, pushState() {}, back() {} };
globalThis.localStorage = { getItem: () => null, setItem() {}, removeItem() {} };
globalThis.document = Object.assign(target(), { visibilityState: 'visible', getElementById: () => overlay, createElement: () => ({}) });
globalThis.window = target();
globalThis.requestAnimationFrame = (fn) => setTimeout(fn, 0);

const settle = () => new Promise((r) => setTimeout(r, 40));
const failures = [];
let checks = 0;
const check = (name, ok, detail = '') => { checks++; if (!ok) failures.push(name + (detail ? ': ' + detail : '')); };
const diffs = () => calls.filter((c) => c.method === 'git.diff').map(({ params: { path: p, staged, untracked, oldPath } }) => ({ p, staged, untracked, ...(oldPath ? { oldPath } : {}) }));
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

replies.set('git.status', () => ({ branch: 'main', root: '/repo', files: [
  { path: 'web/edited.js', staged: ' ', unstaged: 'M' },
  { path: 'web/new.js', staged: '?', unstaged: '?' },
  { path: 'web/staged.js', staged: 'A', unstaged: ' ' },
  { path: 'web/both.js', staged: 'M', unstaged: 'M' },
  { path: 'web/name.js', staged: 'R', unstaged: ' ', orig_path: 'web/old.js' },
] }));
replies.set('git.diff', (p) => ({ diff: `@@ -1 +1 @@\n+${p.staged ? 'in the index' : 'in the folder'}` }));

const { connect } = await import(pathToFileURL(path.join(JS, 'bus.js')).href);
const { openChanges, openDiff, openTurn } = await import(pathToFileURL(path.join(JS, 'views/island.js')).href);
const s = { sessionId: 's1', cwd: '/repo/web' };
connect();
await settle();

await openChanges(s, null);
const said = [...overlay.innerHTML.matchAll(/<span class="m">([^<]*)<\/span>/g)].map((m) => m[1]);
check('each state in words', same(said, ['modified', 'new', 'staged: added', 'staged: modified · modified', 'staged: renamed']), JSON.stringify(said));

const press = async (i) => { await openChanges(s, null); calls.length = 0; buttons[i].onclick(); await settle(); return diffs(); };
check('an edited file is compared, not read as new', same(await press(0), [{ p: 'web/edited.js', staged: false, untracked: false }]), JSON.stringify(diffs()));
check('a new file', same(await press(1), [{ p: 'web/new.js', staged: false, untracked: true }]));
check('a staged file', same(await press(2), [{ p: 'web/staged.js', staged: true, untracked: false }]));
check('both halves', same(await press(3), [{ p: 'web/both.js', staged: true, untracked: false }, { p: 'web/both.js', staged: false, untracked: false }])
  && /Staged/.test(overlay.innerHTML) && /in the index/.test(overlay.innerHTML) && /Not staged/.test(overlay.innerHTML) && /in the folder/.test(overlay.innerHTML));
check('a rename names the old file', same(await press(4), [{ p: 'web/name.js', staged: true, untracked: false, oldPath: 'web/old.js' }]));

// From a card or a tool call: a full path, or one from the session's folder.
for (const given of ['/repo/web/new.js', 'new.js', './new.js']) {
  calls.length = 0;
  await openDiff(s, given);
  check(`${given} is found`, same(diffs(), [{ p: 'web/new.js', staged: false, untracked: true }]), JSON.stringify(diffs()));
}
calls.length = 0;
await openDiff(s, 'committed.js');
check('a clean file says so', diffs().length === 0 && /No uncommitted changes/.test(overlay.innerHTML));

replies.set('git.diff', () => ({ diff: '+' + 'x'.repeat(100000), truncated: true }));
await openDiff(s, 'edited.js');
check('a cut diff and a cut line say so', /line shortened/.test(overlay.innerHTML) && /Only the start/.test(overlay.innerHTML) && overlay.innerHTML.length < 5000);

// ── once it is committed, the branch still shows it ─────────────────────────
replies.set('git.status', () => ({ branch: 'fix', root: '/repo', files: [] }));
replies.set('git.branchChanges', () => ({ root: '/repo', branch: 'fix', head: 'h', base: { name: 'origin/main', ref: 'refs/remotes/origin/main', commit: 'c0', ahead: 2 }, bases: [{ name: 'origin/main', ref: 'refs/remotes/origin/main', commit: 'c0', ahead: 2 }], truncated: false, problem: null,
  files: [{ path: 'web/done.js', status: 'M', added: 3, deleted: 1 }] }));
replies.set('git.branchDiff', () => ({ diff: '@@ -1 +1 @@\n+committed' }));
calls.length = 0;
await openChanges(s, null);
await settle();
check('a clean folder opens on the branch', /web\/done\.js/.test(overlay.innerHTML) && /origin\/main/.test(overlay.innerHTML), overlay.innerHTML.slice(0, 300));
buttons[0].onclick(); await settle();
check("with that file's diff against the base", calls.some((c) => c.method === 'git.branchDiff' && c.params.path === 'web/done.js') && /committed/.test(overlay.innerHTML), JSON.stringify(calls));

// ── what a turn changed ─────────────────────────────────────────────────────
const { parseTurns, placeTurns, filePatch } = await import(pathToFileURL(path.join(JS, 'changes.js')).href);
const { editedFiles } = await import(pathToFileURL(path.join(JS, 'views/transcript.js')).href);
const turn = (n, over) => ({ turn: n, complete: true, files: 1, startedAt: n * 10000, anchorAt: n * 10000 + 50, ...over });
const read = parseTurns({ available: true, enabled: true, turns: [turn(3), turn(1), turn(2, { complete: false }), turn(4, { files: 0 })] });
check('finished turns that changed something, in order', same(read.turns.map((t) => t.turn), [1, 3]) && read.whole);
check('recording that is off leaves the estimate', parseTurns({ available: true, enabled: false, turns: [] }).whole === false && parseTurns(null) === null);
const talk = [{ role: 'user', timestamp: 10000 }, { role: 'assistant', timestamp: 10040 }, { role: 'user', timestamp: 30000 }, { role: 'assistant', timestamp: 30040 }];
const placed = placeTurns([turn(1), turn(3)], talk);
check('each goes under its own turn', placed.get(2)?.[0].turn === 1 && placed.get(4)?.[0].turn === 3 && placed.size === 2, JSON.stringify([...placed]));
check('one from before what is loaded goes nowhere', placeTurns([turn(0, { startedAt: 1, anchorAt: 1 })], talk).size === 0);
const files = [{ path: 'a.js' }, { path: 'b.js' }], both = 'diff --git a/a.js b/a.js\n+one\ndiff --git a/b.js b/b.js\n+two\n';
check("a file's own part of the patch", /two/.test(filePatch(files, both, 1)) && !/one/.test(filePatch(files, both, 1)));
check('none when the patch was cut before it', filePatch(files, 'diff --git a/a.js b/a.js\n+one\n', 1) === '');
const edit = (file, status, over) => ({ name: 'Edit', status, input: { file_path: file, old_string: 'a', new_string: 'b' }, ...over });
const guessed = [...editedFiles([edit('/r/kept.js', 'complete'), edit('/r/denied.js', 'complete', { decision: { outcome: 'denied' } }), edit('/r/failed.js', 'failed'), edit('/r/waiting.js', 'running')]).keys()];
check('the estimate leaves out calls that were denied, failed or wait', same(guessed, ['/r/kept.js']), JSON.stringify(guessed));

// Code a turn pulled is not counted as its own, and the sheet says so.
const saidOf = async (r) => { replies.set('sessions.turnDiff', () => ({ patch: '', files: [{ path: 'web/a.js', status: 'modified', insertions: 1, deletions: 0 }], ...r })); await openTurn(s, 1); await settle(); return (/What this turn changed[^<]*/.exec(overlay.innerHTML) || [''])[0].trim(); };
const whole = 'What this turn changed';
for (const [name, r, words] of [
  ['an ordinary turn', { headMoved: false, pulledFiles: 0, mixedFiles: 0, pulledUnknown: false }, ''],
  ['a commit', { headMoved: true, pulledFiles: 0, mixedFiles: 0, pulledUnknown: false }, ', a commit or another checkout included'],
  ['pulled code left out', { headMoved: true, pulledFiles: 3, mixedFiles: 0, pulledUnknown: false }, ', without the code it pulled'],
  ['files both pulled and edited', { headMoved: true, pulledFiles: 3, mixedFiles: 1, pulledUnknown: false }, ', with some of the code it pulled'],
  ['only files both pulled and edited', { headMoved: true, pulledFiles: 0, mixedFiles: 1, pulledUnknown: false }, ', with the code it pulled'],
  ['a pull that could not be told apart', { headMoved: true, pulledFiles: 0, mixedFiles: 0, pulledUnknown: true }, ', with any code it pulled'],
  ['an engine that does not say', { headMoved: true }, ', a commit or another checkout included'],
]) { const said = await saidOf(r); check(`${name}, in words`, said.startsWith(whole) && said.slice(whole.length) === words, JSON.stringify(said)); }

// What the chat says of a recorded turn stands beside its files.
const one = (path, more) => ({ path, oldPath: '', change: 'modified', during: false, shared: false, ...more });
replies.set('sessions.turnDiff', () => ({ patch: '', files: [{ path: 'web/a.js', status: 'modified', insertions: 1, deletions: 0 }, { path: 'a.js', status: 'added', insertions: 1, deletions: 0 }] }));
const rowsSaid = () => [...overlay.innerHTML.matchAll(/<span class="n mono path">([^<]*)<\/span>\s*<span class="m">(.*?)<\/span><\/span>/g)].map((m) => [m[1], m[2].replace(/<[^>]+>/g, '')]);
await openTurn(s, 1, { root: '/repo', files: [one('/repo/a.js', { during: true })] });
check('a recorded file is marked by its whole path', same(rowsSaid(), [['web/a.js', '+1 −0'], ['a.js', 'added · changed during this turn · +1 −0']]), JSON.stringify(rowsSaid()));
await openTurn(s, 1, { root: 'C:/repo', files: [one('C:\\repo\\web\\a.js', { during: true })] });
check('on Windows too', rowsSaid()[0][1].startsWith('changed during this turn') && rowsSaid()[1][1] === 'added · +1 −0', JSON.stringify(rowsSaid()));
check('and the sheet says what that means', /no tool of the agent/.test(overlay.innerHTML));

// What the chat alone says: every change in words.
await openChanges(s, { more: 2, files: [one('/repo/web/a.js'), one('/repo/web/new.js', { oldPath: '/repo/web/edited.js', change: 'renamed' }), one('/repo/x', { change: 'unknown' }), one('/repo/web/gone.js', { change: 'deleted', during: true, shared: true })] });
check('each file, and what became of it', same(rowsSaid(), [['a.js', 'modified'], ['new.js', 'renamed from edited.js'], ['/repo/x', 'changed'], ['gone.js', 'deleted · changed during this turn, maybe by another agent']]), JSON.stringify(rowsSaid()));
check('those not listed are counted', /2 more files are not listed/.test(overlay.innerHTML));
buttons[0].onclick(); await settle();
check('its diff leads back to the list', /data-return/.test(overlay.innerHTML));

// ── older turns are asked about ─────────────────────────────────────────────
const { askFiles } = await import(pathToFileURL(path.join(JS, 'changes.js')).href);
const asks = () => calls.filter((c) => c.method === 'sessions.changedFiles').map((c) => c.params);
replies.set('sessions.changedFiles', () => ({ more: 1, files: [{ path: '/r/a', change: 'modified', via: 'tool' }, { path: '/r/b', change: 'modified', via: 'folder', edited: true, shared: true }, { path: '/r/c', change: 'deleted', via: 'folder', shared: true }, { path: 7 }] }));
let drew = 0;
const older = askFiles('s1', () => { drew++; });
calls.length = 0;
older.want(s, 1, [{ since: 1, before: 5 }, { since: 5 }]); older.want(s, 1, [{ since: 1, before: 5 }]);
await settle();
check('one at a time, the newest first', same(asks(), [{ sessionId: 's1', sinceSeq: 5 }]) && drew === 1, JSON.stringify(asks()));
check('the answer, as the chat would say it', same(older.get(5).files.map((f) => [f.path, f.during, f.shared]), [['/r/a', false, false], ['/r/b', false, false], ['/r/c', true, true]]) && older.get(5).more === 1, JSON.stringify(older.get(5)));
// What a command of the turn before did can land behind the next message.
replies.set('sessions.changedFiles', () => ({ files: [{ path: '/r/late', change: 'added', via: 'folder', turn: 1 }, { path: '/r/own', change: 'modified', via: 'tool', turn: 6 }, { path: '/r/any', change: 'modified', via: 'tool', turn: null }] }));
older.want(s, 1, [{ since: 6 }]); await settle();
check('a file of the turn before is not of this one', same(older.get(6).files.map((f) => f.path), ['/r/own', '/r/any']), JSON.stringify(older.get(6)));
// A slash command begins a turn here, not for the engine.
replies.set('sessions.changedFiles', () => ({ files: [{ path: '/r/tool', change: 'modified', via: 'tool', turn: 1 }, { path: '/r/made', change: 'added', via: 'folder', turn: 1 }] }));
older.want(s, 1, [{ since: 8, command: true }]); await settle();
check('the turn of a slash command keeps its files', same(older.get(8).files.map((f) => f.path), ['/r/tool', '/r/made']), JSON.stringify(older.get(8)));
// Every answer is kept, however many turns are in view.
replies.set('sessions.changedFiles', () => ({ files: [] }));
const many = Array.from({ length: 260 }, (_, i) => ({ since: 10 + i })), unknown = () => many.filter((t) => older.get(t.since) === undefined);
calls.length = 0;
while (unknown().length && asks().length < 300) { older.want(s, 1, unknown()); await settle(); }
check('each older turn is asked about once', asks().length === 260 && !unknown().length, String(asks().length));
drew = 1;
older.want(s, 2, []);
check('a chat counted anew forgets them', older.get(5) === undefined);
replies.set('sessions.changedFiles', () => { throw new Error('unknown method'); });
calls.length = 0;
older.want(s, 2, [{ since: 1 }]); await settle();
older.want(s, 2, [{ since: 1 }, { since: 5 }]); await settle();
check('a refusal ends the questions', asks().length === 1 && older.get(1) === undefined && drew === 2, JSON.stringify([asks(), drew]));
socket.frame({ op: 'hello', scope: 'operator', methods: ['sessions.conversation'] });
const may = askFiles('s1', () => {});
calls.length = 0;
may.want(s, 1, [{ since: 1 }]); await settle();
check('nor is anything asked that this phone may not', asks().length === 0);

if (failures.length) { console.error(`test-mobile-next-changes: ${failures.length} of ${checks} checks failed:\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-changes: ${checks} checks: states in words, the diff each state needs, renames, paths from cards, clean files, cut diffs, the branch, recorded turns, what the chat says, the questions about older turns and the estimate`);
process.exit(0);
