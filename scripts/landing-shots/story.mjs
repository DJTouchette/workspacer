// The made-up story in every picture on the website: project acme, a few
// agents, and what the app's other pages list. The desktop app and the phone
// page both read it through hub.mjs, so they tell the same story.
//
// Conversation items are `sessions.conversation` items (see
// ../chat-states/states.mjs, which also stamps them). Paths, names, numbers
// and codes are invented.
import { toldCall } from '../told-call.mjs';

export const now = Date.now();
export const MIN = 60_000, HOUR = 60 * MIN, DAY = 24 * HOUR;
export const UPLOADER = '/home/dev/acme/uploader', WEB = '/home/dev/acme/web', DOCS = '/home/dev/acme/docs', INFRA = '/home/dev/acme/infra';
/** Today (or `days` from today) at a local time, so times agree with the jobs' own. */
export const at = (hours, minutes = 0, days = 0) => {
  const d = new Date(now + days * DAY);
  d.setHours(hours, minutes, 0, 0);
  return d.getTime();
};
const iso = (ms) => new Date(ms).toISOString();

// ---- Conversations -------------------------------------------------------

/** Items from `minutesAgo` on; each comes `after` seconds after the one before. */
const talk = (minutesAgo, ...items) => {
  let clock = -minutesAgo * 60;
  return items.flat(Infinity).map(({ after = 6, ...item }) => ({ ...item, ago: -(clock += after) }));
};
let n = 0;
const you = (text, more = {}) => ({ kind: 'user_message', text, message_id: `u${++n}`, ...more });
const says = (text, more = {}) => ({ kind: 'assistant_text', text, message_id: `m${++n}`, ...more });
const call = (name, input, content = 'ok', { after = 3, took = 4 } = {}) => {
  const id = `t${++n}`;
  return [{ kind: 'tool_use', id, name, input, ...toldCall(name, input), after }, { kind: 'tool_result', tool_use_id: id, content, after: took }];
};

const TEST = `#[test]
fn carries_on_after_a_sleep() {
    let queue = Queue::half_done();
    queue.sleep();
    queue.wake();
    assert_eq!(queue.next(), 4);
}
`;
const FIX_ONE = { old_string: '        self.next = 0;', new_string: '        // Carry on after the last finished chunk.\n        self.next = self.finished + 1;\n        self.wake.notify_one();' };
const FIX_TWO = { old_string: '    fn resume_chunk(&mut self) {', new_string: '    fn resume_chunk(&mut self) {\n        // Never send a chunk twice.\n        if self.resuming {\n            return;\n        }' };
const BRIEF = 'Review src/queue.rs and tests/sleep.rs. Report anything that can lose or repeat a chunk. Do not edit files.';
const REVIEW = 'One thing to fix: a second wake can send chunk 4 twice. The rest holds.';

const working = { mode: 'responding', ambientState: 'streaming' };
const CLAUDE = 'sonnet', CODEX = 'gpt-5.6-codex';
/** What the app calls those models; the phone page is told by the hub. */
export const MODEL_NAMES = { [CLAUDE]: 'Sonnet', [CODEX]: 'GPT-5.6 Codex' };

