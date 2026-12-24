#!/usr/bin/env node
// The phone's Changes list and a file's diff (/m-next's js/views/island.js)
// against a scripted hub: a file's state is said in words, an unchanged
// column says nothing, and the diff asks for what git says is there (new,
// staged, not staged, or both) under the session's folder.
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
    setTimeout(() => this.frame({ op: 'result', id: f.id, result: fn ? fn(f.params) : null }), 0);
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
const { openChanges, openDiff } = await import(pathToFileURL(path.join(JS, 'views/island.js')).href);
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

if (failures.length) { console.error(`test-mobile-next-changes: ${failures.length} of ${checks} checks failed:\n  ` + failures.join('\n  ')); process.exit(1); }
console.log(`test-mobile-next-changes: ${checks} checks: states in words, the diff each state needs, renames, paths from cards, clean files, cut diffs`);
process.exit(0);