/** `row` is laid over the session's row. */
export const SESSIONS = [
  { id: 's-upload', title: 'Fix uploads after sleep',
    row: { cwd: UPLOADER, model: CLAUDE, mode: 'approval', ambientState: 'waiting_approval', pendingRequestId: 'a1',
      pendingApproval: { toolName: 'Bash', toolInput: { command: 'cargo test --workspace', description: 'Run the full suite' } } },
    items: talk(14,
      you('Uploads stop when my laptop sleeps. Find out why, fix it, and get Codex to review the fix.'),
      says('I will read the queue first.'),
      call('Grep', { pattern: 'resume_chunk', path: 'src' }, 'src/queue.rs:85'),
      call('Read', { file_path: `${UPLOADER}/src/queue.rs` }, '85 fn resume_chunk'),
      call('Edit', { file_path: `${UPLOADER}/src/queue.rs`, ...FIX_ONE }, 'Updated.'),
      call('Write', { file_path: `${UPLOADER}/tests/sleep.rs`, content: TEST }, 'Written.'),
      call('Bash', { command: 'cargo test --test sleep' }, 'test result: ok. 1 passed', { took: 48 }),
      call('mcp__workspacer__spawn_agent', { message: BRIEF, label: 'Review the upload queue', provider: 'codex' }, '{"sessionId":"s-review","messageQueued":true}'),
      says('Found it. The queue set its place back to zero on every wake, so the server refused the repeat and the upload waited forever. It now carries on from the last finished chunk, and a new test puts it through a sleep.\n\nCodex is reviewing the change.'),
      you(`[fleet] Worker finished:\n- Review the upload queue (session:s-review, cwd ${UPLOADER}) — last reply: ${REVIEW}\n\nReview each result.`, { after: 240 }),
      call('Edit', { file_path: `${UPLOADER}/src/queue.rs`, ...FIX_TWO }, 'Updated.'),
      says('Good catch from Codex: two wakes in a row could send the same chunk twice. That is fixed too. I want to run the full suite before I commit.')) },

  { id: 's-review', title: 'Review the upload queue', row: { parentSessionId: 's-upload', provider: 'codex', model: CODEX, cwd: UPLOADER },
    items: talk(12, you(BRIEF), says(REVIEW, { after: 200 })) },

  { id: 's-windows', title: 'Check it on Windows', row: { provider: 'codex', model: CODEX, cwd: UPLOADER, ...working },
    items: talk(3, you('Check that uploads carry on after a sleep on Windows.'), says('Reading the power events.')) },

  { id: 's-billing', title: 'Billing export to CSV',
    row: { cwd: WEB, provider: 'codex', model: CODEX, mode: 'question', ambientState: 'waiting_question', pendingRequestId: 'q1',
      pendingQuestions: [{ header: 'Refunds', question: 'How should refunds show in the export?', multiSelect: false, options: [
        { label: 'Their own row', description: 'One row per refund, with a minus amount.' },
        { label: 'A column on the invoice', description: 'One row per invoice, refunds beside it.' }] }] },
    items: talk(26, you('Add a CSV export to the billing page. Finance needs it for the monthly close.'),
      says('The export works for invoices. One thing decides the rest.', { after: 340 })) },

  { id: 's-dark', title: 'Dark mode for settings', row: { cwd: WEB, model: CLAUDE, ...working },
    items: talk(5, you('The settings page ignores dark mode. Fix it.'), says('Three colours are written in by hand. Moving them to the theme.'),
      call('Read', { file_path: `${WEB}/src/settings.css` })) },

  { id: 's-docs', title: 'Write the upload guide', row: { cwd: DOCS, provider: 'codex', model: CODEX, ...working },
    items: talk(9, you('Write a short guide to resumable uploads.'), says('Drafting it from the tests.')) },

  { id: 's-search', title: 'Faster search on long lists', row: { cwd: WEB, model: CLAUDE },
    items: talk(95, you('Search is slow past 5,000 rows. Make it fast and open a pull request.'),
      says('Search now keeps an index and answers in 9 ms on 20,000 rows. The pull request is open.', { after: 1500 }),
      you('[pull request] Updates on acme/web #48 https://github.com/acme/web/pull/48 (2 new):\n\n- CI failed on 4f2a9c1d: 1 of 5 checks (event ci-failed)\n  > CI / build (windows) https://github.com/acme/web/actions/runs/1/job/2\n\n- src/search.ts:88 (thread T1)\n  sam:\n  > Can this skip rows that are hidden?\n\nLook into the failed checks.', { after: 900 }),
      call('Read', { file_path: `${WEB}/src/search.ts` }),
      call('Edit', { file_path: `${WEB}/src/search.ts`, old_string: 'for (const row of rows) add(row);', new_string: 'for (const row of rows) {\n  if (row.hidden) continue;\n  add(row);\n}' }, 'Updated.'),
      call('Bash', { command: 'npm test' }, 'ok', { took: 40 }),
      says('Both are done. The Windows build failed on a path with a backslash, and hidden rows are skipped now. I pushed the fix and answered Sam in the thread.')) },

  { id: 's-deps', title: 'Update dependencies', row: { cwd: UPLOADER, model: CLAUDE },
    items: talk((now - at(7)) / MIN, you('Update what is safe to update.'), says('Eleven updated, two held back. The notes say why.', { after: 540 })) },

  { id: 'juno', title: 'Juno', row: { lookout: true, label: 'Juno', model: CLAUDE, cwd: '/home/dev/.workspacer/lookout' },
    items: talk(4, you('How is the upload fix going? Anything else that needs me?'),
      says('The fix works, and Codex reviewed it. Two agents wait for you:\n\n- **Fix uploads after sleep** wants to run the full test suite\n- **Billing export to CSV** asks how refunds should show\n\n**Faster search on long lists** is finished: the pull request is fixed, and Sam has an answer. Three agents are still working, and nothing is stuck.', { after: 9 })) },
];
/** Finished, and not looked at yet. */
export const UNSEEN = { 's-search': now - 50 * MIN };
export const TRIAGE = { version: 1, pinned: {}, later: {}, done: { 's-deps': { at: now - 60 * MIN } }, resurfaced: {} };

// ---- Changes -------------------------------------------------------------

const added = (text) => text.trimEnd().split('\n').map((line) => `+${line}\n`).join('');
export const DIFFS = {
  'src/queue.rs': `diff --git a/src/queue.rs b/src/queue.rs
--- a/src/queue.rs
+++ b/src/queue.rs
@@ -84,6 +84,12 @@ impl Queue {
     /// Called when the machine wakes.
     fn resume_chunk(&mut self) {
-        self.next = 0;
${added(FIX_TWO.new_string.split('\n').slice(1).join('\n'))}${added(FIX_ONE.new_string)}     }
 
     fn finish(&mut self, chunk: usize) {
`,
  'tests/sleep.rs': `diff --git a/tests/sleep.rs b/tests/sleep.rs\nnew file mode 100644\n--- /dev/null\n+++ b/tests/sleep.rs\n@@ -0,0 +1,7 @@\n${added(TEST)}`,
};
const file = (path, status, plus, minus, uncommitted) => ({ path, oldPath: null, status, added: plus, deleted: minus, uncommitted, untracked: false });
const base = { name: 'origin/main', ref: 'refs/remotes/origin/main', commit: '5dfbc77a'.repeat(5), ahead: 2, source: 'closest' };
/** Where the New session form's worktree would start. */
export const BASES = { start: { name: 'main', commit: base.commit, note: null }, problem: null, branch: 'main', branches: ['main', 'fix-sleep'] };
export const BRANCH = { branch: 'fix-sleep', head: '4f2a9c1d'.repeat(5), base, bases: [base], commits: 2, added: 47, deleted: 8,
  files: [file('docs/uploads.md', 'M', 12, 3, false), file('src/queue.rs', 'M', 7, 1, true), file('src/wake.rs', 'M', 21, 4, false), file('tests/sleep.rs', 'A', 7, 0, true)] };
export const COMMITS = [
  { hash: '4f2a9c1', subject: 'Listen for the wake event on every system', authoredAt: Math.floor((now - 3 * HOUR) / 1000) },
  { hash: 'b81d03e', subject: 'Say what happens to an upload when it sleeps', authoredAt: Math.floor((now - 5 * HOUR) / 1000) },
];
export const gitStatus = (cwd) => (cwd === UPLOADER
  ? { branch: 'fix-sleep', upstream: 'origin/fix-sleep', ahead: 2, behind: 0, root: cwd, files: [{ path: 'src/queue.rs', staged: ' ', unstaged: 'M' }, { path: 'tests/sleep.rs', staged: 'A', unstaged: ' ' }] }
  : { branch: 'main', upstream: 'origin/main', ahead: 0, behind: 0, root: cwd, files: [] });

// ---- Jobs ----------------------------------------------------------------

const run = (jobId, startedAt, took, status = 'ok', detail = '') => ({ jobId, startedAt, finishedAt: startedAt + took, status, detail });
export const RUNS = [
  ...[12, 72, 132, 192, 252, 312].map((ago) => run('j-staging', now - ago * MIN, 1200, 'ok', 'All 6 pages answered.')),
  run('j-deps', at(7), 9 * MIN, 'ok', 'spawned s-deps'),
  run('j-deps', at(7, 0, -1), 2000, 'skipped', 'step 1 output was empty'),
  ...[2, 3, 4, 5].map((days) => run('j-deps', at(7, 0, -days), 7 * MIN, 'ok', 'spawned')),
  ...[3, 10, 17, 24].map((days) => run('j-notes', at(16, 30, -days), 4 * MIN, 'ok', 'spawned h-notes')),
];
const JOBS = [
  { id: 'j-crash', name: 'Triage new crash reports', enabled: false, proposedBy: 'Fix uploads after sleep', trigger: { kind: 'daily', at: '08:30' },
    action: { kind: 'spawn', spawn: { cwd: UPLOADER, provider: 'claude', model: CLAUDE, prompt: 'Read the crash reports from the last day. Group them, and say which are new.' } },
    createdAt: now - 20 * MIN, updatedAt: now - 20 * MIN },
  { id: 'j-deps', name: 'Update dependencies', enabled: true, trigger: { kind: 'daily', at: '07:00' }, nextRunAt: at(7, 0, 1),
    action: { kind: 'spawn', spawn: { cwd: UPLOADER, provider: 'claude', model: CLAUDE, prompt: 'Update what is safe to update.\n\n{{output}}',
      context: [{ kind: 'shell', shell: { command: 'cargo outdated' }, skipIfEmpty: true }] } }, createdAt: now - 40 * DAY, updatedAt: now - 12 * DAY },
  { id: 'j-staging', name: 'Check the staging site', enabled: true, trigger: { kind: 'interval', everyMinutes: 60 }, nextRunAt: now + 48 * MIN,
    action: { kind: 'shell', shell: { command: './scripts/check-staging.sh', cwd: WEB } }, createdAt: now - 21 * DAY, updatedAt: now - 21 * DAY },
  { id: 'j-notes', name: 'Draft the release notes', enabled: true, trigger: { kind: 'daily', at: '16:30', days: [new Date(at(16, 30, -3)).getDay()] }, nextRunAt: at(16, 30, 4),
    action: { kind: 'spawn', spawn: { cwd: DOCS, provider: 'codex', model: CODEX, prompt: 'Draft release notes from the pull requests merged this week.' } }, createdAt: now - 60 * DAY, updatedAt: now - 30 * DAY },
];
export const jobs = () => JOBS.map((j) => ({ ...j, lastRun: RUNS.find((r) => r.jobId === j.id) }));

// ---- Tickets -------------------------------------------------------------

const SITE = 'https://acme.example.com';
const ticket = (key, issueType, title, status, statusCategory, updatedAgo, more = {}) => ({ provider: 'jira', key, url: `${SITE}/browse/${key}`, title, status, statusCategory, issueType,
  priority: 'Medium', assignee: 'Dana Reed', reporter: 'Sam Ortiz', created: iso(now - 6 * DAY), updated: iso(now - updatedAgo), description: '', labels: [], subtasks: [], comments: [], commentsTruncated: false, attachments: [], ...more });
export const TICKETS = [
  ticket('UP-33', 'Story', 'Show the time left on large uploads', 'To Do', 'todo', 2 * HOUR, { labels: ['uploads'],
    description: 'People close the app during a large upload because they cannot see how long it takes.\n\n- Show the time left beside the percent\n- Wait ten seconds before the first number, so it does not jump\n- Say "Less than a minute" at the end',
    comments: [{ id: '10', author: 'Sam Ortiz', body: 'Two customers asked for this last week.', created: iso(now - 26 * HOUR) }] }),
  ticket('UP-31', 'Bug', 'Uploads stop when the laptop sleeps', 'In Progress', 'inProgress', 20 * MIN, { priority: 'High' }),
  ticket('WEB-112', 'Story', 'Export invoices to CSV', 'In Progress', 'inProgress', 40 * MIN),
  ticket('WEB-108', 'Task', 'Search is slow on long lists', 'In Review', 'inProgress', 50 * MIN),
  ticket('WEB-115', 'Bug', 'Settings page ignores dark mode', 'In Progress', 'inProgress', 5 * MIN),
  ticket('UP-29', 'Task', 'Write a guide to resumable uploads', 'In Progress', 'inProgress', 9 * MIN),
];
export const TICKET_PROVIDERS = [{ id: 'jira', label: 'Jira', site: SITE, projects: ['UP', 'WEB'], problems: [], available: true, signedIn: true, transport: 'token', attachments: true, user: 'Dana Reed', canWrite: true }];
export const TICKET_MOVES = [['11', 'To Do', 'todo'], ['31', 'In Review', 'inProgress'], ['41', 'Done', 'done']].map(([id, status, statusCategory]) => ({ id, name: status, status, statusCategory, fields: [] }));

// ---- Projects and history ------------------------------------------------

export const PROJECTS = {
  [UPLOADER]: { label: 'uploader', favourite: true, lastOpened: now - 14 * MIN, color: '#5b8def' },
  [WEB]: { label: 'web', favourite: true, lastOpened: now - 5 * MIN, color: '#8b7cf0' },
  [DOCS]: { label: 'docs', lastOpened: now - 9 * MIN, color: '#3fb68b' },
  [INFRA]: { label: 'infra', lastOpened: now - 2 * DAY, color: '#e0794f' },
};
export const GROUPS = [{ id: 'g-acme', name: 'Acme app', folders: [UPLOADER, WEB], color: '#5b8def', icon: '', createdAt: iso(now - 40 * DAY), updatedAt: iso(now - 9 * DAY) }];

export const HISTORY = [
  ['h-crash', 'claude', 'Crash on very long file names', UPLOADER, 21, 38, 7, 52, 'The app crashes when a file name is longer than 255 bytes.'],
  ['h-login', 'codex', 'Remember the last sign-in', WEB, 23, 24, 4, 31, 'Fill in the email address people used last time.'],
  ['h-flaky', 'claude', 'Find the flaky wake test', UPLOADER, 27, 65, 9, 88, 'tests/wake.rs fails about one run in ten. Find out why.'],
  ['h-notes', 'codex', 'Draft the release notes', DOCS, 66, 12, 1, 9, 'Draft release notes from the pull requests merged this week.'],
  ['h-cert', 'claude', 'Rotate the staging certificate', INFRA, 70, 18, 3, 14, 'The staging certificate runs out on Friday. Write the steps, then do them with me.'],
  ['h-retry', 'claude', 'Wait longer between retries', UPLOADER, 75, 47, 6, 41, 'Retries hit the server too often. Add a growing wait with some jitter.'],
  ['h-invoice', 'codex', 'Invoice page in two columns', WEB, 94, 55, 5, 46, 'Put the totals beside the lines on wide screens.'],
  ['h-faq', 'claude', 'Shorter answers in the FAQ', DOCS, 98, 9, 2, 6, 'The FAQ is too long. Cut every answer to two sentences.'],
  ['h-disk', 'codex', 'Warn before the disk is full', INFRA, 120, 33, 4, 27, 'Tell us at 80 percent, not at 100.'],
  ['h-icons', 'claude', 'One set of icons', WEB, 142, 71, 8, 63, 'We use three icon sets. Move everything to one.'],
].map(([sessionId, provider, title, cwd, hours, minutes, userPrompts, toolCalls, firstPrompt]) => ({ sessionId, provider, cwd, mode: 'stopped', transport: 'stream', archived: false,
  updatedAt: now - hours * HOUR, startedAt: now - hours * HOUR - minutes * MIN, endedAt: now - hours * HOUR, name: title, title, model: provider === 'codex' ? CODEX : CLAUDE,
  hidden: false, onSidebar: false, transcriptCopy: true, firstPrompt, userPrompts, toolCalls }));

// ---- Phones, notifications, terminal -------------------------------------

const month = (ms) => new Date(ms).toLocaleDateString('en-GB', { day: 'numeric', month: 'short', year: 'numeric' });
export const REMOTE = {
  tailscale: { available: true, canServe: true, serveActive: true, magicName: 'studio.example.ts.net' },
  devices: [['triage', 'iPhone', 9], ['operator', 'iPad', 23]].map(([scope, name, days]) => ({ id: `d-${name}`, scope, label: `Remote Control: ${scope} device`, created: iso(now - days * DAY),
    expires: iso(now + (90 - days) * DAY), deviceName: `${name} (paired ${month(now - days * DAY)})`, mayApproveTickets: scope === 'operator', approvesTickets: false })),
  // Spells out that it is made up, for anyone who scans the picture.
  code: () => ({ code: 'MADE-UP-CODE-FOR-A-PICTURE', scope: 'triage', expires: iso(Date.now() + 10 * MIN - 2000) }),
};
const dim = '\x1b[2m', green = '\x1b[32m', blue = '\x1b[1;34m', off = '\x1b[0m';
const prompt = `${blue}uploader${off} ${dim}fix-sleep${off} $ `;
export const TERMINAL = [
  `${prompt}git status --short`, ' M src/queue.rs', `${green}A ${off} tests/sleep.rs`,
  `${prompt}cargo test --test sleep`, `${green}    Finished${off} test profile in 2.41s`, `${green}     Running${off} tests/sleep.rs`, '',
  'running 1 test', `test carries_on_after_a_sleep ... ${green}ok${off}`, '', `test result: ${green}ok${off}. 1 passed; 0 failed; finished in 0.62s`, prompt,
].join('\r\n');
